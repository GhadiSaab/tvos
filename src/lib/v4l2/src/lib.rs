//! Safe ownership of a Linux V4L2 capture stream. The kernel ABI stays in C.

use std::ffi::CString;
use std::io;
use std::ptr::NonNull;
use tvos_ipc::{CaptureFormat, HdmiInput};

const fn fourcc(bytes: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*bytes)
}

const NV12M: u32 = fourcc(b"NM12");

fn code(format: CaptureFormat) -> u32 {
    fourcc(match format {
        CaptureFormat::Nv12 => b"NV12",
        CaptureFormat::Mjpg => b"MJPG",
        CaptureFormat::Yuyv => b"YUYV",
        CaptureFormat::Rgb24 => b"RGB3",
        CaptureFormat::Bgrx => b"XR24", // V4L2_PIX_FMT_XBGR32, B G R X in memory
    })
}

fn format(code: u32) -> Option<CaptureFormat> {
    match &code.to_le_bytes() {
        b"NV12" | b"NM12" => Some(CaptureFormat::Nv12),
        b"MJPG" => Some(CaptureFormat::Mjpg),
        b"YUYV" => Some(CaptureFormat::Yuyv),
        b"RGB3" => Some(CaptureFormat::Rgb24),
        b"XR24" | b"BGR4" => Some(CaptureFormat::Bgrx),
        _ => None,
    }
}

#[repr(C)]
#[derive(Default)]
struct RawProbe {
    name: [u8; 32],
    driver: [u8; 16],
    bus: [u8; 32],
    formats: [u32; 32],
    count: u32,
    connector: u32,
    digital: u32,
    multiplanar: u32,
}

#[repr(C)]
struct Request {
    formats: [u32; 8],
    count: u32,
    connector: u32,
    width: u32,
    height: u32,
    fps: u32,
    buffers: u32,
}

#[repr(C)]
#[derive(Default)]
struct RawMode {
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    format: u32,
    buffers: u32,
    stride: [u32; 2],
    colorspace: u32,
    ycbcr_enc: u32,
    quantization: u32,
}

#[repr(C)]
#[derive(Default)]
struct RawFrame {
    data: [*const u8; 2],
    size: [usize; 2],
    mono_ns: i64,
    sequence: u32,
}

#[repr(C)]
struct Handle {
    _opaque: [u8; 0],
}

extern "C" {
    fn tvos_capture_probe(node: *const libc::c_char, out: *mut RawProbe) -> i32;
    fn tvos_capture_open(
        node: *const libc::c_char,
        driver: *const libc::c_char,
        bus: *const libc::c_char,
        request: *const Request,
        mode: *mut RawMode,
        out: *mut *mut Handle,
    ) -> i32;
    fn tvos_capture_close(capture: *mut Handle);
    fn tvos_capture_check_signal(capture: *mut Handle) -> i32;
    fn tvos_capture_next(capture: *mut Handle, timeout: i32, frame: *mut RawFrame) -> i32;
}

fn result(rc: i32) -> io::Result<i32> {
    if rc < 0 {
        Err(io::Error::from_raw_os_error(-rc))
    } else {
        Ok(rc)
    }
}

pub struct Probe {
    pub name: String,
    pub driver: String,
    pub bus: String,
    pub formats: Vec<CaptureFormat>,
    pub connector: u32,
    pub digital: bool,
    pub multiplanar: bool,
}

pub fn probe(node: &str) -> io::Result<Probe> {
    let node = CString::new(node)?;
    let mut raw = RawProbe::default();
    result(unsafe { tvos_capture_probe(node.as_ptr(), &mut raw) })?;
    let read = |s: &[u8]| {
        String::from_utf8_lossy(s.split(|b| *b == 0).next().unwrap_or_default())
            .trim()
            .to_owned()
    };
    let mut formats = Vec::new();
    for code in &raw.formats[..raw.count as usize] {
        if let Some(f) = format(*code) {
            if !formats.contains(&f) {
                formats.push(f);
            }
        }
    }
    Ok(Probe {
        name: read(&raw.name),
        driver: read(&raw.driver),
        bus: read(&raw.bus),
        formats,
        connector: raw.connector,
        digital: raw.digital != 0,
        multiplanar: raw.multiplanar != 0,
    })
}

#[derive(Clone, Copy)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub format: CaptureFormat,
    pub buffers: u32,
    pub stride: [u32; 2],
    /// V4L2 colorspace, Y'CbCr encoding and quantization enums.
    pub color: [u32; 3],
}

pub struct Frame<'a> {
    pub data: [&'a [u8]; 2],
    pub mono_ns: Option<i64>,
    pub sequence: u32,
}

pub struct Stream {
    handle: NonNull<Handle>,
    pub mode: Mode,
}

pub fn video_node(name: &str) -> bool {
    name.strip_prefix("video")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

impl Stream {
    pub fn open(
        input: &HdmiInput,
        formats: &[CaptureFormat],
        width: u32,
        height: u32,
        fps: u32,
        buffers: u32,
    ) -> io::Result<Self> {
        if !input.node.strip_prefix("/dev/").is_some_and(video_node) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let node = CString::new(input.node.as_str())?;
        let driver = CString::new(input.driver.as_str())?;
        let bus = CString::new(input.bus.as_str())?;
        let mut req = Request {
            formats: [0; 8],
            count: 0,
            connector: input.connector,
            width,
            height,
            fps,
            buffers,
        };
        for f in formats
            .iter()
            .copied()
            .filter(|f| input.formats.contains(f))
        {
            let codes: &[u32] = match f {
                CaptureFormat::Nv12 if input.multiplanar => &[code(f), NV12M],
                CaptureFormat::Bgrx => &[code(f), fourcc(b"BGR4")],
                _ => &[code(f)],
            };
            for &cc in codes {
                let Some(slot) = req.formats.get_mut(req.count as usize) else {
                    break;
                };
                *slot = cc;
                req.count += 1;
            }
        }
        let mut raw = RawMode::default();
        let mut ptr = std::ptr::null_mut();
        result(unsafe {
            tvos_capture_open(
                node.as_ptr(),
                driver.as_ptr(),
                bus.as_ptr(),
                &req,
                &mut raw,
                &mut ptr,
            )
        })?;
        let handle = NonNull::new(ptr).expect("successful capture open");
        let mode = Mode {
            width: raw.width,
            height: raw.height,
            fps_num: raw.fps_num,
            fps_den: raw.fps_den,
            format: format(raw.format).expect("requested capture format"),
            buffers: raw.buffers,
            stride: raw.stride,
            color: [raw.colorspace, raw.ycbcr_enc, raw.quantization],
        };
        Ok(Self { handle, mode })
    }

    /// Some receivers report signal loss through input status while still
    /// returning placeholder pictures.
    pub fn check_signal(&self) -> io::Result<()> {
        result(unsafe { tvos_capture_check_signal(self.handle.as_ptr()) }).map(|_| ())
    }

    /// The frame borrows a dequeued MMAP buffer until next() requeues it.
    /// EPIPE asks the caller to reopen and renegotiate digital timings.
    pub fn next(&mut self, timeout_ms: i32) -> io::Result<Option<Frame<'_>>> {
        let mut raw = RawFrame::default();
        if result(unsafe { tvos_capture_next(self.handle.as_ptr(), timeout_ms, &mut raw) })? == 0 {
            return Ok(None);
        }
        let plane = |i: usize| {
            if raw.size[i] == 0 {
                &[][..]
            } else {
                unsafe { std::slice::from_raw_parts(raw.data[i], raw.size[i]) }
            }
        };
        Ok(Some(Frame {
            data: [plane(0), plane(1)],
            mono_ns: (raw.mono_ns > 0).then_some(raw.mono_ns),
            sequence: raw.sequence,
        }))
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { tvos_capture_close(self.handle.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interprets_v4l2_memory_order_and_planar_aliases() {
        assert_eq!(format(fourcc(b"XR24")), Some(CaptureFormat::Bgrx));
        assert_eq!(format(fourcc(b"BX24")), None);
        assert_eq!(format(NV12M), Some(CaptureFormat::Nv12));
        assert_eq!(format(fourcc(b"RGB3")), Some(CaptureFormat::Rgb24));
    }

    #[test]
    fn only_accepts_kernel_video_node_names() {
        assert!(video_node("video120"));
        assert!(!video_node("video"));
        assert!(!video_node("video0/../media1"));
        assert!(!video_node("video４"));
    }
}
