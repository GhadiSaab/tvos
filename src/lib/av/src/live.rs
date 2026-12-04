use crate::{av_error, cstr, sample_bytes, tav, Pcm};
use std::ffi::{c_char, c_void, CString};
use std::ptr::NonNull;
use tvos_ipc::CaptureFormat;

extern "C" {
    fn tav_live_video_open(
        format: i32,
        width: i32,
        height: i32,
        colorspace: u32,
        encoding: u32,
        quantization: u32,
    ) -> *mut c_void;
    fn tav_live_video_convert(
        v: *mut c_void,
        data: *const *const u8,
        size: *const usize,
        stride: *const u32,
        dst: *mut u8,
        width: i32,
        height: i32,
        pitch: i32,
    ) -> i32;
    fn tav_live_video_close(v: *mut c_void);
    fn tav_capture_pcm_open(
        dev: *const c_char,
        rate: u32,
        channels: u32,
        bits: u32,
        latency_us: u32,
        error: *mut i32,
    ) -> *mut c_void;
    fn tav_capture_pcm_read(pcm: *mut c_void, samples: *mut u8, frames: u32, timeout: i32) -> i32;
    fn tav_capture_pcm_close(pcm: *mut c_void);
    fn tav_pcm_open_live(
        dev: *const c_char,
        rate: i32,
        channels: i32,
        bits: i32,
        latency_us: u32,
        err: *mut c_char,
        len: i32,
    ) -> *mut tav;
    fn tav_pcm_write_live(pcm: *mut tav, data: *const u8, frames: i32) -> i32;
}

/// Converts a negotiated SDR capture stream to the shell's BGRX ring.
pub struct LiveVideo(NonNull<c_void>);

impl LiveVideo {
    pub fn new(
        format: CaptureFormat,
        (width, height): (u32, u32),
        color: [u32; 3],
    ) -> Result<Self, String> {
        if width == 0 || height == 0 || width > 4096 || height > 2160 {
            return Err("unsupported capture dimensions".into());
        }
        let format = match format {
            CaptureFormat::Nv12 => 0,
            CaptureFormat::Mjpg => 1,
            CaptureFormat::Yuyv => 2,
            CaptureFormat::Rgb24 => 3,
            CaptureFormat::Bgrx => 4,
        };
        let [space, encoding, quantization] = color;
        let ptr = unsafe {
            tav_live_video_open(
                format,
                width as i32,
                height as i32,
                space,
                encoding,
                quantization,
            )
        };
        NonNull::new(ptr)
            .map(Self)
            .ok_or_else(|| "could not initialize capture conversion".into())
    }

    pub fn convert(
        &mut self,
        data: [&[u8]; 2],
        stride: [u32; 2],
        dst: &mut [u8],
        (width, height): (u32, u32),
        pitch: usize,
    ) -> Result<(), String> {
        if width == 0
            || height == 0
            || width > 4096
            || height > 2160
            || pitch < width as usize * 4
            || pitch > i32::MAX as usize
            || dst.len() / pitch < height as usize
        {
            return Err("invalid capture destination".into());
        }
        let sizes = data.map(<[u8]>::len);
        let ptrs = data.map(|b| {
            if b.is_empty() {
                std::ptr::null()
            } else {
                b.as_ptr()
            }
        });
        let r = unsafe {
            tav_live_video_convert(
                self.0.as_ptr(),
                ptrs.as_ptr(),
                sizes.as_ptr(),
                stride.as_ptr(),
                dst.as_mut_ptr(),
                width as i32,
                height as i32,
                pitch as i32,
            )
        };
        if r < 0 {
            Err(av_error(r))
        } else {
            Ok(())
        }
    }
}

impl Drop for LiveVideo {
    fn drop(&mut self) {
        unsafe { tav_live_video_close(self.0.as_ptr()) };
    }
}

/// A nonblocking ALSA capture stream. The plug layer converts each
/// input to the chosen output sample rate, width and channel layout.
pub struct CapturePcm {
    ptr: NonNull<c_void>,
    frame_bytes: usize,
}

impl CapturePcm {
    pub fn open(
        dev: &str,
        rate: u32,
        channels: u32,
        bits: u32,
        latency_ms: u32,
    ) -> Result<Self, String> {
        let dev = CString::new(dev).map_err(|e| e.to_string())?;
        let mut err = 0;
        let ptr = unsafe {
            tav_capture_pcm_open(
                dev.as_ptr(),
                rate,
                channels,
                bits,
                latency_ms * 1000,
                &mut err,
            )
        };
        let ptr = NonNull::new(ptr).ok_or_else(|| av_error(err))?;
        Ok(Self {
            ptr,
            frame_bytes: channels as usize * sample_bytes(bits),
        })
    }

    pub fn read(&mut self, samples: &mut [u8], timeout_ms: i32) -> Result<usize, String> {
        let frames = samples.len() / self.frame_bytes;
        let r = unsafe {
            tav_capture_pcm_read(
                self.ptr.as_ptr(),
                samples.as_mut_ptr(),
                frames as u32,
                timeout_ms,
            )
        };
        if r < 0 {
            Err(av_error(r))
        } else {
            Ok(r as usize * self.frame_bytes)
        }
    }
}

impl Drop for CapturePcm {
    fn drop(&mut self) {
        unsafe { tav_capture_pcm_close(self.ptr.as_ptr()) };
    }
}

impl Pcm {
    pub fn open_live(
        dev: &str,
        rate: u32,
        channels: u32,
        bits: u32,
        latency_ms: u32,
    ) -> Result<Self, String> {
        let dev = CString::new(dev).map_err(|e| e.to_string())?;
        let mut err = [0; 256];
        let p = unsafe {
            tav_pcm_open_live(
                dev.as_ptr(),
                rate as i32,
                channels as i32,
                bits as i32,
                latency_ms * 1000,
                err.as_mut_ptr(),
                err.len() as i32,
            )
        };
        if p.is_null() {
            return Err(cstr(&err));
        }
        Ok(Self {
            p,
            frame_bytes: channels as usize * sample_bytes(bits),
        })
    }

    /// Write as much as the sink currently accepts. Drop the tail to
    /// bound delay when the source runs faster than the sink.
    pub fn write_live(&mut self, samples: &[u8]) -> Result<usize, String> {
        let r = unsafe {
            tav_pcm_write_live(
                self.p,
                samples.as_ptr(),
                (samples.len() / self.frame_bytes) as i32,
            )
        };
        if r < 0 {
            Err(av_error(r))
        } else {
            Ok(r as usize)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_padded_rgb24_to_letterboxed_bgrx() {
        let mut converter = LiveVideo::new(CaptureFormat::Rgb24, (2, 1), [0; 3]).unwrap();
        let mut dst = [255; 16];
        converter
            .convert(
                [&[255, 0, 0, 0, 255, 0, 0xee, 0xee], &[]],
                [8, 0],
                &mut dst,
                (2, 2),
                8,
            )
            .unwrap();
        assert_eq!(&dst[..3], &[0, 0, 255]);
        assert_eq!(&dst[4..7], &[0, 255, 0]);
        assert_eq!(&dst[8..], &[0; 8]);
    }

    #[test]
    fn reads_nv12_from_one_or_two_planes_and_rejects_short_buffers() {
        let mut converter = LiveVideo::new(CaptureFormat::Nv12, (2, 2), [0; 3]).unwrap();
        let mut packed = [0; 16];
        let mut split = [0; 16];
        converter
            .convert(
                [&[235, 235, 235, 235, 128, 128], &[]],
                [2, 0],
                &mut packed,
                (2, 2),
                8,
            )
            .unwrap();
        converter
            .convert([&[235; 4], &[128; 2]], [2, 2], &mut split, (2, 2), 8)
            .unwrap();
        assert_eq!(packed, split);
        assert!(packed[..3].iter().all(|&c| c > 245));
        assert!(converter
            .convert([&[235; 4], &[128]], [2, 2], &mut split, (2, 2), 8)
            .is_err());
    }

    #[test]
    fn decodes_a_jpeg_after_a_bad_capture_packet() {
        let mut converter = LiveVideo::new(CaptureFormat::Mjpg, (16, 16), [0; 3]).unwrap();
        let mut dst = [0; 16 * 16 * 4];
        assert!(converter
            .convert([b"bad JPEG", &[]], [0; 2], &mut dst, (16, 16), 64)
            .is_err());
        let jpeg = include_bytes!("../tests/fixtures/red.jpg");
        converter
            .convert([jpeg, &[]], [0; 2], &mut dst, (16, 16), 64)
            .unwrap();
        assert!(dst
            .chunks_exact(4)
            .all(|p| p[0] < 5 && p[1] < 5 && p[2] > 245));
    }

    #[test]
    fn reads_yuyv_and_copies_bgrx_using_driver_stride() {
        let mut converter = LiveVideo::new(CaptureFormat::Yuyv, (2, 1), [0; 3]).unwrap();
        let mut dst = [0; 8];
        converter
            .convert([&[16, 128, 235, 128], &[]], [4, 0], &mut dst, (2, 1), 8)
            .unwrap();
        assert_eq!(&dst[..3], &[0; 3]);
        assert!(dst[4..7].iter().all(|&c| c > 245));
        let mut converter = LiveVideo::new(CaptureFormat::Bgrx, (2, 1), [0; 3]).unwrap();
        converter
            .convert(
                [&[1, 2, 3, 0, 4, 5, 6, 0, 99], &[]],
                [9, 0],
                &mut dst,
                (2, 1),
                8,
            )
            .unwrap();
        assert_eq!(dst, [1, 2, 3, 0, 4, 5, 6, 0]);
    }
}
