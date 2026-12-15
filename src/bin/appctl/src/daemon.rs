//! The commands that go through appd (`org.matte.appd.v1`).

use std::path::Path;
use matte_api::appd::*;
use matte_api::rpc::{self, CallError, Reply};
use matte_api::{Connection, Empty};

fn connect() -> Result<Connection, String> {
    let path = std::env::var("MATTE_APPD_SOCKET").unwrap_or_else(|_| matte_api::APPD_SOCKET.into());
    Connection::connect(Path::new(&path)).map_err(|e| format!("appd ({path}): {e}"))
}

fn err(e: CallError) -> String {
    match e {
        CallError::Remote(f) => {
            let detail = f
                .parameters
                .as_object()
                .and_then(|o| o.values().next())
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let name = f.error.rsplit('.').next().unwrap_or(&f.error).to_string();
            if detail.is_empty() {
                name
            } else {
                format!("{name}: {detail}")
            }
        }
        e => e.to_string(),
    }
}

fn print_app(a: &App) {
    let state = match (a.running, a.frozen) {
        (true, true) => "frozen",
        (true, false) => "running",
        _ => "",
    };
    println!(
        "{:<32} {:<10} {:<9} {:<8} {}",
        a.id,
        a.version,
        format!("{:?}", a.class).to_lowercase(),
        state,
        a.permissions.join(",")
    );
}

pub fn run(
    cmd: &str,
    args: &[String],
    repo: Option<&Path>,
    _insecure: &[String],
) -> Result<bool, String> {
    let mut c = connect()?;
    let one = || -> Result<String, String> {
        match args {
            [a] => Ok(a.clone()),
            _ => Err(format!("{cmd} takes one argument")),
        }
    };
    match cmd {
        // A sign-in for a private registry or GitHub (issue #103): the
        // secret is read from standard input, never from the arguments
        // (they show in `ps` and shell history).
        "login" => {
            let (host, username) = match args {
                [h] => (h.clone(), String::new()),
                [h, u] => (h.clone(), u.clone()),
                _ => return Err("login takes a host and, but for a token, a user name".into()),
            };
            eprintln!("password or token for {host}, then Enter:");
            let mut secret = String::new();
            std::io::stdin()
                .read_line(&mut secret)
                .map_err(|e| e.to_string())?;
            let secret = secret.trim_end_matches(['\r', '\n']).to_string();
            rpc::call::<_, Empty>(
                &mut c,
                SET_CREDENTIAL,
                &SetCredential {
                    host,
                    username,
                    secret,
                },
                &[],
            )
            .map_err(err)?;
        }
        "logout" => {
            rpc::call::<_, Empty>(&mut c, REMOVE_CREDENTIAL, &Host { host: one()? }, &[])
                .map_err(err)?;
        }
        "accounts" => {
            let r: Reply<CredentialsReply> =
                rpc::call(&mut c, CREDENTIALS, &Empty {}, &[]).map_err(err)?;
            for a in &r.parameters.hosts {
                println!(
                    "{:<32} {}",
                    a.host,
                    if a.username.is_empty() {
                        "(token)"
                    } else {
                        &a.username
                    }
                );
            }
        }
        "list" => {
            let r: Reply<ListReply> = rpc::call(&mut c, LIST, &Empty {}, &[]).map_err(err)?;
            for a in &r.parameters.apps {
                print_app(a);
            }
        }
        "install" => {
            let reference = one()?;
            if let Some(repo) = repo {
                let text = std::fs::read_to_string(repo)
                    .map_err(|e| format!("{}: {e}", repo.display()))?;
                let name = format!(
                    "file:{}",
                    repo.canonicalize().unwrap_or(repo.to_path_buf()).display()
                );
                rpc::call::<_, Empty>(
                    &mut c,
                    SET_REPOSITORY_KEYS,
                    &SetRepositoryKeys {
                        repository: name,
                        text,
                    },
                    &[],
                )
                .map_err(err)?;
            }
            rpc::send_call(&mut c, INSTALL, &Reference { reference }, true, &[]).map_err(err)?;
            loop {
                let r: Reply<InstallReply> = rpc::recv_reply(&mut c).map_err(err)?;
                if let (Some(d), Some(t)) = (r.parameters.downloaded, r.parameters.total) {
                    eprint!("\r{d}/{t} bytes");
                }
                if !r.continues {
                    eprintln!();
                    if let Some(a) = r.parameters.app {
                        print_app(&a);
                    }
                    break;
                }
            }
        }
        "uninstall" | "clear-data" | "stop" => {
            let method = match cmd {
                "uninstall" => UNINSTALL,
                "clear-data" => CLEAR_DATA,
                _ => STOP,
            };
            rpc::call::<_, Empty>(&mut c, method, &Id { id: one()? }, &[]).map_err(err)?;
        }
        "rollback" => {
            let r: Reply<VersionReply> =
                rpc::call(&mut c, ROLLBACK, &Id { id: one()? }, &[]).map_err(err)?;
            println!("{}", r.parameters.version);
        }
        "launch" => {
            // For tests without the shell: the ui and lifecycle sockets come
            // back to us and are dropped, so the app's connections to them
            // fail; `logs` shows what it did.
            let r: Reply<LaunchReply> =
                rpc::call(&mut c, LAUNCH, &Id { id: one()? }, &[]).map_err(err)?;
            println!(
                "pid {} (apis served by the caller: {})",
                r.parameters.pid,
                r.parameters.apis.join(", ")
            );
        }
        "logs" => {
            let id = one()?;
            if !matte_app_manifest::valid_id(&id) {
                return Err("invalid app id".into());
            }
            let name = format!("app-{id}.log");
            let mut p = std::env::var_os("MATTE_LOG_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| "/run/log".into())
                .join(&name);
            // The serial console doesn't inherit appd's environment. Only
            // consult persistent logs on a development boot.
            if !p.exists() && std::env::var_os("MATTE_LOG_DIR").is_none() {
                let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
                if cmdline.split_whitespace().any(|arg| arg == "matte.dev") {
                    let root = Path::new("/data/log");
                    if let Ok(marker) = std::fs::read_to_string(root.join("latest")) {
                        if let Some(dir) = boot_dir(&marker) {
                            p = root.join(dir).join(name);
                        }
                    }
                }
            }
            print!(
                "{}",
                std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?
            );
        }
        _ => return Err(format!("unknown command {cmd}")),
    }
    Ok(true)
}

fn boot_dir(marker: &str) -> Option<&str> {
    let dir = marker.trim();
    let n = dir.strip_prefix("boot-")?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(dir)
}

#[test]
fn development_log_marker() {
    assert_eq!(boot_dir("boot-12\n"), Some("boot-12"));
    for invalid in ["boot-", "boot-1/../other", "/tmp", "boot-1\nboot-2"] {
        assert_eq!(boot_dir(invalid), None);
    }
}
