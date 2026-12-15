//! The pipes of a stream a sandboxed app feeds.
//!
//! The app passes the read ends of its own pipes with `OpenStream`. The
//! player can't open those, and the app can't see the shell's run folder,
//! so the shell makes a named pipe there for each and copies the app's
//! bytes into it from a thread of its own. Each copy ends when the app
//! closes its end (the stream ends), when the player stops reading, or when
//! the named pipe is taken away (the shell ended the stream). The bytes are
//! compressed video and sound: a few MB/s at most.

use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Where the player reads them.
pub struct Pipes {
    pub video: Option<String>,
    pub audio: Option<String>,
}

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Make the named pipes and start copying into them.
pub fn open(
    generation: u64,
    video: Option<OwnedFd>,
    audio: Option<OwnedFd>,
) -> Result<Pipes, String> {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let start = |fd: Option<OwnedFd>, kind: &str, ext: &str| -> Result<Option<String>, String> {
        let Some(fd) = fd else {
            return Ok(None);
        };
        let path = matte_ipc::run_dir().join(format!("stream-{generation}-{n}-{kind}.{ext}"));
        make_fifo(&path).map_err(|e| format!("can't make {}: {e}", path.display()))?;
        let p = path.clone();
        std::thread::Builder::new()
            .name(format!("stream-{kind}"))
            .spawn(move || pump(std::fs::File::from(fd), &p))
            .map_err(|e| e.to_string())?;
        Ok(Some(path.to_string_lossy().into_owned()))
    };
    Ok(Pipes {
        video: start(video, "video", "ivf")?,
        audio: start(audio, "audio", "aac")?,
    })
}

/// Take the named pipes away: their copies stop.
pub fn remove(paths: &[&str]) {
    use std::os::unix::fs::OpenOptionsExt;
    for p in paths {
        // Unlink alone strands a player already blocked in open(O_RDONLY)
        // if the pump hasn't connected yet. Keep a writer across unlink so
        // that reader gets EOF, and later opens see ENOENT. Never wait here.
        let writer = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(p);
        let _ = std::fs::remove_file(p);
        drop(writer);
    }
}

fn make_fifo(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let _ = std::fs::remove_file(path);
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("a NUL in the path"))?;
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Open `path` for writing once the player reads it (or give up when it is
/// taken away), then copy `from` into it.
fn pump(mut from: std::fs::File, path: &PathBuf) {
    use std::os::unix::fs::OpenOptionsExt;
    let mut to = loop {
        if !path.exists() {
            return;
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        {
            Ok(f) => break f,
            // No reader yet.
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(e) => return log::warn!("stream: {}: {e}", path.display()),
        }
    };
    // Blocking from now on: the player's reading paces the copy.
    unsafe {
        use std::os::fd::AsRawFd;
        let fd = to.as_raw_fd();
        let flags = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
    }
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                log::warn!("stream: reading the app's pipe: {e}");
                break;
            }
        };
        if let Err(e) = to.write_all(&buf[..n]) {
            log::info!("stream: {} closed: {e}", path.display());
            break;
        }
        total += n as u64;
    }
    log::info!("stream: {} done after {total} bytes", path.display());
}

#[test]
fn closing_preview_releases_waiting_player() {
    use std::sync::mpsc;
    let path = std::env::temp_dir().join(format!("preview-{}.ivf", std::process::id()));
    make_fifo(&path).unwrap();
    let reader = path.clone();
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let result = std::fs::File::open(reader).and_then(|mut f| f.read(&mut [0]));
        tx.send(result).unwrap();
    });
    // Wait for the reader, without connecting a real writer. A reader
    // racing removal can also get ENOENT, which is a clean cancellation.
    std::thread::sleep(Duration::from_millis(30));
    remove(&[path.to_str().unwrap()]);
    match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        Ok(n) => assert_eq!(n, 0),
        Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::NotFound),
    }
    thread.join().unwrap();
    assert!(!path.exists());
}
