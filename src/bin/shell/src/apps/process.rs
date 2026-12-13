//! A running app: its process, its socket and its surface.
//!
//! The shell makes a socket pair and a memfd for each app and starts it
//! with them as fds 3 and 4 (`APP_SOCKET_FD`, `APP_SURFACE_FD`). A thread
//! reads what the app sends: frames are copied out of the surface there,
//! off the UI thread, and acknowledged at once; everything else goes to
//! the UI thread. Another thread waits for the process to exit.

use super::Entry;
use crate::services::{Sink, Update};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use matte_ipc::app::*;
use matte_ipc::Connection;

/// The surface holds a 2160p frame (the stage at scale 2): its pages are
/// only allocated as the app draws, so a 1080p app uses a quarter.
pub const SURFACE_BYTES: u64 = 3840 * 2160 * 4;

/// What the shell writes to an app may not take longer than this: an app
/// that stops reading is not allowed to stall the UI.
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);

/// The way to the app: events wait in `queue` until it has said hello and
/// got its welcome.
struct Out {
    conn: Connection,
    ready: bool,
    queue: Vec<AppEvent>,
}

pub struct Running {
    pub id: String,
    /// Tells this run's messages from those of an earlier run of the app.
    pub generation: u64,
    pid: i32,
    writer: Option<Arc<Mutex<Out>>>,
    /// Through appd (decision 0037): events go out over Varlink.
    sandbox: Option<Arc<super::sandbox::Link>>,
    exited: Arc<AtomicBool>,
    /// The last frame, for the window; `None` until the first one.
    pub frame: Option<slint::Image>,
    /// The GPU buffer that frame is in (decision 0044).
    pub gpu_buffer: Option<u32>,
    /// Asked to stop: what it says from now on is ignored.
    pub stopping: bool,
    /// It subscribed to the system API's events.
    pub system_events: bool,
}

/// What the app is told when it says hello.
pub struct Start {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub preferences: Preferences,
    /// The GPU the app draws with, its frames taken as they are (decision
    /// 0044); None: it draws with the CPU, into the surface.
    pub render_node: Option<String>,
}

/// The app's fds `remote` (one per plane; planes of one buffer may name
/// the same fd) in this process, with `pidfd_getfd`: the shell started the
/// app, so it may (Yama allows a parent).
fn take_fds(pidfd: &OwnedFd, remote: &[i32]) -> Result<Vec<OwnedFd>, String> {
    remote
        .iter()
        .map(|&r| {
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_getfd, pidfd.as_raw_fd(), r, 0) };
            if fd < 0 {
                Err(std::io::Error::last_os_error().to_string())
            } else {
                Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
            }
        })
        .collect()
}

fn memfd(name: &str, bytes: u64) -> std::io::Result<OwnedFd> {
    let name = std::ffi::CString::new(name).unwrap_or_default();
    let fd =
        unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::ftruncate(fd.as_raw_fd(), bytes as libc::off_t) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Its size is fixed: an app that shrank it would make the shell's
    // reads of its mapping fault (SIGBUS).
    let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(fd)
}

/// A copy of `fd` at 5 or above, close-on-exec: the child's dup2 to 3 and
/// 4 then can't clobber it.
fn above_four(fd: &impl AsRawFd) -> std::io::Result<OwnedFd> {
    let r = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 5) };
    if r < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(r) })
}

/// The surface, mapped read-only in the shell.
struct Mapping {
    ptr: *const u8,
    len: usize,
}

unsafe impl Send for Mapping {}

impl Mapping {
    fn new(fd: &OwnedFd, len: u64) -> std::io::Result<Self> {
        let len = len as usize;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            ptr: ptr.cast(),
            len,
        })
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.len) };
    }
}

/// Copy the changed parts of a frame out of the surface into `current`
/// (a new buffer when the size changed). `Err`: the frame doesn't fit.
pub(super) fn copy_frame(
    surface: &[u8],
    current: &mut Option<SharedPixelBuffer<Rgba8Pixel>>,
    (width, height, stride): (u32, u32, u32),
    damage: &[Rect],
) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    if width == 0
        || height == 0
        || stride < width
        || (stride as u64 * height as u64 * 4) > surface.len() as u64
    {
        return Err(format!(
            "a {width}x{height} frame (stride {stride}) doesn't fit the surface"
        ));
    }
    let fresh = current
        .as_ref()
        .is_none_or(|b| (b.width(), b.height()) != (width, height));
    let mut next = match current.take() {
        Some(b) if !fresh => b,
        _ => SharedPixelBuffer::new(width, height),
    };
    let rects: Vec<Rect> = if fresh {
        vec![Rect {
            x: 0,
            y: 0,
            w: width,
            h: height,
        }]
    } else {
        damage.to_vec()
    };
    {
        let dst = next.make_mut_bytes();
        for r in rects {
            let x0 = r.x.min(width) as usize;
            let x1 = (r.x.saturating_add(r.w)).min(width) as usize;
            let y1 = (r.y.saturating_add(r.h)).min(height) as usize;
            for y in r.y.min(height) as usize..y1 {
                let src = (y * stride as usize + x0) * 4..(y * stride as usize + x1) * 4;
                let to = (y * width as usize + x0) * 4..(y * width as usize + x1) * 4;
                dst[to].copy_from_slice(&surface[src]);
            }
        }
    }
    *current = Some(next.clone());
    Ok(next)
}

impl Running {
    /// Start `app`. Its messages go to `sink` as `Update::App`.
    pub fn spawn(app: &Entry, start: Start, sink: Sink) -> std::io::Result<Self> {
        if app.sandboxed {
            let (pid, link) = super::sandbox::spawn(
                &app.manifest.id,
                start.generation,
                (start.width, start.height, start.scale),
                start.render_node,
                sink,
                std::path::Path::new(matte_api::APPD_SOCKET),
            )?;
            log::info!(
                "apps: started {} in its sandbox (pid {pid})",
                app.manifest.id
            );
            return Ok(Self {
                id: app.manifest.id.clone(),
                generation: start.generation,
                pid,
                writer: None,
                sandbox: Some(link),
                exited: Arc::new(AtomicBool::new(false)),
                frame: None,
                gpu_buffer: None,
                stopping: false,
                system_events: false,
            });
        }
        let m = &app.manifest;
        let data = super::data_dir(&m.id);
        std::fs::create_dir_all(&data)?;
        let cache = matte_storage::cache_dir(&matte_settings::data_dir(), &m.id);
        std::fs::create_dir_all(&cache)?;
        let (ours, theirs) = UnixStream::pair()?;
        let surface = memfd(&format!("matte-app-{}", m.id), SURFACE_BYTES)?;
        let child_sock = above_four(&theirs)?;
        drop(theirs);
        let child_surface = above_four(&surface)?;
        let (sock_fd, surface_fd) = (child_sock.as_raw_fd(), child_surface.as_raw_fd());
        let mut cmd = std::process::Command::new(super::find_exec(&m.exec));
        cmd.args(&m.args)
            .current_dir(&m.dir)
            .env("MATTE_APP_ID", &m.id);
        unsafe {
            cmd.pre_exec(move || {
                // dup2 leaves the copies without close-on-exec: the app
                // gets exactly these two.
                if libc::dup2(sock_fd, APP_SOCKET_FD) < 0
                    || libc::dup2(surface_fd, APP_SURFACE_FD) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", m.exec.display())))?;
        drop((child_sock, child_surface));
        let pid = child.id() as i32;
        log::info!("apps: started {} (pid {pid})", m.id);

        let conn = Connection::new(ours)?;
        conn.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let writer = Arc::new(Mutex::new(Out {
            conn: conn.try_clone()?,
            ready: false,
            queue: Vec::new(),
        }));
        let exited = Arc::new(AtomicBool::new(false));
        let generation = start.generation;

        // Exit.
        let (flag, id, done) = (exited.clone(), m.id.clone(), sink.clone());
        std::thread::Builder::new()
            .name(format!("wait {id}"))
            .spawn(move || {
                let status = child.wait();
                flag.store(true, Ordering::Release);
                let (ok, how) = match status {
                    Ok(s) if s.success() => (true, "exited".to_string()),
                    Ok(s) => (false, s.to_string()),
                    Err(e) => (false, e.to_string()),
                };
                log::info!("apps: {id} {how}");
                done(Update::AppExited {
                    generation,
                    ok,
                    how,
                });
            })?;

        // Messages.
        let mapping = Mapping::new(&surface, SURFACE_BYTES)?;
        drop(surface);
        let welcome = Welcome {
            protocol: APP_PROTOCOL,
            app_id: m.id.clone(),
            width: start.width,
            height: start.height,
            scale: start.scale,
            surface_bytes: SURFACE_BYTES,
            data_dir: data.to_string_lossy().into_owned(),
            cache_dir: cache.to_string_lossy().into_owned(),
            preferences: start.preferences,
            features: [
                matte_ipc::app::FEATURE_AUDIO_STREAM,
                matte_ipc::app::FEATURE_MUSIC,
            ]
            .into_iter()
            .chain(
                start
                    .render_node
                    .is_some()
                    .then_some(matte_ipc::app::FEATURE_GPU_SURFACE),
            )
            .map(String::from)
            .collect(),
            render_node: start.render_node,
        };
        let (acks, id) = (writer.clone(), m.id.clone());
        std::thread::Builder::new().name(format!("app {id}")).spawn(move || {
            let mut reader = conn;
            match reader.recv::<AppRequest>() {
                Ok(Some(AppRequest::Hello { protocol })) => {
                    let mut out = acks.lock().unwrap();
                    let _ = out.conn.send(&AppEvent::Welcome(welcome));
                    if protocol != APP_PROTOCOL {
                        log::warn!("apps: {id} speaks protocol {protocol}, the shell {APP_PROTOCOL}: refused");
                        return;
                    }
                    for e in std::mem::take(&mut out.queue) {
                        let _ = out.conn.send(&e);
                    }
                    out.ready = true;
                }
                other => {
                    log::warn!("apps: {id} didn't say hello ({other:?})");
                    return;
                }
            }
            let mut current = None;
            // GPU buffers seen: their DMA-BUFs are taken from the app once.
            let mut seen: Vec<u32> = Vec::new();
            let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
            let pidfd = (pidfd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(pidfd as i32) });
            loop {
                match reader.recv::<AppRequest>() {
                    Ok(Some(AppRequest::GpuFrame { buffer, fds, width, height, fourcc, modifier, planes, offsets, pitches })) => {
                        let import = if seen.contains(&buffer) {
                            None
                        } else {
                            let n = (planes as usize).clamp(1, 4);
                            match pidfd.as_ref().map(|p| take_fds(p, &fds[..n])) {
                                Some(Ok(fds)) => {
                                    seen.push(buffer);
                                    Some(Arc::new(crate::app::AppBuffer { fds, width, height, fourcc, modifier, offsets, pitches }))
                                }
                                other => {
                                    let why = match other {
                                        Some(Err(e)) => e,
                                        _ => "no pidfd".into(),
                                    };
                                    log::warn!("apps: {id}: can't take its GPU buffer: {why}");
                                    // It goes on: the buffer is its again.
                                    let out = &mut acks.lock().unwrap().conn;
                                    let _ = out.send(&AppEvent::Release { buffer });
                                    let _ = out.send(&AppEvent::FrameDone);
                                    continue;
                                }
                            }
                        };
                        sink(Update::AppGpuFrame { generation, buffer, import });
                    }
                    Ok(Some(AppRequest::Frame { width, height, stride, damage })) => {
                        let copied = copy_frame(mapping.bytes(), &mut current, (width, height, stride), &damage);
                        let _ = acks.lock().unwrap().conn.send(&AppEvent::FrameDone);
                        match copied {
                            Ok(frame) => sink(Update::AppFrame { generation, frame }),
                            Err(e) => log::warn!("apps: {id}: {e}"),
                        }
                    }
                    Ok(Some(req)) => sink(Update::App { generation, req: Box::new(req) }),
                    Ok(None) => return,
                    Err(e) => {
                        log::warn!("apps: {id}: {e}");
                        return;
                    }
                }
            }
        })?;
        Ok(Self {
            id: m.id.clone(),
            generation,
            pid,
            writer: Some(writer),
            sandbox: None,
            exited,
            frame: None,
            gpu_buffer: None,
            stopping: false,
            system_events: false,
        })
    }

    /// Send the app an event. An app that doesn't take it in time is
    /// killed.
    pub fn send(&self, e: &AppEvent) {
        if self.exited.load(Ordering::Acquire) {
            return;
        }
        if let Some(link) = &self.sandbox {
            if !link.send(e) {
                log::warn!("apps: {} doesn't take events: stopped", self.id);
                link.kill();
            }
            return;
        }
        let Some(writer) = &self.writer else { return };
        let r = writer
            .lock()
            .map_err(|_| std::io::Error::other("poisoned"))
            .and_then(|mut w| {
                if w.ready {
                    w.conn.send(e)
                } else {
                    w.queue.push(e.clone());
                    Ok(())
                }
            });
        if let Err(err) = r {
            log::warn!("apps: {} doesn't take events ({err}): stopped", self.id);
            self.kill();
        }
    }

    /// Ask it to stop, and kill it if it hasn't after `timeout`.
    pub fn stop(&mut self, timeout: Duration) {
        if self.stopping {
            return;
        }
        self.stopping = true;
        self.send(&AppEvent::Stop);
        let (exited, pid, id) = (self.exited.clone(), self.pid, self.id.clone());
        let sandbox = self.sandbox.clone();
        let _ = std::thread::Builder::new()
            .name(format!("stop {id}"))
            .spawn(move || {
                std::thread::sleep(timeout);
                if let Some(link) = sandbox {
                    // appd stops it (crun's pid isn't the app's).
                    link.kill();
                    return;
                }
                if !exited.load(Ordering::Acquire) {
                    log::warn!(
                        "apps: {id} didn't stop within {} ms: killed",
                        timeout.as_millis()
                    );
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
            });
    }

    pub fn kill(&self) {
        if let Some(link) = &self.sandbox {
            link.kill();
            return;
        }
        if !self.exited.load(Ordering::Acquire) {
            unsafe { libc::kill(self.pid, libc::SIGKILL) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_copied_where_they_changed() {
        // A 4x2 surface with a stride of 5 pixels.
        let mut surface = vec![0u8; 5 * 2 * 4];
        for (i, px) in surface.chunks_mut(4).enumerate() {
            px.copy_from_slice(&[i as u8, 0, 0, 255]);
        }
        let mut current = None;
        let f = copy_frame(&surface, &mut current, (4, 2, 5), &[]).unwrap();
        let red: Vec<u8> = f.as_bytes().chunks(4).map(|p| p[0]).collect();
        assert_eq!(
            red,
            [0, 1, 2, 3, 5, 6, 7, 8],
            "the first frame is copied whole"
        );
        surface.iter_mut().step_by(4).for_each(|r| *r += 100);
        let f = copy_frame(
            &surface,
            &mut current,
            (4, 2, 5),
            &[Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 9,
            }],
        )
        .unwrap();
        let red: Vec<u8> = f.as_bytes().chunks(4).map(|p| p[0]).collect();
        assert_eq!(
            red,
            [0, 1, 2, 3, 5, 106, 107, 8],
            "then only the damage, clipped"
        );
        assert!(
            copy_frame(&surface, &mut current, (4, 3, 5), &[]).is_err(),
            "bigger than the surface"
        );
    }
}
