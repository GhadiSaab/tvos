//! The local API against a fake tailscaled on a socket, and tailscaled
//! 1.106.5's real answers (tests/data, from `.dev/tailscale-spike.sh`
//! against Headscale: no real account in them).

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::*;

const STATUS: &str = include_str!("../tests/data/status.json");
const WATCH: &str = include_str!("../tests/data/watch.ndjson");

/// A socket path of its own per test.
fn socket() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let p = std::env::temp_dir().join(format!(
        "matte-tailscale-{}-{}.sock",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&p);
    p
}

/// Answers one request with `answer` (then `then`, if any, after a pause),
/// and returns the request it got: head and body.
fn serve(answer: String, then: Option<String>) -> (PathBuf, JoinHandle<String>) {
    let path = socket();
    let listener = UnixListener::bind(&path).unwrap();
    let h = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut request = String::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = v.trim().parse().unwrap();
            }
            request.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0; length];
        r.read_exact(&mut body).unwrap();
        request.push_str(&String::from_utf8(body).unwrap());
        s.write_all(answer.as_bytes()).unwrap();
        if let Some(t) = then {
            thread::sleep(Duration::from_millis(50));
            s.write_all(t.as_bytes()).unwrap();
            // Stay open: the client stops.
            let _ = s.read(&mut [0; 1]);
        }
        request
    });
    (path, h)
}

fn ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn chunk(s: &str) -> String {
    format!("{:x}\r\n{s}\r\n", s.len())
}

#[test]
fn status_as_tailscaled_says_it() {
    let s: Status = serde_json::from_str(STATUS).unwrap();
    assert_eq!(s.backend_state, State::Running);
    assert!(s.version.starts_with("1.106.5"));
    assert_eq!(s.tailscale_ips[0].to_string(), "100.64.0.2");
    let me = s.me.as_ref().unwrap();
    assert_eq!(
        (me.host_name.as_str(), me.dns_name.as_str()),
        ("matte", "matte.spike.test.")
    );
    assert_eq!(s.account().unwrap().login_name, "spike");
    let t = s.current_tailnet.as_ref().unwrap();
    assert_eq!(t.magic_dns_suffix, "spike.test");
    assert!(t.magic_dns_enabled);
    let peers = s.peers();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].host_name, "peer");
    assert!(peers[0].online);
    assert_eq!(peers[0].tailscale_ips[0].to_string(), "100.64.0.1");
    // tailscaled couldn't write resolv.conf: on the box, always.
    assert!(s.health.iter().any(|h| h.contains("resolv.conf")));
    assert!(s.auth_url.is_empty());
}

#[test]
fn nulls_read_as_empty() {
    let s: Status = serde_json::from_str(
        r#"{"BackendState":"NeedsLogin","AuthURL":"https://login.tailscale.com/a/1","TailscaleIPs":null,"Self":null,"Health":null,"Peer":null,"User":null,"CurrentTailnet":null}"#,
    )
    .unwrap();
    assert_eq!(s.backend_state, State::NeedsLogin);
    assert_eq!(s.auth_url, "https://login.tailscale.com/a/1");
    assert!(s.peers().is_empty() && s.account().is_none());
}

#[test]
fn states_by_number_and_name() {
    let n: Notify = serde_json::from_str(r#"{"State":3}"#).unwrap();
    assert_eq!(n.state, Some(State::NeedsMachineAuth));
    let n: Notify = serde_json::from_str(r#"{"State":42}"#).unwrap();
    assert_eq!(n.state, Some(State::NoState));
    let s: Status = serde_json::from_str(r#"{"BackendState":"Starting"}"#).unwrap();
    assert_eq!(s.backend_state, State::Starting);
}

#[test]
fn events_as_tailscaled_sends_them() {
    let events: Vec<Notify> = WATCH
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events[0].state, Some(State::Running));
    assert!(events[0].browse_to_url.is_none() && events[0].err_message.is_none());
    assert!(events[1].state.is_none());
    assert!(events[1].self_change && events[1].peers_changed);
    assert!(events.iter().all(Notify::changes_status));

    let n: Notify = serde_json::from_str(
        r#"{"BrowseToURL":"https://login.tailscale.com/a/1","ErrMessage":null,"LoginFinished":null,"Health":{}}"#,
    )
    .unwrap();
    assert_eq!(
        n.browse_to_url.as_deref(),
        Some("https://login.tailscale.com/a/1")
    );
    assert!(!n.login_finished && !n.changes_status());
    let n: Notify = serde_json::from_str(r#"{"LoginFinished":{}}"#).unwrap();
    assert!(n.login_finished && n.changes_status());
}

#[test]
fn status_over_the_socket() {
    let (path, h) = serve(ok(STATUS), None);
    let s = Client::new(&path).status().unwrap();
    assert_eq!(s.backend_state, State::Running);
    let req = h.join().unwrap();
    assert!(
        req.starts_with("GET /localapi/v0/status HTTP/1.1\r\n"),
        "{req}"
    );
    assert!(req.contains("\r\nHost: local-tailscaled.sock\r\n"));
    assert!(req.contains("\r\nConnection: close\r\n"));
}

#[test]
fn start_sends_netds_prefs() {
    let (path, h) = serve("HTTP/1.1 204 No Content\r\n\r\n".into(), None);
    Client::new(&path).start(&Prefs::new("matte")).unwrap();
    let req = h.join().unwrap();
    assert!(req.starts_with("POST /localapi/v0/start HTTP/1.1\r\n"));
    let body: serde_json::Value =
        serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"UpdatePrefs": {
            "WantRunning": true, "Hostname": "matte", "CorpDNS": true,
            "RouteAll": false, "NetfilterMode": 0
        }})
    );
}

#[test]
fn login_and_logout_are_posts() {
    for (call, path) in [
        (
            Client::login as fn(&Client) -> Result<(), Error>,
            "/localapi/v0/login-interactive",
        ),
        (Client::logout, "/localapi/v0/logout"),
    ] {
        let (sock, h) = serve("HTTP/1.1 204 No Content\r\n\r\n".into(), None);
        call(&Client::new(&sock)).unwrap();
        let req = h.join().unwrap();
        assert!(
            req.starts_with(&format!("POST {path} HTTP/1.1\r\n")),
            "{req}"
        );
        assert!(req.contains("\r\nContent-Length: 0\r\n"));
    }
}

#[test]
fn refusals_say_why() {
    let text = "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: 21\r\n\r\nlogout access denied\n";
    let (path, h) = serve(text.into(), None);
    match Client::new(&path).logout() {
        Err(Error::Refused {
            status: 403,
            message,
        }) => assert_eq!(message, "logout access denied"),
        other => panic!("{other:?}"),
    }
    h.join().unwrap();

    let json = r#"{"error":"bad prefs"}"#;
    let answer = format!(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\n\r\n{json}",
        json.len()
    );
    let (path, h) = serve(answer, None);
    match Client::new(&path).start(&Prefs::new("matte")) {
        Err(Error::Refused {
            status: 500,
            message,
        }) => assert_eq!(message, "bad prefs"),
        other => panic!("{other:?}"),
    }
    h.join().unwrap();
}

#[test]
fn no_socket_is_not_running() {
    assert!(matches!(
        Client::new(socket()).status(),
        Err(Error::NotRunning)
    ));
}

#[test]
fn events_in_chunks_until_stopped() {
    let mut lines = WATCH.lines();
    let (first, second) = (lines.next().unwrap(), lines.next().unwrap());
    // The first event split over two chunks, the second in the next write.
    let (a, b) = first.split_at(first.len() / 2);
    let head =
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";
    let (path, h) = serve(
        format!("{head}{}{}", chunk(a), chunk(&format!("{b}\n"))),
        Some(chunk(&format!("{second}\n"))),
    );
    let mut watch = Client::new(&path).watch().unwrap();
    assert_eq!(watch.next().unwrap().unwrap().state, Some(State::Running));
    assert!(watch.next().unwrap().unwrap().peers_changed);

    let stopper = watch.stopper().unwrap();
    let t = thread::spawn(move || watch.next());
    thread::sleep(Duration::from_millis(50));
    stopper.stop();
    assert!(t.join().unwrap().is_none(), "a stopped watch ends");
    let req = h.join().unwrap();
    assert!(
        req.starts_with("GET /localapi/v0/watch-ipn-bus?mask=6146 HTTP/1.1\r\n"),
        "{req}"
    );
}

#[test]
fn chunked_body_with_trailers_ends() {
    let body = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{}{}0\r\nX-Trailer: 1\r\n\r\n",
        chunk(&STATUS[..100]),
        chunk(&STATUS[100..])
    );
    let (path, h) = serve(body, None);
    assert_eq!(
        Client::new(&path).status().unwrap().backend_state,
        State::Running
    );
    h.join().unwrap();
}

#[test]
fn daemon_args_as_decided() {
    assert_eq!(
        Paths::new(Path::new("/data"), Path::new("/run/matte")).daemon_args(),
        [
            "--statedir=/data/tailscale/state",
            "--socket=/run/matte/tailscale/tailscaled.sock",
            "--tun=tailscale0",
            "--no-logs-no-support",
        ]
    );
}
