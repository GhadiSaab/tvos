//! Renders screens through the real binary (headless backend) and checks
//! pixels that the design system pins down: ground colour, focus ring,
//! focused-row fill, panel surface.

use std::path::{Path, PathBuf};
use std::process::Command;

const GROUND: [u8; 3] = [0x0E, 0x0D, 0x0C];
const FOCUS: [u8; 3] = [0xFF, 0xFF, 0xFF];
const SURFACE_1: [u8; 3] = [0x18, 0x17, 0x15];
const SURFACE_2: [u8; 3] = [0x21, 0x1F, 0x1D];

fn render(name: &str, script: &str) -> PathBuf {
    render_with(name, script, "software")
}

/// The same, drawn by `renderer` ("software", or "gpu": FemtoVG on this
/// machine's GPU).
fn render_with(name: &str, script: &str, renderer: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("render");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join(format!("{name}.png"));
    // Factory settings every run (what an app published is kept).
    let _ = std::fs::remove_file(dir.join(format!("data-{name}/settings.toml")));
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let status = Command::new(env!("CARGO_BIN_EXE_matte-shell"))
        .args([
            "--backend",
            "headless",
            "--script",
            &format!("{script} shot:{}", out.display()),
            "--renderer",
            renderer,
        ])
        .env("MATTE_POLICY_DIR", repo.join("policy"))
        .env("MATTE_DATA_DIR", dir.join(format!("data-{name}")))
        .env("MATTE_RUN_DIR", dir.join("run"))
        // No featured titles: Home on the plain ground.
        .env("MATTE_FEATURED_DIR", dir.join("no-featured"))
        // The system's apps, from the source tree: Files, Settings, App Store.
        .env(
            "MATTE_APPS_DIRS",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps"),
        )
        .status()
        .expect("run matte-shell");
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
        content.join("matte.files.json"),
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
fn the_sleep_timer_tile_opens_its_list() {
    // Under Network, its tile; OK opens its choices in the panel, on Off.
    let p = render("timer-tile", "boot menu down wait:400");
    assert_eq!(pixel(&p, 1560, 360), FOCUS, "the Sleep timer tile");
    assert_eq!(
        pixel(&p, 1560, 250),
        SURFACE_2,
        "Network, not focused"
    );
    let p = render("timer-list", "boot menu down ok wait:400");
    assert_eq!(pixel(&p, 1700, 270), FOCUS, "Off, focused");
    assert_eq!(pixel(&p, 1700, 380), SURFACE_2, "15 min under it");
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
fn music_shows_its_cover_and_goes_on_behind_home() {
    const SURFACE_2: [u8; 3] = [0x21, 0x1F, 0x1D];
    const TEXT: [u8; 3] = [0xF2, 0xEE, 0xE7];
    // The cover, 560 px in the middle; without one, a plain square.
    let p = render("music", "boot music-demo");
    assert!(!near(pixel(&p, 760, 200), SURFACE_2), "the cover");
    let p = render("music-bare", "boot music-demo-bare");
    assert!(
        near(pixel(&p, 760, 200), SURFACE_2),
        "{:?}",
        pixel(&p, 760, 200)
    );
    // Eight buttons, Previous first.
    let p = render("music-buttons", "boot music-demo up wait:300");
    assert_eq!(pixel(&p, 964, 873), FOCUS, "Previous focused");
    // The lyrics take the cover's place; Up goes into them.
    let p = render("music-lyrics", "boot music-demo tracks wait:900");
    let px = pixels(&p);
    let bright = (96..900).any(|x| {
        let p = &px[(348 * 1920 + x) * 3..][..3];
        p.iter().zip(TEXT).all(|(g, w)| g.abs_diff(w) <= 8)
    });
    assert!(bright, "the line sung is bright");
    let p = render("music-lyrics-in", "boot music-demo tracks up up wait:700");
    assert_ne!(pixel(&p, 964, 873), FOCUS, "no button has the focus");
    // Home says what plays at the left of its bar: OK there opens it.
    let p = render("music-home", "boot music-demo back up left wait:300");
    assert_eq!(pixel(&p, 160, 54), FOCUS, "what plays, focused on Home");
    let p = render("music-none", "boot up left wait:300");
    assert_eq!(pixel(&p, 160, 54), GROUND, "nothing plays: nothing there");
    // Back leaves the screen; quick settings have the music over the tiles.
    let p = render("music-quick", "boot music-demo back menu up wait:500");
    assert_eq!(pixel(&p, 1900, 700), SURFACE_1, "quick settings");
    // Focused, a ring goes round it; the cover blurred is behind it.
    assert_eq!(pixel(&p, 1330, 300), FOCUS, "the music's card focused");
    assert!(!near(pixel(&p, 1700, 215), SURFACE_2), "the cover behind");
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
    // Hold OK on Files: it is picked up (no dialog); Down takes it off.
    let p = render("home-remove", "boot hold down wait:400");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("render");
    let saved = std::fs::read_to_string(dir.join("data-home-remove/settings.toml")).unwrap();
    assert!(saved.contains("home_hidden = [\"matte.files\"]"), "{saved}");
    assert!(
        near(pixel(&p, 150, 813), LIVE_TV),
        "Live TV is first on Home now: {:?}",
        pixel(&p, 150, 813)
    );
}

#[test]
fn a_tile_moved_along_home_stays_there() {
    // Hold OK on Files: picked up at once; one place right, OK.
    render("home-move", "boot hold right ok");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("render");
    let saved = std::fs::read_to_string(dir.join("data-home-move/settings.toml")).unwrap();
    assert!(
        saved.contains(
            "home_order = [\n    \"matte.tv\",\n    \"matte.files\",\n    \"matte.discs\",\n    \"matte.iptv\",\n    \"matte.settings\",\n    \"matte.store\",\n]"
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
    let rgb = pixels(png_path);
    let start = y as usize * 1920 * 3;
    rgb[start..start + 1920 * 3]
        .chunks_exact(3)
        .position(|pixel| pixel == colour)
        .map(|x| x as u32)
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

/// FemtoVG on the GPU (decision 0044) draws what the software renderer
/// draws, give or take anti-aliasing: Home and Quick settings (gradients,
/// a scrim, text, icons) compared pixel by pixel within a tolerance. Needs
/// a render node with an OpenGL ES driver (llvmpipe will do); skipped
/// without one.
#[test]
fn the_gpu_draws_what_the_cpu_draws() {
    let has_node = std::fs::read_dir("/dev/dri").is_ok_and(|d| {
        d.flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("renderD"))
    });
    if !has_node {
        eprintln!("skipped: no render node");
        return;
    }
    for (name, script) in [("home", "boot"), ("quick", "boot menu")] {
        let cpu = pixels(&render_with(&format!("cmp-{name}-cpu"), script, "software"));
        let gpu = pixels(&render_with(&format!("cmp-{name}-gpu"), script, "gpu"));
        let mut far = 0usize;
        let mut sum = 0u64;
        for (c, g) in cpu.chunks(3).zip(gpu.chunks(3)) {
            let d = c.iter().zip(g).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            sum += d as u64;
            far += (d > 24) as usize;
        }
        let n = cpu.len() / 3;
        let mean = sum as f64 / n as f64;
        eprintln!("{name}: mean difference {mean:.3}, {far} of {n} pixels off by more than 24");
        // Edges of text and shapes differ; the picture doesn't.
        assert!(mean < 1.0, "{name}: mean difference {mean}");
        assert!(far < n / 200, "{name}: {far} pixels far off");
    }
}

#[test]
fn an_app_being_installed_is_on_home_with_its_progress() {
    // First on Home: its colour, dimmed, under a ring half
    // full (its right side drawn).
    let p = render("install-pending", "boot install-demo:0.5 wait:400");
    let blue = pixel(&p, 130, 800);
    assert!(near(blue, [0x10, 0x30, 0x60]), "the tile, dimmed: {blue:?}");
    let ring = (218..232).map(|x| pixel(&p, x, 839)).max().unwrap();
    assert!(ring.iter().all(|&c| c > 200), "the ring's right: {ring:?}");
    let left = (168..182).map(|x| pixel(&p, x, 839)).max().unwrap();
    assert!(left.iter().all(|&c| c < 200), "not its left yet: {left:?}");
    // It failed: the tile goes (the toast says why).
    let p = render("install-failed", "boot install-demo:0.5 install-demo:failed wait:300");
    assert!(!near(pixel(&p, 130, 800), [0x10, 0x30, 0x60]));
}
