//! Video composed by the GPU (decision 0044): a frame the display's planes
//! won't take, drawn into the frame the UI is drawn over.
//!
//! Three kinds of frames:
//! - pixels made by the CPU (BGRX, the screen's size): uploaded into a
//!   texture and drawn as they are;
//! - Y'CbCr made by the CPU (XV30, the screen's size: HDR decoded in
//!   software, or copied out of a decoder whose surfaces can't be
//!   imported): uploaded into a 10-bit texture and converted by the
//!   shader below, as the decoder's surfaces are;
//! - surfaces of the GPU's decoder (DMA-BUFs, NV12 or P010): each plane
//!   imported as an EGLImage (R8 and GR88, or R16 and GR1616), and
//!   converted by a shader: YCbCr to RGB with the frame's matrix and range,
//!   and HDR (PQ, HLG) to SDR with the tone mapping curves of
//!   `src/lib/av/csrc/tonemap.c` (decision 0012), the same maths on every
//!   vendor.
//!
//! It draws with OpenGL ES 3 inside FemtoVG's frame (Slint's
//! `BeforeRendering`), after the clear and before the UI, and leaves the GL
//! state it touched as it found it. On a GPU with OpenGL ES 2 only (the
//! Raspberry Pi 3's VideoCore IV, decision 0053) the same shaders run as
//! GLSL ES 1.00, and only 8-bit pictures are drawn: BGRX, NV12 surfaces,
//! subtitles and the UI plane's final pass; 10-bit ones (P010, XV30, the
//! HDR final pass) are refused, and the CPU makes those.
//!
//! Where the frame FemtoVG drew can't be shown as it is, a final pass makes
//! the one the display shows ([`Compositor::begin_target`]): the UI copied
//! into a texture, then drawn into a buffer of the display's own (GBM,
//! scanned out as it is) over what goes under it, converted into the TV's
//! HDR signal if it is in one. Two uses: the UI plane above video on a
//! plane (ARGB8888, its transparency kept, the subtitles under the UI), and
//! the whole screen while the TV is in HDR (10 bits: ARGB2101010, shown as
//! XRGB; video in the signal as it is, the UI converted as
//! `matte_display::hdr::SdrInHdr` does on the CPU). No pixel goes through
//! the CPU either way.

use crate::ffi::*;
use crate::Gles;
use glow::HasContext;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// DRM formats of single planes, for importing a plane of a YCbCr surface.
const R8: u32 = u32::from_le_bytes(*b"R8  ");
const GR88: u32 = u32::from_le_bytes(*b"GR88");
const R16: u32 = u32::from_le_bytes(*b"R16 ");
const GR1616: u32 = u32::from_le_bytes(*b"GR32");
pub const NV12: u32 = u32::from_le_bytes(*b"NV12");
pub const P010: u32 = u32::from_le_bytes(*b"P010");

/// A DMA-BUF plane as an EGLImage, bound to a texture of its own.
struct Plane {
    l: Rc<crate::Libs>,
    display: EGLDisplay,
    image: EGLImage,
    texture: glow::Texture,
}

impl Drop for Plane {
    fn drop(&mut self) {
        if let Some(destroy) = self.l.ext.destroy_image {
            unsafe { destroy(self.display, self.image) };
        }
        // The texture goes with the compositor's context (see `Surface`).
    }
}

/// A picture another process's GPU drew (an app's frame), imported once:
/// its texture is drawn by Slint like any image.
pub struct RgbaImage {
    plane: Plane,
    pub size: (u32, u32),
}

impl RgbaImage {
    /// The GL texture (for `slint::BorrowedOpenGLTextureBuilder`).
    pub fn texture(&self) -> std::num::NonZeroU32 {
        self.plane.texture.0
    }
}

/// A decoder surface imported for drawing: its luma and chroma planes.
pub struct Surface {
    y: Plane,
    uv: Plane,
    size: (u32, u32),
    ten_bit: bool,
}

/// One plane of a DMA-BUF: its fd, offset and pitch.
#[derive(Clone, Copy)]
pub struct DmabufPlane<'a> {
    pub fd: BorrowedFd<'a>,
    pub offset: u32,
    pub pitch: u32,
}

/// How a YCbCr picture is drawn: its rectangle in the surface (x, y, w, h,
/// pixels), where it goes on the screen, its matrix (0 BT.601, 1 BT.709, 2
/// BT.2020) and range, and its transfer (0 SDR, 1 PQ, 2 HLG) with the tone
/// mapping curve (as tonemap.h) and the content's peak (nits) for HDR.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YuvDraw {
    pub src: [u32; 4],
    pub dst: (i32, i32, u32, u32),
    pub encoding: u8,
    pub full_range: bool,
    pub transfer: u8,
    pub tone: u8,
    pub peak_nits: f32,
}

/// What goes under the UI this frame.
pub enum Frame<'a> {
    /// The CPU's picture at the screen's size, BGRX (`stride` bytes a row),
    /// or (`deep`) XRGB2101010, already in the TV's HDR signal. `new`:
    /// other pixels than the last time (they are uploaded).
    Bgrx {
        dst: (i32, i32, u32, u32),
        size: (u32, u32),
        stride: usize,
        pixels: &'a [u8],
        new: bool,
        deep: bool,
    },
    Yuv(&'a Surface, YuvDraw),
    /// The CPU's picture at the screen's size in Y'CbCr: XV30 (packed
    /// 10-bit 4:4:4; Cb in the low bits, then Y, then Cr), the bars black
    /// in it, converted as [`Frame::Yuv`] is with `draw`'s matrix, range
    /// and HDR (its `src` and `dst` aren't used: the whole buffer is drawn).
    Packed {
        size: (u32, u32),
        stride: usize,
        pixels: &'a [u8],
        new: bool,
        draw: YuvDraw,
    },
}

/// Subtitles over the picture: premultiplied BGRA rows of the screen's
/// size (`stride` bytes a row), only `rows` (start, end) holding any;
/// `new` if they changed since the last time (they are uploaded).
#[derive(Clone, Copy)]
pub struct Subtitles<'a> {
    pub pixels: &'a [u8],
    pub stride: usize,
    pub rows: (u32, u32),
    pub new: bool,
}

struct Program {
    program: glow::Program,
    loc: Vec<Option<glow::UniformLocation>>,
    y_dir: Option<glow::UniformLocation>,
}

/// A screen-sized texture: its size, and whether it holds 10-bit pixels.
type ScreenTexture = Option<(glow::Texture, (u32, u32), bool)>;

/// A buffer the final pass draws into, for the display to show as it is:
/// the GBM buffer object, how the display takes it, the same memory as a
/// texture to draw into, and whether the display still has it.
struct TargetBo {
    bo: *mut std::ffi::c_void,
    buffer: crate::Buffer,
    plane: Plane,
    fbo: glow::Framebuffer,
    busy: bool,
}

/// The final pass's buffers of one format and size.
struct Target {
    fourcc: u32,
    size: (u32, u32),
    bos: Vec<TargetBo>,
}

/// Each target starts with two buffers (presenting waits for the screen:
/// one shown, one drawn), and takes a third if the display keeps both.
const TARGET_BUFFERS: usize = 3;

/// Keys of the final pass's buffers: apart from the window surface's
/// (pointers, below 2^47), never used twice.
static NEXT_KEY: AtomicU64 = AtomicU64::new(1 << 62);

pub struct Compositor {
    gl: glow::Context,
    l: Rc<crate::Libs>,
    display: EGLDisplay,
    /// The GBM device of the context (its `Gles` outlives this).
    device: *mut std::ffi::c_void,
    rgb: Program,
    yuv: Program,
    ui: Program,
    /// The CPU's frames, subtitles, the UI for the final pass: textures of
    /// the screen's size.
    frame: ScreenTexture,
    subs: ScreenTexture,
    ui_frame: ScreenTexture,
    /// Textures of surfaces let go of: deleted when the context is current.
    dead: Vec<glow::Texture>,
    targets: Vec<Target>,
    /// The final pass under way: the target and buffer drawn into, and the
    /// framebuffer bound before.
    bound: Option<(usize, usize, Option<glow::Framebuffer>)>,
    /// Into a window's frame (1) or a buffer's (-1, rows top-down).
    y_dir: f32,
    /// OpenGL ES 3, or 2 only.
    es: Es,
    /// Uploads can skip into a row (UNPACK_ROW_LENGTH: ES 3, or ES 2 with
    /// GL_EXT_unpack_subimage); else a picture narrower than its rows goes
    /// up a row at a time.
    row_length: bool,
}

const VERTEX: &str = r#"#version 300 es
uniform vec2 screen;
uniform vec4 dst; // x, y, w, h in screen pixels, from the top left
uniform vec4 src; // in texture coordinates
uniform float y_dir; // 1 into a window's frame, -1 into a buffer's (rows top-down)
out vec2 uv;
void main() {
    vec2 c = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    uv = src.xy + c * src.zw;
    vec2 p = (dst.xy + c * dst.zw) / screen;
    gl_Position = vec4(p.x * 2.0 - 1.0, (1.0 - p.y * 2.0) * y_dir, 0.0, 1.0);
}
"#;

/// [`VERTEX`] for OpenGL ES 2 (GLSL ES 1.00 has no `gl_VertexID`): the
/// corner from a buffer of the four, attribute [`Es::corner`].
const VERTEX_100: &str = r#"#version 100
attribute vec2 corner;
uniform vec2 screen;
uniform vec4 dst;
uniform vec4 src;
uniform float y_dir;
varying vec2 uv;
void main() {
    vec2 c = corner;
    uv = src.xy + c * src.zw;
    vec2 p = (dst.xy + c * dst.zw) / screen;
    gl_Position = vec4(p.x * 2.0 - 1.0, (1.0 - p.y * 2.0) * y_dir, 0.0, 1.0);
}
"#;

/// The corners, in the order `gl_VertexID` gives them in [`VERTEX`].
const CORNERS: [f32; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];

/// A fragment shader below as GLSL ES 1.00, for OpenGL ES 2: `texture2D`,
/// `varying` in, `gl_FragColor` out, and high precision where the GPU has
/// it (the shaders are written so that nothing else differs).
fn glsl_100(fragment: &str) -> String {
    fragment
        .replacen(
            "#version 300 es\nprecision highp float;\n",
            "#version 100\n\
             #ifdef GL_FRAGMENT_PRECISION_HIGH\nprecision highp float;\n\
             #else\nprecision mediump float;\n#endif\n\
             #define color gl_FragColor\n",
            1,
        )
        .replace("\nin vec2 uv;\n", "\nvarying vec2 uv;\n")
        .replace("\nout vec4 color;\n", "\n")
        .replace("texture(", "texture2D(")
}

/// The OpenGL ES the context has (decision 0053).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Es {
    /// 3: the shaders as written, 10-bit textures.
    Three,
    /// 2 only: the shaders as GLSL ES 1.00, the corners from a buffer of
    /// ours on attribute `corner`, 8-bit textures; no separate read and
    /// draw framebuffers.
    Two { corners: glow::Buffer, corner: u32 },
}

impl Es {
    /// Where a framebuffer is bound to draw into, and its binding.
    fn draw_fb(self) -> (u32, u32) {
        match self {
            Es::Three => (glow::DRAW_FRAMEBUFFER, glow::DRAW_FRAMEBUFFER_BINDING),
            Es::Two { .. } => (glow::FRAMEBUFFER, glow::FRAMEBUFFER_BINDING),
        }
    }

    /// Where a framebuffer is bound to read from, and its binding.
    fn read_fb(self) -> (u32, u32) {
        match self {
            Es::Three => (glow::READ_FRAMEBUFFER, glow::READ_FRAMEBUFFER_BINDING),
            Es::Two { .. } => (glow::FRAMEBUFFER, glow::FRAMEBUFFER_BINDING),
        }
    }

    /// Draw the quad of the bound program (TRIANGLE_STRIP, four corners).
    /// With ES 2, our attribute is on only for the draw, and the buffer
    /// bound before is bound again.
    unsafe fn quad(self, gl: &glow::Context) {
        match self {
            Es::Three => gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4),
            Es::Two { corners, corner } => {
                let saved = gl.get_parameter_buffer(glow::ARRAY_BUFFER_BINDING);
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(corners));
                gl.enable_vertex_attrib_array(corner);
                gl.vertex_attrib_pointer_f32(corner, 2, glow::FLOAT, false, 0, 0);
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                gl.disable_vertex_attrib_array(corner);
                gl.bind_buffer(glow::ARRAY_BUFFER, saved);
            }
        }
    }
}

/// BGRX (or premultiplied BGRA) bytes uploaded as RGBA: swapped back.
const RGB: &str = r#"#version 300 es
precision highp float;
uniform sampler2D tex;
uniform float opaque;
in vec2 uv;
out vec4 color;
void main() {
    vec4 t = texture(tex, uv);
    color = vec4(t.bgr, max(t.a, opaque));
}
"#;

const YUV: &str = r#"#version 300 es
precision highp float;
uniform sampler2D tex_y;
uniform sampler2D tex_uv;
uniform float code_scale;  // texture value to code value
uniform vec3 offsets;      // Y, Cb, Cr codes taken off
uniform vec3 ranges;       // and the span they are divided by
uniform mat3 to_rgb;       // Y'CbCr to R'G'B'
uniform int transfer;      // 0 SDR, 1 PQ, 2 HLG
uniform int profile;       // tone mapping curve
uniform float peak;        // content's peak (nits)
uniform int bt2020;        // primaries to convert to BT.709
uniform float chroma_shift; // left-sited chroma: half a luma pixel, in uv
uniform int xv30;          // tex_y holds Cb, Y, Cr (XV30 as RGB10_A2)
in vec2 uv;
out vec4 color;

const float M1 = 2610.0 / 16384.0;
const float M2 = 2523.0 / 4096.0 * 128.0;
const float C1 = 3424.0 / 4096.0;
const float C2 = 2413.0 / 4096.0 * 32.0;
const float C3 = 2392.0 / 4096.0 * 32.0;
const float SDR_WHITE = 203.0;

float pq_to_nits(float e) {
    float p = pow(max(e, 0.0), 1.0 / M2);
    return 10000.0 * pow(max(p - C1, 0.0) / (C2 - C3 * p), 1.0 / M1);
}

float nits_to_pq(float l) {
    float y = pow(max(l, 0.0) / 10000.0, M1);
    return pow((C1 + C2 * y) / (1.0 + C3 * y), M2);
}

float hlg_to_scene(float e) {
    const float a = 0.17883277, b = 0.28466892, c = 0.55991073;
    return e <= 0.5 ? e * e / 3.0 : (exp((e - c) / a) + b) / 12.0;
}

float bt2390(float l, float pk) {
    if (pk <= SDR_WHITE) return min(l / SDR_WHITE, 1.0);
    float pw = nits_to_pq(pk);
    float e1 = nits_to_pq(l) / pw;
    float max_lum = nits_to_pq(SDR_WHITE) / pw;
    float ks = 1.5 * max_lum - 0.5;
    if (e1 >= 1.0) return 1.0;
    float e2 = e1;
    if (e1 > ks) {
        float t = (e1 - ks) / (1.0 - ks), t2 = t * t, t3 = t2 * t;
        e2 = (2.0 * t3 - 3.0 * t2 + 1.0) * ks + (t3 - 2.0 * t2 + t) * (1.0 - ks)
            + (-2.0 * t3 + 3.0 * t2) * max_lum;
    }
    return min(pq_to_nits(e2 * pw) / SDR_WHITE, 1.0);
}

float hable(float x) {
    const float a = 0.15, b = 0.50, c = 0.10, d = 0.20, e = 0.02, f = 0.30;
    return (x * (a * x + c * b) + d * e) / (x * (a * x + b) + d * f) - e / f;
}

float curve(float l, float pk) {
    if (l <= 0.0) return 0.0;
    if (profile == 1) return bt2390(l * 1.5, pk * 1.5);
    if (profile == 2) {
        float x = l / SDR_WHITE * 2.0, w = max(pk, SDR_WHITE) / SDR_WHITE * 2.0;
        return min(hable(x) / hable(w), 1.0);
    }
    if (profile == 3) return min(l / SDR_WHITE, 1.0);
    return bt2390(l, pk);
}

void main() {
    float y;
    vec2 c;
    if (xv30 != 0) {
        vec3 t = texture(tex_y, uv).rgb * code_scale;
        y = t.g;
        c = t.rb;
    } else {
        y = texture(tex_y, uv).r * code_scale;
        // 4:2:0 chroma of MPEG codecs sits on the even luma columns, not
        // between two: where bilinear sampling assumes it, half a luma
        // pixel to the right.
        c = texture(tex_uv, uv + vec2(chroma_shift, 0.0)).rg * code_scale;
    }
    vec3 ycc = (vec3(y, c) - offsets) / ranges;
    vec3 rgb = clamp(to_rgb * ycc, 0.0, 1.0);
    if (transfer != 0) {
        vec3 lin;
        if (transfer == 1) {
            lin = vec3(pq_to_nits(rgb.r), pq_to_nits(rgb.g), pq_to_nits(rgb.b));
        } else {
            // HLG: scene light, then the OOTF of a 1000-nit screen.
            lin = vec3(hlg_to_scene(rgb.r), hlg_to_scene(rgb.g), hlg_to_scene(rgb.b));
            float ys = dot(vec3(0.2627, 0.6780, 0.0593), lin);
            lin *= 1000.0 * pow(max(ys, 0.0), 0.2);
        }
        // One gain for the three channels, from the brightest: hues stay.
        float mx = max(max(lin.r, lin.g), max(lin.b, 1e-3));
        lin *= curve(mx, peak) / mx;
        if (bt2020 != 0) {
            lin = mat3(1.6605, -0.1246, -0.0182,
                       -0.5876, 1.1329, -0.1006,
                       -0.0728, -0.0083, 1.1187) * lin;
        }
        rgb = pow(clamp(lin, 0.0, 1.0), vec3(1.0 / 2.4));
        // Dithered to 8 bits: the 10-bit source's gradients don't band.
        float n = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715))));
        rgb += (n - 0.5) / 255.0;
    }
    color = vec4(rgb, 1.0);
}
"#;

/// The UI (premultiplied RGBA, SDR: BT.709, gamma 2.4) as it is, or
/// converted into the TV's HDR signal: BT.2020 primaries, SDR white at the
/// reference white of BT.2408 (203 nits in PQ, 75% in HLG), as a TV shows
/// SDR in HDR mode; premultiplied again in the signal's code values, which
/// is how the CPU blends it over video (`matte_display::hdr`).
const UI: &str = r#"#version 300 es
precision highp float;
uniform sampler2D tex;
uniform int signal; // 0 as it is, 1 PQ, 2 HLG
in vec2 uv;
out vec4 color;

const float M1 = 2610.0 / 16384.0;
const float M2 = 2523.0 / 4096.0 * 128.0;
const float C1 = 3424.0 / 4096.0;
const float C2 = 2413.0 / 4096.0 * 32.0;
const float C3 = 2392.0 / 4096.0 * 32.0;

vec3 nits_to_pq(vec3 l) {
    vec3 y = pow(max(l, 0.0) / 10000.0, vec3(M1));
    return pow((C1 + C2 * y) / (1.0 + C3 * y), vec3(M2));
}

float hlg(float s) {
    const float a = 0.17883277, b = 0.28466892, c = 0.55991073;
    return s <= 1.0 / 12.0 ? sqrt(3.0 * max(s, 0.0)) : a * log(12.0 * s - b) + c;
}

void main() {
    vec4 t = texture(tex, uv);
    if (signal == 0 || t.a <= 0.0) {
        color = t;
        return;
    }
    vec3 lin = pow(clamp(t.rgb / t.a, 0.0, 1.0), vec3(2.4));
    // BT.709 to BT.2020 (BT.2087), in linear light.
    lin = mat3(0.6274, 0.0691, 0.0164,
               0.3293, 0.9195, 0.0880,
               0.0433, 0.0114, 0.8956) * lin;
    vec3 e = signal == 1
        ? nits_to_pq(lin * 203.0)
        : vec3(hlg(lin.r * 0.2647), hlg(lin.g * 0.2647), hlg(lin.b * 0.2647));
    color = vec4(e * t.a, t.a);
}
"#;

/// The uniforms of each program, in the order of `loc`.
const UI_UNIFORMS: &[&str] = &["screen", "dst", "src", "tex", "signal"];
const RGB_UNIFORMS: &[&str] = &["screen", "dst", "src", "tex", "opaque"];
const YUV_UNIFORMS: &[&str] = &[
    "screen",
    "dst",
    "src",
    "tex_y",
    "tex_uv",
    "code_scale",
    "offsets",
    "ranges",
    "to_rgb",
    "transfer",
    "profile",
    "peak",
    "bt2020",
    "chroma_shift",
    "xv30",
];

unsafe fn program(
    gl: &glow::Context,
    es: Es,
    fragment: &str,
    uniforms: &[&str],
) -> Result<Program, String> {
    let p = gl.create_program()?;
    let mut shaders = Vec::new();
    let (vertex, fragment) = match es {
        Es::Three => (VERTEX, fragment.to_string()),
        Es::Two { corner, .. } => {
            gl.bind_attrib_location(p, corner, "corner");
            (VERTEX_100, glsl_100(fragment))
        }
    };
    for (kind, src) in [
        (glow::VERTEX_SHADER, vertex),
        (glow::FRAGMENT_SHADER, fragment.as_str()),
    ] {
        let s = gl.create_shader(kind)?;
        gl.shader_source(s, src);
        gl.compile_shader(s);
        if !gl.get_shader_compile_status(s) {
            let log = gl.get_shader_info_log(s);
            gl.delete_shader(s);
            gl.delete_program(p);
            return Err(format!("shader: {log}"));
        }
        gl.attach_shader(p, s);
        shaders.push(s);
    }
    gl.link_program(p);
    for s in shaders {
        gl.detach_shader(p, s);
        gl.delete_shader(s);
    }
    if !gl.get_program_link_status(p) {
        let log = gl.get_program_info_log(p);
        gl.delete_program(p);
        return Err(format!("program: {log}"));
    }
    let loc = uniforms
        .iter()
        .map(|u| gl.get_uniform_location(p, u))
        .collect();
    let y_dir = gl.get_uniform_location(p, "y_dir");
    Ok(Program {
        program: p,
        loc,
        y_dir,
    })
}

/// Y'CbCr to R'G'B' for a matrix (0 BT.601, 1 BT.709, 2 BT.2020), as GL's
/// column-major mat3.
fn ycbcr_matrix(encoding: u8) -> [f32; 9] {
    let (kr, kb) = match encoding {
        0 => (0.299, 0.114),
        2 => (0.2627, 0.0593),
        _ => (0.2126, 0.0722),
    };
    let kg = 1.0 - kr - kb;
    // R = Y + 2(1-Kr) Cr; B = Y + 2(1-Kb) Cb; G = (Y - Kr R - Kb B) / Kg.
    let rv = 2.0 * (1.0 - kr);
    let bu = 2.0 * (1.0 - kb);
    let gu = -kb * bu / kg;
    let gv = -kr * rv / kg;
    [1.0, 1.0, 1.0, 0.0, gu, bu, rv, gv, 0.0]
}

/// Code offsets and spans of Y, Cb, Cr for a bit depth and range.
fn code_range(bits: u32, full: bool) -> ([f32; 3], [f32; 3]) {
    let s = (1u32 << (bits - 8)) as f32;
    let max = ((1u32 << bits) - 1) as f32;
    let mid = 128.0 * s;
    if full {
        ([0.0, mid, mid], [max, max, max])
    } else {
        ([16.0 * s, mid, mid], [219.0 * s, 224.0 * s, 224.0 * s])
    }
}

/// GL state the compositor changes, to put back.
struct Saved {
    program: Option<glow::Program>,
    active: i32,
    tex: [Option<glow::Texture>; 2],
    blend: bool,
    blend_func: [i32; 4],
    scissor: bool,
    stencil: bool,
    viewport: [i32; 4],
}

impl Compositor {
    /// The programs, in `g`'s context (current). Fails without OpenGL ES 2
    /// or 3, or without EGL's DMA-BUF import (then video is composed by the
    /// CPU). With ES 2, 8-bit pictures only ([`Self::ten_bit`]).
    pub fn new(g: &Gles) -> Result<Self, String> {
        if !g.egl_extensions.contains("EGL_EXT_image_dma_buf_import") {
            return Err("EGL can't import DMA-BUFs".into());
        }
        let l = g.l.clone();
        if l.ext.create_image.is_none() || l.ext.image_target_texture_2d.is_none() {
            return Err("no EGLImage functions".into());
        }
        let gl = unsafe { glow::Context::from_loader_function_cstr(|n| g.get_proc_address(n)) };
        let v = gl.version();
        if !v.is_embedded || v.major < 2 {
            return Err(format!(
                "OpenGL ES 2 or 3 needed, this is {}.{}",
                v.major, v.minor
            ));
        }
        let es = if v.major >= 3 {
            Es::Three
        } else {
            unsafe {
                // The last attribute: FemtoVG's are the first ones.
                let max = gl.get_parameter_i32(glow::MAX_VERTEX_ATTRIBS);
                let corners = gl.create_buffer()?;
                let saved = gl.get_parameter_buffer(glow::ARRAY_BUFFER_BINDING);
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(corners));
                let bytes: Vec<u8> = CORNERS.iter().flat_map(|c| c.to_ne_bytes()).collect();
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
                gl.bind_buffer(glow::ARRAY_BUFFER, saved);
                Es::Two {
                    corners,
                    corner: max.max(1) as u32 - 1,
                }
            }
        };
        let row_length =
            es == Es::Three || gl.supported_extensions().contains("GL_EXT_unpack_subimage");
        let programs = unsafe {
            (|| {
                Ok::<_, String>((
                    program(&gl, es, RGB, RGB_UNIFORMS)?,
                    program(&gl, es, YUV, YUV_UNIFORMS)?,
                    program(&gl, es, UI, UI_UNIFORMS)?,
                ))
            })()
        };
        let (rgb, yuv, ui) = match programs {
            Ok(p) => p,
            Err(e) => {
                if let Es::Two { corners, .. } = es {
                    unsafe { gl.delete_buffer(corners) };
                }
                return Err(e);
            }
        };
        Ok(Self {
            gl,
            l,
            display: g.display,
            device: g.device,
            rgb,
            yuv,
            ui,
            frame: None,
            subs: None,
            ui_frame: None,
            dead: Vec::new(),
            targets: Vec::new(),
            bound: None,
            y_dir: 1.0,
            es,
            row_length,
        })
    }

    /// It draws 10-bit pictures: P010 surfaces, the CPU's XV30, HDR
    /// tone-mapped for an SDR screen, the final pass into an HDR signal.
    /// Not with OpenGL ES 2 (decision 0053): the CPU makes those.
    pub fn ten_bit(&self) -> bool {
        self.es == Es::Three
    }

    /// Import a decoder surface (NV12 or P010, `planes[0]` luma,
    /// `planes[1]` chroma), for [`Frame::Yuv`]. The context must be
    /// current.
    pub fn import(
        &mut self,
        size: (u32, u32),
        fourcc: u32,
        modifier: u64,
        planes: [DmabufPlane<'_>; 2],
    ) -> Result<Surface, String> {
        let (luma, chroma, ten_bit) = match fourcc {
            NV12 => (R8, GR88, false),
            P010 if !self.ten_bit() => {
                return Err("can't draw P010 with OpenGL ES 2".into());
            }
            P010 => (R16, GR1616, true),
            f => {
                return Err(format!(
                    "can't draw {}",
                    String::from_utf8_lossy(&f.to_le_bytes())
                ))
            }
        };
        let half = (size.0.div_ceil(2), size.1.div_ceil(2));
        let y = self.plane(size, luma, modifier, &[planes[0]])?;
        let uv = self.plane(half, chroma, modifier, &[planes[1]])?;
        Ok(Surface {
            y,
            uv,
            size,
            ten_bit,
        })
    }

    /// Import an RGB picture (ARGB8888 and the like; a compressed layout
    /// may have more than one plane), for drawing as a texture.
    pub fn import_rgba(
        &mut self,
        size: (u32, u32),
        fourcc: u32,
        modifier: u64,
        planes: &[DmabufPlane<'_>],
    ) -> Result<RgbaImage, String> {
        if planes.is_empty() || planes.len() > 4 {
            return Err(format!("{} planes", planes.len()));
        }
        Ok(RgbaImage {
            plane: self.plane(size, fourcc, modifier, planes)?,
            size,
        })
    }

    /// Let go of an imported picture (its texture goes the next time the
    /// context is current).
    pub fn release_rgba(&mut self, i: RgbaImage) {
        self.dead.push(i.plane.texture);
    }

    fn plane(
        &mut self,
        (w, h): (u32, u32),
        fourcc: u32,
        modifier: u64,
        planes: &[DmabufPlane<'_>],
    ) -> Result<Plane, String> {
        let mut a = vec![
            EGL_WIDTH,
            w as i32,
            EGL_HEIGHT,
            h as i32,
            EGL_LINUX_DRM_FOURCC_EXT,
            fourcc as i32,
        ];
        for (p, keys) in planes.iter().zip(EGL_DMA_BUF_PLANES) {
            a.extend_from_slice(&[
                keys[0],
                p.fd.as_raw_fd(),
                keys[1],
                p.offset as i32,
                keys[2],
                p.pitch as i32,
            ]);
            if modifier != crate::MOD_INVALID {
                a.extend_from_slice(&[
                    keys[3],
                    modifier as u32 as i32,
                    keys[4],
                    (modifier >> 32) as u32 as i32,
                ]);
            }
        }
        a.push(EGL_NONE);
        let create = self.l.ext.create_image.unwrap();
        let image = unsafe {
            create(
                self.display,
                std::ptr::null_mut(),
                EGL_LINUX_DMA_BUF_EXT,
                std::ptr::null_mut(),
                a.as_ptr(),
            )
        };
        if image.is_null() {
            return Err(self.l.error("eglCreateImage(DMA-BUF plane)"));
        }
        let gl = &self.gl;
        unsafe {
            let saved = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let texture = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            (self.l.ext.image_target_texture_2d.unwrap())(glow::TEXTURE_2D, image);
            let err = gl.get_error();
            for (k, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
            }
            gl.bind_texture(glow::TEXTURE_2D, saved);
            let plane = Plane {
                l: self.l.clone(),
                display: self.display,
                image,
                texture,
            };
            if err != glow::NO_ERROR {
                gl.delete_texture(texture);
                return Err(format!(
                    "the GPU can't sample {} (GL error {err:#x})",
                    String::from_utf8_lossy(&fourcc.to_le_bytes())
                ));
            }
            Ok(plane)
        }
    }

    /// Let go of a surface (its textures go the next time the context is
    /// current: now if it is).
    pub fn release(&mut self, s: Surface) {
        self.dead.push(s.y.texture);
        self.dead.push(s.uv.texture);
    }

    /// The UI just drawn into the window's frame (FemtoVG's, not swapped),
    /// copied into a texture for [`Self::draw_ui`]. The context must be
    /// current; call it before [`Self::begin_target`].
    pub fn grab_ui(&mut self, size: (u32, u32)) -> Result<(), String> {
        unsafe {
            let gl = &self.gl;
            let active = gl.get_parameter_i32(glow::ACTIVE_TEXTURE);
            gl.active_texture(glow::TEXTURE0);
            let saved_tex = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let (read, binding) = self.es.read_fb();
            let saved_read = gl.get_parameter_framebuffer(binding);
            let r = Self::screen_texture(gl, self.es, &mut self.ui_frame, size, false).map(|t| {
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                gl.bind_framebuffer(read, None);
                gl.copy_tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    0,
                    0,
                    size.0 as i32,
                    size.1 as i32,
                );
            });
            gl.bind_framebuffer(read, saved_read);
            gl.bind_texture(glow::TEXTURE_2D, saved_tex);
            gl.active_texture(active as u32);
            r?;
            match gl.get_error() {
                glow::NO_ERROR => Ok(()),
                e => Err(format!("copying the UI failed (GL error {e:#x})")),
            }
        }
    }

    /// Start the final pass: one of the buffers of `fourcc` at `size` the
    /// display doesn't have, bound and cleared to `clear` (RGBA). Made the
    /// first time with one of `modifiers()` (those the display's plane
    /// takes; none or none that works: the driver's own layout for
    /// scanout). Buffers of another size go. Draw with [`Self::draw`] and
    /// [`Self::draw_ui`], then [`Self::end_target`].
    pub fn begin_target(
        &mut self,
        size: (u32, u32),
        fourcc: u32,
        modifiers: impl FnOnce() -> Vec<u64>,
        clear: [f32; 4],
    ) -> Result<(), String> {
        if self.bound.is_some() {
            return Err("a final pass is already under way".into());
        }
        self.drop_targets(|t| t.size != size);
        let ti = match self
            .targets
            .iter()
            .position(|t| t.fourcc == fourcc && t.size == size)
        {
            Some(i) => i,
            None => {
                let mods = modifiers();
                let mut bos = Vec::new();
                for _ in 0..2 {
                    match self.make_bo(size, fourcc, &mods) {
                        Ok(b) => bos.push(b),
                        Err(e) => {
                            for b in bos {
                                self.destroy_bo(b);
                            }
                            return Err(e);
                        }
                    }
                }
                log::info!(
                    "gl: final pass into {} {}x{} buffers, modifier {:#x}",
                    String::from_utf8_lossy(&fourcc.to_le_bytes()),
                    size.0,
                    size.1,
                    bos[0].buffer.modifier
                );
                self.targets.push(Target { fourcc, size, bos });
                self.targets.len() - 1
            }
        };
        let bi = match self.targets[ti].bos.iter().position(|b| !b.busy) {
            Some(i) => i,
            None if self.targets[ti].bos.len() < TARGET_BUFFERS => {
                // The layout the others got.
                let mods = [self.targets[ti].bos[0].buffer.modifier];
                let b = self.make_bo(size, fourcc, &mods)?;
                self.targets[ti].bos.push(b);
                self.targets[ti].bos.len() - 1
            }
            None => return Err("the display still has every buffer of the final pass".into()),
        };
        unsafe {
            let gl = &self.gl;
            for t in self.dead.drain(..) {
                gl.delete_texture(t);
            }
            let (draw, binding) = self.es.draw_fb();
            let saved = gl.get_parameter_framebuffer(binding);
            let mut cc = [0f32; 4];
            gl.get_parameter_f32_slice(glow::COLOR_CLEAR_VALUE, &mut cc);
            let scissor = gl.is_enabled(glow::SCISSOR_TEST);
            gl.bind_framebuffer(draw, Some(self.targets[ti].bos[bi].fbo));
            gl.disable(glow::SCISSOR_TEST);
            gl.color_mask(true, true, true, true);
            gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.clear_color(cc[0], cc[1], cc[2], cc[3]);
            if scissor {
                gl.enable(glow::SCISSOR_TEST);
            }
            self.bound = Some((ti, bi, saved));
        }
        self.y_dir = -1.0;
        Ok(())
    }

    /// The UI from [`Self::grab_ui`] over what the final pass drew so far,
    /// as it is (`signal` 0) or converted into the TV's HDR signal (1 PQ,
    /// 2 HLG).
    pub fn draw_ui(&mut self, screen: (u32, u32), signal: u8) -> Result<(), String> {
        let Some((t, size, _)) = self.ui_frame else {
            return Err("no UI grabbed".into());
        };
        unsafe {
            let saved = self.save();
            let gl = &self.gl;
            gl.viewport(0, 0, screen.0 as i32, screen.1 as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::STENCIL_TEST);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            let p = &self.ui;
            gl.use_program(Some(p.program));
            gl.uniform_1_f32(p.y_dir.as_ref(), self.y_dir);
            gl.uniform_2_f32(p.loc[0].as_ref(), screen.0 as f32, screen.1 as f32);
            gl.uniform_4_f32(p.loc[1].as_ref(), 0.0, 0.0, size.0 as f32, size.1 as f32);
            // Copied from a window's frame: its rows go from the bottom up.
            gl.uniform_4_f32(p.loc[2].as_ref(), 0.0, 1.0, 1.0, -1.0);
            gl.uniform_1_i32(p.loc[3].as_ref(), 0);
            gl.uniform_1_i32(p.loc[4].as_ref(), signal as i32);
            self.es.quad(gl);
            let e = gl.get_error();
            self.restore(saved);
            match e {
                glow::NO_ERROR => Ok(()),
                e => Err(format!("drawing the UI failed (GL error {e:#x})")),
            }
        }
    }

    /// End the final pass: its buffer, for the display (the GPU finishes it
    /// before the display shows it: implicit fences). Then
    /// [`Self::target_done`] with whether the display took it.
    pub fn end_target(&mut self) -> Result<crate::Buffer, String> {
        let (ti, bi, saved) = self.bound.take().ok_or("no final pass under way")?;
        self.y_dir = 1.0;
        unsafe {
            self.gl.bind_framebuffer(self.es.draw_fb().0, saved);
            self.gl.flush();
        }
        let b = &mut self.targets[ti].bos[bi];
        b.busy = true;
        Ok(b.buffer)
    }

    /// A buffer of the final pass went to the display (`shown`: it shows
    /// it now, until [`Self::released`]), or didn't (free again).
    pub fn target_done(&mut self, key: u64, shown: bool) {
        if let Some(b) = self.target_bo(key) {
            b.busy = shown;
        }
    }

    /// The display no longer shows this buffer: whether it is the final
    /// pass's (it may be drawn into again).
    pub fn released(&mut self, key: u64) -> bool {
        match self.target_bo(key) {
            Some(b) => {
                b.busy = false;
                true
            }
            None => false,
        }
    }

    /// Let go of the final pass's buffers the display doesn't have (no
    /// longer needed: back to SDR, video gone). Their keys, for the display
    /// to let go of their framebuffers.
    pub fn trim_targets(&mut self) -> Vec<u64> {
        let mut gone = Vec::new();
        for t in &mut self.targets {
            let (free, kept): (Vec<_>, Vec<_>) = t.bos.drain(..).partition(|b| !b.busy);
            t.bos = kept;
            gone.extend(free);
        }
        self.targets.retain(|t| !t.bos.is_empty());
        let keys = gone.iter().map(|b| b.buffer.key).collect();
        for b in gone {
            self.destroy_bo(b);
        }
        keys
    }

    fn target_bo(&mut self, key: u64) -> Option<&mut TargetBo> {
        self.targets
            .iter_mut()
            .flat_map(|t| t.bos.iter_mut())
            .find(|b| b.buffer.key == key)
    }

    /// Destroy the targets `which` picks (the display may still show one of
    /// their buffers: its framebuffer keeps the memory).
    fn drop_targets(&mut self, which: impl Fn(&Target) -> bool) {
        let (gone, kept): (Vec<_>, Vec<_>) = self.targets.drain(..).partition(|t| which(t));
        self.targets = kept;
        for t in gone {
            for b in t.bos {
                self.destroy_bo(b);
            }
        }
    }

    fn destroy_bo(&mut self, b: TargetBo) {
        unsafe { self.gl.delete_framebuffer(b.fbo) };
        self.dead.push(b.plane.texture);
        drop(b.plane);
        unsafe { (self.l.gbm.gbm_bo_destroy)(b.bo) };
    }

    /// A buffer for the display to show (scanout) and the GPU to draw into:
    /// with one of `modifiers` if the driver can, else its own layout.
    fn make_bo(
        &mut self,
        size: (u32, u32),
        fourcc: u32,
        modifiers: &[u64],
    ) -> Result<TargetBo, String> {
        let mods: Vec<u64> = modifiers
            .iter()
            .copied()
            .filter(|&m| m != crate::MOD_INVALID)
            .collect();
        let l = self.l.clone();
        let g = &l.gbm;
        let mut why = String::new();
        for with_mods in [true, false] {
            if with_mods && mods.is_empty() {
                continue;
            }
            let bo = unsafe {
                if with_mods {
                    (g.gbm_bo_create_with_modifiers)(
                        self.device,
                        size.0,
                        size.1,
                        fourcc,
                        mods.as_ptr(),
                        mods.len() as u32,
                    )
                } else {
                    (g.gbm_bo_create)(
                        self.device,
                        size.0,
                        size.1,
                        fourcc,
                        GBM_BO_USE_SCANOUT | GBM_BO_USE_RENDERING,
                    )
                }
            };
            if bo.is_null() {
                why = format!(
                    "gbm_bo_create {} {}x{}{} failed",
                    String::from_utf8_lossy(&fourcc.to_le_bytes()),
                    size.0,
                    size.1,
                    if with_mods {
                        " with the plane's modifiers"
                    } else {
                        ""
                    }
                );
                continue;
            }
            match self.wrap_bo(bo, size) {
                Ok(t) => return Ok(t),
                Err(e) => {
                    unsafe { (self.l.gbm.gbm_bo_destroy)(bo) };
                    why = e;
                }
            }
        }
        Err(why)
    }

    /// `bo` as a texture the GPU draws into through a framebuffer.
    fn wrap_bo(&mut self, bo: *mut std::ffi::c_void, size: (u32, u32)) -> Result<TargetBo, String> {
        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        let buffer = unsafe { crate::describe_bo(&self.l.gbm, bo, key) };
        let fds = (0..buffer.planes as i32)
            .map(|p| {
                let fd = unsafe { (self.l.gbm.gbm_bo_get_fd_for_plane)(bo, p) };
                if fd < 0 {
                    Err(format!("gbm_bo_get_fd_for_plane({p}) failed"))
                } else {
                    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let planes: Vec<DmabufPlane> = fds
            .iter()
            .enumerate()
            .map(|(i, fd)| DmabufPlane {
                fd: fd.as_fd(),
                offset: buffer.offsets[i],
                pitch: buffer.pitches[i],
            })
            .collect();
        // EGL took what it needs of the fds: they go after this.
        let plane = self.plane(size, buffer.fourcc, buffer.modifier, &planes)?;
        unsafe {
            let gl = &self.gl;
            let fbo = match gl.create_framebuffer() {
                Ok(f) => f,
                Err(e) => {
                    self.dead.push(plane.texture);
                    return Err(e);
                }
            };
            let (draw, binding) = self.es.draw_fb();
            let saved = gl.get_parameter_framebuffer(binding);
            gl.bind_framebuffer(draw, Some(fbo));
            gl.framebuffer_texture_2d(
                draw,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(plane.texture),
                0,
            );
            let status = gl.check_framebuffer_status(draw);
            gl.bind_framebuffer(draw, saved);
            if status != glow::FRAMEBUFFER_COMPLETE {
                gl.delete_framebuffer(fbo);
                self.dead.push(plane.texture);
                return Err(format!(
                    "the GPU can't draw into {} buffers (framebuffer status {status:#x})",
                    String::from_utf8_lossy(&buffer.fourcc.to_le_bytes())
                ));
            }
            Ok(TargetBo {
                bo,
                buffer,
                plane,
                fbo,
                busy: false,
            })
        }
    }

    unsafe fn save(&self) -> Saved {
        let gl = &self.gl;
        let active = gl.get_parameter_i32(glow::ACTIVE_TEXTURE);
        let mut tex = [None; 2];
        for (i, t) in tex.iter_mut().enumerate() {
            gl.active_texture(glow::TEXTURE0 + i as u32);
            *t = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
        }
        let mut viewport = [0; 4];
        gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
        Saved {
            program: gl.get_parameter_program(glow::CURRENT_PROGRAM),
            active,
            tex,
            blend: gl.is_enabled(glow::BLEND),
            blend_func: [
                gl.get_parameter_i32(glow::BLEND_SRC_RGB),
                gl.get_parameter_i32(glow::BLEND_DST_RGB),
                gl.get_parameter_i32(glow::BLEND_SRC_ALPHA),
                gl.get_parameter_i32(glow::BLEND_DST_ALPHA),
            ],
            scissor: gl.is_enabled(glow::SCISSOR_TEST),
            stencil: gl.is_enabled(glow::STENCIL_TEST),
            viewport,
        }
    }

    unsafe fn restore(&self, s: Saved) {
        let gl = &self.gl;
        for (i, t) in s.tex.iter().enumerate() {
            gl.active_texture(glow::TEXTURE0 + i as u32);
            gl.bind_texture(glow::TEXTURE_2D, *t);
        }
        gl.active_texture(s.active as u32);
        gl.use_program(s.program);
        let set = |cap, on: bool| if on { gl.enable(cap) } else { gl.disable(cap) };
        set(glow::BLEND, s.blend);
        set(glow::SCISSOR_TEST, s.scissor);
        set(glow::STENCIL_TEST, s.stencil);
        let f = s.blend_func.map(|v| v as u32);
        gl.blend_func_separate(f[0], f[1], f[2], f[3]);
        gl.viewport(s.viewport[0], s.viewport[1], s.viewport[2], s.viewport[3]);
    }

    /// A screen-sized RGBA texture in `slot`, made (again) for `size`:
    /// 8 bits a colour, or 10 (`deep`, not with ES 2).
    unsafe fn screen_texture(
        gl: &glow::Context,
        es: Es,
        slot: &mut ScreenTexture,
        size: (u32, u32),
        deep: bool,
    ) -> Result<glow::Texture, String> {
        if deep && es != Es::Three {
            return Err("10-bit textures need OpenGL ES 3".into());
        }
        if let Some((t, s, d)) = slot {
            if *s == size && *d == deep {
                return Ok(*t);
            }
            gl.delete_texture(*t);
            *slot = None;
        }
        let t = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(t));
        let (internal, kind) = if deep {
            (glow::RGB10_A2, glow::UNSIGNED_INT_2_10_10_10_REV)
        } else if es == Es::Three {
            (glow::RGBA8, glow::UNSIGNED_BYTE)
        } else {
            // ES 2 has no sized formats.
            (glow::RGBA, glow::UNSIGNED_BYTE)
        };
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            internal as i32,
            size.0 as i32,
            size.1 as i32,
            0,
            glow::RGBA,
            kind,
            glow::PixelUnpackData::Slice(None),
        );
        for (k, v) in [
            (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
            (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
        }
        *slot = Some((t, size, deep));
        Ok(t)
    }

    /// Rows `rows` of `pixels` (`stride` bytes a row, 4 bytes a pixel:
    /// 8-bit colours, or 10-bit if `deep`) into the bound texture.
    /// `row_length`: in one go, skipping what is past `width` in each row;
    /// else a row at a time if there is any (ES 2 without
    /// GL_EXT_unpack_subimage).
    unsafe fn upload(
        gl: &glow::Context,
        row_length: bool,
        width: u32,
        pixels: &[u8],
        stride: usize,
        rows: (u32, u32),
        deep: bool,
    ) {
        let kind = if deep {
            glow::UNSIGNED_INT_2_10_10_10_REV
        } else {
            glow::UNSIGNED_BYTE
        };
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        let tight = stride == width as usize * 4;
        if row_length || tight {
            if !tight {
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, (stride / 4) as i32);
            }
            let from = rows.0 as usize * stride;
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                rows.0 as i32,
                width as i32,
                (rows.1 - rows.0) as i32,
                glow::RGBA,
                kind,
                glow::PixelUnpackData::Slice(Some(&pixels[from..])),
            );
            if !tight {
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            }
            return;
        }
        for y in rows.0..rows.1 {
            let from = y as usize * stride;
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                y as i32,
                width as i32,
                1,
                glow::RGBA,
                kind,
                glow::PixelUnpackData::Slice(Some(&pixels[from..from + width as usize * 4])),
            );
        }
    }

    /// The YUV program's conversion: code range, matrix, transfer, curve,
    /// peak, primaries.
    unsafe fn yuv_uniforms(gl: &glow::Context, p: &Program, d: &YuvDraw, bits: u32) {
        let (off, span) = code_range(bits, d.full_range);
        gl.uniform_3_f32(p.loc[6].as_ref(), off[0], off[1], off[2]);
        gl.uniform_3_f32(p.loc[7].as_ref(), span[0], span[1], span[2]);
        gl.uniform_matrix_3_f32_slice(p.loc[8].as_ref(), false, &ycbcr_matrix(d.encoding));
        gl.uniform_1_i32(p.loc[9].as_ref(), d.transfer as i32);
        gl.uniform_1_i32(p.loc[10].as_ref(), d.tone as i32);
        let peak = if d.transfer == 2 {
            1000.0
        } else {
            d.peak_nits.clamp(203.0, 10000.0)
        };
        gl.uniform_1_f32(p.loc[11].as_ref(), peak);
        gl.uniform_1_i32(p.loc[12].as_ref(), (d.encoding == 2) as i32);
    }

    /// Draw `frame` (if any) onto a `screen`-sized target (what was there
    /// stays where it doesn't cover), then `subtitles` over it.
    pub fn draw(
        &mut self,
        screen: (u32, u32),
        frame: Option<&Frame<'_>>,
        subtitles: Option<Subtitles<'_>>,
    ) -> Result<(), String> {
        unsafe {
            let saved = self.save();
            let r = self.draw_inner(screen, frame, subtitles);
            self.restore(saved);
            r
        }
    }

    unsafe fn draw_inner(
        &mut self,
        screen: (u32, u32),
        frame: Option<&Frame<'_>>,
        subtitles: Option<Subtitles<'_>>,
    ) -> Result<(), String> {
        let gl = &self.gl;
        let (es, row_length) = (self.es, self.row_length);
        for t in self.dead.drain(..) {
            gl.delete_texture(t);
        }
        gl.viewport(0, 0, screen.0 as i32, screen.1 as i32);
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::STENCIL_TEST);
        gl.disable(glow::BLEND);
        match frame {
            None => {}
            Some(Frame::Bgrx {
                dst,
                size,
                stride,
                pixels,
                new,
                deep,
            }) => {
                gl.active_texture(glow::TEXTURE0);
                let created = self.frame.is_none_or(|(_, s, d)| s != *size || d != *deep);
                let t = Self::screen_texture(gl, es, &mut self.frame, *size, *deep)?;
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                if *new || created {
                    Self::upload(gl, row_length, size.0, pixels, *stride, (0, size.1), *deep);
                }
                let p = &self.rgb;
                gl.use_program(Some(p.program));
                gl.uniform_1_f32(p.y_dir.as_ref(), self.y_dir);
                gl.uniform_2_f32(p.loc[0].as_ref(), screen.0 as f32, screen.1 as f32);
                let (x, y, w, h) = *dst;
                gl.uniform_4_f32(p.loc[1].as_ref(), x as f32, y as f32, w as f32, h as f32);
                gl.uniform_4_f32(p.loc[2].as_ref(), 0.0, 0.0, 1.0, 1.0);
                gl.uniform_1_i32(p.loc[3].as_ref(), 0);
                gl.uniform_1_f32(p.loc[4].as_ref(), 1.0);
                es.quad(gl);
            }
            Some(Frame::Packed {
                size,
                stride,
                pixels,
                new,
                draw,
            }) => {
                gl.active_texture(glow::TEXTURE0);
                let created = self.frame.is_none_or(|(_, s, d)| s != *size || !d);
                let t = Self::screen_texture(gl, es, &mut self.frame, *size, true)?;
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                if *new || created {
                    Self::upload(gl, row_length, size.0, pixels, *stride, (0, size.1), true);
                }
                let p = &self.yuv;
                gl.use_program(Some(p.program));
                gl.uniform_1_f32(p.y_dir.as_ref(), self.y_dir);
                gl.uniform_2_f32(p.loc[0].as_ref(), screen.0 as f32, screen.1 as f32);
                let (x, y, w, h) = draw.dst;
                gl.uniform_4_f32(p.loc[1].as_ref(), x as f32, y as f32, w as f32, h as f32);
                gl.uniform_4_f32(p.loc[2].as_ref(), 0.0, 0.0, 1.0, 1.0);
                gl.uniform_1_i32(p.loc[3].as_ref(), 0);
                gl.uniform_1_i32(p.loc[4].as_ref(), 0);
                gl.uniform_1_f32(p.loc[5].as_ref(), 1023.0);
                Self::yuv_uniforms(gl, p, draw, 10);
                gl.uniform_1_f32(p.loc[13].as_ref(), 0.0);
                gl.uniform_1_i32(p.loc[14].as_ref(), 1);
                es.quad(gl);
            }
            Some(Frame::Yuv(s, d)) => {
                let p = &self.yuv;
                gl.use_program(Some(p.program));
                gl.uniform_1_f32(p.y_dir.as_ref(), self.y_dir);
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(s.y.texture));
                gl.active_texture(glow::TEXTURE1);
                gl.bind_texture(glow::TEXTURE_2D, Some(s.uv.texture));
                let (sw, sh) = (s.size.0 as f32, s.size.1 as f32);
                gl.uniform_2_f32(p.loc[0].as_ref(), screen.0 as f32, screen.1 as f32);
                gl.uniform_4_f32(
                    p.loc[1].as_ref(),
                    d.dst.0 as f32,
                    d.dst.1 as f32,
                    d.dst.2 as f32,
                    d.dst.3 as f32,
                );
                gl.uniform_4_f32(
                    p.loc[2].as_ref(),
                    d.src[0] as f32 / sw,
                    d.src[1] as f32 / sh,
                    d.src[2] as f32 / sw,
                    d.src[3] as f32 / sh,
                );
                gl.uniform_1_i32(p.loc[3].as_ref(), 0);
                gl.uniform_1_i32(p.loc[4].as_ref(), 1);
                // R16 holds P010's 10 bits at the top of 16.
                let (bits, scale) = if s.ten_bit {
                    (10, 65535.0 / 64.0)
                } else {
                    (8, 255.0)
                };
                gl.uniform_1_f32(p.loc[5].as_ref(), scale);
                Self::yuv_uniforms(gl, p, d, bits);
                gl.uniform_1_f32(p.loc[13].as_ref(), 0.5 / sw);
                gl.uniform_1_i32(p.loc[14].as_ref(), 0);
                es.quad(gl);
            }
        }
        if let Some(Subtitles {
            pixels: px,
            stride,
            rows,
            new,
        }) = subtitles
        {
            if rows.1 > rows.0 {
                gl.active_texture(glow::TEXTURE0);
                let created = self.subs.is_none_or(|(_, s, _)| s != screen);
                let t = Self::screen_texture(gl, es, &mut self.subs, screen, false)?;
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                let rows = (rows.0.min(screen.1), rows.1.min(screen.1));
                if new || created {
                    Self::upload(gl, row_length, screen.0, px, stride, rows, false);
                }
                gl.enable(glow::BLEND);
                gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
                let p = &self.rgb;
                gl.use_program(Some(p.program));
                gl.uniform_1_f32(p.y_dir.as_ref(), self.y_dir);
                let (w, h) = (screen.0 as f32, screen.1 as f32);
                let (y0, y1) = (rows.0 as f32, rows.1 as f32);
                gl.uniform_2_f32(p.loc[0].as_ref(), w, h);
                gl.uniform_4_f32(p.loc[1].as_ref(), 0.0, y0, w, y1 - y0);
                gl.uniform_4_f32(p.loc[2].as_ref(), 0.0, y0 / h, 1.0, (y1 - y0) / h);
                gl.uniform_1_i32(p.loc[3].as_ref(), 0);
                gl.uniform_1_f32(p.loc[4].as_ref(), 0.0);
                es.quad(gl);
            }
        }
        match gl.get_error() {
            glow::NO_ERROR => Ok(()),
            e => Err(format!("drawing video failed (GL error {e:#x})")),
        }
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        self.drop_targets(|_| true);
        unsafe {
            let gl = &self.gl;
            for t in self.dead.drain(..) {
                gl.delete_texture(t);
            }
            for (t, _, _) in [self.frame.take(), self.subs.take(), self.ui_frame.take()]
                .into_iter()
                .flatten()
            {
                gl.delete_texture(t);
            }
            gl.delete_program(self.rgb.program);
            gl.delete_program(self.yuv.program);
            gl.delete_program(self.ui.program);
            if let Es::Two { corners, .. } = self.es {
                gl.delete_buffer(corners);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bt709_white_and_red_come_out_right() {
        let m = ycbcr_matrix(1);
        // Column-major: rgb = m * (y, cb, cr).
        let apply = |y: f32, cb: f32, cr: f32| {
            [
                m[0] * y + m[3] * cb + m[6] * cr,
                m[1] * y + m[4] * cb + m[7] * cr,
                m[2] * y + m[5] * cb + m[8] * cr,
            ]
        };
        let w = apply(1.0, 0.0, 0.0);
        assert!(w.iter().all(|v| (v - 1.0).abs() < 1e-6), "{w:?}");
        // BT.709 red: Y 0.2126, Cb -0.1146, Cr 0.5.
        let r = apply(0.2126, -0.114_572, 0.5);
        assert!(
            (r[0] - 1.0).abs() < 1e-3 && r[1].abs() < 1e-3 && r[2].abs() < 1e-3,
            "{r:?}"
        );
    }

    /// The shaders as GLSL ES 1.00 for OpenGL ES 2 (decision 0053):
    /// nothing of GLSL ES 3.00 left.
    #[test]
    fn shaders_for_opengl_es_2() {
        for f in [RGB, YUV, UI] {
            let s = glsl_100(f);
            assert!(s.starts_with("#version 100\n"), "{s}");
            assert!(s.contains("#define color gl_FragColor"));
            assert!(s.contains("varying vec2 uv;"));
            for es3 in ["#version 300", "texture(", "\nin ", "\nout ", "gl_VertexID"] {
                assert!(!s.contains(es3), "{es3} left in:\n{s}");
            }
            // One precision statement, in the #ifdef.
            assert_eq!(s.matches("precision highp float;").count(), 1);
        }
        assert!(
            !VERTEX_100.contains("gl_VertexID") && VERTEX_100.contains("attribute vec2 corner;")
        );
        // The buffer's corners are gl_VertexID's: (id & 1, id >> 1).
        for id in 0..4usize {
            assert_eq!(
                (CORNERS[id * 2], CORNERS[id * 2 + 1]),
                ((id & 1) as f32, (id >> 1) as f32)
            );
        }
    }

    #[test]
    fn code_ranges_by_depth() {
        assert_eq!(
            code_range(8, false),
            ([16.0, 128.0, 128.0], [219.0, 224.0, 224.0])
        );
        assert_eq!(
            code_range(10, false),
            ([64.0, 512.0, 512.0], [876.0, 896.0, 896.0])
        );
        assert_eq!(
            code_range(8, true),
            ([0.0, 128.0, 128.0], [255.0, 255.0, 255.0])
        );
    }
}
