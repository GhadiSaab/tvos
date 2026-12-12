//! `org.matte.audio.v1` (decision 0041): a sandboxed app's own sound.
//!
//! The shell's audio stream (`app/audio_stream.rs`) is the same as for an
//! app of the old protocol: a pipe in the shell's run folder that the
//! player reads. A sandboxed app can't see that folder, so it never gets
//! the path: the shell opens the pipe for it and sends the fd with the
//! `started` event.
//!
//! It opens it once the player reads it, as `matte_app::audio::Writer`
//! does for the old protocol: a pipe nobody reads yet would fail the app's
//! first write (`EPIPE`), and a failed write must mean the stream is over.
//! That wait happens on the thread that holds the app's `Events` call, so
//! the shell's own thread never waits, and the events keep their order.

use matte_api::audio::{self, Event, EventKind, EventReply};
use matte_api::rpc::{self, Fault, Request};
use matte_api::Connection;
use matte_ipc::app::{AudioEvent, AudioRequest};
use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// How long the player has to open the pipe.
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// Keep the kernel's pipe small: a live stream already has buffers in the
/// app and in the player (as `matte_app::audio`).
const PIPE_BYTES: libc::c_int = 16 << 10;

/// What the shell said of the stream, for the app's `Events` thread.
pub type News = AudioEvent;

/// What the shell told the viewer when the pipe couldn't be opened.
pub const COULD_NOT_START: &str = "The sound couldn't start";

/// An audio call, as the shell's request; `Events` is the caller's.
pub fn request(req: &Request) -> Result<AudioRequest, Fault> {
    match req.method.as_str() {
        audio::START => {
            let p: audio::Start = req.params()?;
            if !p.valid() {
                return Err(Fault::new(
                    audio::ERROR_BAD_FORMAT,
                    serde_json::json!({ "rate": p.rate, "channels": p.channels }),
                ));
            }
            Ok(AudioRequest::Start {
                rate: p.rate as u32,
                channels: p.channels as u16,
            })
        }
        audio::PAUSE => Ok(AudioRequest::Pause),
        audio::RESUME => Ok(AudioRequest::Resume),
        audio::STOP => Ok(AudioRequest::Stop),
        m => Err(Fault::method_not_found(m)),
    }
}

enum Opened {
    Pipe(File),
    /// Newer news came first: this stream is already over.
    Superseded(News),
    Failed(String),
    /// The shell went away.
    Gone,
}

/// Open the pipe at `path` for writing once the player reads it, unless
/// newer news comes first.
fn open_when_read(path: &str, rx: &Receiver<News>) -> Opened {
    let until = Instant::now() + OPEN_TIMEOUT;
    loop {
        // Without blocking: a pipe nobody reads yet is ENXIO, tried again.
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
        {
            Ok(f) => {
                use std::os::fd::AsRawFd;
                let fd = f.as_raw_fd();
                // From now on the app's writes wait for room.
                unsafe {
                    let fl = libc::fcntl(fd, libc::F_GETFL);
                    libc::fcntl(fd, libc::F_SETFL, fl & !libc::O_NONBLOCK);
                    libc::fcntl(fd, libc::F_SETPIPE_SZ, PIPE_BYTES);
                }
                return Opened::Pipe(f);
            }
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => {}
            Err(e) => return Opened::Failed(e.to_string()),
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Opened::Failed("the player didn't open it".into());
        }
        match rx.recv_timeout(left.min(Duration::from_millis(20))) {
            Ok(n) => return Opened::Superseded(n),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Opened::Gone,
        }
    }
}

/// The app closed its end of `c` (it exited, or dropped the call).
fn hung_up(c: &Connection) -> bool {
    use std::os::fd::AsRawFd;
    let mut p = libc::pollfd {
        fd: c.stream().as_raw_fd(),
        events: libc::POLLRDHUP,
        revents: 0,
    };
    let n = unsafe { libc::poll(&mut p, 1, 0) };
    n > 0 && p.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0
}

/// Serve the app's `Events` call `c` with what the shell says of its
/// stream, until either goes away. `give_up` ends the shell's stream when
/// its pipe couldn't be opened.
pub fn serve_events(mut c: Connection, rx: Receiver<News>, give_up: impl Fn()) {
    let mut next: Option<News> = None;
    // The shell's own `ended` after a `give_up`: the app already has one.
    let mut swallow_ended = false;
    loop {
        let news = match next.take() {
            Some(n) => n,
            // Its sender lives as long as the app's link, which this
            // thread holds: an app that is gone ends it, news or not.
            None => match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(n) => n,
                Err(RecvTimeoutError::Timeout) if hung_up(&c) => return,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            },
        };
        let (event, pipe) = match news {
            AudioEvent::Ended { .. } if swallow_ended => {
                swallow_ended = false;
                continue;
            }
            AudioEvent::Ended { error } => (
                Event {
                    kind: EventKind::Ended,
                    error,
                },
                None,
            ),
            AudioEvent::Started { path } => {
                swallow_ended = false;
                match open_when_read(&path, &rx) {
                    Opened::Pipe(f) => (
                        Event {
                            kind: EventKind::Started,
                            error: None,
                        },
                        Some(f),
                    ),
                    Opened::Superseded(n) => {
                        next = Some(n);
                        continue;
                    }
                    Opened::Failed(why) => {
                        log::warn!("audio: can't open {path} for the app: {why}");
                        give_up();
                        swallow_ended = true;
                        let error = Some(COULD_NOT_START.to_string());
                        (
                            Event {
                                kind: EventKind::Ended,
                                error,
                            },
                            None,
                        )
                    }
                    Opened::Gone => return,
                }
            }
        };
        let fds: Vec<_> = pipe.iter().map(|f| f.as_fd()).collect();
        if rpc::reply(&mut c, &EventReply { event }, true, &fds).is_err() {
            return;
        }
        // The app's copy is the only writer now: when it closes it, the
        // player reads the end of the stream.
        drop(pipe);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc::channel;

    fn req(method: &str, params: serde_json::Value) -> Request {
        Request {
            method: method.into(),
            parameters: params,
            more: false,
            oneway: false,
            fds: Vec::new(),
        }
    }

    fn fifo(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("matte-shell-saudio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        let _ = std::fs::remove_file(&p);
        let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        p
    }

    #[test]
    fn calls_become_the_shells_requests() {
        let start = req(
            audio::START,
            serde_json::json!({ "rate": 44100, "channels": 2 }),
        );
        assert_eq!(
            request(&start).unwrap(),
            AudioRequest::Start {
                rate: 44_100,
                channels: 2
            }
        );
        let bad = req(
            audio::START,
            serde_json::json!({ "rate": 44100, "channels": 0 }),
        );
        assert_eq!(request(&bad).unwrap_err().error, audio::ERROR_BAD_FORMAT);
        assert_eq!(
            request(&req(audio::PAUSE, serde_json::json!({}))).unwrap(),
            AudioRequest::Pause
        );
        assert_eq!(
            request(&req(audio::STOP, serde_json::json!({}))).unwrap(),
            AudioRequest::Stop
        );
    }

    #[test]
    fn the_pipe_comes_once_the_player_reads_it() {
        let path = fifo("a.wav");
        let (app, shell) = UnixStream::pair().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || serve_events(Connection::new(shell), rx, || {}));
        tx.send(AudioEvent::Started {
            path: path.to_string_lossy().into_owned(),
        })
        .unwrap();
        // The player opens it a little later.
        let p = path.clone();
        let player = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            let mut f = File::open(&p).unwrap();
            let mut got = Vec::new();
            f.read_to_end(&mut got).unwrap();
            got
        });
        let mut app = Connection::new(app);
        let r: rpc::Reply<EventReply> = rpc::recv_reply(&mut app).unwrap();
        assert_eq!(r.parameters.event.kind, EventKind::Started);
        assert_eq!(r.fds.len(), 1);
        let mut pipe = File::from(r.fds.into_iter().next().unwrap());
        pipe.write_all(&audio::wav_header(44_100, 2)).unwrap();
        pipe.write_all(&[1, 2, 3, 4]).unwrap();
        // Closing it is the end of the stream, for the player.
        drop(pipe);
        let got = player.join().unwrap();
        assert_eq!(&got[0..4], b"RIFF");
        assert_eq!(&got[44..], &[1, 2, 3, 4]);

        tx.send(AudioEvent::Ended {
            error: Some("Something else is playing".into()),
        })
        .unwrap();
        let r: rpc::Reply<EventReply> = rpc::recv_reply(&mut app).unwrap();
        assert_eq!(r.parameters.event.kind, EventKind::Ended);
        assert_eq!(
            r.parameters.event.error.as_deref(),
            Some("Something else is playing")
        );
        assert!(r.fds.is_empty());
    }

    #[test]
    fn a_stream_that_ends_before_the_player_reads_it_never_starts() {
        let path = fifo("b.wav");
        let (app, shell) = UnixStream::pair().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || serve_events(Connection::new(shell), rx, || {}));
        tx.send(AudioEvent::Started {
            path: path.to_string_lossy().into_owned(),
        })
        .unwrap();
        tx.send(AudioEvent::Ended { error: None }).unwrap();
        let mut app = Connection::new(app);
        let r: rpc::Reply<EventReply> = rpc::recv_reply(&mut app).unwrap();
        assert_eq!(r.parameters.event.kind, EventKind::Ended);
        assert!(r.fds.is_empty());
    }

    #[test]
    fn the_thread_ends_when_the_app_hangs_up() {
        let (app, shell) = UnixStream::pair().unwrap();
        let (tx, rx) = channel::<News>();
        let t = std::thread::spawn(move || serve_events(Connection::new(shell), rx, || {}));
        drop(app);
        let until = Instant::now() + Duration::from_secs(5);
        while !t.is_finished() {
            assert!(Instant::now() < until, "still waiting for news");
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(tx);
    }

    #[test]
    fn a_pipe_that_cant_be_opened_ends_the_stream_once() {
        let (app, shell) = UnixStream::pair().unwrap();
        let (tx, rx) = channel();
        let (gave_up, gave_up_rx) = channel();
        std::thread::spawn(move || {
            serve_events(Connection::new(shell), rx, move || {
                let _ = gave_up.send(());
            })
        });
        tx.send(AudioEvent::Started {
            path: "/nonexistent/matte-audio.wav".into(),
        })
        .unwrap();
        let mut app = Connection::new(app);
        let r: rpc::Reply<EventReply> = rpc::recv_reply(&mut app).unwrap();
        assert_eq!(r.parameters.event.kind, EventKind::Ended);
        assert_eq!(r.parameters.event.error.as_deref(), Some(COULD_NOT_START));
        gave_up_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        // The shell's own ended, after the stop: not twice.
        tx.send(AudioEvent::Ended { error: None }).unwrap();
        tx.send(AudioEvent::Ended {
            error: Some("next".into()),
        })
        .unwrap();
        let r: rpc::Reply<EventReply> = rpc::recv_reply(&mut app).unwrap();
        assert_eq!(r.parameters.event.error.as_deref(), Some("next"));
    }
}
