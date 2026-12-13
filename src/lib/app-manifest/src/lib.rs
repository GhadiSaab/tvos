//! The app manifest of an OCI-packaged app (decision 0035): the OCI config
//! blob, JSON, `application/vnd.matte.app.config.v1+json`.
//!
//! [`parse`] is the only way in: it refuses unknown keys at every level, a
//! blob over [`MAX_BYTES`], and any value outside the rules of the decision.
//! What it returns can be trusted to be well formed, not to be honest: the
//! `id` is only trusted once its signature is checked (decision 0036).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Media types of the artifact (decision 0035).
pub const ARTIFACT_TYPE: &str = "application/vnd.matte.app.v1";
pub const CONFIG_MEDIA_TYPE: &str = "application/vnd.matte.app.config.v1+json";
pub const PAYLOAD_MEDIA_TYPE: &str = "application/vnd.matte.app.payload.v1.tar+zstd";
/// An optional second layer: the app's tile on Home, a 16:9 PNG. Signed
/// with the rest (the OCI manifest names its digest), readable without
/// mounting the payload.
pub const BANNER_MEDIA_TYPE: &str = "application/vnd.matte.app.banner.v1+png";
/// The largest banner accepted.
pub const MAX_BANNER_BYTES: u64 = 1024 * 1024;

/// The largest manifest accepted.
pub const MAX_BYTES: usize = 64 * 1024;

/// The schema version this crate reads.
pub const SCHEMA_VERSION: u32 = 1;

/// The APIs a box serves, and the highest version of each.
pub const SERVED_APIS: &[(&str, u32)] = &[
    ("ui", 1),
    ("lifecycle", 1),
    ("storage", 1),
    ("player", 1),
    ("content", 1),
    ("notify", 1),
    ("music", 1),
    ("audio", 1),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub id: String,
    pub version: String,
    pub name: String,
    pub entrypoint: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub arch: Arch,
    pub min_api: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<Permission>,
    pub limits: Limits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mono: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handles: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    /// The architecture this program was built for.
    pub fn this() -> Option<Arch> {
        match std::env::consts::ARCH {
            "x86_64" => Some(Arch::X86_64),
            "aarch64" => Some(Arch::Aarch64),
            _ => None,
        }
    }
}

/// The closed list of permissions (decision 0035). An unknown string fails
/// to parse: nothing is ever ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Permission {
    /// Every app has it; accepted so the plan's example still parses.
    #[serde(rename = "ui")]
    Ui,
    #[serde(rename = "lifecycle")]
    Lifecycle,
    #[serde(rename = "storage.shared.media:ro")]
    SharedMediaRead,
    #[serde(rename = "storage.shared.media:rw")]
    SharedMediaWrite,
    #[serde(rename = "network")]
    Network,
    /// Ask the system to install, update and uninstall apps (decision
    /// 0060): an app store. The `apps` socket.
    #[serde(rename = "apps.install")]
    InstallApps,
    #[serde(rename = "gpu")]
    Gpu,
}

impl Permission {
    /// As the manifest writes it.
    pub fn name(self) -> &'static str {
        match self {
            Permission::Ui => "ui",
            Permission::Lifecycle => "lifecycle",
            Permission::SharedMediaRead => "storage.shared.media:ro",
            Permission::SharedMediaWrite => "storage.shared.media:rw",
            Permission::Network => "network",
            Permission::InstallApps => "apps.install",
            Permission::Gpu => "gpu",
        }
    }

    /// Every app has it: not worth showing a viewer.
    pub fn implicit(self) -> bool {
        matches!(self, Permission::Ui | Permission::Lifecycle)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub memory_mib: u32,
    pub pids: u32,
}

/// Which system API sockets an app gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Api {
    Ui,
    Lifecycle,
    Storage,
    Player,
    Content,
    Notify,
    /// `org.matte.apps.v1`, with the `apps.install` permission (decision
    /// 0060). Served by appd itself.
    Apps,
    Music,
    Audio,
}

impl Api {
    pub fn name(self) -> &'static str {
        match self {
            Api::Ui => "ui",
            Api::Lifecycle => "lifecycle",
            Api::Storage => "storage",
            Api::Player => "player",
            Api::Content => "content",
            Api::Notify => "notify",
            Api::Apps => "apps",
            Api::Music => "music",
            Api::Audio => "audio",
        }
    }

    /// Served by the shell (the rest by their own service, or appd).
    pub fn shells(self) -> bool {
        !matches!(self, Api::Storage | Api::Apps)
    }
}

/// What the storage API lets an app do with shared locations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    None,
    Read,
    ReadWrite,
}

impl Manifest {
    pub fn has(&self, p: Permission) -> bool {
        self.permissions.contains(&p)
    }

    pub fn network(&self) -> bool {
        self.has(Permission::Network)
    }

    pub fn gpu(&self) -> bool {
        self.has(Permission::Gpu)
    }

    /// The access to the viewer's drives.
    pub fn media_access(&self) -> Access {
        if self.has(Permission::SharedMediaWrite) {
            Access::ReadWrite
        } else if self.has(Permission::SharedMediaRead) {
            Access::Read
        } else {
            Access::None
        }
    }

    /// The API sockets the app gets: `ui` and `lifecycle` always, `storage`
    /// with a shared-storage permission, `player`, `content`, `notify`
    /// (decision 0040), `music` (0061) and `audio` (0041) when `min_api`
    /// names them, `apps` with `apps.install` (decision 0060).
    pub fn apis(&self) -> Vec<Api> {
        let mut v = vec![Api::Ui, Api::Lifecycle];
        if self.media_access() != Access::None {
            v.push(Api::Storage);
        }
        for a in [
            Api::Player,
            Api::Content,
            Api::Notify,
            Api::Music,
            Api::Audio,
        ] {
            if self.min_api.contains_key(a.name()) {
                v.push(a);
            }
        }
        if self.has(Permission::InstallApps) {
            v.push(Api::Apps);
        }
        v
    }

    /// The version as numbers, for comparing updates.
    pub fn version_numbers(&self) -> (u64, u64, u64) {
        parse_version(&self.version).unwrap_or((0, 0, 0))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    TooLarge(usize),
    Json(String),
    SchemaVersion(u32),
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::TooLarge(n) => write!(f, "the manifest is {n} bytes, more than {MAX_BYTES}"),
            Error::Json(e) => write!(f, "the manifest can't be read: {e}"),
            Error::SchemaVersion(v) => write!(
                f,
                "the manifest is schema version {v}; this system reads {SCHEMA_VERSION}"
            ),
            Error::Invalid(e) => write!(f, "the manifest is wrong: {e}"),
        }
    }
}

impl std::error::Error for Error {}

fn invalid(s: impl Into<String>) -> Error {
    Error::Invalid(s.into())
}

/// Parse and check a config blob.
pub fn parse(bytes: &[u8]) -> Result<Manifest, Error> {
    if bytes.len() > MAX_BYTES {
        return Err(Error::TooLarge(bytes.len()));
    }
    // The version first, so a newer manifest says so instead of failing on
    // a key this version doesn't know.
    #[derive(Deserialize)]
    struct Head {
        #[serde(rename = "schemaVersion")]
        schema_version: u32,
    }
    let head: Head = serde_json::from_slice(bytes).map_err(|e| Error::Json(e.to_string()))?;
    if head.schema_version != SCHEMA_VERSION {
        return Err(Error::SchemaVersion(head.schema_version));
    }
    let m: Manifest = serde_json::from_slice(bytes).map_err(|e| Error::Json(e.to_string()))?;
    validate(&m)?;
    Ok(m)
}

/// An app id: lowercase reverse domain, as `app.toml`'s (decision 0022).
pub fn valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    (3..=128).contains(&id.len())
        && parts.len() >= 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !p.starts_with('-')
                && !p.ends_with('-')
        })
}

/// `MAJOR.MINOR.PATCH`, numbers only, no leading zeros.
pub fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut it = v.split('.');
    let mut n = [0u64; 3];
    for slot in &mut n {
        let p = it.next()?;
        if p.is_empty() || p.len() > 9 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if p.len() > 1 && p.starts_with('0') {
            return None;
        }
        *slot = p.parse().ok()?;
    }
    if it.next().is_some() {
        return None;
    }
    Some((n[0], n[1], n[2]))
}

/// A path inside the payload: absolute for the entrypoint, relative for
/// pictures; never `..`, never empty components, printable ASCII without
/// spaces.
fn valid_path(p: &str, absolute: bool) -> bool {
    if p.is_empty() || p.len() > 255 || p.starts_with('/') != absolute {
        return false;
    }
    let body = p.trim_start_matches('/');
    !body.is_empty()
        && body
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
        && p.bytes().all(|b| b.is_ascii_graphic())
}

fn valid_env_name(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_uppercase() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
        && !n.starts_with("MATTE_")
        && !n.starts_with("LD_")
        && n != "PATH"
        && n != "HOME"
}

fn validate(m: &Manifest) -> Result<(), Error> {
    if !valid_id(&m.id) {
        return Err(invalid(format!(
            "`id` {:?} isn't a reverse domain name",
            m.id
        )));
    }
    if parse_version(&m.version).is_none() {
        return Err(invalid(format!(
            "`version` {:?} isn't MAJOR.MINOR.PATCH",
            m.version
        )));
    }
    let name_len = m.name.chars().count();
    if !(1..=64).contains(&name_len) || m.name.chars().any(char::is_control) {
        return Err(invalid("`name` must be 1 to 64 printable characters"));
    }
    match m.entrypoint.first() {
        None => return Err(invalid("`entrypoint` is empty")),
        Some(p) if !valid_path(p, true) => {
            return Err(invalid(format!(
                "`entrypoint` {p:?} isn't an absolute path in the app"
            )))
        }
        _ => {}
    }
    if m.entrypoint.len() > 64
        || m.entrypoint
            .iter()
            .any(|a| a.len() > 4096 || a.contains('\0'))
    {
        return Err(invalid("`entrypoint` has too many or too long arguments"));
    }
    if m.env.len() > 64 {
        return Err(invalid("`env` has more than 64 variables"));
    }
    for (k, v) in &m.env {
        if !valid_env_name(k) {
            return Err(invalid(format!("`env` can't set {k:?}")));
        }
        if v.len() > 4096 || v.contains('\0') {
            return Err(invalid(format!("`env` {k} is too long")));
        }
    }
    for (api, version) in &m.min_api {
        match SERVED_APIS.iter().find(|(n, _)| n == api) {
            None => {
                return Err(invalid(format!(
                    "`min_api` names {api:?}, which isn't an API"
                )))
            }
            Some((_, served)) if version > served || *version == 0 => {
                return Err(invalid(format!(
                    "`min_api` asks for {api} {version}; this system serves {served}"
                )))
            }
            _ => {}
        }
    }
    let mut seen = m.permissions.clone();
    seen.sort();
    seen.dedup();
    if seen.len() != m.permissions.len() {
        return Err(invalid("`permissions` lists one twice"));
    }
    if m.has(Permission::SharedMediaRead) && m.has(Permission::SharedMediaWrite) {
        return Err(invalid("`permissions` has both media:ro and media:rw"));
    }
    if !(16..=2048).contains(&m.limits.memory_mib) {
        return Err(invalid("`limits.memory_mib` must be 16 to 2048"));
    }
    if !(8..=1024).contains(&m.limits.pids) {
        return Err(invalid("`limits.pids` must be 8 to 1024"));
    }
    if let Some(c) = &m.color {
        let ok =
            c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit());
        if !ok {
            return Err(invalid("`color` must be #RRGGBB"));
        }
    }
    if let Some(mono) = &m.mono {
        if mono.chars().count() != 2 {
            return Err(invalid("`mono` must be two letters"));
        }
    }
    if m.handles.len() > 32 || m.handles.iter().any(|h| h.is_empty() || h.len() > 256) {
        return Err(invalid("`handles` has too many or bad patterns"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
