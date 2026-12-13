//! Apps (decision 0022): which there are (`Registry`), the ones running
//! (`process`), and what they publish for Home (`content`).

pub mod cache;
pub mod content;
pub mod process;
pub mod sandbox;
pub mod sandbox_apis;
pub mod sandbox_audio;
pub mod stream_pipes;

use std::path::{Path, PathBuf};
use matte_app::manifest::{self, Manifest};
use matte_app::uri::{Pattern, Uri};
use matte_ipc::app::AppSource;
use matte_policy::AppsPolicy;

/// Where appd keeps the apps it installed (decision 0038).
pub const SANDBOXED_APPS: &str = "/data/appd/apps";

/// An app the system can start.
#[derive(Debug, Clone)]
pub struct Entry {
    pub manifest: Manifest,
    pub source: AppSource,
    /// Installed by appd from an OCI artifact and run in its sandbox
    /// (decision 0037); `source` is then `Installed`.
    pub sandboxed: bool,
}

impl Entry {
    /// May use the system API.
    pub fn system(&self) -> bool {
        self.source == AppSource::System
    }
}

/// A folder that should have been an app and isn't.
#[derive(Debug, Clone)]
pub struct Broken {
    pub dir: PathBuf,
    pub source: AppSource,
    pub error: String,
}

/// Every app, in the order Home shows them.
#[derive(Debug, Default)]
pub struct Registry {
    pub apps: Vec<Entry>,
    pub broken: Vec<Broken>,
    /// apps.toml's choices of handler: (pattern, app id).
    defaults: Vec<(Pattern, String)>,
}

impl Registry {
    /// The apps in the policy's folders.
    pub fn load(policy: &AppsPolicy) -> Self {
        Self::scan(&policy.app_dirs(), policy)
    }

    /// The apps in `dirs` (the first holds the system's), ordered and
    /// with the handlers chosen by `policy`.
    pub fn scan(dirs: &[PathBuf], policy: &AppsPolicy) -> Self {
        let mut r = Registry::default();
        for (n, dir) in dirs.iter().enumerate() {
            let source = if n == 0 {
                AppSource::System
            } else {
                AppSource::Installed
            };
            let mut folders: Vec<PathBuf> = match std::fs::read_dir(dir) {
                Ok(rd) => rd
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.join("app.toml").is_file())
                    .collect(),
                Err(e) => {
                    log::info!("apps: {}: {e}", dir.display());
                    continue;
                }
            };
            folders.sort();
            for folder in folders {
                match manifest::load(&folder) {
                    Ok(m) => match r.apps.iter().find(|a| a.manifest.id == m.id) {
                        Some(first) => r.broken.push(Broken {
                            dir: folder,
                            source,
                            error: format!(
                                "{} is already the id of {}",
                                m.id,
                                first.manifest.dir.display()
                            ),
                        }),
                        None => r.apps.push(Entry {
                            manifest: m,
                            source,
                            sandboxed: false,
                        }),
                    },
                    Err(e) => {
                        log::warn!("apps: {}: {e}", folder.display());
                        r.broken.push(Broken {
                            dir: folder,
                            source,
                            error: e,
                        });
                    }
                }
            }
        }
        r.add_sandboxed(Path::new(SANDBOXED_APPS));
        let rank = |a: &Entry| {
            policy
                .order
                .iter()
                .position(|id| *id == a.manifest.id)
                .unwrap_or(usize::MAX)
        };
        r.apps.sort_by(|a, b| {
            rank(a).cmp(&rank(b)).then_with(|| {
                a.manifest
                    .name
                    .to_lowercase()
                    .cmp(&b.manifest.name.to_lowercase())
            })
        });
        for (pattern, id) in &policy.uri {
            match Pattern::parse(pattern) {
                Ok(p) => r.defaults.push((p, id.clone())),
                Err(e) => log::warn!("apps.toml: {e}"),
            }
        }
        log::info!(
            "apps: {} ({}){}",
            r.apps.len(),
            r.apps
                .iter()
                .map(|a| a.manifest.id.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            if r.broken.is_empty() {
                String::new()
            } else {
                format!(", {} refused", r.broken.len())
            }
        );
        r
    }

    /// Apps appd installed (decision 0038): their manifests, checked at
    /// install, in `<dir>/<id>/current/manifest.json`, and their banner
    /// layer, if the artifact had one, next to it (`banner.png`). Without
    /// one, the tile shows the colour and two letters.
    pub fn add_sandboxed(&mut self, dir: &Path) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut found: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        found.sort();
        for app_dir in found {
            let path = app_dir.join("current/manifest.json");
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let m = match matte_app_manifest::parse(&bytes) {
                Ok(m) => m,
                Err(e) => {
                    self.broken.push(Broken {
                        dir: app_dir,
                        source: AppSource::Sandboxed,
                        error: e.to_string(),
                    });
                    continue;
                }
            };
            if let Some(first) = self.get(&m.id) {
                self.broken.push(Broken {
                    dir: app_dir,
                    source: AppSource::Sandboxed,
                    error: format!(
                        "{} is already the id of {}",
                        m.id,
                        first.manifest.dir.display()
                    ),
                });
                continue;
            }
            let color = m
                .color
                .as_deref()
                .and_then(|c| u32::from_str_radix(c.trim_start_matches('#'), 16).ok())
                .unwrap_or(0x3A3F4B);
            let mono = m
                .mono
                .clone()
                .unwrap_or_else(|| m.name.chars().take(2).collect());
            let handles = m
                .handles
                .iter()
                .filter_map(|h| Pattern::parse(h).ok())
                .collect();
            self.apps.push(Entry {
                manifest: Manifest {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    version: m.version.clone(),
                    exec: PathBuf::new(),
                    args: Vec::new(),
                    color,
                    mono,
                    banner: Some(app_dir.join("current/banner.png"))
                        .filter(|p| p.is_file())
                        .unwrap_or_default(),
                    icon: PathBuf::new(),
                    handles,
                    provides: Vec::new(),
                    dir: app_dir,
                },
                source: AppSource::Sandboxed,
                sandboxed: true,
            });
        }
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.apps.iter().find(|a| a.manifest.id == id)
    }

    /// The app that opens `uri`: the one apps.toml names for the most
    /// specific pattern matching it (if that app handles it), else the
    /// handler with the most specific pattern, a system app before an
    /// installed one, then the first by id.
    pub fn resolve(&self, uri: &str) -> Option<&Entry> {
        let u = Uri::parse(uri)?;
        let handles = |a: &Entry| {
            a.manifest
                .handles
                .iter()
                .filter(|p| p.matches(&u))
                .map(Pattern::specificity)
                .max()
        };
        let chosen = self
            .defaults
            .iter()
            .filter(|(p, _)| p.matches(&u))
            .max_by_key(|(p, _)| p.specificity())
            .and_then(|(p, id)| match self.get(id) {
                Some(a) if handles(a).is_some() => Some(a),
                _ => {
                    log::warn!("apps.toml: {id} is to open {p} links but doesn't (not installed, or not in its manifest)");
                    None
                }
            });
        chosen.or_else(|| {
            self.apps
                .iter()
                .filter_map(|a| Some((handles(a)?, a)))
                .max_by(|(sa, a), (sb, b)| {
                    sa.cmp(sb)
                        .then_with(|| a.system().cmp(&b.system()))
                        .then_with(|| b.manifest.id.cmp(&a.manifest.id))
                })
                .map(|(_, a)| a)
        })
    }

    /// The patterns apps.toml makes `id` the one to open.
    pub fn defaults_of(&self, id: &str) -> Vec<String> {
        self.defaults
            .iter()
            .filter(|(_, a)| a == id)
            .map(|(p, _)| p.to_string())
            .collect()
    }
}

/// The apps on Home, in order (decision 0023): those the viewer ordered
/// first, then the others in `all`'s order (apps.toml's), less those the
/// viewer removed from Home. Ids that aren't apps any more are skipped.
pub fn home_list(all: &[&str], order: &[String], hidden: &[String]) -> Vec<String> {
    let shown = |id: &str| !hidden.iter().any(|h| h == id);
    let mut out: Vec<String> = Vec::new();
    for id in order
        .iter()
        .map(String::as_str)
        .filter(|id| all.contains(id) && shown(id))
    {
        if !out.iter().any(|o| o == id) {
            out.push(id.to_string());
        }
    }
    for id in all.iter().filter(|id| shown(id)) {
        if !out.iter().any(|o| o == id) {
            out.push(id.to_string());
        }
    }
    out
}

/// Where an app keeps its own files: `<data>/app-data/<id>`.
pub fn data_dir(id: &str) -> PathBuf {
    matte_settings::data_dir().join("app-data").join(id)
}

/// Where a program named without a slash is: next to the shell's own
/// binary (/usr/bin on the box, target/debug in development), else PATH.
pub fn find_exec(exec: &Path) -> PathBuf {
    if exec.components().count() > 1 || exec.is_absolute() {
        return exec.to_path_buf();
    }
    if let Some(here) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(exec)))
    {
        if here.is_file() {
            return here;
        }
    }
    exec.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(root: &Path, folder: &str, id: &str, handles: &str) {
        let d = root.join(folder);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("app.toml"),
            format!("id = \"{id}\"\nname = \"{folder}\"\nversion = \"1\"\nexec = \"x\"\ncolor = \"#000000\"\nbanner = \"banner.png\"\nicon = \"icon.png\"\nhandles = [{handles}]\n"),
        )
        .unwrap();
    }

    fn policy(text: &str) -> AppsPolicy {
        AppsPolicy::parse(
            Path::new("apps.toml"),
            &format!("dirs = [\"/x\"]\nstop_timeout_ms = 1000\n{text}"),
        )
        .unwrap()
    }

    #[test]
    fn home_follows_the_viewers_order_then_the_policys() {
        let all = ["files", "settings", "hello", "movies"];
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            home_list(&all, &[], &[]),
            s(&all),
            "nothing chosen: apps.toml's order"
        );
        assert_eq!(
            home_list(&all, &s(&["hello", "files"]), &[]),
            s(&["hello", "files", "settings", "movies"])
        );
        assert_eq!(
            home_list(&all, &s(&["hello", "gone"]), &s(&["files"])),
            s(&["hello", "settings", "movies"]),
            "hidden and uninstalled left out"
        );
        assert_eq!(
            home_list(&all, &[], &s(&["files", "settings", "hello", "movies"])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn scans_orders_and_resolves() {
        let root = std::env::temp_dir().join(format!("matte-apps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (sys, data) = (root.join("sys"), root.join("data"));
        app(&sys, "files", "matte.files", "\"file\"");
        app(&sys, "settings", "matte.settings", "\"settings\"");
        app(&data, "movies", "org.example.movies", "\"tmdb\", \"file\"");
        app(&data, "shows", "org.example.shows", "\"tmdb://show\"");
        app(&data, "fake", "matte.files", "\"file\"");
        std::fs::create_dir_all(data.join("broken")).unwrap();
        std::fs::write(data.join("broken/app.toml"), "id = 3").unwrap();
        let p = policy("order = [\"matte.settings\"]");
        let r = Registry::scan(&[sys.clone(), data.clone()], &p);
        let ids: Vec<&str> = r.apps.iter().map(|a| a.manifest.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "matte.settings",
                "matte.files",
                "org.example.movies",
                "org.example.shows"
            ],
            "policy order, then by name"
        );
        assert_eq!(r.broken.len(), 2, "a taken id and a bad manifest");
        assert!(r.get("matte.files").unwrap().system());
        assert!(!r.get("org.example.movies").unwrap().system());

        let who = |u: &str| r.resolve(u).map(|a| a.manifest.id.clone());
        assert_eq!(
            who("tmdb://movie/1003596").as_deref(),
            Some("org.example.movies")
        );
        assert_eq!(
            who("tmdb://show/1396/1/1").as_deref(),
            Some("org.example.shows"),
            "the more specific pattern"
        );
        assert_eq!(
            who("file:///run/media/A/x.mkv").as_deref(),
            Some("matte.files"),
            "a system app first"
        );
        assert_eq!(who("https://example.com"), None);
        assert_eq!(who("not a uri"), None);

        // apps.toml decides, for the apps that handle the URI.
        let p = policy("[uri]\n\"file\" = \"org.example.movies\"\n\"tmdb://show\" = \"org.example.movies\"\n\"tmdb\" = \"org.example.shows\"");
        let r = Registry::scan(&[sys, data], &p);
        let who = |u: &str| r.resolve(u).map(|a| a.manifest.id.clone());
        assert_eq!(who("file:///x").as_deref(), Some("org.example.movies"));
        assert_eq!(
            who("tmdb://show/1").as_deref(),
            Some("org.example.movies"),
            "the most specific entry"
        );
        assert_eq!(
            who("tmdb://movie/1").as_deref(),
            Some("org.example.movies"),
            "shows doesn't handle movies: the entry is ignored"
        );
        assert_eq!(r.defaults_of("org.example.movies"), ["file", "tmdb://show"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
