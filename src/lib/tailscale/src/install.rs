//! tailscaled, from Tailscale's own build of its latest stable version
//! (decision 0059). The caller downloads (netd, with matte-http): here the
//! version is chosen, the file checked against its SHA-256, and the
//! program taken out and written.
//!
//! 1. GET [`INDEX`]: [`Release::from_index`].
//! 2. GET [`Release::url`] and [`Release::sha256_url`].
//! 3. [`unpack`], then [`install`].

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The latest stable version and its files, as JSON.
pub const INDEX: &str = "https://pkgs.tailscale.com/stable/?mode=json";
const FILES: &str = "https://pkgs.tailscale.com/stable/";
/// The largest download accepted (about 42 MB today).
pub const MAX_ARCHIVE: u64 = 128 * 1024 * 1024;
/// The largest program accepted (about 45 MB today).
const MAX_PROGRAM: u64 = 256 * 1024 * 1024;

/// Tailscale's name for the box's architecture, if it builds for it.
pub fn arch() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("amd64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

/// A version, and its archive for one architecture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// `tailscale_1.106.5_amd64.tgz`.
    pub file: String,
}

impl Release {
    /// From [`INDEX`]'s answer.
    pub fn from_index(json: &[u8], arch: &str) -> Result<Self, String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Index {
            version: String,
            #[serde(default)]
            tarballs: std::collections::BTreeMap<String, String>,
        }
        let i: Index =
            serde_json::from_slice(json).map_err(|e| format!("Tailscale's list: {e}"))?;
        let file = i
            .tarballs
            .get(arch)
            .ok_or_else(|| format!("Tailscale has no build for {arch}"))?;
        // A file name, never a path.
        if file.contains('/') || !file.ends_with(".tgz") {
            return Err(format!("Tailscale's list names a strange file: {file}"));
        }
        Ok(Self {
            version: i.version,
            file: file.clone(),
        })
    }

    pub fn url(&self) -> String {
        format!("{FILES}{}", self.file)
    }

    /// Its SHA-256, in hex.
    pub fn sha256_url(&self) -> String {
        format!("{}.sha256", self.url())
    }
}

/// A SHA-256 in hex, alone or followed by a file name.
pub fn parse_sha256(text: &str) -> Result<[u8; 32], String> {
    let hex = text.split_whitespace().next().unwrap_or("");
    let bad = || "Tailscale's SHA-256 can't be read".to_string();
    if hex.len() != 64 {
        return Err(bad());
    }
    let mut out = [0; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|_| bad())?;
    }
    Ok(out)
}

/// `tailscaled`, from Tailscale's archive, once its SHA-256 is the one
/// published.
pub fn unpack(archive: &[u8], sha256: &[u8; 32]) -> Result<Vec<u8>, String> {
    if Sha256::digest(archive).as_slice() != sha256 {
        return Err("The download isn't the one Tailscale published (its SHA-256 differs)".into());
    }
    let gz = flate2::read::GzDecoder::new(archive);
    let mut tar = tar::Archive::new(gz);
    let bad = |e: io::Error| format!("Tailscale's archive can't be read: {e}");
    for entry in tar.entries().map_err(bad)? {
        let entry = entry.map_err(bad)?;
        // tailscale_1.106.5_amd64/tailscaled
        let path = entry.path().map_err(bad)?.into_owned();
        let name = path.file_name().and_then(|n| n.to_str());
        if name != Some("tailscaled") || !entry.header().entry_type().is_file() {
            continue;
        }
        let mut program = Vec::new();
        entry
            .take(MAX_PROGRAM + 1)
            .read_to_end(&mut program)
            .map_err(bad)?;
        if program.len() as u64 > MAX_PROGRAM {
            return Err("tailscaled is too large".into());
        }
        if !program.starts_with(b"\x7fELF") {
            return Err("tailscaled isn't a program".into());
        }
        return Ok(program);
    }
    Err("Tailscale's archive has no tailscaled".into())
}

/// Writes `program` as `dir/tailscaled`, runnable, in one step: a program
/// half written is never there under that name.
pub fn install(program: &[u8], dir: &Path) -> io::Result<()> {
    let tmp = dir.join("tailscaled.new");
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&tmp)?;
    f.write_all(program)?;
    f.sync_all()?;
    drop(f);
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp, dir.join("tailscaled"))?;
    // The rename itself, kept across a power cut.
    fs::File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for (path, data) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            tar.append_data(&mut h, path, *data).unwrap();
        }
        let tar = tar.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&tar).unwrap();
        gz.finish().unwrap()
    }

    fn sha(b: &[u8]) -> [u8; 32] {
        Sha256::digest(b).into()
    }

    #[test]
    fn release_from_tailscales_list() {
        let json = br#"{"TarballsVersion":"1.106.5","Tarballs":{"amd64":"tailscale_1.106.5_amd64.tgz","arm64":"tailscale_1.106.5_arm64.tgz"},"Version":"1.106.5"}"#;
        let r = Release::from_index(json, "arm64").unwrap();
        assert_eq!(r.version, "1.106.5");
        assert_eq!(
            r.url(),
            "https://pkgs.tailscale.com/stable/tailscale_1.106.5_arm64.tgz"
        );
        assert_eq!(
            r.sha256_url(),
            "https://pkgs.tailscale.com/stable/tailscale_1.106.5_arm64.tgz.sha256"
        );
        assert!(Release::from_index(json, "riscv64").is_err());
        let path = br#"{"Version":"1","Tarballs":{"amd64":"../x.tgz"}}"#;
        assert!(Release::from_index(path, "amd64").is_err());
    }

    #[test]
    fn sha256_alone_or_with_a_name() {
        let hex = "260dac5f494b7cac5f15afcf52231295e225d7d4200d3cee5af8ba53bc6ccf60";
        let a = parse_sha256(hex).unwrap();
        assert_eq!(a[0], 0x26);
        assert_eq!(a[31], 0x60);
        assert_eq!(parse_sha256(&format!("{hex}  tailscale.tgz\n")).unwrap(), a);
        assert!(parse_sha256("26").is_err());
        assert!(parse_sha256(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn unpack_takes_tailscaled_only_once_checked() {
        let program = b"\x7fELF the daemon";
        let a = archive(&[
            ("tailscale_1.106.5_amd64/tailscale", b"\x7fELF the command"),
            ("tailscale_1.106.5_amd64/tailscaled", program),
            (
                "tailscale_1.106.5_amd64/systemd/tailscaled.service",
                b"[Unit]",
            ),
        ]);
        assert_eq!(unpack(&a, &sha(&a)).unwrap(), program);
        assert!(unpack(&a, &[0; 32]).unwrap_err().contains("SHA-256"));

        let none = archive(&[("tailscale_1/tailscale", b"\x7fELF")]);
        assert!(unpack(&none, &sha(&none))
            .unwrap_err()
            .contains("no tailscaled"));
        let text = archive(&[("tailscale_1/tailscaled", b"#!/bin/sh")]);
        assert!(unpack(&text, &sha(&text))
            .unwrap_err()
            .contains("isn't a program"));
    }

    #[test]
    fn install_replaces_in_one_step() {
        let dir = std::env::temp_dir().join(format!("matte-tailscale-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        install(b"\x7fELF one", &dir).unwrap();
        install(b"\x7fELF two", &dir).unwrap();
        let p = dir.join("tailscaled");
        assert_eq!(fs::read(&p).unwrap(), b"\x7fELF two");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(!dir.join("tailscaled.new").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
