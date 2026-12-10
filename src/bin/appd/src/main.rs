//! `matte-appd`: installs, checks and runs sandboxed OCI apps (decisions
//! 0035 to 0039). A service of `services.toml`, root.
//!
//! ```text
//! matte-appd [--root /data/appd] [--run /run/appd] [--socket /run/matte/appd.varlink]
//!           [--service-dir /run/matte] [--crun /usr/bin/crun] [--mkfs /usr/bin/mkfs.erofs]
//!           [--system-apps /usr/share/matte/apps] [--unprivileged]
//! matte-appd --unpack <mkfs.erofs>        (the unpack worker, started by appd)
//! ```

mod credentials;
mod keys;
mod runner;
mod server;
mod worker;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct Args {
    root: PathBuf,
    run: PathBuf,
    socket: PathBuf,
    service_dir: PathBuf,
    crun: PathBuf,
    mkfs: PathBuf,
    system_apps: PathBuf,
    unprivileged: bool,
}

fn args() -> Args {
    let mut a = Args {
        root: "/data/appd".into(),
        run: "/run/appd".into(),
        socket: matte_api::APPD_SOCKET.into(),
        service_dir: "/run/matte".into(),
        crun: "/usr/bin/crun".into(),
        mkfs: "/usr/bin/mkfs.erofs".into(),
        system_apps: "/usr/share/matte/apps".into(),
        unprivileged: false,
    };
    let v: Vec<String> = std::env::args().skip(1).collect();
    let mut it = v.iter();
    while let Some(k) = it.next() {
        let mut val = || PathBuf::from(it.next().cloned().unwrap_or_default());
        match k.as_str() {
            "--root" => a.root = val(),
            "--run" => a.run = val(),
            "--socket" => a.socket = val(),
            "--service-dir" => a.service_dir = val(),
            "--crun" => a.crun = val(),
            "--mkfs" => a.mkfs = val(),
            "--system-apps" => a.system_apps = val(),
            "--unprivileged" => a.unprivileged = true,
            other => {
                eprintln!("matte-appd: unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    a
}

/// System apps: listed with class system, never containerized (decision
/// 0037). Their ids are reserved.
fn system_apps(dir: &std::path::Path) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let Ok(text) = std::fs::read_to_string(e.path().join("app.toml")) else {
            continue;
        };
        let Ok(t) = text.parse::<toml::Table>() else {
            continue;
        };
        let get = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !get("id").is_empty() {
            out.push((get("id"), get("name"), get("version")));
        }
    }
    out.sort();
    out
}

/// cgroup v2 for the apps (decision 0037): `/matte/apps`, its controllers
/// enabled down to it.
fn prepare_cgroups() {
    let root = PathBuf::from("/sys/fs/cgroup");
    if !root.join("cgroup.controllers").exists() {
        log::error!("no cgroup v2 at /sys/fs/cgroup: sandboxed apps can't run");
        return;
    }
    let _ = std::fs::create_dir_all(root.join("matte/apps"));
    for dir in [root.clone(), root.join("matte"), root.join("matte/apps")] {
        for c in ["+memory", "+pids", "+cpu"] {
            if let Err(e) = std::fs::write(dir.join("cgroup.subtree_control"), c) {
                log::warn!("{}: {c}: {e}", dir.display());
            }
        }
    }
}

fn main() {
    let raw: Vec<String> = std::env::args().collect();
    if raw.get(1).map(String::as_str) == Some("--unpack") {
        worker::main(raw.get(2).map(String::as_str).unwrap_or("mkfs.erofs"));
    }
    matte_ipc::logger::init("appd");
    let a = args();
    let as_root = !a.unprivileged;
    if as_root {
        prepare_cgroups();
        let abi = matte_sandbox::landlock::abi();
        if abi < matte_sandbox::landlock::SCOPE_ABI {
            log::warn!("Landlock ABI {abi}: abstract sockets and signals are not scoped per app");
        }
    }
    let system = system_apps(&a.system_apps);
    let policy = matte_appstore::store::Policy {
        require_verity: as_root,
        as_root,
        reserved_ids: system.iter().map(|s| s.0.clone()).collect(),
        ..Default::default()
    };
    let store = match matte_appstore::store::Store::open(&a.root, policy) {
        Ok(s) => s,
        Err(e) => {
            log::error!("{}: {e}", a.root.display());
            std::process::exit(1);
        }
    };
    let _ = std::fs::create_dir_all(&a.run);
    let _ = std::fs::set_permissions(&a.run, std::fs::Permissions::from_mode(0o711));
    let appd = Arc::new(server::Appd {
        store: Mutex::new(store),
        keys: Mutex::new(keys::Keys::load(&a.root.join("keys.json"))),
        credentials: Mutex::new(credentials::Credentials::load(
            &a.root.join("credentials.json"),
        )),
        runner: Arc::new(runner::Runner {
            crun: a.crun.clone(),
            run_root: a.run.clone(),
            // init's choice: this boot's /data/log directory on a
            // development build, so a failed app can be read off the stick.
            log_dir: std::env::var_os("MATTE_LOG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/run/log")),
            running: Mutex::new(Default::default()),
        }),
        worker: worker::Worker {
            exe: std::env::current_exe().unwrap_or_else(|_| "/usr/bin/matte-appd".into()),
            mkfs: a.mkfs.clone(),
            as_root,
        },
        allowed_uid: unsafe { libc::getuid() },
        exit_watchers: Mutex::new(Vec::new()),
        change_watchers: Mutex::new(Vec::new()),
        system_apps: system,
        service_dir: a.service_dir.clone(),
        as_root,
    });
    if let Some(dir) = a.socket.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::remove_file(&a.socket);
    let listener = match std::os::unix::net::UnixListener::bind(&a.socket) {
        Ok(l) => l,
        Err(e) => {
            log::error!("{}: {e}", a.socket.display());
            std::process::exit(1);
        }
    };
    let _ = std::fs::set_permissions(&a.socket, std::fs::Permissions::from_mode(0o600));
    log::info!("listening on {}", a.socket.display());
    for s in listener.incoming().flatten() {
        let appd = appd.clone();
        std::thread::spawn(move || server::serve(appd, s));
    }
}
