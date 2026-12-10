//! Sign-ins for private app repositories and registries (issue #103):
//! a user name and a password or token per host, kept in
//! `<root>/credentials.json`, readable by root only. They never leave
//! appd except as an `Authorization` header for an `https` URL on the
//! host they were given for (`Authorization`), and `Credentials` lists
//! hosts and user names, never secrets.
//!
//! GitHub is one sign-in: given for `github.com`, a token also opens the
//! repository's files (`raw.githubusercontent.com`, `api.github.com`)
//! and its packages on `ghcr.io`.

use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use matte_oci::Login;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub username: String,
    pub secret: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    /// Host ("ghcr.io", "github.com", "registry.example.org:5000") → its
    /// sign-in.
    pub hosts: BTreeMap<String, Entry>,
    #[serde(skip)]
    path: PathBuf,
}

/// Hosts a `github.com` sign-in also opens.
const GITHUB_HOSTS: &[&str] = &[
    "github.com",
    "raw.githubusercontent.com",
    "api.github.com",
    "ghcr.io",
];

/// A host as typed: lower case, no scheme, no path, no user.
pub fn host(text: &str) -> Result<String, String> {
    let t = text.trim().to_ascii_lowercase();
    let t = t
        .strip_prefix("https://")
        .or_else(|| t.strip_prefix("http://"))
        .unwrap_or(&t);
    let t = t.split('/').next().unwrap_or_default();
    let ok = !t.is_empty()
        && t.len() <= 253
        && !t.contains('@')
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'));
    if ok {
        Ok(t.to_string())
    } else {
        Err(format!("{text:?} is not a host name"))
    }
}

impl Credentials {
    pub fn load(path: &Path) -> Credentials {
        let mut c: Credentials = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        c.path = path.to_path_buf();
        c
    }

    fn save(&self) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let b = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        // Root's alone from the start (mode 0600 at creation), then renamed
        // over the old file.
        let tmp = self.path.with_extension("new");
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(&b)
            .and_then(|()| f.sync_all())
            .and_then(|()| std::fs::rename(&tmp, &self.path))
            .map_err(|e| e.to_string())
    }

    pub fn set(&mut self, host_text: &str, username: &str, secret: &str) -> Result<(), String> {
        let h = host(host_text)?;
        if secret.is_empty() || secret.len() > 4096 || username.len() > 256 {
            return Err("a password or token is needed".into());
        }
        if secret.contains(['\r', '\n']) || username.contains(['\r', '\n', ':']) {
            return Err("line breaks (or a colon in the user name) can't be sent".into());
        }
        self.hosts.insert(
            h,
            Entry {
                username: username.to_string(),
                secret: secret.to_string(),
            },
        );
        self.save()
    }

    pub fn remove(&mut self, host_text: &str) -> Result<bool, String> {
        let h = host(host_text)?;
        let had = self.hosts.remove(&h).is_some();
        if had {
            self.save()?;
        }
        Ok(had)
    }

    /// The sign-in for `host`: its own, else GitHub's for GitHub's hosts.
    fn entry(&self, host: &str) -> Option<&Entry> {
        self.hosts.get(host).or_else(|| {
            GITHUB_HOSTS
                .contains(&host)
                .then(|| self.hosts.get("github.com"))
                .flatten()
        })
    }

    /// The login for the registry `reference` points into.
    pub fn login_for(&self, reference: &str) -> Option<Login> {
        let h = matte_oci::registry_host(reference)?;
        self.entry(&h).map(|e| Login {
            username: if e.username.is_empty() {
                // GitHub takes any user name with a token.
                "token".into()
            } else {
                e.username.clone()
            },
            secret: e.secret.clone(),
        })
    }

    /// The `Authorization` header for `url`: only `https`, only its host.
    pub fn authorization(&self, url: &str) -> Option<String> {
        let rest = url.strip_prefix("https://")?;
        let authority = rest.split(['/', '?', '#']).next()?;
        if authority.contains('@') {
            return None;
        }
        let h = authority.to_ascii_lowercase();
        let e = self.entry(&h)?;
        Some(
            if GITHUB_HOSTS.contains(&h.as_str()) && e.username.is_empty() {
                format!("token {}", e.secret)
            } else if e.username.is_empty() {
                format!("Bearer {}", e.secret)
            } else {
                let pair = format!("{}:{}", e.username, e.secret);
                format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(pair)
                )
            },
        )
    }

    /// Hosts and user names, for Settings and the App Store.
    pub fn list(&self) -> Vec<(String, String)> {
        self.hosts
            .iter()
            .map(|(h, e)| (h.clone(), e.username.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn creds() -> (Dir, Credentials) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("appd-creds-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let c = Credentials::load(&d.join("credentials.json"));
        (Dir(d), c)
    }

    #[test]
    fn a_github_token_opens_files_and_packages() {
        let (d, mut c) = creds();
        c.set("https://GitHub.com/", "", "ghp_x").unwrap();
        assert_eq!(
            c.authorization("https://raw.githubusercontent.com/o/r/main/matte-repo.toml")
                .as_deref(),
            Some("token ghp_x")
        );
        let l = c.login_for("ghcr.io/o/app:latest").unwrap();
        assert_eq!((l.username.as_str(), l.secret.as_str()), ("token", "ghp_x"));
        // Kept for root only, and read back.
        use std::os::unix::fs::PermissionsExt;
        let p = d.path().join("credentials.json");
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            Credentials::load(&p).list(),
            vec![("github.com".into(), String::new())]
        );
    }

    #[test]
    fn never_sent_elsewhere_or_in_clear() {
        let (_d, mut c) = creds();
        c.set("registry.example.org", "me", "pw").unwrap();
        assert_eq!(
            c.authorization("https://registry.example.org/v2/")
                .as_deref(),
            Some("Basic bWU6cHc=")
        );
        assert!(c.authorization("http://registry.example.org/v2/").is_none());
        assert!(c
            .authorization("https://evil.example/registry.example.org")
            .is_none());
        assert!(c.authorization("https://x@registry.example.org/").is_none());
        assert!(c
            .authorization("https://raw.githubusercontent.com/o/r")
            .is_none());
        assert!(c.login_for("ghcr.io/o/app").is_none());
        assert!(c.login_for("oci:/tmp/layout").is_none());
        assert!(c.remove("registry.example.org").unwrap());
        assert!(c
            .authorization("https://registry.example.org/v2/")
            .is_none());
    }

    #[test]
    fn hosts_are_checked() {
        let (_d, mut c) = creds();
        assert!(c.set("a b", "u", "s").is_err());
        assert!(c.set("user@host", "u", "s").is_err());
        assert!(c.set("ghcr.io", "u", "").is_err());
        assert!(c.set("ghcr.io", "u:x", "s").is_err());
        assert!(c.set("ghcr.io", "u", "s\nX-Evil: 1").is_err());
        assert_eq!(
            host("Registry.Example.org:5000/v2").unwrap(),
            "registry.example.org:5000"
        );
    }
}
