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
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let status = Command::new(env!("CARGO_BIN_EXE_tvos-shell"))
        .args(["--backend", "headless", "--script", &format!("{script} shot:{}", out.display())])
        .env("TVOS_POLICY_DIR", repo.join("policy"))
        .env("TVOS_DATA_DIR", dir.join(format!("data-{name}")))
        .env("TVOS_RUN_DIR", dir.join("run"))
        // No featured titles: Home on the plain ground.
        .env("TVOS_FEATURED_DIR", dir.join("no-featured"))
        .status()
        .expect("run tvos-shell");
    assert!(status.success());
    out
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

#[test]
fn home_has_ground_and_focus_ring_on_first_app() {
    let p = render("home", "boot");
    assert_eq!(pixel(&p, 10, 10), GROUND);
    // Focused tile: 208x117 at (96, 861) grown 10%, ring 4px at 4px outside.
    assert_eq!(pixel(&p, 81, 919), FOCUS, "focus ring left edge");
    // Second tile is idle: no ring around it (the gap only holds the
    // focused tile's shadow).
    assert_ne!(pixel(&p, 330, 919), FOCUS);
    assert_eq!(pixel(&p, 440, 893), [0x3A, 0x40, 0x4A], "Settings tile colour");
}

#[test]
fn settings_focused_row_is_white() {
    let p = render("settings", "boot up right ok down down");
    // Third row (HDR, under the VIDEO header), focused: white fill. Rows
    // show their descriptions whether focused or not, so the rows above it
    // are taller.
    assert_eq!(pixel(&p, 1200, 580), FOCUS);
    // Idle rows keep surface-2.
    assert_eq!(pixel(&p, 1200, 288), [0x1E, 0x22, 0x28]);
}

#[test]
fn quick_settings_panel_slides_in() {
    let p = render("quick", "boot menu wait:400");
    assert_eq!(pixel(&p, 1900, 700), SURFACE_1, "panel surface at the right edge");
    // First tile focused (white).
    assert_eq!(pixel(&p, 1450, 300), FOCUS);
}

#[test]
fn hdmi_waiting_picker_live_info_and_unplug_render() {
    let empty = render("hdmi-empty", "boot right right ok");
    assert_eq!(pixel(&empty, 1900, 700), GROUND);
    assert_ne!(
        pixel(&empty, 103, 140),
        GROUND,
        "HDMI heading in the waiting state"
    );

    let picker = render("hdmi-picker", "boot hdmi-inputs:2 right right ok");
    assert_eq!(pixel(&picker, 1100, 215), FOCUS);

    let info = render(
        "hdmi-info",
        "boot right right ok hdmi-inputs:1 hdmi-signal info",
    );
    let panel = pixel(&info, 1900, 700);
    // Software rendering onto a transparent video overlay can round a
    // colour component down by one.
    assert!(panel
        .into_iter()
        .zip(SURFACE_1)
        .all(|(p, s)| p.abs_diff(s) <= 1));
    assert_eq!(
        pixel(&info, 10, 10),
        [0; 3],
        "live picture area stays clear"
    );

    let unplug = render(
        "hdmi-unplug",
        "boot hdmi-inputs:1 right right ok hdmi-signal info hdmi-inputs:0",
    );
    assert_eq!(pixel(&unplug, 1900, 700), GROUND);
}
