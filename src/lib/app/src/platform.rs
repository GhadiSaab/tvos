//! The Slint platform an app runs on: frames drawn by Slint's software
//! renderer straight into the surface the shell gave the app, the shell's
//! events in the event loop. Or, with `--headless`, a scripted run with
//! simulated time that writes PNGs, for tests.

use crate::{deliver, script_step, Error, Event};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::PhysicalSize;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use tvos_ipc::app::*;
use tvos_ipc::Connection;

/// The stage every app is designed for; frames are this times the scale.
pub const STAGE: (u32, u32) = (1920, 1080);

/// Where requests go: the shell, or the log in a scripted run.
#[derive(Clone)]
pub(crate) struct Link(Rc<Option<RefCell<Connection>>>);

impl Link {
    pub(crate) fn send(&self, req: &AppRequest) {
        match &*self.0 {
            Some(c) => {
                if let Err(e) = c.borrow_mut().send(req) {
                    log::warn!("to the shell: {e}");
                }
            }
            // Scripted: what the app asked for, for the test to read.
            None => {
                // Headers carry credentials: their names only.
                let redacted;
                let req = match req {
                    AppRequest::Play(p) => {
                        let mut p = p.clone();
                        p.headers.iter_mut().for_each(|h| h.1 = "…".into());
                        redacted = AppRequest::Play(p);
                        &redacted
                    }
                    r => r,
                };
                log::info!(
                    "request: {}",
                    serde_json::to_string(req).unwrap_or_default()
                )
            }
        }
    }
}

enum Msg {
    Event(AppEvent),
    Invoke(Box<dyn FnOnce() + Send>),
    Quit,
    /// The shell closed the socket.
    Closed,
}

struct Proxy(Sender<Msg>);

impl slint::platform::EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        self.0
            .send(Msg::Quit)
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
    fn invoke_from_event_loop(
        &self,
        f: Box<dyn FnOnce() + Send>,
    ) -> Result<(), slint::EventLoopError> {
        self.0
            .send(Msg::Invoke(f))
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
}

/// The shared memory frames are drawn into.
struct Surface {
    ptr: *mut PremultipliedRgbaColor,
    bytes: usize,
}

impl Surface {
    fn map(fd: i32, bytes: u64) -> Result<Self, Error> {
        let bytes = bytes as usize;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        Ok(Self {
            ptr: ptr.cast(),
            bytes,
        })
    }

    /// The first `pixels` pixels, if the surface holds that many.
    fn pixels(&mut self, pixels: usize) -> Option<&mut [PremultipliedRgbaColor]> {
        (pixels * 4 <= self.bytes)
            .then(|| unsafe { std::slice::from_raw_parts_mut(self.ptr, pixels) })
    }
}

enum Run {
    Shell {
        surface: RefCell<Surface>,
        link: Link,
    },
    Script {
        steps: Vec<String>,
        now_ms: Rc<Cell<u64>>,
    },
}

struct AppPlatform {
    window: Rc<MinimalSoftwareWindow>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    size: Cell<(u32, u32)>,
    run: Run,
    start: Instant,
}

impl Platform for AppPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        match &self.run {
            Run::Script { now_ms, .. } => Duration::from_millis(now_ms.get()),
            Run::Shell { .. } => self.start.elapsed(),
        }
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
        Some(Box::new(Proxy(self.tx.clone())))
    }

    fn run_event_loop(&self) -> Result<(), slint::PlatformError> {
        match &self.run {
            Run::Shell { surface, link } => self.run_shell(surface, link),
            Run::Script { steps, now_ms } => self.run_script(steps, now_ms),
        }
        Ok(())
    }
}

fn set_scale(window: &MinimalSoftwareWindow, (w, h): (u32, u32), scale: f32) {
    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    window.set_size(PhysicalSize::new(w, h));
    window.request_redraw();
}

impl AppPlatform {
    fn run_shell(&self, surface: &RefCell<Surface>, link: &Link) {
        // The surface is ours until the frame drawn in it is with the shell.
        let mut free = true;
        loop {
            slint::platform::update_timers_and_animations();
            if free {
                let (w, h) = self.size.get();
                let mut damage = Vec::new();
                let mut surface = surface.borrow_mut();
                if let Some(pixels) = surface.pixels((w * h) as usize) {
                    self.window.draw_if_needed(|r| {
                        let region = r.render(pixels, w as usize);
                        damage = region
                            .iter()
                            .map(|(p, s)| Rect {
                                x: p.x.max(0) as u32,
                                y: p.y.max(0) as u32,
                                w: s.width,
                                h: s.height,
                            })
                            .filter(|r| r.w > 0 && r.h > 0)
                            .collect();
                    });
                }
                if !damage.is_empty() {
                    link.send(&AppRequest::Frame {
                        width: w,
                        height: h,
                        stride: w,
                        damage,
                    });
                    free = false;
                }
            }
            let wait = if self.window.window().has_active_animations() {
                Some(Duration::from_millis(16))
            } else {
                slint::platform::duration_until_next_timer_update()
            };
            let first = match wait {
                Some(t) => match self.rx.recv_timeout(t) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match self.rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => return,
                },
            };
            let mut next = first;
            while let Some(msg) = next {
                match msg {
                    Msg::Event(AppEvent::FrameDone) => free = true,
                    Msg::Event(AppEvent::Resize {
                        width,
                        height,
                        scale,
                    }) => self.resize(width, height, scale),
                    Msg::Event(AppEvent::Stop) | Msg::Closed => {
                        deliver(Event::Stop);
                        return;
                    }
                    Msg::Event(e) => event(e),
                    Msg::Invoke(f) => f(),
                    Msg::Quit => return,
                }
                next = self.rx.try_recv().ok();
            }
        }
    }

    fn resize(&self, width: u32, height: u32, scale: f32) {
        self.size.set((width, height));
        set_scale(&self.window, (width, height), scale);
    }

    /// Run the steps with simulated time.
    fn run_script(&self, steps: &[String], now_ms: &Rc<Cell<u64>>) {
        let (w, h) = self.size.get();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        let settle = |ms: u64| {
            let mut left = ms;
            loop {
                while let Ok(m) = self.rx.try_recv() {
                    match m {
                        Msg::Event(e) => event(e),
                        Msg::Invoke(f) => f(),
                        Msg::Quit | Msg::Closed => {}
                    }
                }
                slint::platform::update_timers_and_animations();
                if left == 0 {
                    break;
                }
                let step = left.min(16);
                now_ms.set(now_ms.get() + step);
                left -= step;
            }
        };
        if !steps.first().is_some_and(|s| s.starts_with("open:")) {
            deliver(Event::Open(None));
        }
        settle(0);
        for step in steps {
            if let Some(ms) = step.strip_prefix("wait:") {
                settle(ms.parse().unwrap_or(0));
                continue;
            }
            if let Some(path) = step.strip_prefix("shot:") {
                // Animations end before a picture is taken.
                settle(1000);
                self.window.request_redraw();
                self.window.draw_if_needed(|r| {
                    r.render(&mut buf, w as usize);
                });
                if let Err(e) = write_png(path, &buf, w, h) {
                    log::error!("{path}: {e}");
                    std::process::exit(1);
                }
                log::info!("wrote {path}");
                continue;
            }
            if let Some(uri) = step.strip_prefix("open:") {
                deliver(Event::Open(Some(uri.to_string())));
            } else if let Some(file) = step.strip_prefix("event:") {
                let parsed = std::fs::read_to_string(file)
                    .map_err(|e| e.to_string())
                    .and_then(|t| serde_json::from_str::<AppEvent>(&t).map_err(|e| e.to_string()));
                match parsed {
                    Ok(e) => event(e),
                    Err(e) => {
                        log::error!("{file}: {e}");
                        std::process::exit(1);
                    }
                }
            } else if let Some(action) = tvos_ipc::Action::from_name(step) {
                deliver(Event::Action {
                    action,
                    repeat: false,
                });
            } else if script_step(step) {
            } else {
                log::error!("unknown step `{step}`");
                std::process::exit(2);
            }
            // A key press, then the frames after it (focus moves).
            settle(200);
        }
        deliver(Event::Stop);
    }
}

/// An event from the shell, for the app.
fn event(e: AppEvent) {
    let e = match e {
        AppEvent::Open { uri } => Event::Open(uri),
        AppEvent::Action { action, repeat } => Event::Action { action, repeat },
        AppEvent::Visible { visible } => Event::Visible(visible),
        AppEvent::Preferences(p) => Event::Preferences(p),
        AppEvent::PlaybackProgress(p) => Event::PlaybackProgress(p),
        AppEvent::PlaybackEnded(r) => Event::PlaybackEnded(r),
        AppEvent::TextEntered { id, text } => Event::TextEntered { id, text },
        AppEvent::System(s) => Event::System(s),
        AppEvent::Audio(a) => Event::Audio(a),
        AppEvent::Stop => Event::Stop,
        AppEvent::ResolveChannel { id, channel } => Event::ResolveChannel { id, channel },
        AppEvent::RefreshLineup { id } => Event::RefreshLineup { id },
        AppEvent::Welcome(_) | AppEvent::FrameDone | AppEvent::Resize { .. } => return,
    };
    deliver(e);
}

fn write_png(path: &str, buf: &[PremultipliedRgbaColor], w: u32, h: u32) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut out = enc.write_header().map_err(|e| e.to_string())?;
    let rgb: Vec<u8> = buf.iter().flat_map(|p| [p.red, p.green, p.blue]).collect();
    out.write_image_data(&rgb).map_err(|e| e.to_string())
}

/// `--headless --script "<steps>" [--data <dir>] [--id <id>]`.
fn script_args() -> Option<(Vec<String>, Option<String>, Option<String>)> {
    let mut args = std::env::args().skip(1);
    let mut headless = false;
    let (mut script, mut data, mut id) = (String::new(), None, None);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--headless" => headless = true,
            "--script" => script = args.next().unwrap_or_default(),
            "--data" => data = args.next(),
            "--id" => id = args.next(),
            _ => {}
        }
    }
    headless.then(|| {
        (
            script.split_whitespace().map(String::from).collect(),
            data,
            id,
        )
    })
}

/// Connect to the shell (or set up a scripted run) and install the
/// platform.
pub(crate) fn install(exe: &str) -> Result<(Link, Welcome), Error> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let (tx, rx) = mpsc::channel();
    let (link, welcome, run) = match script_args() {
        Some((steps, data, id)) => {
            let app_id = id.unwrap_or_else(|| exe.to_string());
            let data_dir = data
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join(format!("tvos-app-{app_id}")));
            std::fs::create_dir_all(&data_dir)?;
            // The cache next to it: what a scripted run cached is its own.
            let cache_dir = std::path::PathBuf::from(format!("{}-cache", data_dir.display()));
            let welcome = Welcome {
                protocol: APP_PROTOCOL,
                app_id,
                width: STAGE.0,
                height: STAGE.1,
                scale: 1.0,
                surface_bytes: 0,
                data_dir: data_dir.to_string_lossy().into_owned(),
                cache_dir: cache_dir.to_string_lossy().into_owned(),
                preferences: Preferences::default(),
                // What this SDK's shell offers: a scripted run logs the
                // requests instead.
                features: vec![FEATURE_AUDIO_STREAM.to_string()],
            };
            let link = Link(Rc::new(None));
            (
                link,
                welcome,
                Run::Script {
                    steps,
                    now_ms: Rc::new(Cell::new(0)),
                },
            )
        }
        None => {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(APP_SOCKET_FD, &mut st) } != 0
                || st.st_mode & libc::S_IFMT != libc::S_IFSOCK
            {
                return Err(Error::NotStarted);
            }
            use std::os::fd::FromRawFd;
            // Programs the app starts don't get the socket or the surface.
            for fd in [APP_SOCKET_FD, APP_SURFACE_FD] {
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            }
            let stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(APP_SOCKET_FD) };
            let mut conn = Connection::new(stream)?;
            conn.send(&AppRequest::Hello {
                protocol: APP_PROTOCOL,
            })?;
            conn.set_read_timeout(Some(Duration::from_secs(5)))?;
            let welcome = match conn.recv::<AppEvent>()? {
                Some(AppEvent::Welcome(w)) if w.protocol == APP_PROTOCOL => w,
                Some(AppEvent::Welcome(w)) => {
                    return Err(Error::Protocol(format!(
                        "the shell speaks version {}, this app {APP_PROTOCOL}",
                        w.protocol
                    )))
                }
                other => {
                    return Err(Error::Protocol(format!(
                        "expected a welcome, got {other:?}"
                    )))
                }
            };
            conn.set_read_timeout(None)?;
            let surface = Surface::map(APP_SURFACE_FD, welcome.surface_bytes)?;
            // The reader keeps this connection: what came in after the
            // welcome may already be in its buffer. Requests go out on a
            // copy.
            let writer = conn.try_clone()?;
            let mut reader = conn;
            let events = tx.clone();
            std::thread::Builder::new()
                .name("shell".into())
                .spawn(move || {
                    loop {
                        match reader.recv::<AppEvent>() {
                            Ok(Some(e)) => {
                                if events.send(Msg::Event(e)).is_err() {
                                    return;
                                }
                            }
                            // An event a newer shell added: this app has no
                            // use for it, and goes on.
                            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                                log::info!("from the shell, not understood: {e}");
                            }
                            Ok(None) | Err(_) => break,
                        }
                    }
                    let _ = events.send(Msg::Closed);
                })?;
            let link = Link(Rc::new(Some(RefCell::new(writer))));
            (
                link.clone(),
                welcome,
                Run::Shell {
                    surface: RefCell::new(surface),
                    link,
                },
            )
        }
    };
    let size = (welcome.width, welcome.height);
    let platform = AppPlatform {
        window: window.clone(),
        tx,
        rx,
        size: Cell::new(size),
        run,
        start: Instant::now(),
    };
    slint::platform::set_platform(Box::new(platform))
        .map_err(|e| Error::Platform(e.to_string()))?;
    set_scale(&window, size, welcome.scale);
    Ok((link, welcome))
}

/// The app runs a script, not under the shell: work it would do in the
/// background can be done at once (screenshots must not depend on timing).
pub fn headless() -> bool {
    std::env::args().any(|a| a == "--headless")
}
