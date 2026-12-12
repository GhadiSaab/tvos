//! Tailscale, as netd runs it (decision 0059).
//!
//! `tailscaled`, Tailscale's own build, is downloaded the first time the
//! viewer adds Tailscale ([`install`]), and run by netd only while it is
//! the VPN in use: as its own user, with `CAP_NET_ADMIN` and `CAP_NET_RAW`
//! only ([`UID`], [`Paths::daemon_args`]). netd drives it through its local API,
//! HTTP over a Unix socket ([`Client`]), and learns what changes from its
//! events ([`Watch`]). No `tailscale` command is needed.

mod http;
pub mod install;
mod local;
mod status;
#[cfg(test)]
mod tests;

pub use local::{Client, Error, Prefs, Stopper, Watch};
pub use status::{ClientVersion, Notify, Peer, State, Status, Tailnet, User};

use std::path::{Path, PathBuf};

/// tailscaled's user (and group): below the apps' (200000 and up) and
/// appd's unpacker's (199999).
pub const UID: u32 = 199_998;
/// The interface it makes.
pub const TUN: &str = "tailscale0";

/// Where it lives, under the data and run folders (`/data` and
/// `/run/matte` on the box).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// Root's, `0755` (tailscaled's user goes through it to its state):
    /// the program, its version and its state. Removing Tailscale empties
    /// it.
    pub dir: PathBuf,
    /// [`UID`]'s, for its socket.
    pub run: PathBuf,
}

impl Paths {
    pub fn new(data: &Path, run: &Path) -> Self {
        Self {
            dir: data.join("tailscale"),
            run: run.join("tailscale"),
        }
    }

    /// The program, as [`install::install`] writes it.
    pub fn program(&self) -> PathBuf {
        self.dir.join("tailscaled")
    }

    /// Its version, written with it.
    pub fn version(&self) -> PathBuf {
        self.dir.join("version")
    }

    /// Its keys and settings, owned by [`UID`].
    pub fn state(&self) -> PathBuf {
        self.dir.join("state")
    }

    pub fn socket(&self) -> PathBuf {
        self.run.join("tailscaled.sock")
    }

    /// tailscaled's arguments. Its logs stay on the box: nothing is sent to
    /// Tailscale's log server.
    pub fn daemon_args(&self) -> Vec<String> {
        vec![
            format!("--statedir={}", self.state().display()),
            format!("--socket={}", self.socket().display()),
            format!("--tun={TUN}"),
            "--no-logs-no-support".into(),
        ]
    }
}
