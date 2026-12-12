//! Varlink for Matte's system APIs (decision 0039).
//!
//! [`wire`] is the protocol with fds and bounds, [`rpc`] requests, replies
//! and errors, and each interface module the method names and parameter
//! types, held to `api/*.varlink` by tests. Blocking, on purpose: Matte's
//! daemons are threads (decision 0020).

pub mod idl;
pub mod rpc;
pub mod wire;

pub mod appd;
pub mod apps;
pub mod audio;
pub mod content;
pub mod lifecycle;
pub mod music;
pub mod notify;
pub mod player;
pub mod service;
pub mod storage;
pub mod ui;
pub mod update;

pub use rpc::{CallError, Empty, Fault, Reply, Request};
pub use wire::{Connection, Error, Message};

/// Where the APIs are inside an app's container.
pub const APP_SOCKET_DIR: &str = "/run/matte";

/// appd's socket on the host.
pub const APPD_SOCKET: &str = "/run/matte/appd.varlink";

/// A service's control socket for `org.matte.service.v1` (appd → service).
pub fn service_socket(service: &str) -> String {
    format!("/run/matte/{service}.varlink")
}

#[cfg(test)]
mod tests;
