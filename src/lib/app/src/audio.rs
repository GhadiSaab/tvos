//! An app's own sound, played by the system (docs/apps/audio.md, decision
//! 0041).
//!
//! The app asks for a stream ([`crate::App::audio_start`]); the shell opens
//! the system player on a pipe and says where it is
//! ([`crate::AudioEvent::Started`]). A [`Writer`] opens that pipe (on a
//! thread of the app's: writing blocks while the player's queue is full,
//! which paces the app) and sends a WAV header, then the samples. The player
//! takes care of the output device, its format, the volume and Bluetooth,
//! as for a video.

use std::fs::File;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub use tvos_ipc::app::FEATURE_AUDIO_STREAM as FEATURE;

/// Keep the kernel FIFO small: a live stream already has buffers in its
/// producer and in the player.
const PIPE_BYTES: libc::c_int = 16 << 10;

/// The stream's pipe, opened for writing.
pub struct Writer {
    pipe: File,
}

/// A WAV header for a stream of unknown length: interleaved signed 16-bit
/// little-endian samples.
pub fn wav_header(rate: u32, channels: u16) -> [u8; 44] {
    let mut h = [0u8; 44];
    let block = channels as u32 * 2;
    h[0..4].copy_from_slice(b"RIFF");
    // Lengths unknown: the most there can be.
    h[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * block).to_le_bytes());
    h[32..34].copy_from_slice(&(block as u16).to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    h
}

impl Writer {
    /// Open the pipe at `path` (`AudioEvent::Started`) once the player
    /// reads it, and write the header. Gives up after `timeout`, or when
    /// `cancel` is set.
    pub fn open(
        path: &str,
        rate: u32,
        channels: u16,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> std::io::Result<Self> {
        let until = Instant::now() + timeout;
        // Without blocking: a pipe nobody reads yet is ENXIO, tried again.
        let pipe = loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(path)
            {
                Ok(f) => break f,
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => {
                    if Instant::now() > until || cancel.load(Ordering::Relaxed) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "the player didn't open the stream",
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e),
            }
        };
        // From now on writes wait for room: the player paces the app.
        use std::os::fd::AsRawFd;
        let fd = pipe.as_raw_fd();
        unsafe {
            let fl = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, fl & !libc::O_NONBLOCK);
            if libc::fcntl(fd, libc::F_SETPIPE_SZ, PIPE_BYTES) < 0 {
                log::debug!("audio: leaving the stream pipe at its default size");
            }
        }
        let mut w = Writer { pipe };
        w.pipe.write_all(&wav_header(rate, channels))?;
        Ok(w)
    }

    /// Write interleaved samples. An error means the stream is over (the
    /// player stopped reading it).
    pub fn write(&mut self, samples: &[i16]) -> std::io::Result<()> {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        self.pipe.write_all(&bytes)
    }

    /// Write samples already in bytes (S16LE, interleaved).
    pub fn write_bytes(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.pipe.write_all(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn the_header_says_what_the_samples_are() {
        let h = wav_header(44_100, 2);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u16::from_le_bytes([h[22], h[23]]), 2);
        assert_eq!(u32::from_le_bytes([h[24], h[25], h[26], h[27]]), 44_100);
        assert_eq!(u32::from_le_bytes([h[28], h[29], h[30], h[31]]), 176_400);
        assert_eq!(&h[36..40], b"data");
    }

    #[test]
    fn writes_a_header_then_samples_once_someone_reads() {
        let dir = std::env::temp_dir().join(format!("tvos-audio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.wav");
        let _ = std::fs::remove_file(&path);
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let cancel = AtomicBool::new(false);
        // Nobody reads: it gives up.
        assert!(Writer::open(
            path.to_str().unwrap(),
            48_000,
            2,
            Duration::from_millis(60),
            &cancel
        )
        .is_err());
        let p = path.clone();
        let reader = std::thread::spawn(move || {
            let mut f = std::fs::File::open(p).unwrap();
            let mut all = vec![];
            f.read_to_end(&mut all).unwrap();
            all
        });
        let mut w = Writer::open(
            path.to_str().unwrap(),
            48_000,
            2,
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap();
        use std::os::fd::AsRawFd;
        assert_eq!(
            unsafe { libc::fcntl(w.pipe.as_raw_fd(), libc::F_GETPIPE_SZ) },
            PIPE_BYTES
        );
        w.write(&[1, -1]).unwrap();
        drop(w);
        let all = reader.join().unwrap();
        assert_eq!(all.len(), 48);
        assert_eq!(&all[44..], &[1, 0, 0xFF, 0xFF]);
    }
}
