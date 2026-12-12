//! Tailscale (decision 0059): downloaded when the viewer adds it, run
//! while it is the VPN in use.
//!
//! - [`command`]: download (or update), sign out, remove.
//! - [`run`]: starts tailscaled while Tailscale is the VPN in use, the box
//!   is connected and the program is there, and stops it otherwise. A
//!   thread per run of it ([`session`]) tells it what to do through its
//!   local API and publishes what it says.
//!
//! tailscaled makes its interface, the tailnet's routes (no exit node, no
//! subnet routes) and its own routing rules. netd adds only the DNS:
//! MagicDNS before the links' servers (dns.rs), as tailscaled can't write
//! resolv.conf.

use crate::Shared;
use matte_ipc::*;
use matte_tailscale::{self as ts, install, Client, Paths, Prefs, State, Status, Stopper};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
#[cfg(test)]
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// After tailscaled stopped by itself, or didn't start, before it is
/// started again.
const RETRY: Duration = Duration::from_secs(30);
/// How long it has to make its socket.
const START: Duration = Duration::from_secs(30);
/// How long it has to stop when asked.
const STOP: Duration = Duration::from_secs(10);
/// A look at it this often, should nothing say it stopped.
const LOOK: Duration = Duration::from_secs(30);
/// Its last lines of output, logged when it stops by itself.
const LAST_LINES: usize = 40;
const DOWNLOAD_FAILED: &str =
    "Tailscale couldn't be downloaded. Check the connection and try again.";

static WAKE: OnceLock<Wake> = OnceLock::new();
static DOWNLOADING: AtomicBool = AtomicBool::new(false);
/// Asked to remove it: done by [`run`], once tailscaled is stopped.
static REMOVE: AtomicBool = AtomicBool::new(false);

/// Something it depends on changed (the links, the program).
pub fn wake() {
    if let Some(w) = WAKE.get() {
        w.wake();
    }
}

/// `/data/tailscale` and `/run/matte/tailscale` on the box.
fn paths() -> Paths {
    Paths::new(&matte_settings::data_dir(), &matte_ipc::run_dir())
}

/// tailscaled is on the box.
pub fn installed() -> bool {
    paths().program().exists()
}

/// The version on the box, if any.
fn version() -> Option<String> {
    installed().then(|| {
        std::fs::read_to_string(paths().version())
            .unwrap_or_default()
            .trim()
            .to_string()
    })
}

// ------------------------------------------------------------ requests ----

pub fn command(shared: &Shared, req: NetRequest) -> NetResponse {
    if WAKE.get().is_none() {
        return NetResponse::Error {
            message: "Tailscale isn't available here".into(),
        };
    }
    let r = match req {
        NetRequest::TailscaleInstall => download(shared),
        NetRequest::TailscaleLogout => logout(),
        NetRequest::TailscaleRemove => remove(),
        _ => Err("Not a Tailscale request".into()),
    };
    match r {
        Ok(()) => NetResponse::Ok,
        Err(message) => NetResponse::Error { message },
    }
}

/// Download it, in a thread of its own: its progress and outcome are in
/// the status.
fn download(shared: &Shared) -> Result<(), String> {
    if DOWNLOADING.swap(true, SeqCst) {
        return Ok(());
    }
    shared.lock().unwrap().set_tailscale(|t, _| {
        t.download = Some(0);
        t.download_error = None;
    });
    let shared = shared.clone();
    std::thread::spawn(move || {
        let r = fetch(&shared);
        shared.lock().unwrap().set_tailscale(|t, _| {
            t.download = None;
            t.download_error = r.err();
        });
        DOWNLOADING.store(false, SeqCst);
        wake();
    });
    Ok(())
}

/// The latest version, checked and put in place (over the one there: a
/// running tailscaled is started again by [`run`]).
fn fetch(shared: &Shared) -> Result<(), String> {
    let arch = install::arch().ok_or("Tailscale isn't made for this box")?;
    let http = matte_http::Client::new(Duration::from_secs(10), Duration::from_secs(600));
    let get = |what: &str, url: &str, limit: u64| {
        http.get(url, &Vec::new(), limit).map_err(|e| {
            log::warn!("tailscale: {what}: {e}");
            DOWNLOAD_FAILED.to_string()
        })
    };
    let unexpected = |e: String| {
        log::error!("tailscale: {e}");
        "Tailscale's download isn't as expected. Try again later.".to_string()
    };
    let index = get("index", install::INDEX, 1 << 20)?;
    let release = install::Release::from_index(&index, arch).map_err(unexpected)?;
    if version().as_ref() == Some(&release.version) {
        return Ok(());
    }
    let sum = get("checksum", &release.sha256_url(), 4096)?;
    let sum = install::parse_sha256(&String::from_utf8_lossy(&sum)).map_err(unexpected)?;
    let mut shown = 0;
    let archive = http
        .get_progress(&release.url(), &Vec::new(), install::MAX_ARCHIVE, |n| {
            // A status a megabyte, not one a read.
            if n >> 20 != shown {
                shown = n >> 20;
                shared
                    .lock()
                    .unwrap()
                    .set_tailscale(|t, _| t.download = Some(n));
            }
        })
        .map_err(|e| {
            log::warn!("tailscale: archive: {e}");
            DOWNLOAD_FAILED.to_string()
        })?;
    let program = install::unpack(&archive, &sum).map_err(unexpected)?;
    drop(archive);
    let p = paths();
    let put = || -> std::io::Result<()> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&p.dir)?;
        install::install(&program, &p.dir)?;
        std::fs::write(p.version(), &release.version)
    };
    put().map_err(|e| {
        log::error!("tailscale: can't install: {e}");
        "Tailscale couldn't be saved on the box".to_string()
    })?;
    log::info!("tailscale: {} installed", release.version);
    Ok(())
}

fn logout() -> Result<(), String> {
    match Client::new(paths().socket()).logout() {
        Ok(()) => Ok(()),
        // Not running: its keys go, which is signing out for the box.
        Err(ts::Error::NotRunning) => forget(),
        Err(e) => {
            log::warn!("tailscale: can't sign out: {e}");
            Err("Tailscale couldn't sign out. Try again.".into())
        }
    }
}

fn forget() -> Result<(), String> {
    match std::fs::remove_dir_all(paths().state()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            log::error!("tailscale: can't remove its state: {e}");
            Err("Tailscale couldn't sign out. Try again.".into())
        }
        _ => Ok(()),
    }
}

fn remove() -> Result<(), String> {
    // Signed out first, so the box leaves the tailnet's list; its keys go
    // with the rest anyway.
    let _ = Client::new(paths().socket()).logout();
    let mut store = matte_settings::Store::open();
    let ours = |v: &Option<String>| v.as_deref() == Some(TAILSCALE);
    if ours(&store.get().vpn_active) || ours(&store.get().vpn_at_startup) {
        store
            .update(move |s| {
                for v in [&mut s.vpn_active, &mut s.vpn_at_startup] {
                    if ours(v) {
                        *v = None;
                    }
                }
            })
            .map_err(|e| {
                log::error!("tailscale: can't save the settings: {e}");
                "Tailscale couldn't be removed. Try again.".to_string()
            })?;
    }
    REMOVE.store(true, SeqCst);
    wake();
    Ok(())
}

/// The program and its state: what is in its folder (a mount point, which
/// stays).
fn delete() {
    let Ok(dir) = std::fs::read_dir(paths().dir) else {
        return;
    };
    for e in dir.flatten() {
        let p = e.path();
        let r = match e.file_type() {
            Ok(t) if t.is_dir() => std::fs::remove_dir_all(&p),
            _ => std::fs::remove_file(&p),
        };
        if let Err(e) = r {
            log::error!("tailscale: can't remove {}: {e}", p.display());
        }
    }
    log::info!("tailscale: removed");
}

// -------------------------------------------------------------- daemon ----

/// tailscaled, running.
struct Daemon {
    child: Child,
    version: String,
    /// Its session's watch, to end it.
    stopper: Arc<Mutex<Option<Stopper>>>,
    /// Its session publishes while this holds.
    live: Arc<AtomicBool>,
    /// Its session ended.
    ended: Arc<AtomicBool>,
    output: Arc<Mutex<VecDeque<String>>>,
}

impl Daemon {
    fn start(version: String, shared: &Shared) -> std::io::Result<Self> {
        let p = paths();
        // Made by init for its mount, or by an older netd: its user goes
        // through it to its state.
        std::fs::set_permissions(&p.dir, std::fs::Permissions::from_mode(0o755))?;
        for dir in [p.state(), p.run.clone()] {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)?;
            std::os::unix::fs::chown(&dir, Some(ts::UID), Some(ts::UID))?;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        // The kernel makes it root's only (udev, which Matte hasn't, opens
        // it to all): its user's, as nothing else here uses it.
        let tun = std::path::Path::new("/dev/net/tun");
        if tun.metadata()?.mode() & 0o006 != 0o006 {
            std::os::unix::fs::chown(tun, Some(ts::UID), Some(ts::UID))?;
        }
        // Left by one that was killed.
        let _ = std::fs::remove_file(p.socket());
        let mut cmd = Command::new(p.program());
        cmd.args(p.daemon_args())
            .env_clear()
            .env("HOME", p.state())
            .envs(test_env())
            .current_dir(p.state())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // SAFETY: only system calls between fork and exec.
        unsafe { cmd.pre_exec(drop_privileges) };
        let mut child = cmd.spawn()?;
        // Kept, not logged: it says a lot.
        let output = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(err) = child.stderr.take() {
            let output = output.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok) {
                    let mut o = output.lock().unwrap();
                    if o.len() == LAST_LINES {
                        o.pop_front();
                    }
                    o.push_back(line);
                }
            });
        }
        let d = Self {
            child,
            version,
            stopper: Default::default(),
            live: Arc::new(AtomicBool::new(true)),
            ended: Default::default(),
            output,
        };
        let (shared, stopper, live, ended) = (
            shared.clone(),
            d.stopper.clone(),
            d.live.clone(),
            d.ended.clone(),
        );
        std::thread::spawn(move || {
            session(&shared, &stopper, &live);
            ended.store(true, SeqCst);
            wake();
        });
        log::info!("tailscale: {} started", d.version);
        Ok(d)
    }

    /// It stopped by itself, or its session did.
    fn failed(&mut self) -> bool {
        let exited = self.child.try_wait().ok().flatten();
        if let Some(e) = exited {
            log::warn!("tailscale: tailscaled stopped ({e}); it said:");
            for line in self.output.lock().unwrap().iter() {
                log::warn!("tailscaled: {line}");
            }
        }
        exited.is_some() || self.ended.load(SeqCst)
    }

    fn stop(mut self, shared: &Shared) {
        self.live.store(false, SeqCst);
        if let Some(s) = self.stopper.lock().unwrap().take() {
            s.stop();
        }
        // SIGTERM: it takes its routes and interface away.
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let until = Instant::now() + STOP;
        while self.child.try_wait().ok().flatten().is_none() {
            if Instant::now() >= until {
                log::warn!("tailscale: tailscaled doesn't stop: killed");
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        shared.lock().unwrap().set_magic_dns(None);
        log::info!("tailscale: stopped");
    }
}

/// In the child, before exec: tailscaled's user, with only the two
/// capabilities it needs, kept across exec (ambient ones), and no way to
/// gain more.
fn drop_privileges() -> std::io::Result<()> {
    const CAP_NET_ADMIN: u32 = 12;
    const CAP_NET_RAW: u32 = 13;
    const CAPS: u32 = (1 << CAP_NET_ADMIN) | (1 << CAP_NET_RAW);
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    let header = Header {
        version: 0x2008_0522, // _LINUX_CAPABILITY_VERSION_3
        pid: 0,
    };
    let data = [
        Data {
            effective: CAPS,
            permitted: CAPS,
            inheritable: CAPS,
        },
        Data {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        },
    ];
    let uid = ts::UID;
    let ok = unsafe {
        libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0) == 0
            && libc::setgroups(0, std::ptr::null()) == 0
            && libc::setresgid(uid, uid, uid) == 0
            && libc::setresuid(uid, uid, uid) == 0
            && libc::syscall(libc::SYS_capset, &header, data.as_ptr()) == 0
            && [CAP_NET_ADMIN, CAP_NET_RAW].iter().all(|&c| {
                libc::prctl(
                    libc::PR_CAP_AMBIENT,
                    libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong,
                    c as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                ) == 0
            })
            // After the uid changed, which clears it: stops with netd.
            && libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0) == 0
            && libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
    };
    if ok {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

// ------------------------------------------------------------- session ----

/// One run of tailscaled: start it as the box wants it, ask for a sign-in
/// when it needs one, and publish what it says, until it ends.
fn session(shared: &Shared, stopper: &Mutex<Option<Stopper>>, live: &AtomicBool) {
    let client = Client::new(paths().socket());
    let started = Instant::now();
    let watch = loop {
        match client.watch() {
            Ok(w) => break w,
            Err(ts::Error::NotRunning) if started.elapsed() < START && live.load(SeqCst) => {
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => {
                log::warn!("tailscale: can't watch it: {e}");
                return;
            }
        }
    };
    match watch.stopper() {
        Ok(s) => *stopper.lock().unwrap() = Some(s),
        Err(e) => {
            log::warn!("tailscale: {e}");
            return;
        }
    }
    let mut prefs = Prefs::new(&crate::lease::hostname());
    prefs.control_url = test_env()
        .into_iter()
        .find_map(|(k, v)| (k == "TS_CONTROL_URL").then_some(v))
        .unwrap_or_default();
    if let Err(e) = client.start(&prefs) {
        log::error!("tailscale: can't start it: {e}");
        return;
    }
    let mut asked = false;
    for n in watch {
        let n = match n {
            Ok(n) => n,
            Err(e) => {
                log::warn!("tailscale: {e}");
                break;
            }
        };
        if let Some(m) = &n.err_message {
            log::warn!("tailscale: {m}");
        }
        match n.state {
            // Once a sign-in: the address comes as an event. Signing out
            // turned it off: on again first.
            Some(State::NeedsLogin) if !asked => {
                asked = true;
                if let Err(e) = client.start(&prefs).and_then(|()| client.login()) {
                    log::warn!("tailscale: can't ask for a sign-in: {e}");
                }
            }
            Some(State::Running) => asked = false,
            _ => {}
        }
        if n.changes_status() || n.browse_to_url.is_some() {
            match client.status() {
                Ok(s) => publish(shared, live, &s),
                Err(e) => log::warn!("tailscale: can't read its status: {e}"),
            }
        }
    }
}

/// What tailscaled's status says, in netd's.
fn publish(shared: &Shared, live: &AtomicBool, s: &Status) {
    let running = s.backend_state == State::Running;
    let state = match s.backend_state {
        State::Running => VpnState::Connected,
        State::NeedsMachineAuth => VpnState::Failed {
            message: "An administrator of the tailnet has to approve this box".into(),
        },
        State::InUseOtherUser => VpnState::Failed {
            message: "Tailscale is in use by another account".into(),
        },
        _ => VpnState::Connecting,
    };
    let tailnet = s.current_tailnet.as_ref().filter(|_| running);
    let magic = tailnet
        .filter(|t| t.magic_dns_enabled)
        .map(|t| t.magic_dns_suffix.trim_end_matches('.'))
        .filter(|d| domain(d))
        .map(String::from);
    let mut shared = shared.lock().unwrap();
    // Stopped since: what it said no longer holds.
    if !live.load(SeqCst) {
        return;
    }
    shared.set_magic_dns(magic);
    shared.set_tailscale(|t, st| {
        t.update = s
            .client_version
            .as_ref()
            .filter(|v| !v.running_latest && !v.latest_version.is_empty())
            .map(|v| v.latest_version.clone());
        t.login_url = Some(s.auth_url.clone())
            .filter(|u| !u.is_empty() && s.backend_state == State::NeedsLogin);
        t.account = s
            .account()
            .filter(|_| running)
            .map(|u| u.login_name.clone());
        t.tailnet = tailnet.map(|t| t.name.clone());
        t.addresses = s.tailscale_ips.iter().map(|a| a.to_string()).collect();
        t.devices = s
            .peers()
            .into_iter()
            .map(|p| TailscaleDevice {
                name: p.host_name.clone(),
                address: p
                    .tailscale_ips
                    .iter()
                    .find(|a| a.is_ipv4())
                    .map(|a| a.to_string())
                    .unwrap_or_default(),
                os: p.os.clone(),
                online: p.online,
            })
            .collect();
        *st = Some(state);
    });
}

/// tools/tailscale-test.sh's: a Headscale server (its address), and its
/// relay in plain HTTP. Nothing on the box.
fn test_env() -> Vec<(String, String)> {
    if !cfg!(test) {
        return Vec::new();
    }
    ["TS_CONTROL_URL", "TS_DEBUG_USE_DERP_HTTP"]
        .into_iter()
        .filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?)))
        .collect()
}

/// A name fit for resolv.conf's `search` line.
fn domain(d: &str) -> bool {
    !d.is_empty()
        && d.len() <= 253
        && d.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

/// What a run of tailscaled said, once it is over.
fn clear(t: &mut TailscaleStatus) {
    t.login_url = None;
    t.account = None;
    t.tailnet = None;
    t.addresses.clear();
    t.devices.clear();
}

// ---------------------------------------------------------------- loop ----

/// Keep tailscaled running as the settings say, forever (in its own thread).
pub fn run(shared: Shared) {
    let wake = WAKE.get_or_init(Wake::new);
    let mut settings = matte_settings::Reader::watched(self::wake);
    let mut daemon: Option<Daemon> = None;
    // Why it failed, and when to try again.
    let mut failed: Option<(&str, Instant)> = None;
    loop {
        if REMOVE.swap(false, SeqCst) {
            if let Some(d) = daemon.take() {
                d.stop(&shared);
            }
            delete();
            failed = None;
            shared
                .lock()
                .unwrap()
                .set_tailscale(|t, _| *t = TailscaleStatus::default());
        }
        let version = version();
        let active = settings.get().vpn_active.as_deref() == Some(TAILSCALE);
        let link = {
            let s = shared.lock().unwrap();
            s.status
                .interfaces
                .iter()
                .any(|i| i.state == LinkState::Connected)
        };
        let want = active && link && version.is_some();
        if let Some(mut d) = daemon.take() {
            if d.failed() {
                d.stop(&shared);
                failed = Some(("Tailscale stopped unexpectedly", Instant::now() + RETRY));
            } else if !want || version.as_ref() != Some(&d.version) {
                d.stop(&shared);
            } else {
                daemon = Some(d);
            }
        }
        if !want {
            failed = None;
        }
        let mut started = false;
        if let Some(v) = version.clone().filter(|_| want && daemon.is_none()) {
            if failed.is_none_or(|f| Instant::now() >= f.1) {
                match Daemon::start(v, &shared) {
                    Ok(d) => {
                        daemon = Some(d);
                        started = true;
                    }
                    Err(e) => {
                        log::error!("tailscale: can't start tailscaled: {e}");
                        failed = Some(("The box couldn't start Tailscale", Instant::now() + RETRY));
                    }
                }
            }
        }
        // What its session doesn't say.
        let state = match (&daemon, failed) {
            _ if !active => None,
            _ if version.is_none() => Some(VpnState::Failed {
                message: "Tailscale isn't on the box any more: add it again".into(),
            }),
            _ if !link => Some(VpnState::NoNetwork),
            (Some(_), _) if started => Some(VpnState::Connecting),
            (Some(_), _) => None,
            (None, Some((why, _))) => Some(VpnState::Failed {
                message: why.into(),
            }),
            (None, None) => Some(VpnState::Connecting),
        };
        let running = daemon.is_some();
        shared.lock().unwrap().set_tailscale(|t, st| {
            t.version = version;
            if !running || started {
                clear(t);
            }
            if !running || state.is_some() {
                *st = state;
            }
        });
        let next = match (&daemon, failed) {
            (Some(_), _) => Some(Instant::now() + LOOK),
            (None, Some((_, retry))) => Some(retry),
            _ => None,
        };
        wake.wait(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::ToSocketAddrs;

    #[test]
    fn domains() {
        assert!(domain("tail1234.ts.net"));
        assert!(!domain(""));
        assert!(!domain("a.net\nnameserver 1.2.3.4"));
        assert!(!domain("a b"));
    }

    /// netd as on the box, Ethernet connected (by hand: no DHCP here), its
    /// DNS server `dns`, and Tailscale running as the settings say.
    fn the_box(dns: std::net::Ipv4Addr) -> Shared {
        let shared = Shared::default();
        {
            let mut s = shared.lock().unwrap();
            s.set_vpn(VpnStatus::default());
            s.set_iface(Interface {
                name: "box0".into(),
                kind: LinkKind::Ethernet,
                mac: String::new(),
                state: LinkState::Connected,
                ipv4: Some(Ipv4Config {
                    address: "192.168.50.2".into(),
                    prefix_len: 24,
                    gateway: Some("192.168.50.1".into()),
                    dns: vec![dns.to_string()],
                    lease_secs: 0,
                }),
                ipv6_dns: vec![],
                manual_dns: vec![],
            });
            s.set_dns("box0", LinkKind::Ethernet, Some(vec![dns]));
        }
        let s = shared.clone();
        std::thread::spawn(move || run(s));
        shared
    }

    fn choose(v: Option<&str>) {
        let v = v.map(String::from);
        matte_settings::Store::open()
            .update(move |s| s.vpn_active = v.clone())
            .unwrap();
    }

    /// The VPN status once `f` holds, within `secs`.
    fn wait(shared: &Shared, what: &str, secs: u64, f: &dyn Fn(&VpnStatus) -> bool) -> VpnStatus {
        let until = Instant::now() + Duration::from_secs(secs);
        loop {
            let v = shared.lock().unwrap().status.vpn.clone().unwrap();
            if f(&v) {
                eprintln!("ok: {what}");
                return v;
            }
            assert!(Instant::now() < until, "{what}: {v:#?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn sh(cmd: &str) {
        let r = std::process::Command::new("sh").args(["-c", cmd]).status();
        assert!(r.unwrap().success(), "{cmd}");
    }

    fn resolv() -> String {
        std::fs::read_to_string("/run/dns/resolv.conf").unwrap_or_default()
    }

    /// Names as the box finds them (through /run/dns/resolv.conf).
    fn lookup(name: &str) -> Vec<String> {
        (name, 0)
            .to_socket_addrs()
            .map(|a| a.map(|a| a.ip().to_string()).collect())
            .unwrap_or_default()
    }

    /// tailscaled runs as on the box: its user, two capabilities.
    fn as_the_box() {
        let status = std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .filter(|e| {
                let cmd = std::fs::read(e.path().join("cmdline")).unwrap_or_default();
                String::from_utf8_lossy(&cmd).contains("--tun=tailscale0")
            })
            .filter_map(|e| std::fs::read_to_string(e.path().join("status")).ok())
            .find(|s| s.starts_with("Name:\ttailscaled"))
            .expect("tailscaled runs");
        assert!(
            status.contains("Uid:\t199998\t199998\t199998\t199998"),
            "{status}"
        );
        assert!(status.contains("CapEff:\t0000000000003000"), "{status}");
        assert!(status.contains("NoNewPrivs:\t1"), "{status}");
        eprintln!("ok: as on the box (uid 199998, CAP_NET_ADMIN and CAP_NET_RAW only)");
    }

    /// tools/tailscale-test.sh account: with Tailscale's own servers and
    /// your account. Prints the address to sign in at (and writes it to
    /// $TS_LOGIN_FILE), waits for you, then looks at your tailnet: its
    /// devices, one reached and found by name, another name still found.
    /// Signs out at the end, unless $TS_KEEP is set.
    #[test]
    #[ignore]
    fn real_account() {
        let dns = std::env::var("TS_LINK_DNS").expect("TS_LINK_DNS");
        let shared = the_box(dns.parse().unwrap());
        wait(&shared, "installed", 60, &|v| v.tailscale.version.is_some());
        choose(Some(TAILSCALE));
        let v = wait(&shared, "a sign-in address", 120, &|v| {
            v.tailscale.login_url.is_some()
        });
        let url = v.tailscale.login_url.unwrap();
        eprintln!("SIGN IN AT: {url}");
        if let Ok(f) = std::env::var("TS_LOGIN_FILE") {
            std::fs::write(f, &url).unwrap();
        }
        let v = wait(&shared, "signed in and connected", 3600, &|v| {
            v.state == VpnState::Connected && v.tailscale.account.is_some()
        });
        let t = &v.tailscale;
        eprintln!(
            "account: {:?}, tailnet: {:?}, this box: {:?}",
            t.account, t.tailnet, t.addresses
        );
        for d in &t.devices {
            eprintln!(
                "device: {} ({}) {} {}",
                d.name,
                d.os,
                d.address,
                if d.online { "online" } else { "offline" }
            );
        }
        as_the_box();
        eprintln!("resolv.conf:\n{}", resolv());
        // Another name: still found, at once.
        let t0 = Instant::now();
        assert!(!lookup("example.com").is_empty(), "example.com");
        eprintln!("ok: example.com found in {:?}", t0.elapsed());
        match t.devices.iter().find(|d| d.online && !d.address.is_empty()) {
            None => eprintln!("no other device online: nothing to reach"),
            Some(d) => {
                let magic = resolv().contains("100.100.100.100");
                eprintln!(
                    "MagicDNS: {}",
                    if magic { "on" } else { "off in this tailnet" }
                );
                // A moment for the path to it (directly or by a relay).
                let reached = (0..5).any(|_| {
                    std::process::Command::new("ping")
                        .args(["-c1", "-W3", &d.address])
                        .stdout(Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success())
                });
                eprintln!(
                    "{}: {} {}",
                    d.name,
                    d.address,
                    if reached {
                        "answers ping"
                    } else {
                        "doesn't answer ping (it may refuse it)"
                    }
                );
                if magic {
                    let found = lookup(&d.name);
                    eprintln!("{} by name: {found:?}", d.name);
                    assert!(found.contains(&d.address), "{} by name", d.name);
                    eprintln!("ok: found by its name through MagicDNS");
                }
            }
        }
        if std::env::var_os("TS_KEEP").is_none() {
            assert!(matches!(
                command(&shared, NetRequest::TailscaleLogout),
                NetResponse::Ok
            ));
            wait(&shared, "signed out", 60, &|v| {
                v.tailscale.account.is_none()
            });
            choose(None);
            wait(&shared, "off", 60, &|v| v.active.is_none());
        }
    }

    /// tools/tailscale-test.sh: netd's side with the real tailscaled,
    /// against Headscale, in namespaces of their own.
    #[test]
    #[ignore]
    fn real_tailnet() {
        let env = |k: &str| std::env::var(k).expect(k);
        let shared = the_box("192.168.50.1".parse().unwrap());
        let wait = |what: &str, f: &dyn Fn(&VpnStatus) -> bool| wait(&shared, what, 60, f);
        let v = wait("installed", &|v| v.tailscale.version.is_some());
        assert_eq!(v.active, None);

        choose(Some(TAILSCALE));
        let v = wait("a sign-in address", &|v| v.tailscale.login_url.is_some());
        assert_eq!(
            (v.active.as_deref(), &v.state),
            (Some(TAILSCALE), &VpnState::Connecting)
        );
        let url = v.tailscale.login_url.unwrap();
        eprintln!("the QR code: {url}");
        // Approved, as on the viewer's phone.
        sh(&format!(
            "{} {}",
            env("TS_REGISTER"),
            url.rsplit('/').next().unwrap()
        ));
        let v = wait("connected", &|v| {
            v.state == VpnState::Connected && v.tailscale.devices.iter().any(|d| d.online)
        });
        let t = &v.tailscale;
        assert_eq!(
            (
                t.account.is_some(),
                t.tailnet.is_some(),
                t.login_url.as_deref()
            ),
            (true, true, None)
        );
        assert!(t.addresses.iter().any(|a| a.starts_with("100.")), "{t:?}");
        let peer = env("PEER_IP");
        assert_eq!(t.devices[0].name, "peer");
        assert_eq!(t.devices[0].address, peer);

        as_the_box();

        // MagicDNS, written by netd; the other device by its short name.
        let r = resolv();
        assert!(
            r.starts_with(
                "search spike.test\nnameserver 100.100.100.100\nnameserver 192.168.50.1\n"
            ),
            "{r}"
        );
        let found = ("peer", 0)
            .to_socket_addrs()
            .map(|a| a.map(|a| a.ip().to_string()).collect::<Vec<_>>());
        assert_eq!(found.unwrap(), [peer.as_str()], "peer by name");
        sh(&format!("ping -c1 -W5 {peer} >/dev/null"));
        // Another name: from the network's server, through MagicDNS or
        // after it, without waiting for it.
        let t0 = Instant::now();
        let found = ("example.com", 0)
            .to_socket_addrs()
            .map(|a| a.map(|a| a.ip().to_string()).collect::<Vec<_>>());
        eprintln!("example.com in {:?}", t0.elapsed());
        sh("dig +time=2 +tries=1 @100.100.100.100 example.com | grep -E 'status|Query time'");
        assert_eq!(found.unwrap(), ["192.0.2.80"]);
        assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());

        // Signed out: asked to sign in again, the tailnet's DNS gone.
        assert!(matches!(
            command(&shared, NetRequest::TailscaleLogout),
            NetResponse::Ok
        ));
        wait("signed out", &|v| {
            v.tailscale.login_url.is_some() && v.tailscale.account.is_none()
        });
        assert!(!resolv().contains("100.100.100.100"), "{}", resolv());

        // Another VPN, or none: it stops, and takes its interface away.
        choose(None);
        wait("off", &|v| v.active.is_none() && v.state == VpnState::Off);
        let until = Instant::now() + Duration::from_secs(10);
        while Path::new("/sys/class/net/tailscale0").exists() {
            assert!(Instant::now() < until, "tailscale0 stays");
            std::thread::sleep(Duration::from_millis(100));
        }

        assert!(matches!(
            command(&shared, NetRequest::TailscaleRemove),
            NetResponse::Ok
        ));
        wait("removed", &|v| v.tailscale.version.is_none());
        assert_eq!(std::fs::read_dir(paths().dir).unwrap().count(), 0);
    }

    /// The download, for real (needs the internet): tools/tailscale-test.sh
    /// download.
    #[test]
    #[ignore]
    fn real_download() {
        WAKE.get_or_init(Wake::new);
        let shared = Shared::default();
        shared.lock().unwrap().set_vpn(VpnStatus::default());
        assert!(matches!(
            command(&shared, NetRequest::TailscaleInstall),
            NetResponse::Ok
        ));
        let until = Instant::now() + Duration::from_secs(600);
        loop {
            let t = shared.lock().unwrap().status.vpn.clone().unwrap().tailscale;
            if t.download.is_none() && !DOWNLOADING.load(SeqCst) {
                assert_eq!(t.download_error, None);
                break;
            }
            assert!(Instant::now() < until, "{t:?}");
            std::thread::sleep(Duration::from_millis(500));
        }
        let v = version().expect("installed");
        eprintln!(
            "installed {v}: {} bytes",
            std::fs::metadata(paths().program()).unwrap().len()
        );
        let out = std::process::Command::new(paths().program())
            .arg("--version")
            .current_dir(paths().dir)
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&out.stdout).starts_with(&v),
            "{out:?}"
        );
    }
}
