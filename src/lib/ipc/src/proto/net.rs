//! netd: links, Wi-Fi, VPN and the clock.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum NetRequest {
    Status,
    /// Keep the connection open and receive a `Status` after every change.
    Subscribe,
    /// Look for Wi-Fi networks now (iwd also scans by itself while
    /// disconnected).
    WifiScan,
    /// Join a network. `passphrase` for a protected network netd hasn't
    /// joined before; `None` for open or saved networks. The answer only
    /// says the attempt started; the outcome arrives in `WifiStatus`.
    WifiConnect {
        ssid: String,
        passphrase: Option<String>,
    },
    WifiDisconnect,
    /// Delete a saved network (its password) and leave it if connected.
    WifiForget {
        ssid: String,
    },
    /// Save a WireGuard configuration (a `.conf` file's text). Answered
    /// with `VpnAdded`, or an error for the viewer. Holds keys: never logged.
    VpnImport {
        name: String,
        config: String,
    },
    /// Change a saved one; its tunnel is made again if it is the one in use.
    /// May hold keys: never logged.
    VpnEdit {
        id: String,
        changes: VpnChanges,
    },
    /// What the VPN in use has carried, now. Answered with `VpnStats`, or an
    /// error while it isn't connected.
    VpnStats,
    /// Delete a saved one; its tunnel closes if it is the one in use.
    VpnRemove {
        id: String,
    },
    /// Download Tailscale, or its latest version over the one there
    /// (decision 0059). The answer only says it started; the progress and
    /// the outcome arrive in `TailscaleStatus`.
    TailscaleInstall,
    /// Sign the box out of its tailnet.
    TailscaleLogout,
    /// Sign out, and delete Tailscale from the box.
    TailscaleRemove,
}

/// What `vpn_active` holds while Tailscale is the VPN in use: never a
/// WireGuard configuration's id (8 hex digits).
pub const TAILSCALE: &str = "tailscale";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum NetResponse {
    Status(NetStatus),
    Ok,
    VpnAdded { id: String },
    VpnStats(VpnStats),
    Error { message: String },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NetStatus {
    pub interfaces: Vec<Interface>,
    /// `None` without a Wi-Fi adapter (or before iwd is up).
    #[serde(default)]
    pub wifi: Option<WifiStatus>,
    /// `None` where netd doesn't manage the network (desktop development).
    #[serde(default)]
    pub vpn: Option<VpnStatus>,
    /// `None` where netd doesn't set the clock (desktop development).
    #[serde(default)]
    pub clock: Option<ClockStatus>,
}

/// The time from the network (decision 0035).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockStatus {
    /// The server that gave it; `None` until one did.
    pub server: Option<String>,
    /// Why the last attempt failed, for the viewer.
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VpnStatus {
    /// Saved configurations, by name.
    pub profiles: Vec<VpnProfile>,
    /// The one in use (the `vpn_active` setting, as netd applied it).
    pub active: Option<String>,
    pub state: VpnState,
    /// Its kill switch is in place.
    #[serde(default)]
    pub kill_switch: bool,
    /// What that blocks now.
    #[serde(default)]
    pub blocked: VpnBlocked,
    /// Boxed: a status is sent often, and moved around more.
    #[serde(default)]
    pub tailscale: Box<TailscaleStatus>,
}

/// Tailscale (decision 0059): on the box or not, and while it is the VPN
/// in use, the tailnet as it sees it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TailscaleStatus {
    /// The version on the box; `None`: not downloaded.
    pub version: Option<String>,
    /// A download under way: the bytes received so far.
    pub download: Option<u64>,
    /// Why the last download failed, for the viewer.
    pub download_error: Option<String>,
    /// A newer version Tailscale offers.
    pub update: Option<String>,
    /// Signed out: where to sign in (shown as a QR code).
    pub login_url: Option<String>,
    /// Signed in: the account, and its tailnet.
    pub account: Option<String>,
    pub tailnet: Option<String>,
    /// The box's addresses on the tailnet.
    pub addresses: Vec<String>,
    /// The tailnet's other devices, by name.
    pub devices: Vec<TailscaleDevice>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TailscaleDevice {
    pub name: String,
    /// Its IPv4 address on the tailnet.
    pub address: String,
    pub os: String,
    pub online: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VpnBlocked {
    #[default]
    Nothing,
    /// The networks that should go through the VPN.
    Networks,
    /// Everything but the local network.
    Internet,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum VpnState {
    #[default]
    Off,
    /// No Ethernet or Wi-Fi connection to go through.
    NoNetwork,
    Connecting,
    /// The server answered, and goes on doing so.
    Connected,
    /// It doesn't work; netd goes on trying.
    Failed {
        message: String,
    },
}

/// The VPN's tunnel, since it was last made.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VpnStats {
    pub id: String,
    /// How long it has been connected.
    pub connected_secs: u64,
    /// How long ago the server last answered a handshake.
    pub handshake_secs: u64,
    /// Bytes, with WireGuard's own.
    pub received: u64,
    pub sent: u64,
    /// The server's address, its name resolved.
    pub server: String,
}

/// What to change in a saved configuration; `None`: as it is. Its keys
/// never leave netd, so they are replaced without being read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnChanges {
    pub name: Option<String>,
    pub private_key: Option<String>,
    pub address: Option<String>,
    pub public_key: Option<String>,
    pub endpoint: Option<String>,
    /// The server's own networks (`server_routes`).
    pub allowed_ips: Option<String>,
    /// Empty: none.
    pub dns: Option<String>,
    /// Empty: none.
    pub preshared_key: Option<String>,
    /// Empty for these: netd's own choice.
    pub mtu: Option<String>,
    pub listen_port: Option<String>,
    pub keepalive: Option<String>,
}

/// A saved configuration, without its secrets.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VpnProfile {
    pub id: String,
    pub name: String,
    /// The box's address in the VPN.
    pub address: String,
    /// The server's address and public key.
    pub endpoint: String,
    pub public_key: String,
    /// Whether it has a preshared key.
    #[serde(default)]
    pub preshared_key: bool,
    /// What goes through it.
    pub routes: Vec<String>,
    /// Of these, what goes to the server: the others are for further peers.
    #[serde(default)]
    pub server_routes: Vec<String>,
    pub dns: Vec<String>,
    /// `None` for these: netd's own choice.
    #[serde(default)]
    pub mtu: Option<u16>,
    #[serde(default)]
    pub listen_port: Option<u16>,
    /// The server's, in seconds.
    #[serde(default)]
    pub keepalive: Option<u16>,
    /// What the file asks for and the box doesn't do.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WifiStatus {
    /// Kernel interface name, e.g. "wlan0".
    pub device: String,
    /// The radio is on (the `wifi_enabled` setting, as netd applied it).
    #[serde(default = "yes")]
    pub enabled: bool,
    pub state: WifiState,
    pub scanning: bool,
    /// Networks in range, strongest first.
    pub networks: Vec<WifiNetwork>,
    /// The last connection attempt that failed. `seq` grows with each
    /// failure so a client can tell a new one from one it has shown.
    pub last_error: Option<WifiError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum WifiState {
    Disconnected,
    Connecting { ssid: String },
    Connected { ssid: String },
    Disconnecting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WifiSecurity {
    Open,
    /// WPA2/WPA3 Personal (password).
    Psk,
    /// WPA2/WPA3 Enterprise (802.1X): not supported by the UI yet.
    Enterprise,
    Wep,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: String,
    pub security: WifiSecurity,
    /// Signal strength in dBm (e.g. -45 strong, -80 weak).
    pub signal_dbm: i16,
    /// Saved: iwd has its password and joins it by itself.
    pub known: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WifiError {
    pub ssid: String,
    pub message: String,
    pub seq: u32,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkKind {
    Ethernet,
    Wifi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkState {
    /// Interface exists but our policy keeps it down.
    Disabled,
    /// No cable / not associated.
    NoCarrier,
    /// Carrier present, DHCP in progress.
    Configuring,
    Connected,
    /// DHCP gave up; netd retries on its own schedule.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ipv4Config {
    pub address: String,
    pub prefix_len: u8,
    pub gateway: Option<String>,
    pub dns: Vec<String>,
    pub lease_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Interface {
    pub name: String,
    pub kind: LinkKind,
    pub mac: String,
    pub state: LinkState,
    pub ipv4: Option<Ipv4Config>,
    /// DNS servers its IPv6 router announces (RFC 8106), for as long as it
    /// says: used after the DHCP server's.
    #[serde(default)]
    pub ipv6_dns: Vec<String>,
    /// The DNS servers typed for it in Settings, as netd applies them: used
    /// instead of the network's. Empty: Automatic.
    #[serde(default)]
    pub manual_dns: Vec<String>,
}
