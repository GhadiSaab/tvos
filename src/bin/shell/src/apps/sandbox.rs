//! Sandboxed apps (decisions 0037, 0039): launched by appd, reached through
//! `org.matte.ui.v1` and `org.matte.lifecycle.v1` on the listening sockets
//! appd hands back, instead of fd 3 and fd 4.
//!
//! The rest of the shell doesn't know the difference: what the app asks
//! becomes the same `Update`s as an app of the old protocol, and the
//! `AppEvent`s the shell sends are turned into these interfaces' events
//! (those v1 has no event for are dropped).
//!
//! Buffers come from the app (plan section 4.5): each is checked before it
//! is mapped (a memfd, sealed against shrinking and growing, big enough),
//! mapped read-only, and frames are copied out of it at once, so the app
//! gets its buffer back (`released`) right after its commit.
//!
//! The `frame` event that tells it to draw the next one waits until the
//! shell put a frame on screen ([`presented`], after the display's page
//! flip): an app draws at the display's refresh rate at most, and not at
//! all while nothing is drawn (screen off).

use crate::services::{Sink, Update};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use matte_api::rpc::{self, Fault, Request};
use matte_api::{appd, audio, content, idl, lifecycle, music, notify, player, ui, Connection, Empty};
use matte_ipc::app::{AppEvent, AppRequest, AudioRequest, MusicEvent, Rect};

/// Writes to an app that stops reading may not hold the shell up.
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);
/// One buffer at most: a 2160p frame and a little.
const MAX_BUFFER_BYTES: u64 = 3840 * 2160 * 4 + 64 * 1024;

/// Apps whose last frame was copied, waiting for their `frame` event.
static WAITING: Mutex<Vec<Weak<Link>>> = Mutex::new(Vec::new());

/// The shell put a frame on screen: the apps waiting may draw the next.
pub fn presented() {
    let waiting = match WAITING.lock() {
        Ok(mut w) if !w.is_empty() => std::mem::take(&mut *w),
        _ => return,
    };
    for link in waiting.iter().filter_map(Weak::upgrade) {
        if link.exited.load(Ordering::Acquire) {
            continue;
        }
        if let Ok(mut st) = link.streams.lock() {
            let mut f = ui::Event::new(ui::EventKind::Frame);
            f.surface = Some(1);
            send_on(&mut st.ui, &ui::EventReply { event: f });
        }
    }
}

fn wait_for_frame(link: &Arc<Link>) {
    if let Ok(mut w) = WAITING.lock() {
        if !w
            .iter()
            .any(|l| std::ptr::eq(l.as_ptr(), Arc::as_ptr(link)))
        {
            w.push(Arc::downgrade(link));
        }
    }
}

/// A buffer the app attached, mapped read-only.
pub struct Mapped {
    ptr: *const u8,
    len: usize,
    pub offset: usize,
    pub stride: usize,
    pub width: u32,
    pub height: u32,
}

unsafe impl Send for Mapped {}

impl std::fmt::Debug for Mapped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "Mapped({}x{}, {} bytes)",
            self.width, self.height, self.len
        )
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.len) };
    }
}

impl Mapped {
    /// The rows of the frame, `stride` bytes apart from `offset`.
    pub fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

/// Check a buffer the app sent and map it (plan section 4.5's rules).
/// Every failure is the app's: a `BadBuffer` reason.
pub fn check_buffer(fd: BorrowedFd, a: &ui::AttachBuffer) -> Result<Mapped, String> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err("fstat failed".into());
    }
    if st.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Err("not a memfd".into());
    }
    let seals = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS) };
    let needed = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;
    if seals < 0 || seals & needed != needed {
        return Err("not sealed against shrinking and growing".into());
    }
    let size = st.st_size as u64;
    if size == 0 || size > MAX_BUFFER_BYTES {
        return Err(format!("{size} bytes"));
    }
    if a.width <= 0 || a.height <= 0 || a.width > ui::MAX_WIDTH || a.height > ui::MAX_HEIGHT {
        return Err("bad size".into());
    }
    if a.offset < 0 || a.stride < 0 || a.stride % 4 != 0 || a.stride < a.width * 4 {
        return Err("bad stride or offset".into());
    }
    let end = (a.stride as u64)
        .checked_mul(a.height as u64)
        .and_then(|n| n.checked_add(a.offset as u64))
        .ok_or("overflow")?;
    if end > size {
        return Err(format!(
            "offset + stride * height is {end}, the buffer {size}"
        ));
    }
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size as usize,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(format!("mmap: {}", std::io::Error::last_os_error()));
    }
    Ok(Mapped {
        ptr: ptr.cast(),
        len: size as usize,
        offset: a.offset as usize,
        stride: a.stride as usize,
        width: a.width as u32,
        height: a.height as u32,
    })
}

/// The app's event streams, and what waits for them.
#[derive(Default)]
struct Streams {
    lifecycle: Option<Connection>,
    ui: Option<Connection>,
    /// `org.matte.player.v1.Events`, if it listens: playback news is
    /// dropped otherwise (it can't be missed: it asked to play).
    player: Option<Connection>,
    /// `org.matte.music.v1.Events`, likewise.
    music: Option<Connection>,
    /// `org.matte.audio.v1.Events`, if it listens: its own thread holds
    /// the call (`sandbox_audio`), this is what feeds it.
    audio: Option<std::sync::mpsc::Sender<super::sandbox_audio::News>>,
    /// Audio news from before it listened: Events and Start come on
    /// connections of their own, so a Start may be read first.
    audio_queued: Vec<super::sandbox_audio::News>,
    queued: Vec<AppEvent>,
}

pub struct Link {
    pub id: String,
    streams: Mutex<Streams>,
    exited: AtomicBool,
    appd_socket: std::path::PathBuf,
    render_node: Option<String>,
    /// When its last toasts were shown (`notify::PER_MINUTE`).
    toasts: Mutex<std::collections::VecDeque<std::time::Instant>>,
}

impl Link {
    fn new(id: &str, appd_socket: &Path) -> Self {
        Link {
            id: id.to_string(),
            streams: Mutex::new(Streams::default()),
            exited: AtomicBool::new(false),
            appd_socket: appd_socket.to_path_buf(),
            render_node: None,
            toasts: Mutex::new(Default::default()),
        }
    }

    fn with_render_node(mut self, render_node: Option<String>) -> Self {
        self.render_node = render_node;
        self
    }
}

fn send_on(c: &mut Option<Connection>, event: &impl serde::Serialize) -> bool {
    match c {
        Some(conn) => rpc::reply(conn, event, true, &[]).is_ok(),
        None => true,
    }
}

impl Link {
    /// What the shell sends an app, as v1 events. `false`: the app didn't
    /// take it (kill it).
    pub fn send(&self, e: &AppEvent) -> bool {
        if self.exited.load(Ordering::Acquire) {
            return true;
        }
        let Ok(mut s) = self.streams.lock() else {
            return false;
        };
        if let AppEvent::PlaybackProgress(_)
        | AppEvent::PlaybackEnded(_)
        | AppEvent::Music(_)
        | AppEvent::Audio(_) = e
        {
            return Self::deliver(&mut s, e);
        }
        let is_lifecycle = matches!(e, AppEvent::Open { .. } | AppEvent::Stop);
        let ready = if is_lifecycle {
            s.lifecycle.is_some()
        } else {
            s.ui.is_some()
        };
        if !ready {
            if s.queued.len() < 64 {
                s.queued.push(e.clone());
            }
            return true;
        }
        Self::deliver(&mut s, e)
    }

    fn deliver(s: &mut Streams, e: &AppEvent) -> bool {
        let lc = |kind, uri: Option<String>| lifecycle::EventReply {
            event: lifecycle::Event { kind, uri },
        };
        let ui_event = |ev: ui::Event| ui::EventReply { event: ev };
        match e {
            AppEvent::Open { uri } => send_on(
                &mut s.lifecycle,
                &lc(lifecycle::EventKind::Open, uri.clone()),
            ),
            AppEvent::Stop => send_on(&mut s.lifecycle, &lc(lifecycle::EventKind::Stop, None)),
            AppEvent::Action { action, .. } => {
                let mut ev = ui::Event::new(ui::EventKind::Action);
                ev.action = serde_json::to_value(action)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string));
                send_on(&mut s.ui, &ui_event(ev))
            }
            AppEvent::Visible { visible } => {
                let mut ev = ui::Event::new(ui::EventKind::Visible);
                ev.visible = Some(*visible);
                send_on(&mut s.ui, &ui_event(ev))
            }
            // `width` x `height` are the stage in pixels, scale applied
            // (`app_size`): scaling again asked a 4K TV's apps for 7680x4320.
            AppEvent::Resize { width, height, .. } => {
                let mut ev = ui::Event::new(ui::EventKind::Resize);
                ev.width = Some(*width as i64);
                ev.height = Some(*height as i64);
                send_on(&mut s.ui, &ui_event(ev))
            }
            AppEvent::TextEntered { text, .. } => {
                let mut ev = ui::Event::new(ui::EventKind::Text);
                ev.text = text.clone();
                send_on(&mut s.ui, &ui_event(ev))
            }
            AppEvent::Release { buffer } => {
                let mut ev = ui::Event::new(ui::EventKind::Released);
                ev.surface = Some(1);
                ev.buffer_index = Some(*buffer as i64);
                send_on(&mut s.ui, &ui_event(ev))
            }
            AppEvent::FrameDone => send_on(&mut s.ui, &ui_event(ui::Event::new(ui::EventKind::Frame))),
            AppEvent::PlaybackProgress(p) => send_on(
                &mut s.player,
                &player::Event {
                    kind: player::EventKind::Progress,
                    url: p.url.clone(),
                    position_ms: p.position_ms as i64,
                    duration_ms: p.duration_ms as i64,
                    paused: Some(p.paused),
                    dropped_frames: p.dropped_frames.map(|n| n as i64),
                    finished: None,
                    error: None,
                },
            ),
            AppEvent::PlaybackEnded(r) => send_on(
                &mut s.player,
                &player::Event {
                    kind: player::EventKind::Ended,
                    url: r.url.clone(),
                    position_ms: r.position_ms as i64,
                    duration_ms: r.duration_ms as i64,
                    paused: None,
                    dropped_frames: None,
                    finished: Some(r.finished),
                    error: r.error.clone(),
                },
            ),
            AppEvent::Music(m) => {
                let ev = match m {
                    MusicEvent::Progress {
                        index,
                        position_ms,
                        duration_ms,
                        paused,
                    } => music::Event {
                        kind: music::EventKind::Progress,
                        index: Some(*index as i64),
                        position_ms: Some(*position_ms as i64),
                        duration_ms: Some(*duration_ms as i64),
                        paused: Some(*paused),
                        error: None,
                    },
                    MusicEvent::Ended { error } => music::Event {
                        kind: music::EventKind::Ended,
                        index: None,
                        position_ms: None,
                        duration_ms: None,
                        paused: None,
                        error: error.clone(),
                    },
                };
                send_on(&mut s.music, &ev)
            }
            // To the thread that holds its Events call, which waits for the
            // player to read the pipe before it sends it.
            AppEvent::Audio(a) => {
                match &s.audio {
                    Some(tx) => {
                        if tx.send(a.clone()).is_err() {
                            s.audio = None;
                        }
                    }
                    None if s.audio_queued.len() < 16 => s.audio_queued.push(a.clone()),
                    None => {}
                }
                true
            }
            // Nothing in v1 for the rest (player, system news, ...).
            other => {
                log::debug!("apps: no v1 event for {other:?}");
                true
            }
        }
    }

    /// Ask appd to stop it (TERM, then KILL).
    pub fn kill(&self) {
        if self.exited.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut c) = Connection::connect(&self.appd_socket) {
            let _ = rpc::call::<_, Empty>(
                &mut c,
                appd::STOP,
                &appd::Id {
                    id: self.id.clone(),
                },
                &[],
            );
        }
    }
}

/// Start a sandboxed app through appd. Returns its pid (crun's) and the
/// link the shell sends its events through.
pub fn spawn(
    id: &str,
    generation: u64,
    size: (u32, u32, f32),
    render_node: Option<String>,
    sink: Sink,
    appd_socket: &Path,
) -> std::io::Result<(i32, Arc<Link>)> {
    let io = |e: matte_api::CallError| std::io::Error::other(format!("appd: {e}"));
    // Exits first: an app that dies at once must still be seen.
    let mut exits =
        Connection::connect(appd_socket).map_err(|e| std::io::Error::other(e.to_string()))?;
    rpc::send_call(&mut exits, appd::EXITS, &Empty {}, true, &[]).map_err(io)?;
    let mut c =
        Connection::connect(appd_socket).map_err(|e| std::io::Error::other(e.to_string()))?;
    let reply: rpc::Reply<appd::LaunchReply> =
        rpc::call(&mut c, appd::LAUNCH, &appd::Id { id: id.into() }, &[]).map_err(io)?;
    let link = Arc::new(Link::new(id, appd_socket).with_render_node(render_node));
    for (api, fd) in reply.parameters.apis.iter().zip(reply.fds) {
        let listener = UnixListener::from(fd);
        let (link, sink, api) = (link.clone(), sink.clone(), api.clone());
        std::thread::Builder::new()
            .name(format!("{api} {id}"))
            .spawn(move || accept_loop(listener, &api, link, generation, size, sink))?;
    }
    let (l, s, wid) = (link.clone(), sink.clone(), id.to_string());
    std::thread::Builder::new()
        .name(format!("exit {id}"))
        .spawn(move || loop {
            match rpc::recv_reply::<appd::ExitReply>(&mut exits) {
                Ok(r) if r.parameters.id == wid => {
                    l.exited.store(true, Ordering::Release);
                    let e = r.parameters;
                    let ok = e.code == Some(0);
                    let how = if e.oom {
                        "killed: out of memory".to_string()
                    } else {
                        match (e.code, e.signal) {
                            (Some(c), _) => format!("exit status {c}"),
                            (_, Some(s)) => format!("signal {s}"),
                            _ => "exited".into(),
                        }
                    };
                    log::info!("apps: {wid} {how}");
                    s(Update::AppExited {
                        generation,
                        ok,
                        how,
                    });
                    return;
                }
                Ok(_) => {}
                Err(e) => {
                    log::warn!("apps: {wid}: lost appd's exits ({e})");
                    l.exited.store(true, Ordering::Release);
                    s(Update::AppExited {
                        generation,
                        ok: false,
                        how: "appd went away".into(),
                    });
                    return;
                }
            }
        })?;
    Ok((reply.parameters.pid as i32, link))
}

fn accept_loop(
    l: UnixListener,
    api: &str,
    link: Arc<Link>,
    generation: u64,
    size: (u32, u32, f32),
    sink: Sink,
) {
    for s in l.incoming() {
        if link.exited.load(Ordering::Acquire) {
            return;
        }
        let Ok(s) = s else { continue };
        let (link, sink, api) = (link.clone(), sink.clone(), api.to_string());
        let _ = std::thread::Builder::new()
            .name(format!("{api} {}", link.id))
            .spawn(move || {
                let _ = s.set_write_timeout(Some(WRITE_TIMEOUT));
                match api.as_str() {
                    "lifecycle" => serve_lifecycle(s, &link, generation, &sink),
                    "ui" => serve_ui(s, &link, generation, size, &sink),
                    "player" | "content" | "notify" | "music" | "audio" => {
                        serve_media(s, &api, &link, generation, &sink)
                    }
                    _ => {}
                }
            });
    }
}

fn take_stream(
    link: &Link,
    c: &Connection,
    lifecycle: bool,
    size: (u32, u32, f32),
) -> Result<(), Fault> {
    let mut s = link
        .streams
        .lock()
        .map_err(|_| Fault::permission_denied())?;
    let slot = if lifecycle { &s.lifecycle } else { &s.ui };
    if slot.is_some() {
        return Err(Fault::new(
            if lifecycle {
                lifecycle::ERROR_ALREADY_LISTENING
            } else {
                ui::ERROR_ALREADY_LISTENING
            },
            serde_json::json!({}),
        ));
    }
    let stream = c
        .stream()
        .try_clone()
        .map_err(|_| Fault::permission_denied())?;
    let mut conn = Connection::new(stream);
    if !lifecycle {
        // Its stage size first: in pixels, the scale already applied.
        let mut ev = ui::Event::new(ui::EventKind::Resize);
        ev.width = Some(size.0 as i64);
        ev.height = Some(size.1 as i64);
        let _ = rpc::reply(&mut conn, &ui::EventReply { event: ev }, true, &[]);
        s.ui = Some(conn);
    } else {
        s.lifecycle = Some(conn);
    }
    // What waited for this stream.
    let queued = std::mem::take(&mut s.queued);
    for e in queued {
        let for_lifecycle = matches!(e, AppEvent::Open { .. } | AppEvent::Stop);
        let ready = if for_lifecycle {
            s.lifecycle.is_some()
        } else {
            s.ui.is_some()
        };
        if ready {
            Link::deliver(&mut s, &e);
        } else {
            s.queued.push(e);
        }
    }
    Ok(())
}

/// `org.matte.player.v1`, `org.matte.content.v1`, `org.matte.notify.v1`,
/// `org.matte.music.v1` (decisions 0040 and 0061, `sandbox_apis`) and
/// `org.matte.audio.v1` (decision 0041, `sandbox_audio`): one per socket.
fn serve_media(s: UnixStream, api: &str, link: &Link, generation: u64, sink: &Sink) {
    use super::sandbox_apis::{channel, music_request, pictures_dir, play_request, Pictures};
    let mut c = Connection::new(s);
    let (interface, idl_text) = match api {
        "player" => (player::INTERFACE, idl::PLAYER),
        "content" => (content::INTERFACE, idl::CONTENT),
        "music" => (music::INTERFACE, idl::MUSIC),
        "audio" => (audio::INTERFACE, idl::AUDIO),
        _ => (notify::INTERFACE, idl::NOTIFY),
    };
    let app_dir = Path::new(super::SANDBOXED_APPS).join(&link.id);
    let to_shell = |req: AppRequest| {
        sink(Update::App {
            generation,
            req: Box::new(req),
        })
    };
    let ok = |c: &mut Connection| {
        rpc::reply(c, &Empty {}, false, &[]).map_err(|_| Fault::permission_denied())
    };
    loop {
        let Ok(mut req) = rpc::recv_request(&mut c) else {
            return;
        };
        if rpc::builtin(&mut c, &req, "shell", &[(interface, idl_text)]).unwrap_or(true) {
            continue;
        }
        if req.interface() != interface {
            let _ = rpc::reply_error(&mut c, &Fault::interface_not_found(req.interface()));
            continue;
        }
        let r: Result<(), Fault> = match req.method.as_str() {
            player::PLAY => req.params::<player::Play>().and_then(|p| {
                let mut pics =
                    Pictures::new(&app_dir, &pictures_dir(&link.id), player::MAX_PICTURE_FILES);
                let p = play_request(p, &mut pics)?;
                to_shell(AppRequest::Play(p));
                ok(&mut c)
            }),
            music::PLAY => req.params::<music::Play>().and_then(|p| {
                let mut pics =
                    Pictures::new(&app_dir, &pictures_dir(&link.id), music::MAX_PICTURE_FILES);
                let m = music_request(p, &mut pics)?;
                to_shell(AppRequest::PlayMusic(m));
                ok(&mut c)
            }),
            player::OPEN_STREAM => req.params::<player::OpenStream>().and_then(|p| {
                let mut fds = std::mem::take(&mut req.fds);
                let mut take = |i: Option<i64>| -> Result<Option<std::os::fd::OwnedFd>, Fault> {
                    match i {
                        None => Ok(None),
                        Some(i) => usize::try_from(i)
                            .ok()
                            .filter(|&i| i < fds.len())
                            .map(|i| Some(fds.remove(i)))
                            .ok_or_else(|| {
                                Fault::new(
                                    player::ERROR_STREAM_REFUSED,
                                    serde_json::json!({ "reason": "no such fd" }),
                                )
                            }),
                    }
                };
                // Audio first: removing it doesn't move a lower video index.
                let (vi, ai) = (p.video_fd, p.audio_fd);
                let (video, audio) = if ai.unwrap_or(-1) > vi.unwrap_or(-1) {
                    let a = take(ai)?;
                    (take(vi)?, a)
                } else {
                    let v = take(vi)?;
                    (v, take(ai)?)
                };
                if video.is_none() && audio.is_none() {
                    return Err(Fault::new(
                        player::ERROR_STREAM_REFUSED,
                        serde_json::json!({ "reason": "neither video nor sound" }),
                    ));
                }
                let pipes = super::stream_pipes::open(generation, video, audio).map_err(|e| {
                    log::warn!("stream: {e}");
                    Fault::new(
                        player::ERROR_STREAM_REFUSED,
                        serde_json::json!({ "reason": e }),
                    )
                })?;
                to_shell(AppRequest::Stream(matte_ipc::app::StreamRequest::Start {
                    video: pipes.video,
                    audio: pipes.audio,
                    audio_offset_ms: p.audio_offset_ms,
                }));
                ok(&mut c)
            }),
            player::STREAM_BOUNDS => req.params::<ui::Rect>().and_then(|p| {
                let valid = |pos: i64, size: i64| {
                    (1..=10000).contains(&size) && (0..=10000 - size).contains(&pos)
                };
                if !valid(p.x, p.w) || !valid(p.y, p.h) {
                    return Err(Fault::new(
                        player::ERROR_STREAM_REFUSED,
                        serde_json::json!({"reason":"bounds outside the stage"}),
                    ));
                }
                to_shell(AppRequest::Stream(matte_ipc::app::StreamRequest::Bounds {
                    rect: [p.x as u32, p.y as u32, p.w as u32, p.h as u32],
                }));
                ok(&mut c)
            }),
            player::STREAM_PLAY => {
                to_shell(AppRequest::Stream(matte_ipc::app::StreamRequest::Play));
                ok(&mut c)
            }
            player::STREAM_PAUSE => {
                to_shell(AppRequest::Stream(matte_ipc::app::StreamRequest::Pause));
                ok(&mut c)
            }
            player::CLOSE_STREAM => {
                to_shell(AppRequest::Stream(matte_ipc::app::StreamRequest::Stop));
                ok(&mut c)
            }
            method @ (player::EVENTS | music::EVENTS) if req.more => {
                let stream = c
                    .stream()
                    .try_clone()
                    .map_err(|_| Fault::permission_denied());
                match (stream, link.streams.lock()) {
                    (Ok(st), Ok(mut s)) => {
                        let (slot, taken) = if method == player::EVENTS {
                            (&mut s.player, player::ERROR_ALREADY_LISTENING)
                        } else {
                            (&mut s.music, music::ERROR_ALREADY_LISTENING)
                        };
                        if slot.is_none() {
                            *slot = Some(Connection::new(st));
                            return;
                        }
                        Err(Fault::new(taken, serde_json::json!({})))
                    }
                    _ => Err(Fault::permission_denied()),
                }
            }
            player::EVENTS | music::EVENTS => Err(Fault::expected_more()),
            audio::EVENTS if req.more => {
                let stream = c
                    .stream()
                    .try_clone()
                    .map_err(|_| Fault::permission_denied());
                let (tx, rx) = std::sync::mpsc::channel();
                match (stream, link.streams.lock()) {
                    (Ok(st), Ok(mut s)) if s.audio.is_none() => {
                        for n in std::mem::take(&mut s.audio_queued) {
                            let _ = tx.send(n);
                        }
                        s.audio = Some(tx);
                        drop(s);
                        // Its pipe couldn't be opened: the shell's stream
                        // ends too.
                        let give_up = || to_shell(AppRequest::Audio(AudioRequest::Stop));
                        super::sandbox_audio::serve_events(Connection::new(st), rx, give_up);
                        if let Ok(mut s) = link.streams.lock() {
                            s.audio = None;
                        }
                        return;
                    }
                    (Ok(_), Ok(_)) => Err(Fault::new(
                        audio::ERROR_ALREADY_LISTENING,
                        serde_json::json!({}),
                    )),
                    _ => Err(Fault::permission_denied()),
                }
            }
            audio::EVENTS => Err(Fault::expected_more()),
            audio::START | audio::PAUSE | audio::RESUME | audio::STOP => {
                super::sandbox_audio::request(&req).and_then(|a| {
                    to_shell(AppRequest::Audio(a));
                    ok(&mut c)
                })
            }
            content::PUBLISH => req.params::<content::Publish>().and_then(|p| {
                let mut pics = Pictures::new(
                    &app_dir,
                    &pictures_dir(&link.id),
                    super::content::MAX_ITEMS * 3,
                );
                let ch = channel(p, &mut pics)?;
                to_shell(AppRequest::Publish { channel: ch });
                ok(&mut c)
            }),
            content::UNPUBLISH => req.params::<content::Unpublish>().and_then(|p| {
                to_shell(AppRequest::Unpublish { id: p.id });
                ok(&mut c)
            }),
            notify::NOTIFY => req.params::<notify::Notify>().and_then(|p| {
                if p.text.chars().count() > notify::MAX_TEXT || p.text.trim().is_empty() {
                    return Err(Fault::new(
                        notify::ERROR_TOO_LONG,
                        serde_json::json!({ "max": notify::MAX_TEXT }),
                    ));
                }
                {
                    let mut t = link.toasts.lock().map_err(|_| Fault::permission_denied())?;
                    let now = std::time::Instant::now();
                    while t
                        .front()
                        .is_some_and(|f| now.duration_since(*f) > Duration::from_secs(60))
                    {
                        t.pop_front();
                    }
                    if t.len() >= notify::PER_MINUTE {
                        return Err(Fault::new(notify::ERROR_TOO_OFTEN, serde_json::json!({})));
                    }
                    t.push_back(now);
                }
                to_shell(AppRequest::Notify {
                    text: p.text.chars().filter(|c| !c.is_control()).collect(),
                    tone: match p.tone {
                        notify::Tone::Success => matte_ipc::app::Tone::Success,
                        notify::Tone::Info => matte_ipc::app::Tone::Info,
                        notify::Tone::Warning => matte_ipc::app::Tone::Warning,
                    },
                    history: p.history,
                });
                ok(&mut c)
            }),
            m => Err(Fault::method_not_found(m)),
        };
        if let Err(f) = r {
            if rpc::reply_error(&mut c, &f).is_err() {
                return;
            }
        }
    }
}

fn serve_lifecycle(s: UnixStream, link: &Link, generation: u64, sink: &Sink) {
    let mut c = Connection::new(s);
    loop {
        let Ok(req) = rpc::recv_request(&mut c) else {
            return;
        };
        if rpc::builtin(
            &mut c,
            &req,
            "shell",
            &[(lifecycle::INTERFACE, idl::LIFECYCLE)],
        )
        .unwrap_or(true)
        {
            continue;
        }
        let r: Result<(), Fault> = match req.method.as_str() {
            lifecycle::READY => {
                if let Ok(mut a) = Connection::connect(&link.appd_socket) {
                    let _ = rpc::call::<_, Empty>(
                        &mut a,
                        appd::READY,
                        &appd::Id {
                            id: link.id.clone(),
                        },
                        &[],
                    );
                }
                rpc::reply(&mut c, &Empty {}, false, &[]).map_err(|_| Fault::permission_denied())
            }
            lifecycle::EVENTS if req.more => match take_stream(link, &c, true, (0, 0, 1.0)) {
                // The connection is the stream's now.
                Ok(()) => return,
                Err(f) => Err(f),
            },
            lifecycle::EVENTS => Err(Fault::expected_more()),
            lifecycle::REQUEST_QUIT => {
                sink(Update::App {
                    generation,
                    req: Box::new(AppRequest::Close),
                });
                rpc::reply(&mut c, &Empty {}, false, &[]).map_err(|_| Fault::permission_denied())
            }
            lifecycle::OPEN_URL => match req.params::<lifecycle::OpenUrl>() {
                Ok(p) if p.uri.len() <= 4096 && !p.uri.contains(char::is_control) => {
                    sink(Update::App {
                        generation,
                        req: Box::new(AppRequest::OpenUri { uri: p.uri }),
                    });
                    rpc::reply(&mut c, &Empty {}, false, &[])
                        .map_err(|_| Fault::permission_denied())
                }
                Ok(p) => Err(Fault::new(
                    lifecycle::ERROR_INVALID_URI,
                    serde_json::json!({ "uri": p.uri.chars().take(64).collect::<String>() }),
                )),
                Err(f) => Err(f),
            },
            m => Err(Fault::method_not_found(m)),
        };
        if let Err(f) = r {
            if rpc::reply_error(&mut c, &f).is_err() {
                return;
            }
        }
    }
}

/// One app's surface: its buffers and the frame being composed.
#[derive(Default)]
pub struct Surface {
    pub created: Option<(i64, i64)>,
    pub buffers: Vec<Option<Mapped>>,
    pub gpu_buffers: Vec<Option<Arc<crate::app::AppBuffer>>>,
    pub gpu_sent: Vec<bool>,
    pub current: Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>>,
}

/// What a `Commit` produced: either a copied CPU frame or a zero-copy GPU buffer.
pub enum UiFrame {
    Cpu(slint::SharedPixelBuffer<slint::Rgba8Pixel>, i64),
    Gpu {
        buffer: u32,
        import: Option<Arc<crate::app::AppBuffer>>,
    },
}

impl std::fmt::Debug for UiFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UiFrame::Cpu(_, i) => write!(f, "UiFrame::Cpu(buffer={i})"),
            UiFrame::Gpu { buffer, import } => {
                write!(f, "UiFrame::Gpu(buffer={buffer}, import={})", import.is_some())
            }
        }
    }
}

/// Handle one ui call (everything but Events). Pure enough to test: the
/// frame copied (or GPU buffer), if any, is returned.
pub fn ui_call(
    surface: &mut Surface,
    req: &Request,
) -> Result<(serde_json::Value, Option<UiFrame>), Fault> {
    let err = |name: &str, p: serde_json::Value| Fault::new(name, p);
    match req.method.as_str() {
        ui::CREATE_SURFACE => {
            let p: ui::CreateSurface = req.params()?;
            if p.format != ui::FORMAT_RGBA8888 {
                return Err(err(
                    ui::ERROR_BAD_FORMAT,
                    serde_json::json!({ "format": p.format.chars().take(64).collect::<String>() }),
                ));
            }
            if p.width <= 0 || p.height <= 0 || p.width > ui::MAX_WIDTH || p.height > ui::MAX_HEIGHT
            {
                return Err(err(
                    ui::ERROR_TOO_LARGE,
                    serde_json::json!({ "max_width": ui::MAX_WIDTH, "max_height": ui::MAX_HEIGHT }),
                ));
            }
            if surface.created.is_some() {
                return Err(err(ui::ERROR_BUSY, serde_json::json!({})));
            }
            surface.created = Some((p.width, p.height));
            surface.buffers = (0..ui::MAX_BUFFERS).map(|_| None).collect();
            surface.gpu_buffers = (0..ui::MAX_BUFFERS).map(|_| None).collect();
            surface.gpu_sent = vec![false; ui::MAX_BUFFERS as usize];
            Ok((serde_json::json!({ "surface": 1 }), None))
        }
        ui::ATTACH_BUFFER => {
            let p: ui::AttachBuffer = req.params()?;
            if p.surface != 1 || surface.created.is_none() {
                return Err(err(
                    ui::ERROR_NO_SUCH_SURFACE,
                    serde_json::json!({ "surface": p.surface }),
                ));
            }
            if p.buffer_index < 0 || p.buffer_index >= ui::MAX_BUFFERS {
                return Err(err(
                    ui::ERROR_TOO_MANY_BUFFERS,
                    serde_json::json!({ "max": ui::MAX_BUFFERS }),
                ));
            }
            let fd = usize::try_from(p.buffer_fd)
                .ok()
                .and_then(|i| req.fds.get(i))
                .ok_or_else(|| {
                    err(
                        ui::ERROR_BAD_BUFFER,
                        serde_json::json!({ "reason": "no fd with the call" }),
                    )
                })?;
            let (w, h) = surface.created.unwrap_or_default();
            if p.width > w || p.height > h {
                return Err(err(
                    ui::ERROR_TOO_LARGE,
                    serde_json::json!({ "max_width": w, "max_height": h }),
                ));
            }
            let m = check_buffer(fd.as_fd(), &p).map_err(|reason| {
                err(
                    ui::ERROR_BAD_BUFFER,
                    serde_json::json!({ "reason": reason }),
                )
            })?;
            let idx = p.buffer_index as usize;
            surface.buffers[idx] = Some(m);
            surface.gpu_buffers[idx] = None;
            surface.gpu_sent[idx] = false;
            Ok((serde_json::json!({}), None))
        }
        ui::ATTACH_DMABUF => {
            let p: ui::AttachDmabuf = req.params()?;
            if p.surface != 1 || surface.created.is_none() {
                return Err(err(
                    ui::ERROR_NO_SUCH_SURFACE,
                    serde_json::json!({ "surface": p.surface }),
                ));
            }
            if p.buffer_index < 0 || p.buffer_index >= ui::MAX_BUFFERS {
                return Err(err(
                    ui::ERROR_TOO_MANY_BUFFERS,
                    serde_json::json!({ "max": ui::MAX_BUFFERS }),
                ));
            }
            let (w, h) = surface.created.unwrap_or_default();
            if p.width <= 0 || p.height <= 0 || p.width > w || p.height > h {
                return Err(err(
                    ui::ERROR_TOO_LARGE,
                    serde_json::json!({ "max_width": w, "max_height": h }),
                ));
            }
            let n = p.plane_fds.len();
            if n == 0 || n > 4 || p.offsets.len() != n || p.pitches.len() != n {
                return Err(err(
                    ui::ERROR_BAD_BUFFER,
                    serde_json::json!({ "reason": "invalid plane count" }),
                ));
            }
            let mut fds = Vec::with_capacity(n);
            for &fd_idx in &p.plane_fds {
                let fd = usize::try_from(fd_idx)
                    .ok()
                    .and_then(|i| req.fds.get(i))
                    .ok_or_else(|| {
                        err(
                            ui::ERROR_BAD_BUFFER,
                            serde_json::json!({ "reason": "missing plane fd" }),
                        )
                    })?;
                let dup = fd.try_clone().map_err(|e| {
                    err(
                        ui::ERROR_BAD_BUFFER,
                        serde_json::json!({ "reason": format!("dup fd: {e}") }),
                    )
                })?;
                fds.push(dup);
            }
            let mut offsets = [0u32; 4];
            let mut pitches = [0u32; 4];
            for i in 0..n {
                offsets[i] = u32::try_from(p.offsets[i]).unwrap_or(0);
                pitches[i] = u32::try_from(p.pitches[i]).unwrap_or(0);
            }
            let idx = p.buffer_index as usize;
            surface.buffers[idx] = None;
            surface.gpu_buffers[idx] = Some(Arc::new(crate::app::AppBuffer {
                fds,
                width: p.width as u32,
                height: p.height as u32,
                fourcc: p.fourcc as u32,
                modifier: p.modifier as u64,
                offsets,
                pitches,
            }));
            surface.gpu_sent[idx] = false;
            Ok((serde_json::json!({}), None))
        }
        ui::COMMIT => {
            let p: ui::Commit = req.params()?;
            if p.surface != 1 {
                return Err(err(
                    ui::ERROR_NO_SUCH_SURFACE,
                    serde_json::json!({ "surface": p.surface }),
                ));
            }
            let idx = usize::try_from(p.buffer_index)
                .ok()
                .filter(|&i| i < ui::MAX_BUFFERS as usize)
                .ok_or_else(|| {
                    err(
                        ui::ERROR_NO_SUCH_BUFFER,
                        serde_json::json!({ "buffer_index": p.buffer_index }),
                    )
                })?;
            if let Some(gpu_buf) = surface.gpu_buffers.get(idx).and_then(|b| b.as_ref()) {
                let import = if surface.gpu_sent[idx] {
                    None
                } else {
                    surface.gpu_sent[idx] = true;
                    Some(Arc::clone(gpu_buf))
                };
                return Ok((
                    serde_json::json!({}),
                    Some(UiFrame::Gpu {
                        buffer: idx as u32,
                        import,
                    }),
                ));
            }
            let m = surface
                .buffers
                .get(idx)
                .and_then(|b| b.as_ref())
                .ok_or_else(|| {
                    err(
                        ui::ERROR_NO_SUCH_BUFFER,
                        serde_json::json!({ "buffer_index": p.buffer_index }),
                    )
                })?;
            let damage: Vec<Rect> = if p.damage.len() > ui::MAX_DAMAGE {
                Vec::new() // everything
            } else {
                p.damage
                    .iter()
                    .filter(|r| r.w > 0 && r.h > 0 && r.x >= 0 && r.y >= 0)
                    .map(|r| Rect {
                        x: r.x.min(u32::MAX as i64) as u32,
                        y: r.y.min(u32::MAX as i64) as u32,
                        w: r.w.min(u32::MAX as i64) as u32,
                        h: r.h.min(u32::MAX as i64) as u32,
                    })
                    .collect()
            };
            let damage = if damage.is_empty() {
                vec![Rect {
                    x: 0,
                    y: 0,
                    w: m.width,
                    h: m.height,
                }]
            } else {
                damage
            };
            let bytes = &m.bytes()[m.offset..];
            let frame = super::process::copy_frame(
                bytes,
                &mut surface.current,
                (m.width, m.height, (m.stride / 4) as u32),
                &damage,
            )
            .map_err(|reason| {
                err(
                    ui::ERROR_BAD_BUFFER,
                    serde_json::json!({ "reason": reason }),
                )
            })?;
            Ok((serde_json::json!({}), Some(UiFrame::Cpu(frame, p.buffer_index))))
        }
        ui::REQUEST_TEXT => Ok((serde_json::json!({}), None)),
        m => Err(Fault::method_not_found(m)),
    }
}

/// Text from the app for the keyboard's labels: bounded, no control
/// characters.
fn short(s: Option<&str>, max: usize) -> String {
    s.unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}

fn serve_ui(s: UnixStream, link: &Arc<Link>, generation: u64, size: (u32, u32, f32), sink: &Sink) {
    let mut c = Connection::new(s);
    let mut surface = Surface::default();
    loop {
        let Ok(req) = rpc::recv_request(&mut c) else {
            return;
        };
        if rpc::builtin(&mut c, &req, "shell", &[(ui::INTERFACE, idl::UI)]).unwrap_or(true) {
            continue;
        }
        if req.method == ui::EVENTS {
            if !req.more {
                let _ = rpc::reply_error(&mut c, &Fault::expected_more());
                continue;
            }
            match take_stream(link, &c, false, size) {
                Ok(()) => return,
                Err(f) => {
                    let _ = rpc::reply_error(&mut c, &f);
                    continue;
                }
            }
        }
        if req.method == ui::REQUEST_TEXT {
            match req.params::<ui::RequestText>() {
                Ok(p) => {
                    sink(Update::App {
                        generation,
                        req: Box::new(AppRequest::TextInput(matte_ipc::app::TextRequest {
                            id: 1,
                            title: p.title.chars().take(64).collect(),
                            secret: p.secret,
                            max_len: p.max_length.clamp(0, 1024) as u32,
                            subtitle: short(p.subtitle.as_deref(), 128),
                            initial: short(p.initial.as_deref(), 1024),
                            min_len: p.min_length.unwrap_or(0).clamp(0, 1024) as u32,
                            done_label: short(p.done_label.as_deref(), 24),
                            layout: match p.layout {
                                Some(ui::TextLayout::Address) => matte_ipc::app::TextLayout::Address,
                                _ => matte_ipc::app::TextLayout::Text,
                            },
                            ..Default::default()
                        })),
                    });
                }
                Err(f) => {
                    let _ = rpc::reply_error(&mut c, &f);
                    continue;
                }
            }
        }
        if req.method == ui::GET_RENDER_NODE {
            let reply = ui::RenderNodeReply {
                path: link.render_node.clone(),
            };
            if rpc::reply(&mut c, &reply, false, &[]).is_err() {
                return;
            }
            continue;
        }
        match ui_call(&mut surface, &req) {
            Ok((params, frame)) => {
                if rpc::reply(&mut c, &params, false, &[]).is_err() {
                    return;
                }
                match frame {
                    Some(UiFrame::Cpu(frame, i)) => {
                        sink(Update::AppFrame { generation, frame });
                        // Copied already: the buffer is the app's again. The
                        // next frame is due once this one is on screen.
                        wait_for_frame(link);
                        if let Ok(mut st) = link.streams.lock() {
                            let mut ev = ui::Event::new(ui::EventKind::Released);
                            ev.surface = Some(1);
                            ev.buffer_index = Some(i);
                            send_on(&mut st.ui, &ui::EventReply { event: ev });
                        }
                    }
                    Some(UiFrame::Gpu { buffer, import }) => {
                        sink(Update::AppGpuFrame {
                            generation,
                            buffer,
                            import,
                        });
                        wait_for_frame(link);
                    }
                    None => {}
                }
            }
            Err(f) => {
                if rpc::reply_error(&mut c, &f).is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::{FromRawFd, OwnedFd};

    fn memfd(len: usize, seals: i32) -> OwnedFd {
        let fd = unsafe {
            libc::memfd_create(c"t".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING)
        };
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        let px: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        f.write_all(&px).unwrap();
        if seals != 0 {
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) }, 0);
        }
        f.into()
    }

    fn attach(w: i64, h: i64, stride: i64, offset: i64) -> ui::AttachBuffer {
        ui::AttachBuffer {
            surface: 1,
            buffer_index: 0,
            buffer_fd: 0,
            offset,
            stride,
            width: w,
            height: h,
        }
    }

    const SEALED: i32 = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;

    #[test]
    fn unsealed_or_small_or_strange_buffers_are_refused() {
        let ok = memfd(64 * 64 * 4, SEALED);
        assert!(check_buffer(ok.as_fd(), &attach(64, 64, 256, 0)).is_ok());
        let unsealed = memfd(64 * 64 * 4, 0);
        assert!(check_buffer(unsealed.as_fd(), &attach(64, 64, 256, 0))
            .unwrap_err()
            .contains("sealed"));
        let shrink_only = memfd(64 * 64 * 4, libc::F_SEAL_SHRINK);
        assert!(check_buffer(shrink_only.as_fd(), &attach(64, 64, 256, 0)).is_err());
        // Too small for its rows.
        assert!(check_buffer(ok.as_fd(), &attach(64, 64, 256, 4)).is_err());
        assert!(check_buffer(ok.as_fd(), &attach(64, 65, 256, 0)).is_err());
        // Stride under the width, not a multiple of 4, overflowing.
        assert!(check_buffer(ok.as_fd(), &attach(64, 64, 252, 0)).is_err());
        assert!(check_buffer(ok.as_fd(), &attach(63, 64, 254, 0)).is_err());
        assert!(check_buffer(ok.as_fd(), &attach(64, 64, i64::MAX - 3, 0)).is_err());
        assert!(check_buffer(ok.as_fd(), &attach(64, 64, 256, i64::MAX)).is_err());
        assert!(check_buffer(ok.as_fd(), &attach(-1, 64, 256, 0)).is_err());
        assert!(check_buffer(ok.as_fd(), &attach(5000, 64, 20000, 0)).is_err());
        // Not a memfd: a pipe.
        let (r, _w) = std::io::pipe().unwrap();
        assert!(check_buffer(r.as_fd(), &attach(1, 1, 4, 0))
            .unwrap_err()
            .contains("memfd"));
    }

    fn req(method: &str, params: serde_json::Value, fds: Vec<OwnedFd>) -> Request {
        Request {
            method: method.into(),
            parameters: params,
            more: false,
            oneway: false,
            fds,
        }
    }

    #[test]
    fn create_attach_commit() {
        let mut s = Surface::default();
        let big = req(
            ui::CREATE_SURFACE,
            serde_json::json!({"width": 7680, "height": 4320, "format": ui::FORMAT_RGBA8888, "scale_hint": 1.0}),
            vec![],
        );
        assert_eq!(
            ui_call(&mut s, &big).unwrap_err().error,
            ui::ERROR_TOO_LARGE
        );
        let fmt = req(
            ui::CREATE_SURFACE,
            serde_json::json!({"width": 64, "height": 64, "format": "nv12", "scale_hint": 1.0}),
            vec![],
        );
        assert_eq!(
            ui_call(&mut s, &fmt).unwrap_err().error,
            ui::ERROR_BAD_FORMAT
        );
        let create = req(
            ui::CREATE_SURFACE,
            serde_json::json!({"width": 64, "height": 64, "format": ui::FORMAT_RGBA8888, "scale_hint": 1.0}),
            vec![],
        );
        ui_call(&mut s, &create).unwrap();
        assert_eq!(ui_call(&mut s, &create).unwrap_err().error, ui::ERROR_BUSY);

        let commit = |i: i64| {
            req(
                ui::COMMIT,
                serde_json::json!({"surface": 1, "buffer_index": i, "damage": []}),
                vec![],
            )
        };
        assert_eq!(
            ui_call(&mut s, &commit(0)).unwrap_err().error,
            ui::ERROR_NO_SUCH_BUFFER
        );
        let a = |i: i64, fds| {
            req(
                ui::ATTACH_BUFFER,
                serde_json::json!({"surface": 1, "buffer_index": i, "buffer_fd": 0, "offset": 0, "stride": 256, "width": 64, "height": 64}),
                fds,
            )
        };
        assert_eq!(
            ui_call(&mut s, &a(0, vec![])).unwrap_err().error,
            ui::ERROR_BAD_BUFFER
        );
        assert_eq!(
            ui_call(&mut s, &a(3, vec![memfd(64 * 64 * 4, SEALED)]))
                .unwrap_err()
                .error,
            ui::ERROR_TOO_MANY_BUFFERS
        );
        assert_eq!(
            ui_call(&mut s, &a(0, vec![memfd(64 * 64 * 4, 0)]))
                .unwrap_err()
                .error,
            ui::ERROR_BAD_BUFFER
        );
        ui_call(&mut s, &a(0, vec![memfd(64 * 64 * 4, SEALED)])).unwrap();
        let (_, frame) = ui_call(&mut s, &commit(0)).unwrap();
        let (frame, released) = match frame {
            Some(UiFrame::Cpu(f, r)) => (f, Some(r)),
            _ => panic!("expected Cpu frame"),
        };
        assert_eq!((frame.width(), frame.height()), (64, 64));
        assert_eq!(frame.as_bytes()[..8], [0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(released, Some(0));
        // Bad damage is clipped or ignored, never trusted.
        let wild = req(
            ui::COMMIT,
            serde_json::json!({"surface": 1, "buffer_index": 0,
            "damage": [{"x": -5, "y": 0, "w": 10, "h": 10}, {"x": 60, "y": 60, "w": 1000000, "h": 1000000}]}),
            vec![],
        );
        ui_call(&mut s, &wild).unwrap();
        let flood: Vec<_> = (0..1000)
            .map(|i| serde_json::json!({"x": i % 64, "y": 0, "w": 1, "h": 1}))
            .collect();
        let many = req(
            ui::COMMIT,
            serde_json::json!({"surface": 1, "buffer_index": 0, "damage": flood}),
            vec![],
        );
        ui_call(&mut s, &many).unwrap();
        // Unknown fields: refused, not ignored.
        let extra = req(
            ui::COMMIT,
            serde_json::json!({"surface": 1, "buffer_index": 0, "damage": [], "x": 1}),
            vec![],
        );
        assert!(ui_call(&mut s, &extra).is_err());
    }

    #[test]
    fn events_wait_for_their_stream_then_translate() {
        let link = Link::new("a.b", Path::new("/nonexistent"));
        assert!(link.send(&AppEvent::Open { uri: None }));
        assert!(link.send(&AppEvent::Visible { visible: false }));
        assert_eq!(link.streams.lock().unwrap().queued.len(), 2);
        let (a, b) = UnixStream::pair().unwrap();
        let c = Connection::new(a);
        take_stream(&link, &c, true, (1920, 1080, 1.0)).unwrap();
        // The lifecycle event went; the ui one still waits.
        assert_eq!(link.streams.lock().unwrap().queued.len(), 1);
        let mut peer = Connection::new(b);
        let m = peer.recv().unwrap();
        assert_eq!(m.json["parameters"]["event"]["kind"], "open");
        assert_eq!(m.json["continues"], true);
        assert!(
            take_stream(&link, &c, true, (0, 0, 1.0)).is_err(),
            "one Events per app"
        );
    }

    /// A 4K screen: the shell's stage is 3840x2160 at scale 2, scale
    /// already applied. The app is told that, not 7680x4320 (more than
    /// `ui::MAX_WIDTH`: its surface was refused and it quit).
    #[test]
    fn resize_is_the_stage_in_pixels() {
        let link = Link::new("a.b", Path::new("/nonexistent"));
        let (a, b) = UnixStream::pair().unwrap();
        let c = Connection::new(a);
        take_stream(&link, &c, false, (3840, 2160, 2.0)).unwrap();
        let mut peer = Connection::new(b);
        let first = peer.recv().unwrap();
        assert_eq!(first.json["parameters"]["event"]["kind"], "resize");
        assert_eq!(first.json["parameters"]["event"]["width"], 3840);
        assert_eq!(first.json["parameters"]["event"]["height"], 2160);
        assert!(link.send(&AppEvent::Resize {
            width: 1920,
            height: 1080,
            scale: 1.0,
        }));
        let next = peer.recv().unwrap();
        assert_eq!(next.json["parameters"]["event"]["width"], 1920);
        assert_eq!(next.json["parameters"]["event"]["height"], 1080);
    }

    /// The SDK against these servers, over real sockets: a surface, sealed
    /// buffers, a commit that becomes a frame, events both ways.
    #[test]
    fn sdk_end_to_end() {
        let dir = std::env::temp_dir().join(format!("matte-shell-sdk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let link = Arc::new(Link::new("com.example.player", &dir.join("no-appd")));
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |u: Update| {
            let s = match u {
                Update::AppFrame { frame, .. } => format!(
                    "frame {}x{} {:?}",
                    frame.width(),
                    frame.height(),
                    &frame.as_bytes()[..4]
                ),
                Update::App { req, .. } => format!("{req:?}"),
                _ => "other".into(),
            };
            let _ = tx.lock().unwrap().send(s);
        });
        for api in ["ui", "lifecycle"] {
            let l = UnixListener::bind(dir.join(format!("{api}.sock"))).unwrap();
            let (link, sink) = (link.clone(), sink.clone());
            std::thread::spawn(move || accept_loop(l, api, link, 7, (1920, 1080, 1.0), sink));
        }
        // The shell's first event, before the app listens: queued.
        link.send(&AppEvent::Open { uri: None });
        std::env::set_var("MATTE_API_DIR", &dir);
        let app = matte_sdk::App::connect().unwrap();
        let mut events = Vec::new();
        let next = || app.next_event().unwrap();
        // Both streams start: the open (queued) and the stage size.
        for _ in 0..2 {
            events.push(next());
        }
        assert!(events.contains(&matte_sdk::Event::Open(None)), "{events:?}");
        assert!(
            events.contains(&matte_sdk::Event::Resize(1920, 1080)),
            "{events:?}"
        );
        let mut s = app.create_surface(320, 180).unwrap();
        s.buffer_mut(0)
            .chunks_mut(4)
            .for_each(|p| p.copy_from_slice(&[10, 20, 30, 255]));
        s.commit(0, &[]).unwrap();
        assert_eq!(rx.recv().unwrap(), "frame 320x180 [10, 20, 30, 255]");
        assert_eq!(next(), matte_sdk::Event::Released(0));
        // The next frame is asked for once one reached the screen.
        presented();
        assert_eq!(next(), matte_sdk::Event::Frame);
        presented();
        app.ready().unwrap();
        link.send(&AppEvent::Action {
            action: matte_ipc::proto::Action::Back,
            repeat: false,
        });
        assert_eq!(next(), matte_sdk::Event::Action("back".into()));
        app.request_quit().unwrap();
        assert_eq!(rx.recv().unwrap(), "Close");
        link.send(&AppEvent::Stop);
        assert_eq!(next(), matte_sdk::Event::Stop);
        // A second surface is refused; the first keeps working.
        assert!(app.create_surface(10, 10).is_err());
        s.commit(
            1,
            &[matte_sdk::Rect {
                x: 0,
                y: 0,
                w: 10,
                h: 10,
            }],
        )
        .unwrap();
    }

    /// player and notify over real sockets: a URL the player mustn't open,
    /// toasts past the rate, playback news on the player's stream.
    #[test]
    fn media_apis_end_to_end() {
        let dir = std::env::temp_dir().join(format!("matte-shell-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let link = Arc::new(Link::new("com.example.player", &dir.join("no-appd")));
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |u: Update| {
            if let Update::App { req, .. } = u {
                let _ = tx.lock().unwrap().send(format!("{req:?}"));
            }
        });
        for api in ["player", "notify", "music"] {
            let l = UnixListener::bind(dir.join(format!("{api}.sock"))).unwrap();
            let (link, sink) = (link.clone(), sink.clone());
            std::thread::spawn(move || accept_loop(l, api, link, 7, (1920, 1080, 1.0), sink));
        }
        let mut p = Connection::connect(&dir.join("player.sock")).unwrap();
        let e = rpc::call::<_, Empty>(
            &mut p,
            player::PLAY,
            &player::Play {
                url: "file:///etc/shadow".into(),
                title: "x".into(),
                ..Default::default()
            },
            &[],
        )
        .unwrap_err();
        assert!(matches!(e, matte_api::CallError::Remote(f) if f.error == player::ERROR_BAD_URL));
        rpc::call::<_, Empty>(
            &mut p,
            player::PLAY,
            &player::Play {
                url: "https://example.org/v.mkv".into(),
                title: "Film".into(),
                ..Default::default()
            },
            &[],
        )
        .unwrap();
        assert!(rx
            .recv()
            .unwrap()
            .starts_with("Play(PlayRequest { url: \"https://example.org/v.mkv\""));

        let mut events = Connection::connect(&dir.join("player.sock")).unwrap();
        rpc::send_call(&mut events, player::EVENTS, &Empty {}, true, &[]).unwrap();
        // The stream is taken once its call is read: wait for it.
        for _ in 0..100 {
            if link.streams.lock().unwrap().player.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        link.send(&AppEvent::PlaybackEnded(matte_ipc::app::PlaybackResult {
            url: "https://example.org/v.mkv".into(),
            position_ms: 5000,
            duration_ms: 6000,
            finished: false,
            error: None,
        }));
        let ev: rpc::Reply<player::Event> = rpc::recv_reply(&mut events).unwrap();
        assert_eq!(ev.parameters.kind, player::EventKind::Ended);
        assert_eq!(
            (ev.parameters.position_ms, ev.parameters.finished),
            (5000, Some(false))
        );

        // Music has its own socket and its own news.
        let mut m = Connection::connect(&dir.join("music.sock")).unwrap();
        let play = |url: &str| music::Play {
            items: vec![music::Item {
                url: url.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let e = rpc::call::<_, Empty>(&mut m, music::PLAY, &play("cdda:///dev/sr0?track=1"), &[])
            .unwrap_err();
        assert!(matches!(e, matte_api::CallError::Remote(f) if f.error == music::ERROR_BAD_URL));
        rpc::call::<_, Empty>(
            &mut m,
            music::PLAY,
            &play("https://example.org/a.flac"),
            &[],
        )
        .unwrap();
        assert!(rx.recv().unwrap().starts_with("PlayMusic("));
        let mut events = Connection::connect(&dir.join("music.sock")).unwrap();
        rpc::send_call(&mut events, music::EVENTS, &Empty {}, true, &[]).unwrap();
        for _ in 0..100 {
            if link.streams.lock().unwrap().music.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        link.send(&AppEvent::Music(MusicEvent::Progress {
            index: 2,
            position_ms: 10,
            duration_ms: 20,
            paused: false,
        }));
        let ev: rpc::Reply<music::Event> = rpc::recv_reply(&mut events).unwrap();
        assert_eq!(
            (ev.parameters.kind, ev.parameters.index),
            (music::EventKind::Progress, Some(2))
        );

        let mut n = Connection::connect(&dir.join("notify.sock")).unwrap();
        let toast = |n: &mut Connection, text: &str| {
            rpc::call::<_, Empty>(
                n,
                notify::NOTIFY,
                &notify::Notify {
                    text: text.into(),
                    tone: notify::Tone::Info,
                    history: false,
                },
                &[],
            )
        };
        let long = "x".repeat(notify::MAX_TEXT + 1);
        assert!(toast(&mut n, &long).is_err());
        for _ in 0..notify::PER_MINUTE {
            toast(&mut n, "Signed in").unwrap();
        }
        let e = toast(&mut n, "again").unwrap_err();
        assert!(matches!(e, matte_api::CallError::Remote(f) if f.error == notify::ERROR_TOO_OFTEN));
        // Another interface on this socket isn't served.
        let e =
            rpc::call::<_, Empty>(&mut n, player::PLAY, &player::Play::default(), &[]).unwrap_err();
        assert!(matches!(e, matte_api::CallError::Remote(_)));
    }

    #[test]
    fn audio_end_to_end() {
        use std::io::{Read, Write};
        let dir = std::env::temp_dir().join(format!("matte-shell-audio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let link = Arc::new(Link::new("dev.example.music", &dir.join("no-appd")));
        let (tx, rx) = std::sync::mpsc::channel::<AppRequest>();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |u: Update| {
            if let Update::App { req, .. } = u {
                let _ = tx.lock().unwrap().send(*req);
            }
        });
        let l = UnixListener::bind(dir.join("audio.sock")).unwrap();
        let (l2, s2) = (link.clone(), sink.clone());
        std::thread::spawn(move || accept_loop(l, "audio", l2, 7, (1920, 1080, 1.0), s2));
        let start = audio::Start {
            rate: 48_000,
            channels: 2,
        };

        let mut a = Connection::connect(&dir.join("audio.sock")).unwrap();
        // What the shell says before the app listens waits for it.
        link.send(&AppEvent::Audio(matte_ipc::app::AudioEvent::Ended {
            error: Some("Something else is playing".into()),
        }));

        let mut events = Connection::connect(&dir.join("audio.sock")).unwrap();
        rpc::send_call(&mut events, audio::EVENTS, &Empty {}, true, &[]).unwrap();
        for _ in 0..100 {
            if link.streams.lock().unwrap().audio.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let r: rpc::Reply<audio::EventReply> = rpc::recv_reply(&mut events).unwrap();
        assert_eq!(
            r.parameters.event.error.as_deref(),
            Some("Something else is playing")
        );
        let mut again = Connection::connect(&dir.join("audio.sock")).unwrap();
        let e = rpc::call::<_, Empty>(&mut again, audio::EVENTS, &Empty {}, &[]).unwrap_err();
        assert!(matches!(e, matte_api::CallError::Remote(_)));

        rpc::call::<_, Empty>(&mut a, audio::START, &start, &[]).unwrap();
        assert_eq!(
            rx.recv().unwrap(),
            AppRequest::Audio(AudioRequest::Start {
                rate: 48_000,
                channels: 2
            })
        );
        let bad = audio::Start {
            rate: 1,
            channels: 2,
        };
        let e = rpc::call::<_, Empty>(&mut a, audio::START, &bad, &[]).unwrap_err();
        assert!(matches!(e, matte_api::CallError::Remote(f) if f.error == audio::ERROR_BAD_FORMAT));

        // The shell made its pipe and opened the player on it.
        let path = dir.join("audio-7-1.wav");
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        link.send(&AppEvent::Audio(matte_ipc::app::AudioEvent::Started {
            path: path.to_string_lossy().into_owned(),
        }));
        let p = path.clone();
        let player = std::thread::spawn(move || {
            let mut got = Vec::new();
            std::fs::File::open(&p)
                .unwrap()
                .read_to_end(&mut got)
                .unwrap();
            got
        });
        let r: rpc::Reply<audio::EventReply> = rpc::recv_reply(&mut events).unwrap();
        assert_eq!(r.parameters.event.kind, audio::EventKind::Started);
        let mut pipe = std::fs::File::from(r.fds.into_iter().next().unwrap());
        pipe.write_all(&audio::wav_header(48_000, 2)).unwrap();
        pipe.write_all(&[0, 1, 0, 1]).unwrap();
        drop(pipe);
        assert_eq!(player.join().unwrap().len(), 48);

        rpc::call::<_, Empty>(&mut a, audio::PAUSE, &Empty {}, &[]).unwrap();
        assert_eq!(rx.recv().unwrap(), AppRequest::Audio(AudioRequest::Pause));
        link.send(&AppEvent::Audio(matte_ipc::app::AudioEvent::Ended {
            error: None,
        }));
        let r: rpc::Reply<audio::EventReply> = rpc::recv_reply(&mut events).unwrap();
        assert_eq!(r.parameters.event.kind, audio::EventKind::Ended);
        // Another interface on this socket isn't served.
        let e =
            rpc::call::<_, Empty>(&mut a, player::PLAY, &player::Play::default(), &[]).unwrap_err();
        assert!(matches!(e, matte_api::CallError::Remote(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
