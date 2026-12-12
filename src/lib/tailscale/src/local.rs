//! tailscaled's local API: HTTP over its Unix socket.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;

use crate::http::{self, Body};
use crate::status::{Notify, Status};

/// How long one request may take (events have no limit).
const TIMEOUT: Duration = Duration::from_secs(10);
/// The largest answer read: a status with a few hundred devices.
const MAX_BODY: u64 = 16 * 1024 * 1024;
/// What `watch` asks for (`ipn.NotifyWatchOpt`): the state now
/// (`NotifyInitialState`, 1 << 1), Tailscale's word on this version
/// (`NotifyInitialClientVersion`, 1 << 11), and the devices' changes
/// (`NotifyPeerChanges`, 1 << 12).
const WATCH_MASK: u32 = (1 << 1) | (1 << 11) | (1 << 12);

#[derive(Debug)]
pub enum Error {
    /// No tailscaled listening: not started yet, or gone.
    NotRunning,
    Io(io::Error),
    /// It refused the request: its status and what it said.
    Refused {
        status: u16,
        message: String,
    },
    /// An answer that isn't what it should be.
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotRunning => f.write_str("tailscaled isn't running"),
            Error::Io(e) => write!(f, "tailscaled: {e}"),
            Error::Refused { status, message } => write!(f, "tailscaled ({status}): {message}"),
            Error::Invalid(e) => write!(f, "tailscaled's answer: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

/// tailscaled's settings, as netd sets them (`ipn.Prefs`): all of them at
/// once. What isn't here is Tailscale's default.
#[derive(Clone, Debug, Serialize)]
pub struct Prefs {
    /// Empty: Tailscale's own servers.
    #[serde(rename = "ControlURL", skip_serializing_if = "String::is_empty")]
    pub control_url: String,
    #[serde(rename = "WantRunning")]
    pub want_running: bool,
    /// The box's name on the tailnet.
    #[serde(rename = "Hostname")]
    pub hostname: String,
    /// MagicDNS: tailscaled's resolver (100.100.100.100) answers the
    /// tailnet's names. It can't write resolv.conf: netd does.
    #[serde(rename = "CorpDNS")]
    pub corp_dns: bool,
    /// Other devices' networks (subnet routes).
    #[serde(rename = "RouteAll")]
    pub route_all: bool,
    /// `preftype.NetfilterMode`: always 0, off. The box has no packet filter.
    #[serde(rename = "NetfilterMode")]
    netfilter_mode: u8,
}

impl Prefs {
    /// Running, MagicDNS on, nothing of other devices' networks.
    pub fn new(hostname: &str) -> Self {
        Self {
            control_url: String::new(),
            want_running: true,
            hostname: hostname.into(),
            corp_dns: true,
            route_all: false,
            netfilter_mode: 0,
        }
    }
}

/// Talks to the tailscaled listening at a socket. Each call is a
/// connection of its own: cheap, and nothing to keep.
#[derive(Clone, Debug)]
pub struct Client {
    socket: PathBuf,
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    /// Its state, the box's addresses, the account, the other devices.
    pub fn status(&self) -> Result<Status, Error> {
        let body = self.call("GET", "/localapi/v0/status", None)?;
        serde_json::from_slice(&body).map_err(|e| Error::Invalid(e.to_string()))
    }

    /// Applies `prefs` and starts: connects if signed in, else waits for
    /// [`Client::login`].
    pub fn start(&self, prefs: &Prefs) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Options<'a> {
            #[serde(rename = "UpdatePrefs")]
            update_prefs: &'a Prefs,
        }
        let body = serde_json::to_vec(&Options {
            update_prefs: prefs,
        })
        .expect("plain JSON");
        self.call("POST", "/localapi/v0/start", Some(&body))
            .map(drop)
    }

    /// Asks Tailscale for an address to sign in at: it comes as an event
    /// ([`Notify::browse_to_url`]) and in the status.
    pub fn login(&self) -> Result<(), Error> {
        self.call("POST", "/localapi/v0/login-interactive", None)
            .map(drop)
    }

    /// Signs out: the box leaves the tailnet; its keys are forgotten.
    pub fn logout(&self) -> Result<(), Error> {
        self.call("POST", "/localapi/v0/logout", None).map(drop)
    }

    /// Its events, from now: the first one says the state.
    pub fn watch(&self) -> Result<Watch, Error> {
        let stream = self.connect(None)?;
        let stop = stream.try_clone()?;
        let path = format!("/localapi/v0/watch-ipn-bus?mask={WATCH_MASK}");
        let r = http::request(stream, "GET", &path, None)?;
        if r.status != 200 {
            return Err(refused(r.status, r.body));
        }
        Ok(Watch {
            lines: BufReader::new(r.body),
            stop,
        })
    }

    fn connect(&self, timeout: Option<Duration>) -> Result<UnixStream, Error> {
        let s = UnixStream::connect(&self.socket).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Error::NotRunning,
            _ => Error::Io(e),
        })?;
        s.set_read_timeout(timeout)?;
        s.set_write_timeout(Some(TIMEOUT))?;
        Ok(s)
    }

    fn call(&self, method: &str, path: &str, body: Option<&[u8]>) -> Result<Vec<u8>, Error> {
        let stream = self.connect(Some(TIMEOUT))?;
        let r = http::request(stream, method, path, body)?;
        if !(200..300).contains(&r.status) {
            return Err(refused(r.status, r.body));
        }
        let mut out = Vec::new();
        r.body.take(MAX_BODY + 1).read_to_end(&mut out)?;
        if out.len() as u64 > MAX_BODY {
            return Err(Error::Invalid("too long".into()));
        }
        Ok(out)
    }
}

/// What tailscaled answered with a refusal: plain text, or JSON's `error`.
fn refused(status: u16, body: Body) -> Error {
    let mut text = String::new();
    let _ = body.take(4096).read_to_string(&mut text);
    let message = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("error")?.as_str().map(str::to_owned))
        .unwrap_or(text);
    Error::Refused {
        status,
        message: message.trim().to_owned(),
    }
}

/// tailscaled's events, as they come.
pub struct Watch {
    lines: BufReader<Body>,
    stop: UnixStream,
}

impl Watch {
    /// Ends the watch from another thread: [`Watch`]'s iteration ends.
    pub fn stopper(&self) -> io::Result<Stopper> {
        Ok(Stopper(self.stop.try_clone()?))
    }
}

/// Ends once tailscaled closed the stream (it exited) or
/// [`Stopper::stop`] was called.
impl Iterator for Watch {
    type Item = Result<Notify, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut line = String::new();
        loop {
            line.clear();
            match self.lines.by_ref().take(MAX_BODY).read_line(&mut line) {
                Ok(0) => return None,
                Err(e) => return Some(Err(e.into())),
                Ok(_) if line.trim().is_empty() => continue,
                Ok(_) => {
                    return Some(
                        serde_json::from_str(&line).map_err(|e| Error::Invalid(e.to_string())),
                    )
                }
            }
        }
    }
}

/// Ends a [`Watch`] being read in another thread.
pub struct Stopper(UnixStream);

impl Stopper {
    pub fn stop(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}
