//! VPN: one WireGuard tunnel at a time (decision 0032).
//!
//! Policy:
//! - Configurations are saved in /data/wireguard, one file each, private to
//!   root. The `vpn_active` setting names the one in use. When
//!   the box starts, that is the one `vpn_at_startup` names, or none.
//! - The tunnel goes over the preferred link (Ethernet, then Wi-Fi), and is
//!   made again when that link or its lease changes.
//! - Its routes and DNS servers are in place only while the server answers:
//!   a server that is down doesn't cut the box off. Without the tunnel,
//!   traffic goes out directly, unless the VPN has its kill switch on.
//! - The kill switch (`vpn_kill_switch`) refuses what should go through the
//!   VPN whenever the tunnel isn't there to take it (see `Barrier`): from
//!   before the first link is configured until the viewer turns the VPN off.
//! - The local network always stays reachable directly: its route wins over
//!   the same one through the tunnel.
//! - A tunnel that gets no answer is taken down and made again, its
//!   server's name resolved again (its address may have changed).
//! - The tunnel carries IPv4 only: while one that should take IPv6 too is in
//!   use (connected, or behind its kill switch), the links have no IPv6
//!   (see `set_ipv6`), so that nothing goes around it.
//!
//! The kernel does the rest (handshakes, encryption) and has no event for a
//! handshake: netd looks when one is due (see `Tunnel::next_look`).

use crate::{wg, Ctl, Shared};
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddrV4, ToSocketAddrs};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use matte_ipc::*;
use matte_wireguard::{Cidr, Config, Setting};

const IFACE: &str = "wg0";
/// WireGuard's usual MTU: 1500 less its headers (over IPv6, the larger).
const MTU: u16 = 1420;
/// Lower than Ethernet's and Wi-Fi's default routes, higher than the
/// connected networks' own routes (0).
const METRIC: u32 = 50;
/// The kill switch's: after the tunnel's routes, before any link's.
const BARRIER_METRIC: u32 = 60;
/// Keeps the tunnel open through the router's NAT, and makes the kernel
/// start the handshake by itself.
const KEEPALIVE: u16 = 25;
/// How long a server has to answer before the viewer is told it doesn't.
const ANSWER: Duration = Duration::from_secs(20);
/// Before trying again after a failure.
const RETRY: Duration = Duration::from_secs(30);
/// With keepalives, a live tunnel has a new handshake every 2 minutes, or 3
/// at the very most: older than this, the server is gone.
const STALE: Duration = Duration::from_secs(200);
/// Saved configurations, at most.
const MAX_PROFILES: usize = 32;
const MAX_NAME: usize = 40;

static WAKE: OnceLock<Wake> = OnceLock::new();
/// Saving and removing one at a time.
static FILES: Mutex<()> = Mutex::new(());

/// Something the tunnel depends on changed (the links, the files).
pub fn wake() {
    if let Some(w) = WAKE.get() {
        w.wake();
    }
}

// --------------------------------------------------------------- files ----

struct Saved {
    id: String,
    name: String,
    config: Config,
}

fn dir() -> PathBuf {
    matte_settings::data_dir().join("wireguard")
}

/// An id is ours: 8 hex digits, so never a path.
fn valid_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The name on one line, at most `MAX_NAME` characters.
fn clean_name(name: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_NAME)
        .collect();
    match n.trim() {
        "" => "WireGuard".into(),
        n => n.into(),
    }
}

// The line naming the tunnel in its .conf file.
const NAME_LINE: &str = "# Matte name: ";

fn load(dir: &Path) -> Vec<Saved> {
    let mut v: Vec<Saved> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().into_string().ok()?;
            let id = file.strip_suffix(".conf").filter(|i| valid_id(i))?;
            let text = std::fs::read_to_string(e.path())
                .map_err(|e| log::error!("vpn: {file}: {e}"))
                .ok()?;
            let name = text.lines().next()?.strip_prefix(NAME_LINE)?;
            let config = matte_wireguard::parse(&text)
                .map_err(|e| log::error!("vpn: {file}: {e}"))
                .ok()?;
            Some(Saved {
                id: id.into(),
                name: name.into(),
                config,
            })
        })
        .collect();
    v.sort_by(|a, b| (a.name.to_lowercase(), &a.id).cmp(&(b.name.to_lowercase(), &b.id)));
    v
}

fn save(dir: &Path, name: &str, text: &str) -> Result<String, String> {
    matte_wireguard::parse(text)?;
    let _one = FILES.lock().unwrap();
    if load(dir).len() >= MAX_PROFILES {
        return Err("Too many VPNs are saved. Remove one first.".into());
    }
    let mut r = [0u8; 4];
    if unsafe { libc::getrandom(r.as_mut_ptr().cast(), r.len(), 0) } != r.len() as isize {
        return Err("The VPN couldn't be saved. Try again.".into());
    }
    let id = format!("{:08x}", u32::from_ne_bytes(r));
    write(dir, &id, name, text)?;
    Ok(id)
}

/// Write a configuration's file, whole or not at all.
fn write(dir: &Path, id: &str, name: &str, text: &str) -> Result<(), String> {
    let text = text.trim_start_matches('\u{feff}');
    let tmp = dir.join("new.tmp");
    let write = || -> std::io::Result<()> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        write!(f, "{NAME_LINE}{}\n{text}", clean_name(name))?;
        f.sync_all()?;
        std::fs::rename(&tmp, dir.join(format!("{id}.conf")))
    };
    write().map_err(|e| {
        log::error!("vpn: can't save: {e}");
        let _ = std::fs::remove_file(&tmp);
        "The VPN couldn't be saved. Try again.".to_string()
    })
}

/// Change a saved one: only what `c` names, the rest of its file is kept.
fn change(dir: &Path, id: &str, c: VpnChanges) -> Result<(), String> {
    let gone = || "This VPN isn't saved".to_string();
    if !valid_id(id) {
        return Err(gone());
    }
    let _one = FILES.lock().unwrap();
    let file = std::fs::read_to_string(dir.join(format!("{id}.conf"))).map_err(|_| gone())?;
    let (first, text) = file.split_once('\n').ok_or_else(gone)?;
    let name = c
        .name
        .unwrap_or_else(|| first.strip_prefix(NAME_LINE).unwrap_or("").into());
    let changes: Vec<(Setting, String)> = [
        (Setting::PrivateKey, c.private_key),
        (Setting::Address, c.address),
        (Setting::Dns, c.dns),
        (Setting::PublicKey, c.public_key),
        (Setting::PresharedKey, c.preshared_key),
        (Setting::Endpoint, c.endpoint),
        (Setting::AllowedIps, c.allowed_ips),
        (Setting::Mtu, c.mtu),
        (Setting::ListenPort, c.listen_port),
        (Setting::Keepalive, c.keepalive),
    ]
    .into_iter()
    .filter_map(|(s, v)| Some((s, v?)))
    .collect();
    write(dir, id, &name, &matte_wireguard::edit(text, &changes)?)
}

fn remove(dir: &Path, id: &str) -> Result<(), String> {
    if !valid_id(id) {
        return Err("This VPN isn't saved".into());
    }
    let _one = FILES.lock().unwrap();
    match std::fs::remove_file(dir.join(format!("{id}.conf"))) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            log::error!("vpn: can't remove {id}: {e}");
            Err("The VPN couldn't be removed. Try again.".into())
        }
        _ => Ok(()),
    }
}

/// A request about the saved configurations.
pub fn command(req: NetRequest) -> NetResponse {
    if WAKE.get().is_none() {
        return NetResponse::Error {
            message: "VPNs aren't available here".into(),
        };
    }
    let r = match req {
        NetRequest::VpnImport { name, config } => save(&dir(), &name, &config).map(|id| {
            log::info!("vpn: {id} saved");
            NetResponse::VpnAdded { id }
        }),
        NetRequest::VpnEdit { id, changes } => change(&dir(), &id, changes).map(|()| {
            log::info!("vpn: {id} changed");
            NetResponse::Ok
        }),
        NetRequest::VpnRemove { id } => remove(&dir(), &id).map(|()| {
            log::info!("vpn: {id} removed");
            NetResponse::Ok
        }),
        _ => Err("Not a VPN request".into()),
    };
    wake();
    r.unwrap_or_else(|message| NetResponse::Error { message })
}

/// What the tunnel in use has carried. Read when asked: Settings does while
/// it shows it.
pub fn stats(shared: &Shared) -> NetResponse {
    let (id, since) = {
        let s = shared.lock().unwrap();
        let id = s.status.vpn.as_ref().and_then(|v| v.active.clone());
        (id, s.vpn_since)
    };
    match (id, since, wg::stats(IFACE)) {
        (Some(id), Some(since), Ok(s)) => NetResponse::VpnStats(VpnStats {
            id,
            connected_secs: since.elapsed().as_secs(),
            handshake_secs: s.handshake.map_or(0, |h| age(h).as_secs()),
            received: s.received,
            sent: s.sent,
            server: s.server.map(|a| a.to_string()).unwrap_or_default(),
        }),
        _ => NetResponse::Error {
            message: "The VPN isn't connected".into(),
        },
    }
}

fn profile(s: &Saved) -> VpnProfile {
    let c = &s.config;
    let server = c.server();
    VpnProfile {
        id: s.id.clone(),
        name: s.name.clone(),
        address: c.address.to_string(),
        endpoint: server.map(|(_, e)| e.to_string()).unwrap_or_default(),
        public_key: server
            .map(|(p, _)| p.public_key.to_base64())
            .unwrap_or_default(),
        preshared_key: server.is_some_and(|(p, _)| p.preshared_key.is_some()),
        routes: c.routes().map(|r| r.to_string()).collect(),
        server_routes: server
            .map(|(p, _)| p.allowed_ips.iter().map(|r| r.to_string()).collect())
            .unwrap_or_default(),
        dns: c.dns.iter().map(|d| d.to_string()).collect(),
        mtu: c.mtu,
        // 0 is any port; and a keepalive of 0 isn't used (see KEEPALIVE).
        listen_port: c.listen_port.filter(|p| *p != 0),
        keepalive: server.and_then(|(p, _)| p.keepalive).filter(|k| *k != 0),
        notes: c.notes.clone(),
    }
}

// ---------------------------------------------------------- underneath ----

/// The link the tunnel goes over.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Underlay {
    iface: String,
    network: Cidr,
    gateway: Option<Ipv4Addr>,
}

/// The preferred connected link: Ethernet, then Wi-Fi.
fn underlay(interfaces: &[Interface]) -> Option<Underlay> {
    let up = |kind| {
        interfaces.iter().find_map(|i| {
            let c = i
                .ipv4
                .as_ref()
                .filter(|_| i.kind == kind && i.state == LinkState::Connected)?;
            Some(Underlay {
                iface: i.name.clone(),
                network: Cidr {
                    address: c.address.parse().ok()?,
                    prefix: c.prefix_len,
                },
                gateway: c.gateway.as_ref().and_then(|g| g.parse().ok()),
            })
        })
    };
    up(LinkKind::Ethernet).or_else(|| up(LinkKind::Wifi))
}

/// The route that keeps the tunnel's own packets to `server` out of the
/// tunnel. None to the box itself (the smoke test's server).
fn server_route(server: Ipv4Addr, link: &Underlay, index: u32) -> Option<wg::Route> {
    if server.is_loopback() {
        return None;
    }
    let gateway = if link.network.contains(server) {
        None
    } else {
        Some(link.gateway?)
    };
    Some(wg::Route {
        to: Cidr {
            address: server,
            prefix: 32,
        },
        index,
        gateway,
        metric: 0,
    })
}

// --------------------------------------------------------- kill switch ----

/// The kill switch: routes that refuse the VPN's networks, behind the
/// tunnel's own and before the links'. They belong to no interface, so they
/// stay when the tunnel, a link or netd itself goes away. The local network
/// (its own route wins) and the server (`server_route`) are still reached.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Barrier {
    up: bool,
    /// It refuses everything, names included.
    all: bool,
}

impl Barrier {
    /// As this configuration wants it; `None`: no kill switch.
    fn set(c: Option<&Config>) -> Self {
        let mut networks: Vec<Cidr> = Vec::new();
        for n in c.into_iter().flat_map(|c| c.routes()) {
            if !networks.contains(&n) {
                networks.push(n);
            }
        }
        match wg::set_barrier(&networks, BARRIER_METRIC) {
            Ok(()) => Self {
                up: c.is_some(),
                all: c.is_some_and(|c| c.everything()),
            },
            Err(e) => {
                log::error!("vpn: can't set the kill switch: {e}");
                Self::default()
            }
        }
    }
}

// ---------------------------------------------------------------- IPv6 ----

/// The kernel's IPv6 settings, one directory per interface.
const IPV6_CONF: &str = "/proc/sys/net/ipv6/conf";

/// Whether the links have IPv6: none while a VPN that should take it is in
/// use, since the tunnel and the barrier are IPv4. Turned off, the kernel
/// drops the links' IPv6 addresses and routes, and their routers' DNS
/// servers are forgotten; given back, it makes them again from the routers'
/// advertisements, and their DNS servers are asked for again. `default`
/// covers the links that appear meanwhile; loopback keeps its own.
fn set_ipv6(off: bool, shared: &Shared) {
    // No IPv6 in the kernel: nothing to turn off.
    let Ok(dir) = std::fs::read_dir(IPV6_CONF) else {
        return;
    };
    let value = if off { "1" } else { "0" };
    let links = dir
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| !matches!(n.as_str(), "all" | "default" | "lo"));
    // `default` first: a link that appears while this runs gets it too.
    let mut changed = false;
    for name in std::iter::once("default".to_string()).chain(links) {
        let path = Path::new(IPV6_CONF).join(&name).join("disable_ipv6");
        if std::fs::read_to_string(&path).is_ok_and(|v| v.trim() == value) {
            continue;
        }
        match std::fs::write(&path, value) {
            Ok(()) => changed = true,
            // Gone meanwhile.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::error!(
                "vpn: can't turn IPv6 {} on {name}: {e}",
                if off { "off" } else { "on" }
            ),
        }
    }
    if !changed {
        return;
    }
    log::info!("vpn: IPv6 {}", if off { "off" } else { "on again" });
    let names: Vec<String> = {
        let s = shared.lock().unwrap();
        s.status.interfaces.iter().map(|i| i.name.clone()).collect()
    };
    for name in names {
        if off {
            shared.lock().unwrap().forget_announced_dns(&name);
        } else {
            crate::ra::rejoined(shared, &name);
        }
    }
}

/// While the server's name is resolved, the links' DNS servers can be
/// reached through the barrier. For that moment, other names can be too.
struct DnsWindow<'a> {
    barrier: Barrier,
    shared: &'a Shared,
    routes: Vec<wg::Route>,
}

impl<'a> DnsWindow<'a> {
    fn open(link: &Underlay, barrier: Barrier, shared: &'a Shared) -> Self {
        let servers = {
            let mut s = shared.lock().unwrap();
            s.set_vpn_dns(vec![], false);
            s.link_dns()
        };
        let index = wg::index(&link.iface);
        // IPv4's: the barrier is routes, and covers IPv4 only.
        let routes = servers
            .into_iter()
            .filter_map(|s| match s.addr {
                std::net::IpAddr::V4(a) => Some(a),
                std::net::IpAddr::V6(_) => None,
            })
            .filter_map(|s| server_route(s, link, index?))
            .filter(|r| {
                wg::add_route(r)
                    .map_err(|e| log::warn!("vpn: can't reach a DNS server: {e}"))
                    .is_ok()
            })
            .collect();
        Self {
            barrier,
            shared,
            routes,
        }
    }
}

impl Drop for DnsWindow<'_> {
    fn drop(&mut self) {
        for r in &self.routes {
            let _ = wg::del_route(r);
        }
        self.shared
            .lock()
            .unwrap()
            .set_vpn_dns(vec![], self.barrier.all);
    }
}

/// The VPN in use, and whether its kill switch is on.
fn wanted<'a>(s: &matte_settings::Settings, saved: &'a [Saved]) -> (Option<&'a Saved>, bool) {
    let want = s
        .vpn_active
        .as_ref()
        .and_then(|id| saved.iter().find(|s| s.id == *id));
    let kill = want.is_some_and(|w| s.vpn_kill_switch.contains(&w.id));
    (want, kill)
}

/// Before any link is configured: choose the VPN the box starts with, and
/// set its kill switch, so that nothing gets out before the tunnel is made.
pub fn prepare(shared: &Shared) {
    at_startup(
        &matte_ipc::run_dir().join("vpn-started"),
        &dir(),
        &mut matte_settings::Store::open(),
    );
    let saved = load(&dir());
    let mut settings = matte_settings::Reader::new();
    let (want, kill) = wanted(settings.get(), &saved);
    let barrier = Barrier::set(want.filter(|_| kill).map(|w| &w.config));
    if barrier.up {
        log::info!("vpn: kill switch on");
    }
    // No tunnel yet: only the kill switch keeps IPv6 off. A netd that was
    // killed may have left it off; `run` gives it back if it should be.
    set_ipv6(
        barrier.up && want.is_some_and(|w| w.config.wants_ipv6()),
        shared,
    );
    shared.lock().unwrap().set_vpn_dns(vec![], barrier.all);
    // Left by a netd that was killed: only now that the barrier is there.
    if wg::index(IFACE).is_some() {
        let _ = wg::delete(IFACE);
    }
}

// -------------------------------------------------------------- tunnel ----

struct Tunnel {
    id: String,
    /// As it was opened with: changed since, the tunnel is made again.
    config: Config,
    link: Underlay,
    started: Instant,
    /// Routes to the servers, outside the tunnel: removed with it.
    pinned: Vec<wg::Route>,
    /// Its routes and DNS servers are in place: the server answers.
    in_use: bool,
    next_look: Instant,
}

impl Tunnel {
    /// Make the interface and start the handshake.
    fn open(s: &Saved, link: Underlay, barrier: Barrier, shared: &Shared) -> Result<Self, String> {
        let named = |p: &matte_wireguard::Peer| {
            let e = p.endpoint.as_ref();
            e.is_some_and(|e| e.host.parse::<Ipv4Addr>().is_err())
        };
        let window = (barrier.up && s.config.peers.iter().any(named))
            .then(|| DnsWindow::open(&link, barrier, shared));
        let peers = s
            .config
            .peers
            .iter()
            .map(|p| {
                let endpoint = match &p.endpoint {
                    None => None,
                    Some(e) => Some(resolve(&e.host, e.port)?),
                };
                Ok(wg::Peer {
                    public_key: p.public_key.clone(),
                    preshared_key: p.preshared_key.clone(),
                    endpoint,
                    allowed_ips: p.allowed_ips.clone(),
                    keepalive: p.keepalive.filter(|k| *k != 0).unwrap_or(KEEPALIVE),
                })
            })
            .collect::<Result<Vec<_>, String>>();
        drop(window);
        let peers = peers?;
        let failed = |what: &str, e: std::io::Error| {
            log::error!("vpn: can't {what}: {e}");
            "The box couldn't set up the VPN".to_string()
        };
        wg::create(IFACE, s.config.mtu.unwrap_or(MTU))
            .map_err(|e| failed("make the interface", e))?;
        let now = Instant::now();
        // From here on, dropping it cleans up.
        let mut t = Self {
            id: s.id.clone(),
            config: s.config.clone(),
            link,
            started: now,
            pinned: Vec::new(),
            in_use: false,
            next_look: now + Duration::from_millis(250),
        };
        wg::configure(IFACE, &s.config.private_key, s.config.listen_port, &peers)
            .map_err(|e| failed("configure the interface", e))?;
        let index = wg::index(&t.link.iface).ok_or("The network connection was lost")?;
        for server in peers.iter().filter_map(|p| p.endpoint) {
            if let Some(r) = server_route(*server.ip(), &t.link, index) {
                wg::add_route(&r).map_err(|e| failed("add the server's route", e))?;
                if !t.pinned.contains(&r) {
                    t.pinned.push(r);
                }
            }
        }
        // Only the box's own address: its network, if it is to go through
        // the tunnel, is in AllowedIPs, and gets its route with the others.
        let ctl = Ctl::new().map_err(|e| failed("open a socket", e))?;
        ctl.set_addr(IFACE, s.config.address.address, Ipv4Addr::BROADCAST)
            .and_then(|()| ctl.set_up(IFACE))
            .map_err(|e| failed("bring the interface up", e))?;
        Ok(t)
    }

    /// The server answers: send traffic through it.
    fn use_it(&mut self, c: &Config, shared: &Shared) -> std::io::Result<()> {
        let index = wg::index(IFACE).ok_or(std::io::ErrorKind::NotFound)?;
        for to in c.routes() {
            wg::add_route(&wg::Route {
                to,
                index,
                gateway: None,
                metric: METRIC,
            })?;
        }
        shared.lock().unwrap().set_vpn_dns(c.dns.clone(), false);
        self.in_use = true;
        Ok(())
    }

    fn close(self, barrier: Barrier, shared: &Shared) {
        shared.lock().unwrap().set_vpn_dns(vec![], barrier.all);
        // Drop does the rest.
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Err(e) = wg::delete(IFACE) {
            log::warn!("vpn: can't delete {IFACE}: {e}");
        }
        for r in &self.pinned {
            // Gone already if its link is.
            let _ = wg::del_route(r);
        }
    }
}

fn resolve(host: &str, port: u16) -> Result<SocketAddrV4, String> {
    let found = (host, port).to_socket_addrs().map_err(|e| {
        log::warn!("vpn: can't resolve the server's name: {e}");
        "The VPN server's name wasn't found".to_string()
    })?;
    found
        .filter_map(|a| match a {
            std::net::SocketAddr::V4(a) => Some(a),
            _ => None,
        })
        .next()
        .ok_or_else(|| "The VPN server has no IPv4 address".into())
}

/// How long ago a handshake was; one in the future (the clock went back)
/// counts as now.
fn age(handshake: u64) -> Duration {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    now.saturating_sub(Duration::from_secs(handshake))
}

const NO_ANSWER: &str = "The VPN server doesn't answer";

/// What a look at the tunnel found.
#[derive(Debug, PartialEq, Eq)]
enum Look {
    /// The server answers; look again after this long.
    Alive(Duration),
    /// No answer yet; look again after this long.
    Waiting(Duration),
    /// No answer in time.
    Dead,
}

/// `age`: of the last handshake; `open`: how long the tunnel has been.
fn look(age: Option<Duration>, open: Duration) -> Look {
    match age {
        Some(a) if a < STALE => Look::Alive(STALE - a),
        Some(_) => Look::Dead,
        None if open < ANSWER => {
            // Quick at first (an answer takes a round trip), then slower.
            Look::Waiting((open / 2).clamp(Duration::from_millis(250), Duration::from_secs(2)))
        }
        None => Look::Dead,
    }
}

/// The last failure, until it works or something changes.
struct Failure {
    id: String,
    config: Config,
    link: Underlay,
    why: String,
    retry: Instant,
}

impl Failure {
    fn new(s: &Saved, link: &Underlay, why: String) -> Self {
        Self {
            id: s.id.clone(),
            config: s.config.clone(),
            link: link.clone(),
            why,
            retry: Instant::now() + RETRY,
        }
    }
}

/// The first run since the box started (`marker`, in /run, isn't there
/// yet): use the VPN chosen for startup, or none. A netd that is only
/// restarted leaves the one in use alone.
fn at_startup(marker: &Path, dir: &Path, store: &mut matte_settings::Store) {
    if marker.exists() {
        return;
    }
    let mark = || {
        std::fs::create_dir_all(marker.parent().unwrap_or(Path::new("/")))?;
        std::fs::write(marker, "")
    };
    if let Err(e) = mark() {
        log::warn!("vpn: {}: {e}", marker.display());
    }
    let saved = load(dir);
    let start = store.get().vpn_at_startup.clone().filter(|id| {
        saved.iter().any(|s| s.id == *id) || (id == TAILSCALE && crate::tailscale::installed())
    });
    if store.get().vpn_active != start {
        if let Err(e) = store.update(move |s| s.vpn_active = start.clone()) {
            log::error!("vpn: can't save the settings: {e}");
        }
    }
}

/// Keep the tunnel as the settings say, forever (in its own thread).
pub fn run(shared: Shared) {
    let wake = WAKE.get_or_init(Wake::new);
    let mut settings = matte_settings::Reader::watched(self::wake);
    let mut tunnel: Option<Tunnel> = None;
    let mut failed: Option<Failure> = None;
    let mut had_barrier = None;
    loop {
        let saved = load(&dir());
        let (want, kill) = wanted(settings.get(), &saved);
        // First, so that closing the tunnel below lets nothing out.
        let barrier = Barrier::set(want.filter(|_| kill).map(|w| &w.config));
        if had_barrier
            .replace(barrier.up)
            .is_some_and(|b| b != barrier.up)
        {
            log::info!("vpn: kill switch {}", if barrier.up { "on" } else { "off" });
        }
        // With it, at once; given back only below, once the tunnel is known.
        let ipv6_kept_in = want.is_some_and(|w| w.config.wants_ipv6());
        if barrier.up && ipv6_kept_in {
            set_ipv6(true, &shared);
        }
        let link = underlay(&shared.lock().unwrap().status.interfaces);

        // Not this one any more, or changed, or not over this link.
        let keep = |id: &str, c: &Config, l: &Underlay| {
            want.is_some_and(|w| w.id == id && w.config == *c)
                && link.as_ref().is_some_and(|x| x == l)
        };
        if let Some(t) = tunnel.take_if(|t| !keep(&t.id, &t.config, &t.link)) {
            log::info!("vpn: {} closed", t.id);
            t.close(barrier, &shared);
        }
        if !tunnel.as_ref().is_some_and(|t| t.in_use) {
            shared.lock().unwrap().set_vpn_dns(vec![], barrier.all);
        }
        if failed
            .as_ref()
            .is_some_and(|f| !keep(&f.id, &f.config, &f.link))
        {
            failed = None;
        }

        let mut state = VpnState::Off;
        let mut next = None;
        if let Some(w) = want {
            state = match &link {
                None => VpnState::NoNetwork,
                Some(link) => {
                    let due = failed.as_ref().is_none_or(|f| Instant::now() >= f.retry);
                    if tunnel.is_none() && due {
                        if failed.is_none() {
                            publish(&shared, &saved, Some(w), barrier, VpnState::Connecting);
                        }
                        match Tunnel::open(w, link.clone(), barrier, &shared) {
                            Ok(t) => {
                                log::info!("vpn: {} connecting over {}", w.id, link.iface);
                                tunnel = Some(t);
                            }
                            Err(e) => {
                                log::warn!("vpn: {}: {e}", w.id);
                                failed = Some(Failure::new(w, link, e));
                            }
                        }
                    }
                    if let Some(mut t) = tunnel.take() {
                        let stats = wg::stats(IFACE).unwrap_or_else(|e| {
                            log::warn!("vpn: can't read the tunnel's state: {e}");
                            Default::default()
                        });
                        let mut seen = look(stats.handshake.map(age), t.started.elapsed());
                        if matches!(seen, Look::Alive(_)) && !t.in_use {
                            match t.use_it(&w.config, &shared) {
                                Ok(()) => log::info!("vpn: {} connected", w.id),
                                Err(e) => {
                                    log::error!("vpn: can't add its routes: {e}");
                                    seen = Look::Dead;
                                }
                            }
                        }
                        match seen {
                            Look::Alive(d) => {
                                failed = None;
                                t.next_look = Instant::now() + d;
                                tunnel = Some(t);
                            }
                            Look::Waiting(d) => {
                                t.next_look = Instant::now() + d;
                                tunnel = Some(t);
                            }
                            Look::Dead => {
                                log::warn!("vpn: {}: no answer from the server", w.id);
                                t.close(barrier, &shared);
                                failed = Some(Failure::new(w, link, NO_ANSWER.into()));
                            }
                        }
                    }
                    match (&tunnel, &failed) {
                        (Some(t), _) if t.in_use => VpnState::Connected,
                        // Trying again: what went wrong stays on screen.
                        (_, Some(f)) => VpnState::Failed {
                            message: f.why.clone(),
                        },
                        _ => VpnState::Connecting,
                    }
                }
            };
            next = match (&tunnel, &failed) {
                (Some(t), _) => Some(t.next_look),
                (None, Some(f)) => Some(f.retry),
                _ => None,
            };
        }
        let in_use = barrier.up || tunnel.as_ref().is_some_and(|t| t.in_use);
        set_ipv6(in_use && ipv6_kept_in, &shared);
        publish(&shared, &saved, want, barrier, state);
        wake.wait(next);
    }
}

fn publish(
    shared: &Shared,
    saved: &[Saved],
    active: Option<&Saved>,
    barrier: Barrier,
    state: VpnState,
) {
    let blocked = match barrier {
        Barrier { up: false, .. } => VpnBlocked::Nothing,
        _ if state == VpnState::Connected => VpnBlocked::Nothing,
        Barrier { all: true, .. } => VpnBlocked::Internet,
        _ => VpnBlocked::Networks,
    };
    shared.lock().unwrap().set_vpn(VpnStatus {
        profiles: saved.iter().map(profile).collect(),
        active: active.map(|a| a.id.clone()),
        state,
        kill_switch: barrier.up,
        blocked,
        // Its own part: State::set_vpn adds it.
        tailscale: Default::default(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::UdpSocket;
    use std::os::fd::AsRawFd;

    const CONF: &str = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\nAddress = 10.0.0.2/24\n[Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\nEndpoint = 1.2.3.4:51820\nAllowedIPs = 10.0.0.0/24\n";

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("matte-vpn-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn saved_privately_listed_by_name_and_removed() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("files");
        let b = save(&d, "b\nPostUp = x", CONF).unwrap();
        let a = save(&d, "A", CONF).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&d), 0o700);
        assert_eq!(mode(&d.join(format!("{a}.conf"))), 0o600);
        let l = load(&d);
        assert_eq!([&l[0].id, &l[1].id], [&a, &b]);
        assert_eq!(l[1].name, "b PostUp = x");
        assert!(l[1].config.notes.is_empty(), "the name is only a name");
        // What is published has no secret.
        assert!(!format!("{:?}", profile(&l[0])).contains("yAnz5TF"));
        assert!(save(&d, "bad", "[Interface]").is_err());
        // Changed in place: same id, still private, the key kept.
        let c = VpnChanges {
            name: Some("Z".into()),
            endpoint: Some("5.6.7.8:1".into()),
            ..Default::default()
        };
        change(&d, &a, c).unwrap();
        assert_eq!(mode(&d.join(format!("{a}.conf"))), 0o600);
        let l2 = load(&d);
        assert_eq!((l2[1].id.as_str(), l2[1].name.as_str()), (a.as_str(), "Z"));
        assert_eq!(profile(&l2[1]).endpoint, "5.6.7.8:1");
        assert_eq!(l2[1].config.private_key, l[0].config.private_key);
        // One that couldn't work leaves the file as it was.
        let c = VpnChanges {
            address: Some("nowhere".into()),
            ..Default::default()
        };
        assert!(change(&d, &a, c.clone()).is_err());
        assert_eq!(load(&d)[1].config, l2[1].config);
        assert!(change(&d, "00000000", c.clone()).is_err());
        assert!(change(&d, "../x", c).is_err());
        assert!(remove(&d, "../../etc").is_err());
        remove(&d, &a).unwrap();
        assert_eq!(load(&d).len(), 1);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_box_starts_with_the_vpn_chosen_for_it() {
        let d = tmp("startup");
        let (a, b) = (save(&d, "a", CONF).unwrap(), save(&d, "b", CONF).unwrap());
        let marker = d.join("run/vpn-started");
        let mut store = matte_settings::Store::open_at(d.join("settings.toml"));
        let mut boot = |active: Option<&String>, start: Option<&String>, first: bool| {
            let (active, start) = (active.cloned(), start.cloned());
            store
                .update(move |s| {
                    s.vpn_active = active.clone();
                    s.vpn_at_startup = start.clone();
                })
                .unwrap();
            if first {
                let _ = std::fs::remove_file(&marker);
            }
            at_startup(&marker, &d, &mut store);
            store.get().vpn_active.clone()
        };
        assert_eq!(boot(None, Some(&a), true), Some(a.clone()), "it was off");
        assert_eq!(boot(Some(&b), Some(&a), true), Some(a.clone()));
        assert_eq!(boot(Some(&b), None, true), None, "none is chosen");
        assert_eq!(boot(Some(&b), Some(&"00000000".into()), true), None);
        // netd restarted, not the box: what is in use stays.
        assert_eq!(boot(Some(&b), Some(&a), false), Some(b.clone()));
        assert_eq!(boot(None, Some(&a), false), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn iface(name: &str, kind: LinkKind, state: LinkState, address: &str) -> Interface {
        Interface {
            name: name.into(),
            kind,
            mac: String::new(),
            state,
            ipv4: Some(Ipv4Config {
                address: address.into(),
                prefix_len: 24,
                gateway: Some("192.168.1.1".into()),
                dns: vec![],
                lease_secs: 0,
            }),
            ipv6_dns: vec![],
            manual_dns: vec![],
        }
    }

    #[test]
    fn goes_over_ethernet_then_wifi() {
        let wifi = iface("wlan0", LinkKind::Wifi, LinkState::Connected, "192.168.1.3");
        let eth = |s| iface("eth0", LinkKind::Ethernet, s, "192.168.1.2");
        let on = |l: &[Interface]| underlay(l).map(|u| u.iface);
        assert_eq!(
            on(&[wifi.clone(), eth(LinkState::Connected)]).as_deref(),
            Some("eth0")
        );
        assert_eq!(
            on(&[wifi, eth(LinkState::NoCarrier)]).as_deref(),
            Some("wlan0")
        );
        assert_eq!(on(&[eth(LinkState::Configuring)]), None);
    }

    #[test]
    fn the_server_is_reached_outside_the_tunnel() {
        let link = underlay(&[iface(
            "eth0",
            LinkKind::Ethernet,
            LinkState::Connected,
            "192.168.1.2",
        )])
        .unwrap();
        let gw = |ip: [u8; 4]| server_route(ip.into(), &link, 2).map(|r| r.gateway);
        assert_eq!(gw([1, 2, 3, 4]), Some(Some([192, 168, 1, 1].into())));
        assert_eq!(gw([192, 168, 1, 9]), Some(None), "on the local network");
        assert_eq!(gw([127, 0, 0, 1]), None);
    }

    #[test]
    fn when_to_look_and_when_to_give_up() {
        let s = Duration::from_secs;
        assert_eq!(look(None, s(0)), Look::Waiting(Duration::from_millis(250)));
        assert_eq!(look(None, s(10)), Look::Waiting(s(2)));
        assert_eq!(look(None, ANSWER), Look::Dead);
        assert_eq!(look(Some(s(20)), s(500)), Look::Alive(s(180)));
        assert_eq!(look(Some(STALE), s(500)), Look::Dead);
    }

    /// A real tunnel, with data through it: needs a network namespace, so
    /// it is run by tools/vpn-test.sh, which also runs the server.
    #[test]
    #[ignore = "run by tools/vpn-test.sh"]
    fn real_tunnel() {
        let env = |k: &str| std::env::var(k).expect(k);
        let ping = |ip: &str| {
            std::process::Command::new("ping")
                .args(["-c1", "-W2", ip])
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        let resolv = || std::fs::read_to_string(crate::RESOLV).unwrap_or_default();
        let shared = Shared::default();
        let id = save(&dir(), "Test", &env("VPN_CONF")).unwrap();
        {
            let mut s = shared.lock().unwrap();
            let mut i = iface(
                "box0",
                LinkKind::Ethernet,
                LinkState::Connected,
                "192.168.50.2",
            );
            i.ipv4.as_mut().unwrap().gateway = Some("192.168.50.1".into());
            s.set_iface(i);
            s.set_dns(
                "box0",
                LinkKind::Ethernet,
                Some(vec![[192, 168, 50, 1].into()]),
            );
        }
        prepare(&shared);
        let runner = shared.clone();
        std::thread::spawn(move || run(runner));
        let wait = |what: &str, f: &dyn Fn(&VpnStatus) -> bool| {
            let end = Instant::now() + Duration::from_secs(30);
            loop {
                let v = shared.lock().unwrap().status.vpn.clone();
                if v.as_ref().is_some_and(f) {
                    return;
                }
                assert!(Instant::now() < end, "{what}: {v:?}");
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let set = |v: Option<String>| {
            matte_settings::Store::open()
                .update(move |s| s.vpn_active = v.clone())
                .unwrap()
        };
        wait("listed, off", &|v| {
            v.profiles.len() == 1 && v.state == VpnState::Off
        });
        assert!(!ping("10.9.0.1"), "nothing goes through before it is on");
        set(Some(id.clone()));
        wait("connected", &|v| v.state == VpnState::Connected);
        let read = || match stats(&shared) {
            NetResponse::VpnStats(s) => s,
            r => panic!("{r:?}"),
        };
        let before = read();
        assert!(ping("10.9.0.1"), "the server, through the tunnel");
        let after = read();
        assert!(
            after.received >= before.received + 84,
            "{before:?} {after:?}"
        );
        assert!(after.sent >= before.sent + 84, "{before:?} {after:?}");
        assert_eq!(after.server, "198.51.100.1:51820");
        assert!(after.handshake_secs < 30 && after.connected_secs < 30);
        assert!(ping("203.0.113.9"), "everything goes through (0.0.0.0/0)");
        assert!(ping("192.168.50.1"), "the local network, directly");
        assert_eq!(
            resolv(),
            "nameserver 10.9.0.1\noptions timeout:2 attempts:2\n"
        );
        // A new name changes nothing to the tunnel; a new server makes it
        // again, and so does going back to the right one.
        let edit = |c: VpnChanges| {
            change(&dir(), &id, c).unwrap();
            wake();
        };
        let index = wg::index(IFACE);
        edit(VpnChanges {
            name: Some("Renamed".into()),
            ..Default::default()
        });
        wait("renamed", &|v| v.profiles[0].name == "Renamed");
        assert_eq!(wg::index(IFACE), index, "the same tunnel");
        let server = |port: u16| VpnChanges {
            endpoint: Some(format!("198.51.100.1:{port}")),
            ..Default::default()
        };
        edit(server(51999));
        wait("the old tunnel closed", &|v| {
            v.state == VpnState::Connecting
        });
        assert!(!ping("10.9.0.1"));
        edit(server(51820));
        wait("connected with the right server", &|v| {
            v.state == VpnState::Connected
        });
        assert!(ping("10.9.0.1"), "its keys were kept");
        set(None);
        wait("off", &|v| v.state == VpnState::Off);
        assert!(matches!(stats(&shared), NetResponse::Error { .. }));
        assert!(wg::index(IFACE).is_none());
        assert!(!ping("10.9.0.1"));
        assert_eq!(
            resolv(),
            "nameserver 192.168.50.1\noptions timeout:2 attempts:2\n"
        );
        // The link goes away and comes back.
        set(Some(id.clone()));
        wait("connected again", &|v| v.state == VpnState::Connected);
        shared.lock().unwrap().remove_iface("box0");
        wait("no network", &|v| v.state == VpnState::NoNetwork);
        assert!(wg::index(IFACE).is_none());
        // Removing the one in use closes it.
        assert_eq!(remove(&dir(), &id), Ok(()));
        wake();
        wait("removed", &|v| {
            v.profiles.is_empty() && v.state == VpnState::Off
        });
        // A server that doesn't answer: said, and the box not cut off.
        let dead = env("VPN_CONF").replace(":51820", ":51999");
        let id = save(&dir(), "Dead", &dead).unwrap();
        let mut i = iface(
            "box0",
            LinkKind::Ethernet,
            LinkState::Connected,
            "192.168.50.2",
        );
        i.ipv4.as_mut().unwrap().gateway = Some("192.168.50.1".into());
        shared.lock().unwrap().set_iface(i);
        set(Some(id));
        wait("no answer", &|v| {
            v.state
                == VpnState::Failed {
                    message: NO_ANSWER.into(),
                }
        });
        assert!(ping("198.51.100.1"), "still reached directly");
        assert_eq!(
            resolv(),
            "nameserver 192.168.50.1\noptions timeout:2 attempts:2\n"
        );
    }

    /// What leaves box0 that the kill switch should have kept in: packets
    /// to anything but the server and the local network (IPv6's included),
    /// and DNS requests.
    #[derive(Default)]
    struct Leaks {
        direct: std::sync::atomic::AtomicUsize,
        names: std::sync::atomic::AtomicUsize,
        /// Of `direct`, over IPv6; counted on its own.
        ipv6: std::sync::atomic::AtomicUsize,
    }

    impl Leaks {
        fn take(&self) -> (usize, usize) {
            use std::sync::atomic::Ordering::SeqCst;
            (self.direct.swap(0, SeqCst), self.names.swap(0, SeqCst))
        }

        fn take_ipv6(&self) -> usize {
            self.ipv6.swap(0, std::sync::atomic::Ordering::SeqCst)
        }

        /// Watch every packet box0 sends, from now on.
        fn watch() -> std::sync::Arc<Self> {
            use std::sync::atomic::Ordering::SeqCst;
            let all = (libc::ETH_P_ALL as u16).to_be();
            let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_RAW, all as i32) };
            assert!(fd >= 0, "{}", std::io::Error::last_os_error());
            let leaks = std::sync::Arc::new(Self::default());
            let out = leaks.clone();
            std::thread::spawn(move || loop {
                let mut b = [0u8; 2048];
                let mut from: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
                let mut len = std::mem::size_of_val(&from) as u32;
                let n = unsafe {
                    let from = &mut from as *mut _ as *mut libc::sockaddr;
                    libc::recvfrom(fd, b.as_mut_ptr().cast(), b.len(), 0, from, &mut len)
                };
                // Over Ethernet, sent by us, not on wg0 or lo.
                let sent = from.sll_pkttype == libc::PACKET_OUTGOING;
                let box0 = Some(from.sll_ifindex as u32) == wg::index("box0");
                if !sent || !box0 {
                    continue;
                }
                // IPv6 beyond the link (not neighbour discovery).
                if n >= 54 && b[12..14] == [0x86, 0xdd] {
                    let to = std::net::Ipv6Addr::from(<[u8; 16]>::try_from(&b[38..54]).unwrap());
                    if !to.is_multicast() && !to.is_unicast_link_local() {
                        out.ipv6.fetch_add(1, SeqCst);
                        out.direct.fetch_add(1, SeqCst);
                    }
                    continue;
                }
                if n < 38 || b[12..14] != [8, 0] {
                    continue;
                }
                let to = Ipv4Addr::new(b[30], b[31], b[32], b[33]);
                let local = to.octets()[..3] == [192, 168, 50];
                if b[23] == 17 && b[36..38] == 53u16.to_be_bytes() {
                    out.names.fetch_add(1, SeqCst);
                } else if !local && !to.is_multicast() && to != Ipv4Addr::new(198, 51, 100, 1) {
                    out.direct.fetch_add(1, SeqCst);
                }
            });
            leaks
        }
    }

    /// The kill switch: an app sends to the internet all along, and every
    /// packet that leaves the box is looked at. Run by tools/vpn-test.sh;
    /// about 5 minutes (a server that vanishes takes 200 s to be missed).
    #[test]
    #[ignore = "run by tools/vpn-test.sh"]
    fn kill_switch() {
        let sh = |cmd: &str| {
            let r = std::process::Command::new("sh").args(["-c", cmd]).status();
            assert!(r.unwrap().success(), "{cmd}");
        };
        let server = std::env::var("VPN_SERVER_PID").unwrap();
        let server = |cmd: &str| sh(&format!("nsenter -t {server} -n {cmd}"));
        let conf = std::env::var("VPN_CONF").unwrap();
        let shared = Shared::default();
        let link = |up: bool| {
            if !up {
                let mut s = shared.lock().unwrap();
                s.remove_iface("box0");
                s.set_dns("box0", LinkKind::Ethernet, None);
                return;
            }
            let mut i = iface(
                "box0",
                LinkKind::Ethernet,
                LinkState::Connected,
                "192.168.50.2",
            );
            i.ipv4.as_mut().unwrap().gateway = Some("192.168.50.1".into());
            let mut s = shared.lock().unwrap();
            s.set_dns(
                "box0",
                LinkKind::Ethernet,
                Some(vec![[192, 168, 50, 1].into()]),
            );
            s.set_iface(i);
        };
        let wait = |what: &str, secs: u64, f: &dyn Fn(&VpnStatus) -> bool| {
            let end = Instant::now() + Duration::from_secs(secs);
            loop {
                let v = shared.lock().unwrap().status.vpn.clone();
                if v.as_ref().is_some_and(f) {
                    return;
                }
                assert!(Instant::now() < end, "{what}: {v:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let connected = |v: &VpnStatus| v.state == VpnState::Connected;
        let failed = |v: &VpnStatus| matches!(v.state, VpnState::Failed { .. });
        let pause = || std::thread::sleep(Duration::from_secs(1));
        let set = |f: fn(&mut matte_settings::Settings, String), id: &str| {
            let id = id.to_string();
            let r = matte_settings::Store::open().update(move |s| f(s, id.clone()));
            r.unwrap()
        };

        // The box is off: no address yet. It starts with this VPN.
        sh("ip route del default; ip addr flush dev box0");
        let id = save(&dir(), "Test", &conf).unwrap();
        set(
            |s, id| {
                s.vpn_at_startup = Some(id.clone());
                s.vpn_kill_switch = vec![id];
            },
            &id,
        );
        let leaks = Leaks::watch();
        std::thread::spawn(|| {
            let s = UdpSocket::bind("0.0.0.0:0").unwrap();
            let s6 = UdpSocket::bind("[::]:0").unwrap();
            loop {
                let _ = s.send_to(b"app", "192.0.2.80:9");
                let _ = s6.send_to(b"app", "[2001:db8:ff::80]:9");
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        // IPv6 comes back by itself: addresses, routes and DNS servers.
        let ipv6_back = |what: &str| {
            let end = Instant::now() + Duration::from_secs(20);
            leaks.take_ipv6();
            while leaks.take_ipv6() == 0 {
                assert!(Instant::now() < end, "{what}: no IPv6");
                std::thread::sleep(Duration::from_millis(100));
            }
            let resolv = || std::fs::read_to_string(crate::RESOLV).unwrap_or_default();
            while !resolv().contains("nameserver 2001:db8:50::53") {
                assert!(Instant::now() < end, "{what}: {}", resolv());
                std::thread::sleep(Duration::from_millis(100));
            }
        };

        // Startup: the network comes before the tunnel, and nothing leaves.
        prepare(&shared);
        let plug = "ip addr add 192.168.50.2/24 dev box0 && ip route add default via 192.168.50.1 metric 100";
        sh(plug);
        link(true);
        // The network has IPv6 too: its router, in the server's namespace,
        // gives addresses, a route and a DNS server (SLAAC, RDNSS).
        let router = std::env::var("VPN_SERVER_PID").unwrap();
        std::thread::spawn(move || {
            let ns = std::fs::File::open(format!("/proc/{router}/ns/net")).unwrap();
            let r = unsafe { libc::setns(ns.as_raw_fd(), libc::CLONE_NEWNET) };
            assert_eq!(r, 0, "{}", std::io::Error::last_os_error());
            crate::ra::advertise(
                "srv0",
                "2001:db8:50::".parse().unwrap(),
                "2001:db8:50::53".parse().unwrap(),
            )
        });
        let ra = shared.clone();
        std::thread::spawn(move || crate::ra::run(ra));
        pause();
        assert_eq!(leaks.take(), (0, 0), "at startup");
        let lookup = || ("app.example", 80).to_socket_addrs().is_ok();
        assert!(!lookup());
        assert_eq!(leaks.take(), (0, 0), "no name either");
        let runner = shared.clone();
        std::thread::spawn(move || run(runner));
        // The time is asked for all along too, and never past the barrier.
        let clock = shared.clone();
        std::thread::spawn(move || crate::sntp::run(clock));
        wait("connected", 30, &connected);
        pause();
        assert_eq!(leaks.take(), (0, 0), "connecting");
        sh("ping -c1 -W2 203.0.113.9 >/dev/null");

        // The cable is pulled, and plugged back.
        sh("ip link set box0 down");
        link(false);
        wait("no network", 10, &|v| v.state == VpnState::NoNetwork);
        sh("ip link set box0 up && ip route add default via 192.168.50.1 metric 100");
        link(true);
        wait("connected again", 40, &connected);
        pause();
        assert_eq!(leaks.take(), (0, 0), "cable");

        // netd is restarted: the next one finds the barrier, and the tunnel
        // of the one before goes.
        prepare(&Shared::default());
        pause();
        assert_eq!(leaks.take(), (0, 0), "netd restarted");
        wake();
        wait("missed", 40, &|v| !connected(v));
        wait("made again", 60, &connected);
        assert_eq!(leaks.take(), (0, 0), "made again");

        // The server vanishes: blocked, but not the local network.
        server("ip link set wgs down");
        wait("the server is missed", 260, &failed);
        wait("blocked", 1, &|v| v.blocked == VpnBlocked::Internet);
        pause();
        assert!(!lookup());
        assert_eq!(leaks.take(), (0, 0), "server gone");
        sh("ping -c1 -W2 192.168.50.1 >/dev/null");
        server("ip link set wgs up");
        wait("back by itself", 70, &connected);
        wait("unblocked", 1, &|v| v.blocked == VpnBlocked::Nothing);
        assert_eq!(leaks.take(), (0, 0), "server back");

        // A server with a name: only its resolution gets out.
        let named = VpnChanges {
            endpoint: Some("vpn.example:51820".into()),
            ..Default::default()
        };
        change(&dir(), &id, named).unwrap();
        wake();
        wait("no such name", 40, &failed);
        let (direct, names) = leaks.take();
        assert_eq!(direct, 0, "resolving");
        assert!(names > 0, "its name was asked");
        assert!(!lookup());
        assert_eq!(leaks.take(), (0, 0), "the window is closed again");

        // Without the kill switch, the same traffic does get out: the
        // checks above do see it.
        set(|s, _| s.vpn_kill_switch.clear(), &id);
        wait("no kill switch", 10, &|v| !v.kill_switch);
        pause();
        assert!(leaks.take().0 > 0, "directly, as chosen");
        // Not connected: IPv6 too, which the checks above see as well.
        ipv6_back("no kill switch");
        // Turned off with the kill switch on: nothing is blocked either.
        set(|s, id| s.vpn_kill_switch = vec![id], &id);
        wait("kill switch", 10, &|v| v.kill_switch);
        pause();
        leaks.take();
        pause();
        assert_eq!(leaks.take().0, 0, "on again");
        set(|s, _| s.vpn_active = None, &id);
        wait("off", 40, &|v| v.state == VpnState::Off);
        pause();
        assert!(leaks.take().0 > 0, "the VPN is off");
        ipv6_back("the VPN is off");
    }
}
