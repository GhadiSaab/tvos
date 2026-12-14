//! Repositories (decision 0028, docs/apps/repository.md): where one is, and
//! what its `matte-repo.toml` lists.
//!
//! A wrong header or a file that can't be read fails the whole repository;
//! a wrong `[[apps]]` entry is skipped with why, and the rest loads.

use serde::Deserialize;
use std::collections::HashSet;

/// The newest `format` this store reads: 2 adds apps published as signed
/// OCI artifacts (`oci` and `keys`, decision 0036) next to format 1's
/// GitHub releases (`source`).
pub const FORMAT: u32 = 2;

/// The tag the store installs from an OCI repository: the latest release
/// (docs/apps/oci-publishing.md). It is resolved to a digest first, and
/// that digest is what gets installed.
pub const OCI_TAG: &str = "latest";

/// The categories an app may have.
pub const CATEGORIES: [&str; 5] = ["video", "music", "games", "tools", "other"];

/// Where a repository's file is, from what was typed: `owner/repo` (its
/// default branch), `owner/repo@ref`, or an `https` URL. A github.com link
/// to a repository (as a browser shows it) counts as `owner/repo`: it is
/// what people copy, and the page itself is never a repository file.
pub fn locate(text: &str) -> Result<String, String> {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix("https://") {
        let rest = rest.strip_prefix("www.").unwrap_or(rest);
        if let Some(path) = rest.strip_prefix("github.com/") {
            let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
            match parts.as_slice() {
                [o, r] => return locate(&format!("{o}/{}", r.trim_end_matches(".git"))),
                [o, r, "tree", git_ref @ ..] if !git_ref.is_empty() => {
                    return locate(&format!("{o}/{r}@{}", git_ref.join("/")))
                }
                _ => {}
            }
        }
        if rest.is_empty() || rest.contains(char::is_whitespace) {
            return Err(format!("{t} isn't a link"));
        }
        return Ok(t.to_string());
    }
    if t.starts_with("http://") {
        return Err("A repository is read over https only".into());
    }
    let (repo, git_ref) = match t.split_once('@') {
        Some((r, g)) => (r, Some(g)),
        None => (t, None),
    };
    let Some((owner, name)) = repo.split_once('/') else {
        return Err("Type owner/repository, owner/repository@branch, or an https link".into());
    };
    if !github_name(owner) || !github_name(name) {
        return Err(format!("{repo} isn't a GitHub repository's name"));
    }
    let git_ref = match git_ref {
        Some(g)
            if g.is_empty()
                || g.starts_with(['/', '.'])
                || g.contains("..")
                || g.contains(char::is_whitespace) =>
        {
            return Err(format!("{g} isn't a branch or a tag"))
        }
        Some(g) => g,
        None => "HEAD",
    };
    Ok(format!(
        "https://raw.githubusercontent.com/{owner}/{name}/{git_ref}/matte-repo.toml"
    ))
}

/// A GitHub owner's or repository's name.
pub fn github_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !s.starts_with('.')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A repository's file, read and checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Index {
    pub name: String,
    pub description: String,
    pub homepage: Option<String>,
    pub apps: Vec<StoreApp>,
    /// Entries that can't be installed, each with why. Those with an id
    /// of their own are in `apps` all the same (`Source::Unavailable`).
    pub skipped: Vec<String>,
}

/// Where an app's releases are: an OCI repository (`ghcr.io/owner/app`),
/// signed artifacts the system installs and runs in their sandbox
/// (decisions 0035 to 0038, 0060). The packages of GitHub releases
/// (`source = "github:…"`, decision 0029) aren't installed any more.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Oci(String),
    /// An entry that can't be installed, kept so that the store still
    /// shows it: why, as its page says instead of Install.
    Unavailable(String),
}

impl Source {
    /// Who makes it: the OCI repository's first part.
    pub fn maker(&self) -> &str {
        match self {
            Source::Oci(r) => r.split('/').nth(1).unwrap_or(r),
            Source::Unavailable(_) => "",
        }
    }

    /// Where it is, as a page shows it.
    pub fn place(&self) -> String {
        match self {
            Source::Oci(r) => r.clone(),
            Source::Unavailable(_) => String::new(),
        }
    }
}

/// One app a repository lists.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreApp {
    pub id: String,
    pub source: Source,
    pub name: String,
    pub summary: String,
    pub description: String,
    pub color: String,
    pub mono: String,
    /// URLs, relative paths already resolved.
    pub icon: Option<String>,
    pub screenshots: Vec<String>,
    pub categories: Vec<String>,
    pub prerelease: bool,
    pub min_os: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIndex {
    format: u32,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    apps: Vec<toml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawApp {
    id: String,
    #[serde(default)]
    source: Option<String>,
    /// Format 2: the OCI repository and its signing keys (appd reads the
    /// keys, see `matte_app_trust::repo`).
    #[serde(default)]
    oci: Option<String>,
    #[serde(default)]
    keys: Option<toml::Value>,
    name: String,
    summary: String,
    color: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    mono: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    screenshots: Vec<String>,
    #[serde(default)]
    categories: Vec<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    min_os: Option<String>,
}

/// Read a repository's file, fetched from `url`. `system` holds the ids of
/// system apps, which an entry can't take.
pub fn parse(url: &str, text: &str, system: &HashSet<String>) -> Result<Index, String> {
    // The format first, alone: a newer file is refused with that reason,
    // not with whatever key it added.
    let format = toml::from_str::<toml::Table>(text)
        .map_err(|e| format!("it isn't a repository file ({})", e.message()))?
        .get("format")
        .and_then(|f| f.as_integer());
    match format {
        None => return Err("it isn't a repository file (no format)".into()),
        Some(f) if f > FORMAT as i64 => {
            return Err(format!(
                "it is format {f}, and this version of Matte reads format {FORMAT}: update Matte"
            ))
        }
        Some(f) if f < 1 => return Err(format!("format {f} doesn't exist")),
        _ => {}
    }
    let raw: RawIndex =
        toml::from_str(text).map_err(|e| format!("its header is wrong ({})", e.message()))?;
    let _ = raw.format;
    if raw.name.trim().is_empty() {
        return Err("it has no name".into());
    }
    if let Some(h) = raw
        .homepage
        .as_deref()
        .filter(|h| !h.starts_with("https://"))
    {
        return Err(format!("its homepage {h} isn't https"));
    }
    let mut apps: Vec<StoreApp> = Vec::new();
    let mut skipped = Vec::new();
    for (n, value) in raw.apps.into_iter().enumerate() {
        let label = value
            .get("id")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| format!("entry {}", n + 1));
        let r = value
            .clone()
            .try_into::<RawApp>()
            .map_err(|e| e.message().to_string())
            .and_then(|a| app(url, a, format.unwrap_or(1)));
        match r {
            Ok(a) if apps.iter().any(|o| o.id == a.id) => {
                skipped.push(format!("{label}: listed twice"))
            }
            Ok(a) if system.contains(&a.id) => {
                skipped.push(format!("{label}: a system app has this id"))
            }
            Ok(a) => apps.push(a),
            Err(e) => {
                if let Some(a) = unavailable(url, &value, &e)
                    .filter(|a| !apps.iter().any(|o| o.id == a.id) && !system.contains(&a.id))
                {
                    apps.push(a);
                }
                skipped.push(format!("{label}: {e}"));
            }
        }
    }
    Ok(Index {
        name: raw.name,
        description: raw.description,
        homepage: raw.homepage,
        apps,
        skipped,
    })
}

/// An OCI repository without tag or digest: `registry/path`, the registry
/// a host name (with a port, maybe).
pub fn oci_repository(r: &str) -> bool {
    let Some((registry, path)) = r.split_once('/') else {
        return false;
    };
    let host = registry.split(':').next().unwrap_or("");
    !host.is_empty()
        && host.contains('.')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        && registry
            .split(':')
            .nth(1)
            .is_none_or(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        && !path.is_empty()
        && path.split('/').all(|seg| {
            !seg.is_empty()
                && seg.chars().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')
                })
        })
}

/// An app's id, as app.toml's rule (docs/apps/manifest.md).
pub fn app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with(['.', '-'])
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
}

fn app(url: &str, a: RawApp, format: i64) -> Result<StoreApp, String> {
    if !app_id(&a.id) {
        return Err("id: lowercase letters, digits, dots and dashes only".into());
    }
    let source = match (&a.source, &a.oci) {
        (Some(src), None) => {
            return Err(format!(
                "source {src}: packages aren't installed any more, only signed OCI artifacts (oci = …)"
            ))
        }
        (None, Some(_)) if format < 2 => return Err("oci: needs format = 2".into()),
        (None, Some(oci)) => {
            if !oci_repository(oci) {
                return Err(format!(
                    "oci {oci}: a registry and a repository, like ghcr.io/owner/app"
                ));
            }
            match &a.keys {
                Some(toml::Value::Array(k)) if !k.is_empty() => {}
                _ => return Err("keys: an oci app needs its signing keys".into()),
            }
            Source::Oci(oci.clone())
        }
        (Some(_), Some(_)) => return Err("source and oci: one or the other".into()),
        (None, None) => return Err("source or oci: where its releases are".into()),
    };
    if a.name.trim().is_empty() {
        return Err("name is empty".into());
    }
    if a.color.len() != 7
        || !a.color.starts_with('#')
        || !a.color[1..].chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(format!("color {}: #RRGGBB", a.color));
    }
    if let Some(c) = a
        .categories
        .iter()
        .find(|c| !CATEGORIES.contains(&c.as_str()))
    {
        return Err(format!("category {c}: one of {}", CATEGORIES.join(", ")));
    }
    let prerelease = match a.channel.as_deref() {
        None | Some("stable") => false,
        Some("prerelease") => true,
        Some(c) => return Err(format!("channel {c}: stable or prerelease")),
    };
    if let Some(v) = a.min_os.as_deref().filter(|v| version(v).is_none()) {
        return Err(format!("min_os {v}: a version, like 0.4"));
    }
    let mono = a
        .mono
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| a.name.chars().take(2).collect());
    Ok(StoreApp {
        icon: a.icon.as_deref().map(|p| resolve(url, p)).transpose()?,
        screenshots: a
            .screenshots
            .iter()
            .map(|p| resolve(url, p))
            .collect::<Result<_, _>>()?,
        id: a.id,
        source,
        name: a.name,
        summary: a.summary,
        description: a.description,
        color: a.color,
        mono,
        categories: a.categories,
        prerelease,
        min_os: a.min_os,
    })
}

/// An entry that can't be installed (`why`), as the store shows it all
/// the same: what of it reads, defaults for the rest. None without an id.
fn unavailable(url: &str, value: &toml::Value, why: &str) -> Option<StoreApp> {
    let text = |k: &str| value.get(k).and_then(|v| v.as_str()).unwrap_or("").trim();
    let id = text("id");
    if !app_id(id) {
        return None;
    }
    let name = match text("name") {
        "" => id,
        n => n,
    };
    let color = match text("color") {
        c if c.len() == 7
            && c.starts_with('#')
            && c[1..].chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            c
        }
        _ => "#2D2A27",
    };
    let strings = |k: &str| -> Vec<String> {
        value
            .get(k)
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(String::from))
            .collect()
    };
    let why = if value.get("source").is_some() && value.get("oci").is_none() {
        "Its maker still publishes it as an old package: Matte now installs only signed, sandboxed apps.".to_string()
    } else {
        format!("Its repository lists it wrong ({why}).")
    };
    Some(StoreApp {
        id: id.into(),
        source: Source::Unavailable(why),
        name: name.into(),
        summary: text("summary").into(),
        description: text("description").into(),
        color: color.into(),
        mono: match text("mono") {
            "" => name.chars().take(2).collect(),
            m => m.into(),
        },
        icon: Some(text("icon"))
            .filter(|i| !i.is_empty())
            .and_then(|i| resolve(url, i).ok()),
        screenshots: strings("screenshots")
            .iter()
            .filter_map(|p| resolve(url, p).ok())
            .collect(),
        categories: strings("categories")
            .into_iter()
            .filter(|c| CATEGORIES.contains(&c.as_str()))
            .collect(),
        prerelease: false,
        min_os: None,
    })
}

/// A picture's place: an `https` URL, or a path next to the repository's
/// file.
pub fn resolve(base: &str, path: &str) -> Result<String, String> {
    if path.starts_with("https://") {
        return Ok(path.to_string());
    }
    if path.is_empty()
        || path.contains("://")
        || path.starts_with('/')
        || path.split('/').any(|s| s == ".." || s.is_empty())
    {
        return Err(format!(
            "{path}: a path next to the repository file, or an https URL"
        ));
    }
    let dir = &base[..base.rfind('/').map(|i| i + 1).unwrap_or(base.len())];
    Ok(format!("{dir}{path}"))
}

/// A version's numbers ("0.4.1": [0, 4, 1]); anything after a `-` or `+`
/// (a prerelease, a build) is left out.
pub fn version(v: &str) -> Option<Vec<u64>> {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
    core.split('.')
        .map(|n| n.parse().ok())
        .collect::<Option<Vec<u64>>>()
        .filter(|n| !n.is_empty())
}

/// `a` is older than `b`, by their numbers (missing ones are 0).
pub fn older(a: &str, b: &str) -> bool {
    match (version(a), version(b)) {
        (Some(mut a), Some(mut b)) => {
            let n = a.len().max(b.len());
            a.resize(n, 0);
            b.resize(n, 0);
            a < b
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &str = "https://raw.githubusercontent.com";

    #[test]
    fn locates_what_was_typed() {
        let main = format!("{RAW}/DimMarr/tvos-jellyfin/HEAD/matte-repo.toml");
        assert_eq!(locate("DimMarr/tvos-jellyfin"), Ok(main.clone()));
        assert_eq!(
            locate(" https://github.com/DimMarr/tvos-jellyfin "),
            Ok(main.clone())
        );
        assert_eq!(
            locate("https://www.github.com/DimMarr/tvos-jellyfin.git"),
            Ok(main)
        );
        assert_eq!(
            locate("o/r@v1.0"),
            Ok(format!("{RAW}/o/r/v1.0/matte-repo.toml"))
        );
        assert_eq!(
            locate("https://github.com/o/r/tree/feat/x"),
            Ok(format!("{RAW}/o/r/feat/x/matte-repo.toml"))
        );
        assert_eq!(
            locate("https://apps.example.org/tv/repo.toml"),
            Ok("https://apps.example.org/tv/repo.toml".into())
        );
        for bad in [
            "tvos-jellyfin",
            "http://example.org/r.toml",
            "../etc/passwd",
            "o/r@../x",
            "o/r@",
            "o r/x",
        ] {
            assert!(locate(bad).is_err(), "{bad}");
        }
    }

    fn system() -> HashSet<String> {
        ["matte.files".to_string()].into()
    }

    const URL: &str = "https://raw.githubusercontent.com/o/apps/HEAD/matte-repo.toml";

    #[test]
    fn reads_the_official_repository() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../matte-repo.toml"
        ))
        .unwrap();
        let i = parse(URL, &text, &system()).unwrap();
        assert_eq!(i.name, "Matte");
        // Entries still published as packages only are left out.
        assert!(
            i.skipped.iter().all(|s| s.contains("packages")),
            "{:?}",
            i.skipped
        );
        let j = i
            .apps
            .iter()
            .find(|a| a.id == "dev.dimmarr.jellyfin")
            .expect("Jellyfin is listed");
        assert!(matches!(&j.source, Source::Oci(r) if r.starts_with("ghcr.io/dimmarr/")));
        let e = i
            .apps
            .iter()
            .find(|a| a.id == "dev.ghadisaab.encore")
            .expect("Encore is listed");
        assert_eq!(e.source, Source::Oci("ghcr.io/ghadisaab/encore".into()));
        let c = i
            .apps
            .iter()
            .find(|a| a.id == "dev.ghadisaab.cobalt")
            .expect("Cobalt is listed");
        assert_eq!(c.source, Source::Oci("ghcr.io/ghadisaab/matte-cobalt".into()));
    }

    #[test]
    fn reads_the_documented_example() {
        let text = r##"
format = 2
name = "Matte Community"
description = "Apps from the community."
homepage = "https://github.com/example/tvos-apps"

[[apps]]
id = "org.example.hello"
oci = "ghcr.io/example/hello"
keys = [{ id = "k", pem = """
-----BEGIN PUBLIC KEY-----
x
-----END PUBLIC KEY-----
""" }]
name = "Hello"
summary = "Says hello."
description = "Longer text for the detail screen."
color = "#6A4BC4"
icon = "icons/hello.png"
screenshots = ["shots/hello-1.png", "https://cdn.example.org/2.png"]
categories = ["tools"]
channel = "prerelease"
min_os = "0.4"
"##;
        let i = parse(URL, text, &system()).unwrap();
        let a = &i.apps[0];
        assert_eq!(
            (a.mono.as_str(), a.prerelease, a.min_os.as_deref()),
            ("He", true, Some("0.4"))
        );
        assert_eq!(
            a.icon.as_deref(),
            Some("https://raw.githubusercontent.com/o/apps/HEAD/icons/hello.png")
        );
        assert_eq!(a.screenshots[1], "https://cdn.example.org/2.png");
    }

    #[test]
    fn reads_oci_entries_in_format_2() {
        let key = "keys = [{ id = \"k\", pem = \"\"\"\n-----BEGIN PUBLIC KEY-----\nx\n-----END PUBLIC KEY-----\n\"\"\" }]";
        let entry = |id: &str, extra: &str| {
            format!("[[apps]]\nid = \"{id}\"\nname = \"N\"\nsummary = \"\"\ncolor = \"#000000\"\n{extra}\n")
        };
        let text = format!(
            "format = 2\nname = \"R\"\n{}{}{}{}{}{}",
            entry("oci", &format!("oci = \"ghcr.io/o/app\"\n{key}")),
            entry("gh", "source = \"github:o/r\""),
            entry("nokeys", "oci = \"ghcr.io/o/a\""),
            entry(
                "both",
                &format!("source = \"github:o/r\"\noci = \"ghcr.io/o/a\"\n{key}")
            ),
            entry("tagged", &format!("oci = \"ghcr.io/o/a:1.0\"\n{key}")),
            entry("ghkeys", &format!("source = \"github:o/r\"\n{key}")),
        );
        let i = parse(URL, &text, &system()).unwrap();
        let installable: Vec<_> = i
            .apps
            .iter()
            .filter(|a| matches!(a.source, Source::Oci(_)))
            .map(|a| (a.id.as_str(), a.source.clone()))
            .collect();
        assert_eq!(installable, [("oci", Source::Oci("ghcr.io/o/app".into()))]);
        // The others are shown all the same, with why they can't be.
        let why = |id: &str| match &i.apps.iter().find(|a| a.id == id).unwrap().source {
            Source::Unavailable(w) => w.clone(),
            s => panic!("{id}: {s:?}"),
        };
        assert!(why("gh").contains("old package"));
        assert!(why("nokeys").contains("signing keys"));
        assert_eq!(i.skipped.len(), 5, "{:?}", i.skipped);
        assert!(i.skipped.iter().any(|s| s.contains("packages")));
        // Format 1 has no oci.
        let old = format!(
            "format = 1\nname = \"R\"\n{}",
            entry("oci", &format!("oci = \"ghcr.io/o/app\"\n{key}"))
        );
        assert!(parse(URL, &old, &system()).unwrap().skipped[0].contains("format = 2"));
        for good in [
            "ghcr.io/o/a",
            "localhost.lan:5000/a/b/c",
            "registry.example.org/a_b",
        ] {
            assert!(oci_repository(good), "{good}");
        }
        for bad in [
            "ghcr.io",
            "o/a",
            "ghcr.io/O/a",
            "ghcr.io/o/a:1",
            "ghcr.io/o/a@sha256:x",
            "ghcr.io//a",
            "ghcr.io:/a",
        ] {
            assert!(!oci_repository(bad), "{bad}");
        }
    }

    #[test]
    fn a_bad_entry_is_skipped_a_bad_header_fails() {
        let key = "keys = [{ id = \"k\", pem = \"\"\"\n-----BEGIN PUBLIC KEY-----\nx\n-----END PUBLIC KEY-----\n\"\"\" }]";
        let entry = |id: &str, extra: &str| {
            format!("[[apps]]\nid = \"{id}\"\noci = \"ghcr.io/o/{}\"\n{key}\nname = \"N\"\nsummary = \"\"\ncolor = \"#000000\"\n{extra}\n", id.to_lowercase())
        };
        let text = format!(
            "format = 2\nname = \"R\"\n{}{}{}{}{}{}{}{}",
            entry("good", ""),
            entry("good", ""),
            entry("matte.files", ""),
            entry("Bad.Id", ""),
            entry("cat", "categories = [\"news\"]"),
            entry("pic", "icon = \"../secret.png\""),
            entry("typo", "colour = \"#000000\""),
            "[[apps]]\nid = \"src\"\nsource = \"gitlab:o/r\"\nname = \"N\"\nsummary = \"\"\ncolor = \"#000000\"\n",
        );
        let i = parse(URL, &text, &system()).unwrap();
        assert_eq!(
            i.apps
                .iter()
                .filter(|a| matches!(a.source, Source::Oci(_)))
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            ["good"]
        );
        // Shown, but not installable: those with an id of their own; not
        // the second "good", the system app's id or a bad id.
        assert_eq!(
            i.apps.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            ["good", "cat", "pic", "typo", "src"]
        );
        let pic = i.apps.iter().find(|a| a.id == "pic").unwrap();
        assert_eq!(pic.icon, None, "its bad picture left out");
        assert_eq!(i.skipped.len(), 7, "{:?}", i.skipped);
        assert!(i.skipped[1].contains("system app"));

        assert!(
            parse(URL, "format = 3\nname = \"R\"\nwhatever = 1", &system())
                .unwrap_err()
                .contains("update Matte")
        );
        assert!(parse(URL, "name = \"R\"", &system()).is_err());
        assert!(
            parse(URL, "format = 1\nname = \"R\"\nextra = 1", &system()).is_err(),
            "an unknown key in the header"
        );
        assert!(parse(URL, "<html>", &system()).is_err());
        assert!(
            parse(URL, "format = 1\nname = \"R\"", &system())
                .unwrap()
                .apps
                .is_empty(),
            "no apps: empty"
        );
    }

    #[test]
    fn compares_versions() {
        assert!(older("0.3.9", "0.4"));
        assert!(!older("0.4", "0.4.0"));
        assert!(!older("1.0.0", "0.9"));
        assert!(older("v0.1.0", "0.1.1-beta.1"));
        assert!(!older("x", "1"));
    }
}
