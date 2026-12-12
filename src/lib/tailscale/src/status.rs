//! What tailscaled says, read from its JSON: only what netd and Settings
//! use. Go writes an empty list or map as `null`: those read as empty.

use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::{Deserialize, Deserializer};

/// tailscaled's state (`ipn.State`). In events it is a number, in the
/// status its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    NoState,
    InUseOtherUser,
    /// Signed out, or never signed in: [`crate::Client::login`].
    NeedsLogin,
    /// Signed in, waiting for the tailnet's admin to approve the device.
    NeedsMachineAuth,
    Stopped,
    Starting,
    Running,
}

impl State {
    const ALL: [State; 7] = [
        State::NoState,
        State::InUseOtherUser,
        State::NeedsLogin,
        State::NeedsMachineAuth,
        State::Stopped,
        State::Starting,
        State::Running,
    ];

    fn name(self) -> &'static str {
        match self {
            State::NoState => "NoState",
            State::InUseOtherUser => "InUseOtherUser",
            State::NeedsLogin => "NeedsLogin",
            State::NeedsMachineAuth => "NeedsMachineAuth",
            State::Stopped => "Stopped",
            State::Starting => "Starting",
            State::Running => "Running",
        }
    }
}

impl<'de> Deserialize<'de> for State {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Number(u64),
            Name(String),
        }
        // A state this version doesn't know reads as NoState.
        Ok(match Raw::deserialize(d)? {
            Raw::Number(n) => State::ALL.get(n as usize).copied().unwrap_or_default(),
            Raw::Name(s) => State::ALL
                .into_iter()
                .find(|v| v.name() == s)
                .unwrap_or_default(),
        })
    }
}

/// `GET /localapi/v0/status`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Status {
    #[serde(default, deserialize_with = "nullable")]
    pub version: String,
    #[serde(default)]
    pub backend_state: State,
    /// Where to sign in, while [`State::NeedsLogin`]: the QR code.
    #[serde(rename = "AuthURL", default, deserialize_with = "nullable")]
    pub auth_url: String,
    /// The box's own addresses on the tailnet.
    #[serde(rename = "TailscaleIPs", default, deserialize_with = "nullable")]
    pub tailscale_ips: Vec<IpAddr>,
    #[serde(rename = "Self", default)]
    pub me: Option<Peer>,
    /// Problems, said for people. Includes, always on the box, that
    /// tailscaled couldn't set the DNS servers: netd sets them.
    #[serde(default, deserialize_with = "nullable")]
    pub health: Vec<String>,
    #[serde(default)]
    pub current_tailnet: Option<Tailnet>,
    /// The other devices, by public key.
    #[serde(default, deserialize_with = "nullable")]
    pub peer: BTreeMap<String, Peer>,
    /// Accounts, by user id (as text: JSON keys).
    #[serde(default, deserialize_with = "nullable")]
    pub user: BTreeMap<String, User>,
    #[serde(default)]
    pub client_version: Option<ClientVersion>,
}

impl Status {
    /// The account the box is signed in with.
    pub fn account(&self) -> Option<&User> {
        self.user.get(&self.me.as_ref()?.user_id.to_string())
    }

    /// The other devices, by name.
    pub fn peers(&self) -> Vec<&Peer> {
        let mut v: Vec<&Peer> = self.peer.values().collect();
        v.sort_by_key(|p| p.host_name.to_lowercase());
        v
    }
}

/// A device on the tailnet (`ipnstate.PeerStatus`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Peer {
    #[serde(rename = "ID", default, deserialize_with = "nullable")]
    pub id: String,
    #[serde(default, deserialize_with = "nullable")]
    pub host_name: String,
    /// `name.tailnet.ts.net.`, with its final dot.
    #[serde(rename = "DNSName", default, deserialize_with = "nullable")]
    pub dns_name: String,
    #[serde(rename = "OS", default, deserialize_with = "nullable")]
    pub os: String,
    #[serde(rename = "UserID", default)]
    pub user_id: i64,
    #[serde(rename = "TailscaleIPs", default, deserialize_with = "nullable")]
    pub tailscale_ips: Vec<IpAddr>,
    /// Connected to Tailscale's servers now.
    #[serde(default)]
    pub online: bool,
    /// Offers itself as an exit node, and is allowed to.
    #[serde(default)]
    pub exit_node_option: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Tailnet {
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    /// The tailnet's domain (`tail1234.ts.net`): MagicDNS names end with it.
    #[serde(rename = "MagicDNSSuffix", default, deserialize_with = "nullable")]
    pub magic_dns_suffix: String,
    #[serde(rename = "MagicDNSEnabled", default)]
    pub magic_dns_enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct User {
    #[serde(default, deserialize_with = "nullable")]
    pub login_name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub display_name: String,
}

/// What Tailscale's servers say of this version.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ClientVersion {
    #[serde(default)]
    pub running_latest: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub latest_version: String,
    #[serde(default)]
    pub urgent_security_update: bool,
}

/// One event of `watch-ipn-bus` (`ipn.Notify`): each field only when it
/// changed.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Notify {
    #[serde(default)]
    pub state: Option<State>,
    /// Where to sign in: show it (the QR code).
    #[serde(rename = "BrowseToURL", default)]
    pub browse_to_url: Option<String>,
    #[serde(default)]
    pub err_message: Option<String>,
    /// Signing in went through.
    #[serde(default, deserialize_with = "present")]
    pub login_finished: bool,
    #[serde(default)]
    pub client_version: Option<ClientVersion>,
    /// The box itself, or other devices, changed (added, removed, online or
    /// not): read the status again.
    #[serde(default, deserialize_with = "present")]
    pub self_change: bool,
    #[serde(default, deserialize_with = "present")]
    pub peers_changed: bool,
    #[serde(default, deserialize_with = "present")]
    pub peer_changed_patch: bool,
    #[serde(default, deserialize_with = "present")]
    pub peers_removed: bool,
}

impl Notify {
    /// Something the status shows changed.
    pub fn changes_status(&self) -> bool {
        self.state.is_some()
            || self.login_finished
            || self.client_version.is_some()
            || self.self_change
            || self.peers_changed
            || self.peer_changed_patch
            || self.peers_removed
    }
}

/// `null` as the type's empty value.
fn nullable<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// Whether the field is there and not `null`, whatever it holds.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Option::<serde::de::IgnoredAny>::deserialize(d)?.is_some())
}
