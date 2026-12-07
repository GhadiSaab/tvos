//! App Store, run headless (no shell, no network): the repository's
//! policy/store.toml, the official tvos-repo.toml read from disk, and what
//! it does on OK. Headless, it says what it would do and never downloads.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// Run `script` after reading the official repository file, and shoot
/// the screen: the picture and what the app logged.
fn render(name: &str, script: &str) -> (PathBuf, String) {
    render_index(name, &repo_root().join("tvos-repo.toml"), script)
}

fn render_index(name: &str, index: &Path, script: &str) -> (PathBuf, String) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("store-render")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("shot.png");
    let repo = repo_root();
    let run = Command::new(env!("CARGO_BIN_EXE_tvos-store"))
        .args(["--headless", "--data", &dir.join("data").to_string_lossy()])
        .args([
            "--script",
            &format!("index:{} {script} shot:{}", index.display(), out.display()),
        ])
        .env("TVOS_POLICY_DIR", repo.join("policy"))
        .env(
            "TVOS_APPS_DIRS",
            format!(
                "{}:{}",
                repo.join("src/apps").display(),
                dir.join("apps").display()
            ),
        )
        .output()
        .expect("run tvos-store");
    let log = String::from_utf8_lossy(&run.stderr).into_owned();
    assert!(run.status.success(), "{log}");
    (out, log)
}

fn pixel(png_path: &Path, x: u32, y: u32) -> [u8; 3] {
    let decoder = png::Decoder::new(std::fs::File::open(png_path).unwrap());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (1920, 1080));
    let i = ((y * info.width + x) * 3) as usize;
    [buf[i], buf[i + 1], buf[i + 2]]
}

/// The middle of the first card's tile, and of the page's first button.
const CARD_1: (u32, u32) = (96 + 201, 54 + 190 + 113);
const BUTTON_1: (u32, u32) = (96 + 560 + 64 + 12, 54 + 80 + 315 - 36);
const WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];

#[test]
fn lists_the_official_repositorys_apps() {
    let (p, log) = render("grid", "");
    assert_eq!(pixel(&p, 10, 10), [0x0B, 0x0D, 0x10], "ground");
    assert_eq!(
        pixel(&p, CARD_1.0, CARD_1.1),
        [0x6B, 0x4F, 0xC8],
        "Jellyfin's tile, in its colour"
    );
    assert!(!log.contains("skipped"), "{log}");
}

#[test]
fn installs_the_latest_release() {
    // No release known yet: the page looks for it, and offers nothing.
    let (_, log) = render("looking", "ok ok");
    assert!(
        log.contains("store: looking up dev.dimmarr.jellyfin"),
        "{log}"
    );
    assert!(!log.contains("store: Install"), "{log}");

    let (p, _) = render("page", "release:dev.dimmarr.jellyfin@0.1.0 ok");
    assert_eq!(pixel(&p, BUTTON_1.0, BUTTON_1.1), WHITE, "Install focused");
    let (_, log) = render("install", "release:dev.dimmarr.jellyfin@0.1.0 ok ok");
    assert!(log.contains("store: Install dev.dimmarr.jellyfin"), "{log}");
}

#[test]
fn opens_updates_or_removes_an_installed_app() {
    // Installed: Open first, focused, so OK opens it.
    let current = "installed:dev.dimmarr.jellyfin@0.1.0 release:dev.dimmarr.jellyfin@0.1.0 ok";
    let (p, log) = render("open", &format!("{current} ok"));
    assert!(log.contains("store: Open dev.dimmarr.jellyfin"), "{log}");
    assert_eq!(pixel(&p, BUTTON_1.0, BUTTON_1.1), WHITE, "Open focused");

    // A newer release: Open, Update, then the ⋯.
    let (_, log) = render(
        "update",
        "installed:dev.dimmarr.jellyfin@0.0.1 release:dev.dimmarr.jellyfin@0.1.0 ok right ok",
    );
    assert!(log.contains("store: Update dev.dimmarr.jellyfin"), "{log}");

    // Removing is in the ⋯: a dialog with Cancel focused first.
    let (p, log) = render("remove-asked", &format!("{current} right ok"));
    assert!(!log.contains("store: Remove"), "{log}");
    assert_eq!(
        pixel(&p, 960 - 380 + 56 + 12, 540 + 170 - 56 - 36),
        WHITE,
        "Cancel focused"
    );
    let (_, log) = render("remove-cancelled", &format!("{current} right ok ok"));
    assert!(!log.contains("store: Remove"), "{log}");
    let (_, log) = render("remove", &format!("{current} right ok right ok"));
    assert!(log.contains("store: Remove dev.dimmarr.jellyfin"), "{log}");
}

#[test]
fn adds_a_repository() {
    // The last card opens Repositories.
    let (p, _) = render("repositories", "right right ok");
    assert_eq!(
        pixel(&p, 96 + 650, 54 + 230 + 48),
        WHITE,
        "the first row focused"
    );
    let (_, log) = render("add", "right right ok typed:DimMarr/tvos-jellyfin");
    assert!(
        log.contains("store: adding repository DimMarr/tvos-jellyfin"),
        "{log}"
    );
    let (_, log) = render("add-bad", "right right ok typed:not-a-repository");
    assert!(!log.contains("store: adding repository"), "{log}");
    let (_, log) = render("add-twice", "right right ok typed:RichardDorian/tvos");
    assert!(
        !log.contains("store: adding repository"),
        "already there: {log}"
    );
}

/// A format 2 repository: a sandboxed app, its permissions on its page,
/// and installing it (through appd, which headless runs never reach).
#[test]
fn offers_a_sandboxed_app() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("store-render");
    std::fs::create_dir_all(&dir).unwrap();
    let index = dir.join("format-2.toml");
    std::fs::write(
        &index,
        r##"format = 2
name = "Sandboxed"
[[apps]]
id = "org.example.player"
oci = "ghcr.io/example/player"
name = "Player"
summary = "Plays things"
color = "#C0392B"
keys = [{ id = "k", pem = """
-----BEGIN PUBLIC KEY-----
x
-----END PUBLIC KEY-----
""" }]
"##,
    )
    .unwrap();
    let (p, log) = render_index("oci-grid", &index, "");
    assert!(!log.contains("skipped"), "{log}");
    assert_eq!(
        pixel(&p, CARD_1.0 - 120, CARD_1.1),
        [0xC0, 0x39, 0x2B],
        "its tile"
    );
    let (p, _) = render_index(
        "oci-page",
        &index,
        "oci-release:org.example.player@1.2.0 ok",
    );
    assert_eq!(pixel(&p, BUTTON_1.0, BUTTON_1.1), WHITE, "Install focused");
    let (_, log) = render_index(
        "oci-install",
        &index,
        "oci-release:org.example.player@1.2.0 ok ok",
    );
    assert!(log.contains("store: Install org.example.player"), "{log}");
}
