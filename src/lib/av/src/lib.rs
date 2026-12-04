//! The player's decoder and sound output: FFmpeg (libavformat, libavcodec,
//! VA-API) and alsa-lib, behind the small C layer in `csrc/tav.c`. Only
//! mechanics live there; every decision is the player's.

mod live;
pub use live::{CapturePcm, LiveVideo};

use std::ffi::{c_char, c_int, CStr, CString};

#[repr(C)]
struct RawInfo {
    duration_us: i64,
    width: c_int,
    height: c_int,
    fps_num: c_int,
    fps_den: c_int,
    transfer: c_int,
    hw: c_int,
    audio_channels: c_int,
    audio_rate: c_int,
    video_codec: [c_char; 32],
    audio_codec: [c_char; 32],
    audio_lang: [c_char; 16],
    title: [c_char; 256],
    container: [c_char; 64],
    video_profile: [c_char; 32],
    pixel_format: [c_char; 32],
    bit_depth: c_int,
    primaries: [c_char; 24],
    transfer_name: [c_char; 24],
    range: [c_char; 8],
    video_bitrate: i64,
    audio_bitrate: i64,
    bitrate: i64,
    audio_profile: [c_char; 32],
    audio_layout: [c_char; 64],
    audio_sample_format: [c_char; 16],
    audio_tracks: c_int,
    subtitle_tracks: c_int,
    decode_threads: c_int,
    hw_driver: [c_char; 160],
    frame_format: [c_char; 32],
    frame_sw_format: [c_char; 32],
    frames_decoded: i64,
    gpu_frames: i64,
    tone_map: [c_char; 64],
    mastering_xy: [f64; 8],
    mastering_max: f64,
    mastering_min: f64,
    max_cll: c_int,
    max_fall: c_int,
    decode_errors: i64,
}

#[repr(C)]
struct RawTrack {
    id: c_int,
    kind: c_int,
    codec: [c_char; 32],
    lang: [c_char; 16],
    title: [c_char; 128],
    channels: c_int,
    is_default: c_int,
    forced: c_int,
    hearing_impaired: c_int,
    bitmap: c_int,
    external: c_int,
}

#[allow(non_camel_case_types)]
type tav = std::ffi::c_void;

/// `tav_surface` (tav.h).
#[repr(C)]
#[derive(Clone, Copy)]
struct RawSurface {
    fd: c_int,
    width: u32,
    height: u32,
    fourcc: u32,
    modifier: u64,
    planes: u32,
    offset: [u32; 4],
    pitch: [u32; 4],
}

/// `tav_plane_frame` (tav.h).
#[repr(C)]
#[derive(Default)]
struct RawPlaneFrame {
    surface: c_int,
    src: [c_int; 4],
    dst: [c_int; 4],
    encoding: c_int,
    full_range: c_int,
}

extern "C" {
    fn tav_video_plane(t: *mut tav, hold: c_int, pf: *mut RawPlaneFrame, why: *mut c_char, len: c_int) -> c_int;
    fn tav_plane_surfaces(t: *mut tav, list: *mut *const RawSurface, generation: *mut u64) -> c_int;
    fn tav_plane_release(t: *mut tav);
    fn tav_subtitle_sig(t: *mut tav) -> i64;
    fn tav_subtitle_draw(t: *mut tav, dst: *mut u8, stride: c_int, y0: *mut c_int, y1: *mut c_int) -> c_int;
    fn tav_plane_release_one(t: *mut tav, hold: c_int);
    fn tav_plane_blocker(t: *mut tav, why: *mut c_char, len: c_int) -> c_int;
    fn tav_open(url: *const c_char, hwaccel: c_int, err: *mut c_char, len: c_int) -> *mut tav;
    fn tav_close(t: *mut tav);
    fn tav_info(t: *mut tav, i: *mut RawInfo);
    fn tav_set_video_output(t: *mut tav, w: c_int, h: c_int) -> c_int;
    fn tav_set_tone_mapping(t: *mut tav, profile: c_int);
    fn tav_set_hdr_output(t: *mut tav, transfer: c_int);
    fn tav_set_passthrough(t: *mut tav, mode: *const c_char, rate: *mut c_int, channels: *mut c_int) -> c_int;
    fn tav_pcm_open_iec(card: c_int, device: c_int, ctl: c_int, rate: c_int, ch: c_int, err: *mut c_char, len: c_int) -> *mut tav;
    fn tav_set_audio_output(t: *mut tav, rate: c_int, channels: c_int, bits: c_int) -> c_int;
    fn tav_next(t: *mut tav, pts_us: *mut i64) -> c_int;
    fn tav_video(t: *mut tav, dst: *mut u8, stride: c_int) -> c_int;
    fn tav_audio(t: *mut tav, data: *mut *const u8) -> c_int;
    fn tav_seek(t: *mut tav, us: i64) -> c_int;
    fn tav_tracks(t: *mut tav, out: *mut RawTrack, max: c_int) -> c_int;
    fn tav_selected(t: *mut tav, audio: *mut c_int, subtitle: *mut c_int);
    fn tav_select_audio(t: *mut tav, id: c_int) -> c_int;
    fn tav_select_subtitle(t: *mut tav, id: c_int) -> c_int;
    fn tav_add_subtitle_file(
        t: *mut tav,
        path: *const c_char,
        lang: *const c_char,
        title: *const c_char,
        err: *mut c_char,
        len: c_int,
    ) -> c_int;
    fn tav_set_subtitle_font(t: *mut tav, path: *const c_char);
    fn tav_strerror(e: c_int, buf: *mut c_char, len: c_int);
    fn tav_pcm_open(dev: *const c_char, rate: c_int, ch: c_int, bits: c_int, err: *mut c_char, len: c_int) -> *mut tav;
    fn tav_pcm_write(p: *mut tav, data: *const u8, frames: c_int) -> c_int;
    fn tav_pcm_delay_us(p: *mut tav) -> i64;
    fn tav_pcm_drop(p: *mut tav);
    fn tav_pcm_drain(p: *mut tav);
    fn tav_pcm_close(p: *mut tav);
}

fn cstr(b: &[c_char]) -> String {
    unsafe { CStr::from_ptr(b.as_ptr()) }.to_string_lossy().into_owned()
}

fn av_error(e: c_int) -> String {
    let mut buf = [0 as c_char; 128];
    unsafe { tav_strerror(e, buf.as_mut_ptr(), buf.len() as c_int) };
    cstr(&buf)
}

/// Dynamic range of the video, from its transfer function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transfer {
    Sdr,
    Pq,
    Hlg,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    /// None for streams without a known end (live).
    pub duration_us: Option<i64>,
    /// (width, height) of the video; None for audio only.
    pub video: Option<(u32, u32)>,
    pub fps: (u32, u32),
    pub transfer: Transfer,
    /// Decoded by the GPU.
    pub hw: bool,
    pub video_codec: String,
    /// (codec, channels, rate, language) of the audio.
    pub audio: Option<(String, u32, u32, Option<String>)>,
    pub title: Option<String>,
    /// HDR mastering metadata, if the container has some.
    pub mastering: Option<Mastering>,
    pub details: Details,
}

/// A decoder surface as a DMA-BUF (see [`Media::plane_surfaces`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Surface {
    /// In this process.
    pub fd: i32,
    pub size: (u32, u32),
    /// DRM format (fourcc) and modifier.
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: u32,
    pub offsets: [u32; 4],
    pub pitches: [u32; 4],
}

/// The YCbCr matrix of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YcbcrEncoding {
    Bt601,
    Bt709,
    Bt2020,
}

/// Where a frame on a display plane goes: the picture (x, y, w, h) in
/// surface `surface`, onto (x, y, w, h) of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneFrame {
    pub surface: usize,
    pub src: [u32; 4],
    pub dst: (i32, i32, u32, u32),
    pub encoding: YcbcrEncoding,
    pub full_range: bool,
}

/// What the player's information panel shows about the media and the
/// decoder. Strings are empty when unknown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Details {
    pub container: String,
    pub video_profile: String,
    /// As coded, e.g. "yuv420p10le".
    pub pixel_format: String,
    pub bit_depth: u32,
    pub primaries: String,
    pub transfer: String,
    pub range: String,
    /// Bits per second, if the file says.
    pub video_bitrate: Option<u64>,
    pub audio_bitrate: Option<u64>,
    pub bitrate: Option<u64>,
    pub audio_profile: String,
    pub audio_layout: String,
    pub audio_sample_format: String,
    pub audio_tracks: u32,
    pub subtitle_tracks: u32,
    /// Threads of the software decoder.
    pub decode_threads: u32,
    /// The VA-API driver's description, when the GPU decodes.
    pub hw_driver: String,
    /// What the decoder hands out ("vaapi": frames in GPU memory) and,
    /// for those, the format they are copied out in ("p010le").
    pub frame_format: String,
    pub frame_sw_format: String,
    pub frames_decoded: u64,
    pub gpu_frames: u64,
    /// How HDR frames are tone-mapped ("Natural · PQ peak 1000 nits"),
    /// once one was shown; empty for SDR.
    pub tone_map: String,
    /// Corrupt packets or frames the decoders skipped so far.
    pub decode_errors: u64,
}

/// HDR mastering metadata as the container gives it (SMPTE ST 2086,
/// CTA-861.3); zero fields are unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Mastering {
    /// CIE xy of the mastering display's red, green, blue, and white.
    pub primaries: [(f64, f64); 3],
    pub white: (f64, f64),
    pub max_nits: f64,
    pub min_nits: f64,
    pub max_cll: u32,
    pub max_fall: u32,
}

/// Tone mapping curves for HDR video on an SDR screen (csrc/tonemap.c).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToneMapping {
    Natural = 0,
    Bright = 1,
    Filmic = 2,
    Reference = 3,
}

/// What `next` decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// A video frame with this presentation time (µs); take it with `video`.
    Video(Option<i64>),
    /// Audio; take it with `audio`.
    Audio(Option<i64>),
    End,
}

/// An open file or stream.
/// An audio or subtitle track.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    /// The stream's index, or a subtitle file's id (see `add_subtitle_file`).
    pub id: usize,
    pub audio: bool,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub channels: Option<u32>,
    pub default: bool,
    pub forced: bool,
    pub hearing_impaired: bool,
    /// Picture subtitles (PGS, DVD, DVB).
    pub bitmap: bool,
    /// A subtitle file next to the video.
    pub external: bool,
}

pub struct Media {
    t: *mut tav,
    /// Audio output channels and bytes per sample (set_audio_output).
    channels: usize,
    sample_bytes: usize,
}

// The C side has no thread affinity; one owner at a time.
unsafe impl Send for Media {}

impl Media {
    /// Open `url` (a path or anything FFmpeg opens). With `hwaccel`, video
    /// decodes on the GPU (VA-API) when it can.
    pub fn open(url: &str, hwaccel: bool) -> Result<Self, String> {
        let u = CString::new(url).map_err(|e| e.to_string())?;
        let mut err = [0 as c_char; 256];
        let t = unsafe { tav_open(u.as_ptr(), hwaccel as c_int, err.as_mut_ptr(), err.len() as c_int) };
        if t.is_null() {
            return Err(cstr(&err));
        }
        Ok(Self { t, channels: 0, sample_bytes: 2 })
    }

    pub fn info(&self) -> Info {
        let mut r: RawInfo = unsafe { std::mem::zeroed() };
        unsafe { tav_info(self.t, &mut r) };
        let opt = |s: String| (!s.is_empty()).then_some(s);
        Info {
            duration_us: (r.duration_us > 0).then_some(r.duration_us),
            video: (r.width > 0).then_some((r.width as u32, r.height as u32)),
            fps: if r.fps_num > 0 && r.fps_den > 0 { (r.fps_num as u32, r.fps_den as u32) } else { (0, 1) },
            transfer: match r.transfer {
                1 => Transfer::Pq,
                2 => Transfer::Hlg,
                _ => Transfer::Sdr,
            },
            hw: r.hw != 0,
            video_codec: cstr(&r.video_codec),
            audio: (r.audio_channels > 0).then(|| {
                (cstr(&r.audio_codec), r.audio_channels as u32, r.audio_rate as u32, opt(cstr(&r.audio_lang)))
            }),
            title: opt(cstr(&r.title)),
            mastering: (r.mastering_max > 0.0 || r.max_cll > 0 || r.mastering_xy[0] > 0.0).then(|| Mastering {
                primaries: [
                    (r.mastering_xy[0], r.mastering_xy[1]),
                    (r.mastering_xy[2], r.mastering_xy[3]),
                    (r.mastering_xy[4], r.mastering_xy[5]),
                ],
                white: (r.mastering_xy[6], r.mastering_xy[7]),
                max_nits: r.mastering_max,
                min_nits: r.mastering_min,
                max_cll: r.max_cll.max(0) as u32,
                max_fall: r.max_fall.max(0) as u32,
            }),
            details: Details {
                container: cstr(&r.container),
                video_profile: cstr(&r.video_profile),
                pixel_format: cstr(&r.pixel_format),
                bit_depth: r.bit_depth.max(0) as u32,
                primaries: cstr(&r.primaries),
                transfer: cstr(&r.transfer_name),
                range: cstr(&r.range),
                video_bitrate: (r.video_bitrate > 0).then_some(r.video_bitrate as u64),
                audio_bitrate: (r.audio_bitrate > 0).then_some(r.audio_bitrate as u64),
                bitrate: (r.bitrate > 0).then_some(r.bitrate as u64),
                audio_profile: cstr(&r.audio_profile),
                audio_layout: cstr(&r.audio_layout),
                audio_sample_format: cstr(&r.audio_sample_format),
                audio_tracks: r.audio_tracks.max(0) as u32,
                subtitle_tracks: r.subtitle_tracks.max(0) as u32,
                decode_threads: r.decode_threads.max(0) as u32,
                hw_driver: cstr(&r.hw_driver),
                frame_format: cstr(&r.frame_format),
                frame_sw_format: cstr(&r.frame_sw_format),
                frames_decoded: r.frames_decoded.max(0) as u64,
                gpu_frames: r.gpu_frames.max(0) as u64,
                tone_map: cstr(&r.tone_map),
                decode_errors: r.decode_errors.max(0) as u64,
            },
        }
    }

    /// Send the audio track as it is (`mode`: "ac3", "eac3", "dts" for
    /// the core, "dtshd-ma", "truehd"), in IEC 61937 bursts that `audio`
    /// gives as S16_LE frames: returns their (rate, channels). `None`:
    /// decode again (then call `set_audio_output`).
    pub fn set_passthrough(&mut self, mode: Option<&str>) -> Result<Option<(u32, u32)>, String> {
        let m = mode.map(|m| CString::new(m).map_err(|e| e.to_string())).transpose()?;
        let (mut rate, mut ch) = (0, 0);
        let r = unsafe { tav_set_passthrough(self.t, m.as_ref().map_or(std::ptr::null(), |m| m.as_ptr()), &mut rate, &mut ch) };
        if r < 0 {
            return Err(av_error(r));
        }
        if mode.is_none() {
            return Ok(None);
        }
        self.channels = ch as usize;
        self.sample_bytes = 2;
        Ok(Some((rate as u32, ch as u32)))
    }

    /// The screen's signal, from the next frame on: SDR (HDR frames are
    /// tone-mapped into BGRX), or an HDR transfer: frames in it are sent
    /// as they are, XRGB2101010 BT.2020.
    pub fn set_hdr_output(&mut self, signal: Transfer) {
        let t = match signal {
            Transfer::Sdr => 0,
            Transfer::Pq => 1,
            Transfer::Hlg => 2,
        };
        unsafe { tav_set_hdr_output(self.t, t) };
    }

    /// How HDR frames are brought to SDR, from the next one on.
    pub fn set_tone_mapping(&mut self, profile: ToneMapping) {
        unsafe { tav_set_tone_mapping(self.t, profile as c_int) };
    }

    pub fn set_video_output(&mut self, w: u32, h: u32) {
        unsafe { tav_set_video_output(self.t, w as c_int, h as c_int) };
    }

    /// Samples of `bits` 16 come as S16, 24 and 32 as S32 (little
    /// endian, interleaved). Returns the channel count used (2, 6 or 8).
    pub fn set_audio_output(&mut self, rate: u32, channels: u32, bits: u32) -> Result<u32, String> {
        let r = unsafe { tav_set_audio_output(self.t, rate as c_int, channels as c_int, bits as c_int) };
        if r < 0 {
            return Err(av_error(r));
        }
        self.channels = r as usize;
        self.sample_bytes = sample_bytes(bits);
        Ok(r as u32)
    }

    /// Decode until the next frame (or the end).
    pub fn next_frame(&mut self) -> Result<Frame, String> {
        let mut pts = i64::MIN;
        let r = unsafe { tav_next(self.t, &mut pts) };
        let pts = (pts != i64::MIN).then_some(pts);
        match r {
            1 => Ok(Frame::Video(pts)),
            2 => Ok(Frame::Audio(pts)),
            0 => Ok(Frame::End),
            e => Err(av_error(e)),
        }
    }

    /// Convert the last video frame into `dst` (BGRX, `stride` bytes a row).
    pub fn video(&mut self, dst: &mut [u8], stride: usize) -> Result<(), String> {
        let r = unsafe { tav_video(self.t, dst.as_mut_ptr(), stride as c_int) };
        if r < 0 { Err("can't convert the video frame".into()) } else { Ok(()) }
    }

    /// The last video frame for a display plane, kept alive in `hold`
    /// (letting go of the one held there before): `Ok(Err(why))` if it
    /// can't go on one (then [`Media::video`] converts it). HDR for an SDR
    /// screen is tone-mapped by the GPU first, into an NV12 BT.709 surface.
    pub fn video_plane(&mut self, hold: usize) -> Result<Result<PlaneFrame, String>, String> {
        let mut pf = RawPlaneFrame::default();
        let mut why = [0 as c_char; 128];
        let r = unsafe { tav_video_plane(self.t, hold as c_int, &mut pf, why.as_mut_ptr(), why.len() as c_int) };
        match r {
            1 => Ok(Ok(PlaneFrame {
                surface: pf.surface as usize,
                src: pf.src.map(|v| v.max(0) as u32),
                dst: (pf.dst[0], pf.dst[1], pf.dst[2].max(0) as u32, pf.dst[3].max(0) as u32),
                encoding: match pf.encoding {
                    2 => YcbcrEncoding::Bt2020,
                    1 => YcbcrEncoding::Bt709,
                    _ => YcbcrEncoding::Bt601,
                },
                full_range: pf.full_range != 0,
            })),
            0 => Ok(Err(unsafe { CStr::from_ptr(why.as_ptr()) }.to_string_lossy().into_owned())),
            e => Err(av_error(e)),
        }
    }

    /// The decoder's surfaces exported so far (their fds are this
    /// process's) and the table's generation: a new one means new surfaces.
    pub fn plane_surfaces(&mut self) -> (Vec<Surface>, u64) {
        let mut p: *const RawSurface = std::ptr::null();
        let mut gen = 0u64;
        let n = unsafe { tav_plane_surfaces(self.t, &mut p, &mut gen) };
        let raw = if n > 0 && !p.is_null() { unsafe { std::slice::from_raw_parts(p, n as usize) } } else { &[] };
        let list = raw
            .iter()
            .map(|s| Surface {
                fd: s.fd,
                size: (s.width, s.height),
                fourcc: s.fourcc,
                modifier: s.modifier,
                planes: s.planes.min(4),
                offsets: s.offset,
                pitches: s.pitch,
            })
            .collect();
        (list, gen)
    }

    /// Let go of every frame held for a plane.
    pub fn plane_release(&mut self) {
        unsafe { tav_plane_release(self.t) }
    }

    /// The subtitles showing on the last video frame, laid out, as a value
    /// that changes when they do; 0 when none shows. For frames on a plane,
    /// whose subtitles are a layer of their own ([`Media::draw_subtitles`]).
    pub fn subtitle_sig(&mut self) -> i64 {
        unsafe { tav_subtitle_sig(self.t) }
    }

    /// Draw those subtitles onto `dst` (the output's size, premultiplied
    /// ARGB8888, clear), in the HDR signal when frames are in one: the rows
    /// drawn, if any.
    pub fn draw_subtitles(&mut self, dst: &mut [u8], stride: usize) -> Option<(u32, u32)> {
        let (mut y0, mut y1) = (0, 0);
        let r = unsafe { tav_subtitle_draw(self.t, dst.as_mut_ptr(), stride as c_int, &mut y0, &mut y1) };
        (r > 0 && y1 > y0).then_some((y0 as u32, y1 as u32))
    }

    /// Let go of the frame held in `hold`.
    pub fn plane_release_one(&mut self, hold: usize) {
        unsafe { tav_plane_release_one(self.t, hold as c_int) }
    }

    /// Why the last video frame can't go on a display plane (software
    /// decoding, HDR the GPU can't tone-map: HLG, a curve other than
    /// Natural, a driver without it), or None.
    pub fn plane_blocker(&mut self) -> Option<String> {
        let mut why = [0 as c_char; 128];
        let r = unsafe { tav_plane_blocker(self.t, why.as_mut_ptr(), why.len() as c_int) };
        (r != 0).then(|| unsafe { CStr::from_ptr(why.as_ptr()) }.to_string_lossy().into_owned())
    }

    /// The last audio frame, interleaved, in the format set_audio_output
    /// chose (as bytes).
    pub fn audio(&mut self) -> Result<&[u8], String> {
        let mut p: *const u8 = std::ptr::null();
        let n = unsafe { tav_audio(self.t, &mut p) };
        if n < 0 {
            return Err(av_error(n));
        }
        Ok(unsafe { std::slice::from_raw_parts(p, n as usize * self.channels * self.sample_bytes) })
    }

    /// Has an audio stream (set_audio_output was accepted).
    pub fn has_audio_output(&self) -> bool {
        self.channels > 0
    }

    /// Every audio and subtitle track, subtitle files last.
    pub fn tracks(&self) -> Vec<Track> {
        let mut raw: Vec<RawTrack> = (0..64).map(|_| unsafe { std::mem::zeroed() }).collect();
        let n = unsafe { tav_tracks(self.t, raw.as_mut_ptr(), raw.len() as c_int) }.max(0) as usize;
        let opt = |s: String| (!s.is_empty()).then_some(s);
        raw[..n]
            .iter()
            .map(|r| Track {
                id: r.id as usize,
                audio: r.kind == 2,
                codec: cstr(&r.codec),
                language: opt(cstr(&r.lang)),
                title: opt(cstr(&r.title)),
                channels: (r.channels > 0).then_some(r.channels as u32),
                default: r.is_default != 0,
                forced: r.forced != 0,
                hearing_impaired: r.hearing_impaired != 0,
                bitmap: r.bitmap != 0,
                external: r.external != 0,
            })
            .collect()
    }

    /// The audio track and the subtitle track in use.
    pub fn selected(&self) -> (Option<usize>, Option<usize>) {
        let (mut a, mut s) = (-1, -1);
        unsafe { tav_selected(self.t, &mut a, &mut s) };
        ((a >= 0).then_some(a as usize), (s >= 0).then_some(s as usize))
    }

    /// Switch the audio track (same output format). Seek afterwards: the
    /// new track's sound starts where the picture is.
    pub fn select_audio(&mut self, id: usize) -> Result<(), String> {
        let r = unsafe { tav_select_audio(self.t, id as c_int) };
        if r < 0 {
            return Err(av_error(r));
        }
        Ok(())
    }

    /// Show a subtitle track, drawn into the frames (None: no subtitles).
    /// Seek afterwards so an embedded track's packets around now are read.
    pub fn select_subtitle(&mut self, id: Option<usize>) -> Result<(), String> {
        let r = unsafe { tav_select_subtitle(self.t, id.map(|i| i as c_int).unwrap_or(-1)) };
        if r < 0 {
            return Err(av_error(r));
        }
        Ok(())
    }

    /// A text subtitle file (SRT, ASS, WebVTT) as one more track; returns
    /// its id.
    pub fn add_subtitle_file(&mut self, path: &str, language: Option<&str>, title: Option<&str>) -> Result<usize, String> {
        let c = |s: &str| CString::new(s).map_err(|e| e.to_string());
        let (p, l, t) = (c(path)?, c(language.unwrap_or(""))?, c(title.unwrap_or(""))?);
        let mut err = [0 as c_char; 256];
        let r = unsafe { tav_add_subtitle_file(self.t, p.as_ptr(), l.as_ptr(), t.as_ptr(), err.as_mut_ptr(), err.len() as c_int) };
        if r < 0 {
            return Err(cstr(&err));
        }
        Ok(r as usize)
    }

    /// The font for text subtitles (their files may carry their own).
    pub fn set_subtitle_font(&mut self, path: &str) {
        if let Ok(p) = CString::new(path) {
            unsafe { tav_set_subtitle_font(self.t, p.as_ptr()) };
        }
    }

    pub fn seek(&mut self, us: i64) -> Result<(), String> {
        let r = unsafe { tav_seek(self.t, us) };
        if r < 0 { Err(av_error(r)) } else { Ok(()) }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        unsafe { tav_close(self.t) }
    }
}

/// Bytes of one sample of `bits` (24 travels in 32).
pub fn sample_bytes(bits: u32) -> usize {
    if bits > 16 { 4 } else { 2 }
}

/// An ALSA playback device.
pub struct Pcm {
    p: *mut tav,
    frame_bytes: usize,
}

unsafe impl Send for Pcm {}

impl Pcm {
    /// `bits` as Media::set_audio_output: 16 is S16_LE, 24 and 32 S32_LE.
    pub fn open(dev: &str, rate: u32, channels: u32, bits: u32) -> Result<Self, String> {
        let d = CString::new(dev).map_err(|e| e.to_string())?;
        let mut err = [0 as c_char; 256];
        let p = unsafe {
            tav_pcm_open(d.as_ptr(), rate as c_int, channels as c_int, bits as c_int, err.as_mut_ptr(), err.len() as c_int)
        };
        if p.is_null() {
            return Err(cstr(&err));
        }
        Ok(Self { p, frame_bytes: channels as usize * sample_bytes(bits) })
    }

    /// An HDMI or S/PDIF output (`hw:card,device`) for passthrough: marked
    /// non-audio (its IEC958 control `ctl_index`) while open, taking the
    /// bursts of `Media::set_passthrough` bit for bit.
    pub fn open_iec(card: u32, device: u32, ctl_index: u32, rate: u32, channels: u32) -> Result<Self, String> {
        let mut err = [0 as c_char; 256];
        let p = unsafe {
            tav_pcm_open_iec(
                card as c_int,
                device as c_int,
                ctl_index as c_int,
                rate as c_int,
                channels as c_int,
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if p.is_null() {
            return Err(cstr(&err));
        }
        Ok(Self { p, frame_bytes: channels as usize * 2 })
    }

    /// Write interleaved samples (as from Media::audio); blocks while the
    /// device's buffer is full.
    pub fn write(&mut self, samples: &[u8]) -> Result<(), String> {
        let frames = samples.len() / self.frame_bytes;
        let r = unsafe { tav_pcm_write(self.p, samples.as_ptr(), frames as c_int) };
        if r < 0 { Err(format!("ALSA write failed ({r})")) } else { Ok(()) }
    }

    /// How long until what was written last is heard.
    pub fn delay_us(&self) -> i64 {
        unsafe { tav_pcm_delay_us(self.p) }
    }

    /// Throw away what is buffered (pause, seek).
    pub fn drop_buffered(&mut self) {
        unsafe { tav_pcm_drop(self.p) }
    }

    /// Play out what is buffered (end of stream).
    pub fn drain(&mut self) {
        unsafe { tav_pcm_drain(self.p) }
    }
}

impl Drop for Pcm {
    fn drop(&mut self) {
        unsafe { tav_pcm_close(self.p) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clip made by the ffmpeg CLI from FFmpeg's test sources (`inputs`
    /// are lavfi graphs), or None without the CLI.
    pub(super) fn clip(name: &str, inputs: &[&str], codecs: &[&str]) -> Option<std::path::PathBuf> {
        let dir = std::env::temp_dir().join(format!("tvos-av-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let mut cmd = std::process::Command::new("ffmpeg");
        cmd.args(["-v", "error", "-y"]);
        for i in inputs {
            cmd.args(["-f", "lavfi", "-i", i]);
        }
        let ok = cmd.args(codecs).arg(&path).status().is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg CLI: skipped");
        }
        ok.then_some(path)
    }

    #[test]
    fn decodes_video_and_audio_in_order() {
        // 2 s of 1280x720 at 24000/1001 with a stereo tone, losslessly coded
        // so every frame and sample comes back.
        let Some(path) = clip(
            "av.mkv",
            &["testsrc2=size=1280x720:rate=24000/1001:duration=2", "sine=frequency=440:sample_rate=48000:duration=2"],
            &["-c:v", "ffv1", "-c:a", "pcm_s16le", "-ac", "2"],
        ) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        let i = m.info();
        assert_eq!(i.video, Some((1280, 720)));
        assert_eq!(i.fps, (24000, 1001));
        assert_eq!(i.audio.as_ref().map(|a| a.1), Some(2));
        m.set_video_output(1920, 1080);
        assert_eq!(m.set_audio_output(48000, 2, 16).unwrap(), 2);
        let mut frame = vec![0u8; 1920 * 1080 * 4];
        let (mut videos, mut samples, mut last) = (0, 0, -1);
        loop {
            match m.next_frame().unwrap() {
                Frame::Video(pts) => {
                    let pts = pts.unwrap();
                    assert!(pts > last, "video in order");
                    last = pts;
                    m.video(&mut frame, 1920 * 4).unwrap();
                    videos += 1;
                }
                Frame::Audio(_) => samples += m.audio().unwrap().len() / 4, // S16 stereo
                Frame::End => break,
            }
        }
        assert_eq!(videos, 48, "2 s at 23.976");
        assert!((95_000..=96_100).contains(&samples), "{samples} samples");
        // 16:9 into 16:9: no bars, picture everywhere.
        let px = |x: usize, y: usize| &frame[(y * 1920 + x) * 4..][..3];
        assert_ne!(px(960, 540), [0, 0, 0]);
    }

    #[test]
    fn decodes_24_bit_sound_to_s32() {
        // 24-bit 5.1: comes out as S32 with the bits under 16 kept, in
        // ALSA's channel order.
        let Some(path) = clip(
            "s24.mkv",
            &["aevalsrc=0.5*sin(2*PI*440*t):s=96000:d=1"],
            &["-af", "pan=5.1|FL=c0|FR=0*c0|FC=0*c0|LFE=0*c0|BL=0*c0|BR=0*c0", "-c:a", "pcm_s24le"],
        ) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        assert_eq!(m.set_audio_output(96000, 6, 24).unwrap(), 6);
        let (mut frames, mut fine) = (0, false);
        while let Ok(f) = m.next_frame() {
            match f {
                Frame::Audio(_) => {
                    let a = m.audio().unwrap();
                    assert_eq!(a.len() % (6 * 4), 0);
                    for frame in a.chunks(24) {
                        let s = |c: usize| i32::from_le_bytes(frame[c * 4..c * 4 + 4].try_into().unwrap());
                        // Only front left carries the tone.
                        assert!((1..6).all(|c| s(c) == 0), "silent channels");
                        fine |= s(0) & 0xff00 != 0;
                    }
                    frames += a.len() / 24;
                }
                Frame::End => break,
                Frame::Video(_) => {}
            }
        }
        assert!((95_000..=96_100).contains(&frames), "{frames} frames");
        assert!(fine, "24-bit precision kept");
    }

    #[test]
    fn plays_16_and_24_bit_samples() {
        // ALSA's null device takes any format; frames are counted in the
        // right size (a wrong stride would read past the buffer).
        for (bits, bytes) in [(16, 2), (24, 4)] {
            let Ok(mut p) = Pcm::open("null", 48000, 6, bits) else {
                eprintln!("no ALSA null device: skipped");
                return;
            };
            p.write(&vec![0u8; 480 * 6 * bytes]).unwrap();
        }
    }

    extern "C" {
        fn tone_curve(profile: c_int, nits: f64, peak: f64) -> f64;
    }

    #[test]
    fn tone_curves() {
        let c = |p: ToneMapping, nits: f64, peak: f64| unsafe { tone_curve(p as c_int, nits, peak) };
        for p in [ToneMapping::Natural, ToneMapping::Bright, ToneMapping::Filmic, ToneMapping::Reference] {
            // Black stays black, the content's peak reaches the screen's
            // white, and brighter is never darker.
            assert_eq!(c(p, 0.0, 1000.0), 0.0);
            assert!((c(p, 1000.0, 1000.0) - 1.0).abs() < 1e-6, "{p:?} peak");
            let v: Vec<f64> = (0..=100).map(|i| c(p, i as f64 * 10.0, 1000.0)).collect();
            assert!(v.windows(2).all(|w| w[1] >= w[0]), "{p:?} monotonic");
        }
        // Natural is exact in the shadows and mid-tones (below the knee)...
        assert!((c(ToneMapping::Natural, 50.0, 1000.0) - 50.0 / 203.0).abs() < 1e-3);
        // ...and rolls diffuse white off to keep room for highlights.
        let white = c(ToneMapping::Natural, 203.0, 1000.0);
        assert!((0.5..0.8).contains(&white), "{white}");
        // Bright lifts it; Reference keeps it at the screen's white and
        // clips above; Filmic is darker.
        assert!(c(ToneMapping::Bright, 203.0, 1000.0) > white);
        assert_eq!(c(ToneMapping::Reference, 203.0, 1000.0), 1.0);
        assert_eq!(c(ToneMapping::Reference, 600.0, 1000.0), 1.0);
        assert!(c(ToneMapping::Filmic, 50.0, 1000.0) < c(ToneMapping::Natural, 50.0, 1000.0));
        // Content no brighter than SDR is not compressed.
        assert!((c(ToneMapping::Natural, 100.0, 203.0) - 100.0 / 203.0).abs() < 1e-9);
    }

    #[test]
    fn tone_maps_hdr_frames() {
        // Grey at PQ 0.58 (diffuse white, 203 nits) in BT.2020, 10-bit.
        let Some(pq) = clip(
            "pq.mkv",
            &["color=c=0x949494:size=320x180:rate=25:duration=0.2"],
            &[
                "-vf",
                "format=yuv420p10le,setparams=color_trc=smpte2084:color_primaries=bt2020:colorspace=bt2020nc",
                "-c:v",
                "ffv1",
            ],
        ) else {
            return;
        };
        let grey = |m: &mut Media| {
            m.set_video_output(320, 180);
            let mut frame = vec![0u8; 320 * 180 * 4];
            while m.next_frame().unwrap() != Frame::Video(Some(0)) {}
            m.video(&mut frame, 320 * 4).unwrap();
            frame[(90 * 320 + 160) * 4]
        };
        let mut m = Media::open(pq.to_str().unwrap(), false).unwrap();
        let mut level = |p| {
            m.set_tone_mapping(p);
            m.seek(0).unwrap();
            grey(&mut m)
        };
        let (natural, reference, filmic) = (level(ToneMapping::Natural), level(ToneMapping::Reference), level(ToneMapping::Filmic));
        // Reference: diffuse white is the screen's white. Natural rolls it
        // off a little, Filmic more.
        assert!(reference >= 250, "{reference}");
        assert!((190..250).contains(&natural), "{natural}");
        assert!(filmic < natural, "{filmic} < {natural}");
        assert!(m.info().details.tone_map.starts_with("Filmic · PQ"), "{}", m.info().details.tone_map);

        // A screen in the TV's own PQ signal: the frame as it is, 10-bit.
        // Grey at PQ 0.58: code 593 of 1023 in each channel.
        m.set_hdr_output(Transfer::Pq);
        m.seek(0).unwrap();
        m.set_video_output(320, 180);
        let mut frame = vec![0u8; 320 * 180 * 4];
        while m.next_frame().unwrap() != Frame::Video(Some(0)) {}
        m.video(&mut frame, 320 * 4).unwrap();
        let px = u32::from_le_bytes(frame[(90 * 320 + 160) * 4..][..4].try_into().unwrap());
        let (r, g, b) = ((px >> 20) & 1023, (px >> 10) & 1023, px & 1023);
        assert!((588..=598).contains(&r) && r.abs_diff(g) <= 2 && g.abs_diff(b) <= 2, "{r} {g} {b}");
        assert_eq!(m.info().details.tone_map, "", "not tone-mapped");

        // The same picture tagged SDR is shown as coded, not tone-mapped.
        let Some(sdr) = clip("sdr.mkv", &["color=c=0x949494:size=320x180:rate=25:duration=0.2"], &["-c:v", "ffv1"]) else { return };
        let mut m = Media::open(sdr.to_str().unwrap(), false).unwrap();
        assert!((146..=150).contains(&grey(&mut m)));
        assert_eq!(m.info().details.tone_map, "");
    }

    #[test]
    fn passes_compressed_sound_through_as_iec61937() {
        // (encoder, passthrough mode, IEC 61937 data type, rate, channels)
        let cases = [
            ("ac3", "ac3", 0x01, 48000, 2),
            ("eac3", "eac3", 0x15, 192000, 2),
            ("dca", "dts", 0x0b, 48000, 2), // DTS type I (512 samples a frame)
            ("truehd", "truehd", 0x16, 192000, 8), // MAT, high bit rate
        ];
        for (enc, mode, kind, rate, ch) in cases {
            let Some(path) = clip(
                &format!("pt-{mode}.mkv"),
                &["sine=frequency=440:sample_rate=48000:duration=2"],
                &["-ac", "2", "-c:a", enc, "-strict", "-2"],
            ) else {
                return;
            };
            let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
            assert_eq!(m.set_passthrough(Some(mode)).unwrap(), Some((rate, ch)), "{mode}");
            let (mut frames, mut bursts) = (0usize, 0);
            let mut times = Vec::new();
            loop {
                match m.next_frame().unwrap() {
                    Frame::Audio(pts) => {
                        let a = m.audio().unwrap();
                        times.push((pts.unwrap(), a.len() / (ch as usize * 2)));
                        // Whole bursts each time (the muxer's output is
                        // flushed per packet).
                        let w0 = u16::from_le_bytes([a[0], a[1]]);
                        let w1 = u16::from_le_bytes([a[2], a[3]]);
                        assert_eq!((w0, w1), (0xF872, 0x4E1F), "{mode}: starts on a burst");
                        assert_eq!(a.len() % (ch as usize * 2), 0);
                        // Each burst starts with Pa Pb (F872 4E1F) and its type.
                        let w = |i: usize| u16::from_le_bytes([a[i], a[i + 1]]);
                        for i in (0..a.len().saturating_sub(6)).step_by(2) {
                            if w(i) == 0xF872 && w(i + 2) == 0x4E1F {
                                assert_eq!(w(i + 4) & 0x7f, kind, "{mode} data type");
                                bursts += 1;
                            }
                        }
                        frames += a.len() / (ch as usize * 2);
                    }
                    Frame::End => break,
                    Frame::Video(_) => {}
                }
            }
            assert!(bursts > 10, "{mode}: {bursts} bursts");
            // Each burst is stamped with its first packet's time: they
            // follow on from each other (TrueHD's muxer holds 24 packets
            // per burst; stamping the last one's was 19 ms late).
            eprintln!("{mode}: first bursts at {:?}", &times[..3]);
            for w in times.windows(2) {
                let expect = w[0].0 + (w[0].1 as i64 * 1_000_000 / rate as i64);
                assert!((w[1].0 - expect).abs() <= 1_000, "{mode}: {:?} then {:?}, expected {expect}", w[0], w[1]);
            }
            // The bursts take the clip's time at the IEC rate.
            let secs = frames as f64 / rate as f64;
            assert!((1.8..2.2).contains(&secs), "{mode}: {secs} s");
            // And back to decoding.
            assert_eq!(m.set_passthrough(None).unwrap(), None);
        }
        // A mode that doesn't suit the track is refused.
        let Some(path) = clip("pt-aac.mkv", &["sine=duration=1"], &["-c:a", "aac"]) else { return };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        assert!(m.set_passthrough(Some("ac3")).is_err());
    }

    #[test]
    fn letterboxes_a_4_3_picture() {
        let Some(path) = clip("4x3.mkv", &["testsrc2=size=640x480:rate=25:duration=1"], &["-c:v", "ffv1"]) else { return };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        m.set_video_output(1920, 1080);
        let mut frame = vec![0u8; 1920 * 1080 * 4];
        while m.next_frame().unwrap() != Frame::End {
            if m.video(&mut frame, 1920 * 4).is_ok() {
                break;
            }
        }
        let px = |x: usize, y: usize| &frame[(y * 1920 + x) * 4..][..3];
        // 4:3 in 1080 tall is 1440 wide: 240 px bars each side.
        assert_eq!(px(100, 540), [0, 0, 0]);
        assert_eq!(px(1820, 540), [0, 0, 0]);
        assert_ne!(px(960, 300), [0, 0, 0]);
    }

    const FONT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../assets/fonts/Inter-Variable.ttf");

    /// An SRT file: "HELLO THERE" from 0.5 s to 2.5 s.
    fn srt(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tvos-av-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, "1\n00:00:00,500 --> 00:00:02,500\nHELLO THERE\n\n").unwrap();
        path
    }

    /// Bright pixels in the bottom third of a black picture: subtitle text.
    fn text_pixels(m: &mut Media, at_us: i64) -> usize {
        let (w, h) = (640usize, 360usize);
        m.set_video_output(w as u32, h as u32);
        m.seek(0).unwrap();
        let mut frame = vec![0u8; w * h * 4];
        loop {
            match m.next_frame().unwrap() {
                Frame::Video(Some(p)) if p >= at_us => break,
                Frame::End => panic!("no frame at {at_us}"),
                _ => {}
            }
        }
        m.video(&mut frame, w * 4).unwrap();
        frame[w * 4 * (h * 2 / 3)..].chunks(4).filter(|p| p[0] > 200 && p[1] > 200 && p[2] > 200).count()
    }

    /// Subtitles as a layer of their own (frames on a display plane): laid
    /// out once while they don't change, drawn premultiplied on clear
    /// pixels, only on their rows, gone after their end.
    #[test]
    fn subtitles_as_a_layer() {
        let Some(path) = clip("layer.mkv", &["color=black:size=320x240:rate=25:duration=3"], &["-c:v", "ffv1"]) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        m.set_subtitle_font(FONT);
        let sub = srt("layer.srt");
        let id = m.add_subtitle_file(sub.to_str().unwrap(), None, None).unwrap();
        m.select_subtitle(Some(id)).unwrap();
        let (w, h) = (640usize, 360usize);
        m.set_video_output(w as u32, h as u32);
        m.seek(0).unwrap();
        let mut sigs = Vec::new();
        let mut layer = vec![0u8; w * h * 4];
        let mut rows = None;
        loop {
            match m.next_frame().unwrap() {
                Frame::Video(Some(p)) => {
                    let sig = m.subtitle_sig();
                    sigs.push((p, sig));
                    if p >= 1_000_000 && rows.is_none() {
                        assert_ne!(sig, 0, "showing at {p}");
                        rows = m.draw_subtitles(&mut layer, w * 4);
                    }
                }
                Frame::End => break,
                _ => {}
            }
        }
        assert!(sigs.iter().filter(|(p, _)| *p < 500_000 || *p >= 2_500_000).all(|(_, s)| *s == 0), "none outside 0.5-2.5 s");
        let shown: std::collections::BTreeSet<i64> = sigs.iter().filter(|(p, _)| (600_000..2_400_000).contains(p)).map(|(_, s)| *s).collect();
        assert_eq!(shown.len(), 1, "the same while the text doesn't change: {shown:?}");
        let (y0, y1) = rows.expect("drawn");
        assert!(y0 > h as u32 / 2 && y1 <= h as u32, "near the bottom: {y0}..{y1}");
        let px: Vec<&[u8]> = layer.chunks(4).collect();
        assert!(px[..y0 as usize * w].iter().all(|p| p == &[0, 0, 0, 0]), "clear above");
        let opaque = px.iter().filter(|p| p[3] == 255).count();
        assert!(opaque > 50, "text drawn ({opaque} px)");
        // Premultiplied: no colour brighter than its alpha.
        assert!(px.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
    }

    #[test]
    fn audio_and_subtitle_tracks() {
        let sub = srt("in.srt");
        let Some(path) = clip(
            "tracks.mkv",
            &["color=black:size=320x240:rate=25:duration=3", "sine=frequency=440:duration=3", "sine=frequency=880:duration=3"],
            &[
                "-i",
                sub.to_str().unwrap(),
                "-map",
                "0",
                "-map",
                "1",
                "-map",
                "2",
                "-map",
                "3",
                "-c:v",
                "ffv1",
                "-c:a",
                "pcm_s16le",
                "-c:s",
                "srt",
                "-metadata:s:a:0",
                "language=eng",
                "-metadata:s:a:1",
                "language=fra",
                "-metadata:s:s:0",
                "language=eng",
            ],
        ) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        m.set_subtitle_font(FONT);
        let tracks = m.tracks();
        let langs: Vec<(bool, Option<&str>)> = tracks.iter().map(|t| (t.audio, t.language.as_deref())).collect();
        assert_eq!(langs, vec![(true, Some("eng")), (true, Some("fra")), (false, Some("eng"))]);
        assert!(!tracks[2].bitmap && !tracks[2].external);
        let (a, s) = m.selected();
        assert_eq!((a, s), (Some(tracks[0].id), None));

        // Another audio track, same output.
        assert_eq!(m.set_audio_output(48000, 2, 16).unwrap(), 2);
        m.select_audio(tracks[1].id).unwrap();
        assert_eq!(m.selected().0, Some(tracks[1].id));
        m.seek(0).unwrap();
        let audio = loop {
            if let Frame::Audio(_) = m.next_frame().unwrap() {
                break m.audio().unwrap().len();
            }
        };
        assert!(audio > 0);

        // No subtitles: black. The embedded track: text at 1 s, none at 2.8 s.
        assert_eq!(text_pixels(&mut m, 1_000_000), 0);
        m.select_subtitle(Some(tracks[2].id)).unwrap();
        assert!(text_pixels(&mut m, 1_000_000) > 50, "subtitle drawn");
        assert_eq!(text_pixels(&mut m, 2_800_000), 0, "and gone after its end");
        m.select_subtitle(None).unwrap();
        assert_eq!(text_pixels(&mut m, 1_000_000), 0);

        // A file next to the video.
        let id = m.add_subtitle_file(srt("Movie.fr.srt").to_str().unwrap(), Some("fra"), None).unwrap();
        let file = m.tracks().into_iter().find(|t| t.id == id).unwrap();
        assert!(file.external && file.language.as_deref() == Some("fra"));
        m.select_subtitle(Some(id)).unwrap();
        assert!(text_pixels(&mut m, 1_000_000) > 50, "subtitle file drawn");
    }

    #[test]
    fn seeks_in_a_file() {
        let Some(path) = clip("seek.mkv", &["testsrc2=size=320x240:rate=25:duration=6"], &["-g", "25"]) else { return };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        let i = m.info();
        assert!(i.duration_us.is_some_and(|d| (5_900_000..=6_100_000).contains(&d)));
        assert!(i.details.container.contains("Matroska"), "{:?}", i.details);
        assert_eq!((i.details.bit_depth, i.details.pixel_format.as_str()), (8, "yuv420p"));
        assert!(i.details.decode_threads >= 1);
        m.seek(4_000_000).unwrap();
        let first = loop {
            if let Frame::Video(p) = m.next_frame().unwrap() {
                break p.unwrap();
            }
        };
        // Lands on the keyframe at or before 4 s.
        assert!((3_000_000..=4_000_000).contains(&first), "{first}");
    }

    /// The first video frame at or after `at` (µs), converted, and its time.
    fn frame_at(m: &mut Media, at: i64, half: i64) -> (i64, Vec<u8>) {
        let (w, h) = (160usize, 120usize);
        m.set_video_output(w as u32, h as u32);
        let mut frame = vec![0u8; w * h * 4];
        loop {
            match m.next_frame().unwrap() {
                Frame::Video(Some(p)) if p + half >= at => {
                    m.video(&mut frame, w * 4).unwrap();
                    return (p, frame);
                }
                Frame::End => panic!("no frame at {at}"),
                _ => {}
            }
        }
    }

    #[test]
    fn times_start_at_the_files_start() {
        // MPEG-TS starts at 1.4 s, here 10 s later still: times handed out
        // are from the start, seeks go back to the file's own.
        let Some(path) = clip(
            "start.ts",
            &["testsrc2=size=320x240:rate=25:duration=6", "sine=frequency=440:sample_rate=48000:duration=6"],
            &["-c:v", "mpeg2video", "-g", "25", "-c:a", "mp2", "-output_ts_offset", "10", "-f", "mpegts"],
        ) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        let d = m.info().duration_us.unwrap();
        assert!((5_900_000..=6_200_000).contains(&d), "{d}");
        m.set_audio_output(48000, 2, 16).unwrap();
        let (mut video, mut audio) = (None, None);
        while video.is_none() || audio.is_none() {
            match m.next_frame().unwrap() {
                Frame::Video(p) => {
                    video.get_or_insert(p.unwrap());
                }
                Frame::Audio(p) => {
                    m.audio().unwrap();
                    audio.get_or_insert(p.unwrap());
                }
                Frame::End => panic!("ended"),
            }
        }
        let (v, a) = (video.unwrap(), audio.unwrap());
        assert!((0..=100_000).contains(&v) && (0..=100_000).contains(&a), "first video at {v}, audio at {a}");
        // Near the end: lands on the keyframe before (one a second).
        let to = d - 500_000;
        m.seek(to).unwrap();
        let first = loop {
            match m.next_frame().unwrap() {
                Frame::Video(p) => break p.unwrap(),
                Frame::End => panic!("nothing after a seek to {to}"),
                Frame::Audio(_) => {
                    m.audio().unwrap();
                }
            }
        };
        assert!((to - 1_100_000..=to).contains(&first), "seek to {to}: {first}");
        let (p, _) = frame_at(&mut m, to, 20_000);
        assert!((p - to).abs() <= 20_000, "{p}");
    }

    #[test]
    fn skips_corrupt_packets() {
        // Ten JPEG frames and ten MP2 frames full of noise, in a file that
        // is otherwise fine: they are skipped and counted, the rest plays.
        let Some(path) = clip(
            "corrupt.mkv",
            &["testsrc2=size=320x240:rate=25:duration=4", "sine=frequency=440:sample_rate=48000:duration=4"],
            &[
                "-c:v",
                "mjpeg",
                "-c:a",
                "mp2",
                "-bsf:v",
                "noise=amount=if(between(n\\,30\\,39)\\,1\\,0)",
                "-bsf:a",
                "noise=amount=if(between(n\\,40\\,49)\\,1\\,0)",
            ],
        ) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        m.set_audio_output(48000, 2, 16).unwrap();
        let (mut videos, mut last) = (0, 0);
        loop {
            match m.next_frame() {
                Ok(Frame::Video(p)) => {
                    videos += 1;
                    last = p.unwrap();
                }
                Ok(Frame::Audio(_)) => {
                    m.audio().unwrap();
                }
                Ok(Frame::End) => break,
                Err(e) => panic!("gave up after {videos} frames: {e}"),
            }
        }
        let errors = m.info().details.decode_errors;
        assert!(errors >= 10, "{errors} errors counted");
        assert!((80..100).contains(&videos), "{videos} frames");
        assert!(last >= 3_900_000, "to the end: {last}");
    }

    #[test]
    fn seeks_to_a_frame_decoded_whole() {
        // H.264 with B-frames (some of them references): frames before the
        // target are decoded only partly (skip_frame), the one at it whole,
        // the same as when played through.
        let Some(path) = clip(
            "bframes.mkv",
            &["testsrc2=size=320x240:rate=25:duration=4"],
            &["-c:v", "libx264", "-g", "50", "-bf", "3", "-preset", "veryfast"],
        ) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        for at in [1_520_000, 1_560_000, 3_000_000] {
            m.seek(0).unwrap();
            let (p, played) = frame_at(&mut m, at, 20_000);
            m.seek(at).unwrap();
            let (q, sought) = frame_at(&mut m, at, 20_000);
            assert_eq!(p, q);
            assert!(played == sought, "frame at {at} differs after a seek");
        }
        // And every frame after it.
        m.seek(1_520_000).unwrap();
        let mut n = 0;
        while let Frame::Video(_) | Frame::Audio(_) = m.next_frame().unwrap() {
            n += 1;
        }
        assert!(n >= 60, "{n} frames after");
    }
}

#[cfg(test)]
mod gpu {
    use super::tests::clip;
    use super::*;
    /// A frame of a real file with a subtitle track, as an image to look at:
    /// `TAV_CLIP=file TAV_SUB=<track id> TAV_AT=<seconds> TAV_OUT=x.ppm
    /// cargo test -p tvos-av -- --ignored subtitle_frame`.
    #[test]
    #[ignore]
    fn subtitle_frame() {
        let env = |k: &str| std::env::var(k).unwrap();
        let mut m = super::Media::open(&env("TAV_CLIP"), true).unwrap();
        m.set_subtitle_font(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../assets/fonts/Inter-Variable.ttf"));
        println!("{:#?}", m.tracks());
        m.select_subtitle(Some(env("TAV_SUB").parse().unwrap())).unwrap();
        let at = (env("TAV_AT").parse::<f64>().unwrap() * 1e6) as i64;
        let (w, h) = (1920usize, 1080usize);
        m.set_video_output(w as u32, h as u32);
        // Back a little: the subtitle's packet comes before its frame.
        m.seek(at - 5_000_000).unwrap();
        let mut frame = vec![0u8; w * h * 4];
        loop {
            match m.next_frame().unwrap() {
                super::Frame::Video(Some(p)) if p >= at => break,
                super::Frame::End => panic!("ended"),
                _ => {}
            }
        }
        m.video(&mut frame, w * 4).unwrap();
        let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
        for p in frame.chunks(4) {
            ppm.extend_from_slice(&[p[2], p[1], p[0]]);
        }
        std::fs::write(env("TAV_OUT"), ppm).unwrap();
    }

    /// Decodes with VA-API on this machine's GPU and prints the details:
    /// `TAV_CLIP=file cargo test -p tvos-av -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn gpu_details() {
        let path = std::env::var("TAV_CLIP").unwrap();
        let mut m = super::Media::open(&path, true).unwrap();
        let (w, h) = (1920, 1080);
        m.set_video_output(w as u32, h as u32);
        let mut frame = vec![0u8; w * h * 4];
        let (mut videos, mut convert) = (0, std::time::Duration::ZERO);
        while videos < 60 {
            if let super::Frame::Video(_) = m.next_frame().unwrap() {
                let t = std::time::Instant::now();
                m.video(&mut frame, w * 4).unwrap();
                convert += t.elapsed();
                videos += 1;
            }
        }
        println!("{:#?}", m.info());
        println!("to {w}x{h} BGRX: {:.1} ms a frame", convert.as_secs_f64() * 1000.0 / videos as f64);
    }

    /// A GPU-decoded frame goes to a display plane as the decoder's own
    /// surface: exported once (same surface, same entry), letterboxed, its
    /// matrix and range from the stream. Needs a VA-API GPU: skipped
    /// without one (the frame is then decoded in software).
    #[test]
    fn gpu_frames_are_exported_for_display_planes() {
        // 4K HEVC Main 10, BT.2020 PQ, like a UHD disc; 2.39:1 inside 16:9.
        let Some(path) = clip(
            "uhd.mkv",
            &["testsrc2=size=3840x1608:rate=24:duration=1"],
            &["-pix_fmt", "yuv420p10le", "-c:v", "libx265", "-x265-params", "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc", "-preset", "ultrafast"],
        ) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), true).unwrap();
        m.set_video_output(1920, 1080);
        // The first frames are converted while the TV is still in SDR:
        // tone-mapped, and the information panel says so.
        let mut frame = vec![0u8; 1920 * 1080 * 4];
        loop {
            if let Frame::Video(_) = m.next_frame().unwrap() {
                m.video(&mut frame, 1920 * 4).unwrap();
                break;
            }
        }
        assert!(!m.info().details.tone_map.is_empty(), "tone-mapped for SDR");
        m.set_hdr_output(Transfer::Pq);
        let mut first = None;
        for _ in 0..200 {
            if let Frame::Video(_) = m.next_frame().unwrap() {
                let pf = match m.video_plane(0).unwrap() {
                    Ok(pf) => pf,
                    Err(why) => {
                        eprintln!("not on a plane ({why}): skipped");
                        return;
                    }
                };
                first = Some(pf);
                break;
            }
        }
        let pf = first.expect("a video frame");
        assert_eq!(m.info().details.tone_map, "", "on the plane as it is: not tone-mapped any more");
        assert_eq!(pf.src, [0, 0, 3840, 1608]);
        assert_eq!(pf.dst, (0, 138, 1920, 804), "2.39:1 letterboxed in 1080p");
        assert_eq!((pf.encoding, pf.full_range), (YcbcrEncoding::Bt2020, false));
        let (surfaces, gen) = m.plane_surfaces();
        let s = surfaces[pf.surface];
        assert_eq!(s.fourcc, u32::from_le_bytes(*b"P010"), "10-bit stays 10-bit");
        assert!(s.size.0 >= 3840 && s.size.1 >= 1608 && s.planes == 2, "{s:?}");
        assert!(unsafe { libc::fcntl(s.fd, libc::F_GETFD) } >= 0, "the DMA-BUF fd is open");
        println!("surface {s:?}, modifier {:#x}", s.modifier);
        // An SDR screen: HDR is tone-mapped by the GPU into a surface of its
        // own (NV12, BT.709), where the driver can (Intel's iHD); else the
        // CPU does it.
        m.set_hdr_output(Transfer::Sdr);
        m.set_tone_mapping(ToneMapping::Filmic);
        assert!(m.plane_blocker().is_some_and(|why| why.contains("Filmic")), "only Natural on the GPU");
        m.set_tone_mapping(ToneMapping::Natural);
        match m.video_plane(1).unwrap() {
            Ok(pf) => {
                assert_eq!(pf.src, [0, 0, 3840, 1608]);
                assert_eq!(pf.dst, (0, 138, 1920, 804));
                assert_eq!((pf.encoding, pf.full_range), (YcbcrEncoding::Bt709, false));
                let (surfaces, gen_sdr) = m.plane_surfaces();
                assert_ne!(gen, gen_sdr, "a pool of its own");
                assert_eq!(surfaces[pf.surface].fourcc, u32::from_le_bytes(*b"NV12"));
                let tm = m.info().details.tone_map;
                assert!(tm.starts_with("Natural") && tm.ends_with("on the GPU"), "{tm}");
            }
            Err(why) => eprintln!("HDR for SDR not on a plane ({why})"),
        }
        m.set_hdr_output(Transfer::Pq);
        // More frames: surfaces come from a fixed pool, each exported once.
        let mut seen = std::collections::BTreeSet::new();
        let mut gen = None;
        for i in 0..20 {
            if let Frame::Video(_) = m.next_frame().unwrap() {
                let pf = m.video_plane(i % 4).unwrap().unwrap();
                seen.insert(pf.surface);
                gen.get_or_insert(m.plane_surfaces().1);
            }
        }
        let (surfaces, gen2) = m.plane_surfaces();
        assert_eq!(gen, Some(gen2));
        assert!(seen.iter().all(|&i| i < surfaces.len()) && surfaces.len() <= 64);
        m.plane_release();
    }
}
