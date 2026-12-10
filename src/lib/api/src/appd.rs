//! `org.matte.appd.v1` (api/org.matte.appd.v1.varlink).

use serde::{Deserialize, Serialize};

pub const INTERFACE: &str = "org.matte.appd.v1";

/// Where appd keeps the apps it installed, one folder per id.
pub const APPS_DIR: &str = "/data/appd/apps";
pub const INSPECT: &str = "org.matte.appd.v1.Inspect";
pub const INSTALL: &str = "org.matte.appd.v1.Install";
pub const UNINSTALL: &str = "org.matte.appd.v1.Uninstall";
pub const CLEAR_DATA: &str = "org.matte.appd.v1.ClearData";
pub const ROLLBACK: &str = "org.matte.appd.v1.Rollback";
pub const LIST: &str = "org.matte.appd.v1.List";
pub const LAUNCH: &str = "org.matte.appd.v1.Launch";
pub const READY: &str = "org.matte.appd.v1.Ready";
pub const STOP: &str = "org.matte.appd.v1.Stop";
pub const SUSPEND: &str = "org.matte.appd.v1.Suspend";
pub const RESUME: &str = "org.matte.appd.v1.Resume";
pub const EXITS: &str = "org.matte.appd.v1.Exits";
pub const CHANGES: &str = "org.matte.appd.v1.Changes";
pub const SET_REPOSITORY_KEYS: &str = "org.matte.appd.v1.SetRepositoryKeys";
pub const SET_CREDENTIAL: &str = "org.matte.appd.v1.SetCredential";
pub const REMOVE_CREDENTIAL: &str = "org.matte.appd.v1.RemoveCredential";
pub const CREDENTIALS: &str = "org.matte.appd.v1.Credentials";
pub const AUTHORIZATION: &str = "org.matte.appd.v1.Authorization";

pub const ERROR_NO_SUCH_APP: &str = "org.matte.appd.v1.NoSuchApp";
pub const ERROR_NOT_VERIFIED: &str = "org.matte.appd.v1.NotVerified";
pub const ERROR_INSTALL_FAILED: &str = "org.matte.appd.v1.InstallFailed";
pub const ERROR_RUNNING: &str = "org.matte.appd.v1.Running";
pub const ERROR_NOT_RUNNING: &str = "org.matte.appd.v1.NotRunning";
pub const ERROR_NOTHING_TO_ROLL_BACK: &str = "org.matte.appd.v1.NothingToRollBack";
pub const ERROR_UNSUPPORTED: &str = "org.matte.appd.v1.Unsupported";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Sandboxed,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub id: String,
    pub version: String,
    pub name: String,
    pub class: Class,
    pub permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub versions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    pub running: bool,
    pub frozen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inspected {
    pub manifest: String,
    pub digest: String,
    pub payload_size: i64,
    pub key_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub reference: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectReply {
    pub app: Inspected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<App>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloaded: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Id {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionReply {
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListReply {
    pub apps: Vec<App>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchReply {
    pub pid: i64,
    pub apis: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExitReply {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i64>,
    pub oom: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRepositoryKeys {
    pub repository: String,
    pub text: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetCredential {
    pub host: String,
    pub username: String,
    pub secret: String,
}

impl std::fmt::Debug for SetCredential {
    // Never the secret, in logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SetCredential({}, {}, ***)", self.host, self.username)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub host: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub host: String,
    pub username: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialsReply {
    pub hosts: Vec<Credential>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Url {
    pub url: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorizationReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
}

impl std::fmt::Debug for AuthorizationReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AuthorizationReply({})",
            if self.header.is_some() { "***" } else { "none" }
        )
    }
}

/// One call to appd on [`crate::APPD_SOCKET`], on its own connection (the
/// shell, the App Store and Settings). For calls with progress or streams,
/// use [`crate::rpc`] on a [`crate::Connection`].
pub fn call<P: Serialize, R: serde::de::DeserializeOwned>(
    method: &str,
    parameters: &P,
) -> Result<R, crate::CallError> {
    let mut c = crate::Connection::connect(std::path::Path::new(crate::APPD_SOCKET))?;
    crate::rpc::call(&mut c, method, parameters, &[]).map(|r| r.parameters)
}

/// What an appd error says, for a viewer: the reason it carries when it
/// has one, else its name's last part.
pub fn reason(e: &crate::CallError) -> String {
    match e {
        crate::CallError::Remote(f) => f
            .parameters
            .get("reason")
            .and_then(|r| r.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| f.error.rsplit('.').next().unwrap_or(&f.error).to_string()),
        crate::CallError::Wire(_) => "the app service isn't running".into(),
        e => e.to_string(),
    }
}
