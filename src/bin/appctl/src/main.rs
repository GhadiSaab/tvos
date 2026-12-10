//! `matte-appctl`: OCI apps from the command line (decisions 0035 to 0038).
//!
//! ```text
//! matte-appctl inspect <ref> [--repo <matte-repo.toml>] [--insecure <host>]...
//! matte-appctl login <host> [<user>]    (password or token on stdin)
//! matte-appctl logout <host>
//! matte-appctl accounts
//! matte-appctl keygen <dir>                                   (signing)
//! matte-appctl pack <manifest.json> <payload-dir> <oci-dir> --tag <t>
//!                  [--key <key.pem>] [--reference <ref>] [--tag-signature]
//!                  [--banner <banner.png>]
//! ```
//!
//! `<ref>` is a registry reference (`ghcr.io/owner/app:1.0`) or an OCI
//! layout (`oci:<dir>:<tag>`). `inspect` fetches the OCI manifest, the
//! signature and the app manifest only, never the payload.

use std::path::PathBuf;
use std::process::ExitCode;
use matte_app_trust as trust;

mod daemon;

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  matte-appctl inspect <ref> [--repo <matte-repo.toml>] [--insecure <host>]...\n  \
         matte-appctl keygen <dir>\n  \
         matte-appctl pack <manifest.json> <payload-dir> <oci-dir> --tag <tag> [--key <key.pem>] [--reference <ref>] [--tag-signature] [--banner <png>]\n  \
         matte-appctl install <ref> [--repo <file>] [--insecure <host>]...\n  \
         matte-appctl uninstall|clear-data|launch|stop|rollback <id>\n  \
         matte-appctl list\n  \
         matte-appctl login <host> [<user>]   (password or token on stdin)\n  \
         matte-appctl logout <host>\n  \
         matte-appctl accounts\n  \
         matte-appctl logs <id>"
    );
    ExitCode::from(2)
}

/// Options after the positional arguments.
struct Opts {
    positional: Vec<String>,
    repo: Option<PathBuf>,
    insecure: Vec<String>,
    tag: Option<String>,
    key: Option<PathBuf>,
    reference: Option<String>,
    tag_signature: bool,
    banner: Option<PathBuf>,
}

fn opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        positional: Vec::new(),
        repo: None,
        insecure: Vec::new(),
        tag: None,
        key: None,
        reference: None,
        tag_signature: false,
        banner: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--repo" => o.repo = Some(value("--repo")?.into()),
            "--insecure" => o.insecure.push(value("--insecure")?),
            "--tag" => o.tag = Some(value("--tag")?),
            "--key" => o.key = Some(value("--key")?.into()),
            "--reference" => o.reference = Some(value("--reference")?),
            "--tag-signature" => o.tag_signature = true,
            "--banner" => o.banner = Some(value("--banner")?.into()),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            s => o.positional.push(s.to_string()),
        }
    }
    Ok(o)
}

/// The keys to check with: a repository file given with `--repo`, else
/// the ones appd keeps.
fn keyring(o: &Opts) -> Result<trust::repo::Keyring, String> {
    let path = o
        .repo
        .clone()
        .unwrap_or_else(|| PathBuf::from("/data/appd/keys.json"));
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if path.extension().is_some_and(|e| e == "json") {
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    } else {
        trust::repo::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }
}

fn inspect(o: &Opts) -> Result<bool, String> {
    let [reference] = o.positional.as_slice() else {
        return Err("inspect takes one reference".into());
    };
    let ring = keyring(o)?;
    for s in &ring.skipped {
        eprintln!("repository: skipped {s}");
    }
    let mut src = matte_oci::open(reference, &o.insecure).map_err(|e| e.to_string())?;
    let keys = |id: &str| ring.usable(id);
    // A failed signature still shows the manifest when it can be read: it
    // is what the viewer would be refused, and why.
    match matte_appstore::head::fetch(src.as_mut(), &keys) {
        Ok(h) => {
            println!("artifact   {}", src.describe());
            println!("digest     {}", h.oci_manifest.digest);
            println!(
                "payload    {} ({} bytes, not downloaded)",
                h.payload.digest, h.payload.size
            );
            println!(
                "signature  verified with key {:?} of {}{}",
                h.verified.key_id,
                h.manifest.id,
                h.verified
                    .reference
                    .as_deref()
                    .map(|r| format!(" (signed for {r})"))
                    .unwrap_or_default()
            );
            println!("{}", h.manifest.to_json());
            Ok(true)
        }
        Err(e) => {
            println!("artifact   {}", src.describe());
            println!("signature  NOT VERIFIED: {e}");
            Ok(false)
        }
    }
}

#[cfg(feature = "signing")]
fn keygen(o: &Opts) -> Result<bool, String> {
    let [dir] = o.positional.as_slice() else {
        return Err("keygen takes a folder".into());
    };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let k = trust::sign::KeyPair::generate();
    let private = dir.join("key.pem");
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&private)
            .map_err(|e| format!("{}: {e}", private.display()))?;
        f.write_all(k.to_pkcs8_pem().as_bytes())
            .map_err(|e| e.to_string())?;
    }
    std::fs::write(dir.join("key.pub"), k.public_pem()).map_err(|e| e.to_string())?;
    println!("{}", dir.join("key.pub").display());
    Ok(true)
}

#[cfg(feature = "signing")]
fn pack(o: &Opts) -> Result<bool, String> {
    use matte_appstore::pack;
    let [manifest, payload_dir, out] = o.positional.as_slice() else {
        return Err("pack takes a manifest, a payload folder and an output folder".into());
    };
    let tag = o.tag.as_deref().ok_or("pack needs --tag")?;
    let config = std::fs::read(manifest).map_err(|e| format!("{manifest}: {e}"))?;
    // Packing a manifest a box would refuse helps nobody.
    let m = matte_app_manifest::parse(&config).map_err(|e| format!("{manifest}: {e}"))?;
    let tar = pack::tar_dir(payload_dir.as_ref()).map_err(|e| e.to_string())?;
    let payload = pack::zstd(&tar);
    let key = match &o.key {
        Some(k) => Some(pack::read_key(k).map_err(|e| e.to_string())?),
        None => None,
    };
    let reference = o.reference.clone().unwrap_or_else(|| m.id.clone());
    let sign = match &key {
        None => pack::Signature::None,
        Some(k) if o.tag_signature => pack::Signature::Tag(k),
        Some(k) => pack::Signature::Referrer(k),
    };
    let banner = match &o.banner {
        Some(p) => {
            let b = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
            if !b.starts_with(b"\x89PNG\r\n\x1a\n")
                || b.len() as u64 > matte_app_manifest::MAX_BANNER_BYTES
            {
                return Err(format!("{}: a PNG of 1 MiB at most", p.display()));
            }
            Some(b)
        }
        None => None,
    };
    let d = pack::artifact_with_banner(
        out.as_ref(),
        tag,
        &config,
        &payload,
        banner.as_deref(),
        &reference,
        sign,
    )
    .map_err(|e| e.to_string())?;
    println!("{d}");
    Ok(true)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((cmd, rest)) = args.split_first() else {
        return usage();
    };
    let o = match opts(rest) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("matte-appctl: {e}");
            return usage();
        }
    };
    let r = match cmd.as_str() {
        "inspect" => inspect(&o),
        #[cfg(feature = "signing")]
        "keygen" => keygen(&o),
        #[cfg(feature = "signing")]
        "pack" => pack(&o),
        "install" | "uninstall" | "clear-data" | "launch" | "stop" | "rollback" | "list"
        | "logs" | "login" | "logout" | "accounts" => {
            daemon::run(cmd, &o.positional, o.repo.as_deref(), &o.insecure)
        }
        _ => return usage(),
    };
    match r {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("matte-appctl: {e}");
            ExitCode::FAILURE
        }
    }
}
