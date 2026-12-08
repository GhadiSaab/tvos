//! Renders screens through the real binary (headless backend) and checks
//! pixels that the design system pins down: ground colour, focus ring,
//! focused-row fill, panel surface.

use std::path::{Path, PathBuf};
use std::process::Command;

const GROUND: [u8; 3] = [0x0B, 0x0D, 0x10];
const FOCUS: [u8; 3] = [0xFF, 0xFF, 0xFF];
const SURFACE_1: [u8; 3] = [0x15, 0x18, 0x1D];

fn render(name: &str, script: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("render");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join(format!("{name}.png"));
    // Factory settings every run (what an app published is kept).
    let _ = std::fs::remove_file(dir.join(format!("data-{name}/settings.toml")));
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let status = Command::new(env!("CARGO_BIN_EXE_tvos-shell"))
        .args([
            "--backend",
            "headless",
            "--script",
            &format!("{script} shot:{}", out.display()),
        ])
        .env("TVOS_POLICY_DIR", repo.join("policy"))
        .env("TVOS_DATA_DIR", dir.join(format!("data-{name}")))
        .env("TVOS_RUN_DIR", dir.join("run"))
        // No featured titles: Home on the plain ground.
        .env("TVOS_FEATURED_DIR", dir.join("no-featured"))
        // The system's apps, from the source tree: Files, Settings, App Store.
        .env(
            "TVOS_APPS_DIRS",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps"),
        )
        .status()
        .expect("run tvos-shell");
    assert!(status.success());
    out
}

/// Live TV's colour (app.toml), second on Home after Files: its banner is
/// that, a little lighter at the top left.
const LIVE_TV: [u8; 3] = [0xB8, 0x43, 0x2F];

/// Within a few shades of `want`.
fn near(got: [u8; 3], want: [u8; 3]) -> bool {
    got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 24)
}

/// The picture's RGB bytes, 1920x1080.
fn pixels(png_path: &Path) -> Vec<u8> {
    let decoder = png::Decoder::new(std::fs::File::open(png_path).unwrap());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (1920, 1080));
    buf
}

fn pixel(png_path: &Path, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * 1920 + x) * 3) as usize;
    pixels(png_path)[i..i + 3].try_into().unwrap()
}

#[test]
fn home_has_ground_and_focus_ring_on_first_app() {
    let p = render("home", "boot");
    assert_eq!(pixel(&p, 10, 10), GROUND);
    // Focused tile: 208x117 at (96, 781) grown 10%, ring 4px at 4px outside.
    assert_eq!(pixel(&p, 81, 839), FOCUS, "focus ring left edge");
    // Second tile is idle: no ring around it (the gap only holds the
    // focused tile's shadow).
    assert_ne!(pixel(&p, 330, 839), FOCUS);
    assert!(
        near(pixel(&p, 440, 813), LIVE_TV),
        "Live TV's banner: {:?}",
        pixel(&p, 440, 813)
    );
}

#[test]
fn home_shows_what_apps_publish_under_the_apps() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("render");
    let content = dir.join("data-rows/content");
    std::fs::create_dir_all(&content).unwrap();
    std::fs::write(
        content.join("tvos.files.json"),
        r#"[{"id":"continue","kind":"continue-watching","title":"Continue watching","items":[
            {"id":"a","title":"Holidays","subtitle":"MOVIES","uri":"file:///x.mkv","progress":0.5}]}]"#,
    )
    .unwrap();
    let p = render("rows", "boot down");
    // The row comes up to the middle of the screen, its first card
    // focused, on the app's colour.
    assert_eq!(
        pixel(&p, 96 + 100, 576 + 60),
        [0x1E, 0x7A, 0x50],
        "Files' colour behind a card without a picture"
    );
}

#[test]
fn quick_settings_panel_slides_in() {
    let p = render("quick", "boot menu wait:400");
    assert_eq!(
        pixel(&p, 1900, 700),
        SURFACE_1,
        "panel surface at the right edge"
    );
    // First tile focused (white).
    assert_eq!(pixel(&p, 1450, 300), FOCUS);
}

#[test]
fn holding_home_opens_quick_settings_and_tapping_it_goes_home() {
    // From All apps (the last tile on Home's row): Home held opens quick
    // settings over it.
    let p = render("home-hold", "boot right right right ok home-hold wait:400");
    assert_eq!(
        pixel(&p, 1900, 700),
        SURFACE_1,
        "panel surface at the right edge"
    );
    assert_eq!(pixel(&p, 1450, 300), FOCUS, "first tile focused");
    // Tapped, it goes Home: no panel, focus back on Home's All apps tile.
    let p = render("home-tap", "boot right right right ok home-tap wait:400");
    assert_ne!(pixel(&p, 1900, 700), SURFACE_1, "no panel");
    assert_eq!(
        pixel(&p, 801, 839),
        FOCUS,
        "focus ring on Home's All apps tile"
    );
}

#[test]
fn player_buttons_follow_what_the_app_gave() {
    // About, Subtitles, Audio, Chapters, Info, right-aligned: Up focuses
    // the first (About), OK opens its panel with the poster.
    let p = render("player-about", "player-demo up ok wait:600");
    assert_eq!(
        pixel(&p, 1300, 873),
        FOCUS,
        "About focused, the leftmost of five"
    );
    assert_ne!(pixel(&p, 230, 560), GROUND, "the poster in the About panel");
    // No About nor chapters from the app: Subtitles, Audio, Info only.
    let p = render("player-bare", "player-demo-bare up wait:300");
    assert_eq!(
        pixel(&p, 1524, 873),
        FOCUS,
        "Subtitles focused, the leftmost of three"
    );
    assert_ne!(pixel(&p, 1300, 873), FOCUS, "no About button");
}

#[test]
fn seeking_shows_the_apps_picture_above_the_playhead() {
    // Right moves the playhead 30 s on: the demo's trickplay picture (cut
    // out of its poster) shows above it, framed in white, kept on screen
    // at the left edge; OK seeks there and the picture goes.
    let p = render("player-scrub", "player-demo right trick-wait");
    assert_eq!(pixel(&p, 300, 688), FOCUS, "the picture's frame");
    assert_ne!(pixel(&p, 300, 800), GROUND, "the picture");
    let p = render(
        "player-scrub-ok",
        "player-demo right trick-wait ok wait:400",
    );
    assert_ne!(pixel(&p, 300, 688), FOCUS, "no picture once it seeks");
}

#[test]
fn holding_ok_on_a_tile_takes_it_off_home() {
    // Hold OK on Files: its options; Remove from Home.
    let p = render("home-remove", "boot hold down ok");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("render");
    let saved = std::fs::read_to_string(dir.join("data-home-remove/settings.toml")).unwrap();
    assert!(saved.contains("home_hidden = [\"tvos.files\"]"), "{saved}");
    assert!(
        near(pixel(&p, 150, 813), LIVE_TV),
        "Live TV is first on Home now: {:?}",
        pixel(&p, 150, 813)
    );
}

#[test]
fn a_tile_moved_along_home_stays_there() {
    // Hold OK on Files, Move, one place right, OK.
    render("home-move", "boot hold ok right ok");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("render");
    let saved = std::fs::read_to_string(dir.join("data-home-move/settings.toml")).unwrap();
    assert!(
        saved.contains(
            "home_order = [\n    \"tvos.tv\",\n    \"tvos.files\",\n    \"tvos.discs\",\n    \"tvos.iptv\",\n    \"tvos.settings\",\n    \"tvos.store\",\n]"
        ),
        "{saved}"
    );
}

#[test]
fn back_hides_the_player_controls_while_paused() {
    // The demo is paused. The playhead and the title are white: none left
    // where the controls were, once Back hid them.
    let controls = |name: &str, keys: &str| {
        let p = render(name, &format!("player-demo {keys} wait:600"));
        (860..1000)
            .step_by(4)
            .any(|y| pixel(&p, 100, y) != pixel(&p, 4, 4))
    };
    assert!(controls("player-paused", ""));
    assert!(!controls("player-hidden", "back"));
    assert!(controls("player-shown-again", "back down"));
    // Info from there: its controls stay once its panel closes.
    assert!(controls(
        "player-info-after-hidden",
        "back info back down wait:5000"
    ));
}

/// Where `colour` is first found along row `y`.
fn find(png_path: &Path, y: u32, colour: [u8; 3]) -> Option<u32> {
    (0..1920).find(|&x| pixel(png_path, x, y) == colour)
}

#[test]
fn live_tv_shows_its_channel_and_lists_the_others() {
    // The banner: the channel, LIVE in red, the programme's time line
    // filled up to now (no playhead: nothing to seek to).
    let p = render("live", "boot live-demo");
    assert!(
        find(&p, 716, [0xE5, 0x48, 0x4D]).is_some(),
        "the LIVE pill beside the channel"
    );
    assert_eq!(pixel(&p, 100, 944), FOCUS, "the programme's time line");
    // OK: the channel list, on the channel that is on (the second).
    let p = render("live-list", "boot live-demo ok wait:300");
    assert_eq!(pixel(&p, 500, 262), FOCUS, "the second row, focused");
    assert_ne!(pixel(&p, 500, 158), FOCUS, "the first, not");
    // Down then OK tunes the third: the list closes.
    let p = render("live-list-tune", "boot live-demo ok down ok wait:300");
    assert_ne!(pixel(&p, 500, 366), FOCUS, "the list closed");
}

#[test]
fn live_tv_paused_behind_live() {
    // The pill is grey and says how far behind; the bar is what is kept,
    // the playhead in it (329 s of 480 s), not at its end.
    let p = render("live-paused", "boot live-demo-paused");
    assert!(
        find(&p, 716, [0xE5, 0x48, 0x4D]).is_none(),
        "no red LIVE pill behind live"
    );
    let head = find(&p, 935, FOCUS).expect("the playhead");
    assert!((1000..1400).contains(&head), "the playhead at {head}");
    assert_ne!(pixel(&p, 1700, 944), FOCUS, "not filled to the end");
}

#[test]
fn a_low_battery_shows_on_home() {
    // The warning colour somewhere in a rectangle.
    let amber = |p: &Path, xs: std::ops::Range<usize>, ys: std::ops::Range<usize>| {
        let buf = pixels(p);
        ys.into_iter().any(|y| {
            xs.clone()
                .any(|x| buf[(y * 1920 + x) * 3..][..3] == [0xF2, 0xB6, 0x5A])
        })
    };
    // A controller at 15%: by Home's clock, once the toast is gone.
    let low = "boot battery-demo:0 battery-demo:1 wait:5000";
    let p = render("battery-home", low);
    assert!(amber(&p, 1480..1580, 64..96), "the low one on Home");
    // Nothing connected: nothing there.
    let p = render("battery-none", "boot battery-demo:0 wait:400");
    assert!(!amber(&p, 1300..1740, 64..96));
}

#[test]
fn an_apps_toast_carries_its_tone_on_its_icon() {
    // The success colour, as the badge on the App Store's icon.
    let p = render("app-toast", "boot wait:300 app-toast:tvos.store:Signed_in");
    let buf = pixels(&p);
    let green = (40..130).any(|y| {
        (1000..1560).any(|x| {
            near(
                buf[(y * 1920 + x) * 3..][..3].try_into().unwrap(),
                [0x5F, 0xD3, 0x9A],
            )
        })
    });
    assert!(green, "the tone badge");
}
