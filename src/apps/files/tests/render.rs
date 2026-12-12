//! Files, run headless (no shell): a drive with folders and videos, the
//! listing focused.

use std::path::{Path, PathBuf};
use std::process::Command;

fn render(name: &str, script: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("files-render");
    let drive = dir.join("drive");
    std::fs::create_dir_all(drive.join("Season 1")).unwrap();
    std::fs::write(drive.join("Holidays.mkv"), b"x").unwrap();
    let out = dir.join(format!("{name}.png"));
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let status = Command::new(env!("CARGO_BIN_EXE_matte-files"))
        .args(["--headless", "--data", &dir.join("data").to_string_lossy()])
        .args([
            "--script",
            &format!(
                "{} {script} shot:{}",
                format!("volume:MOVIES={}", drive.display()),
                out.display()
            ),
        ])
        .env("MATTE_POLICY_DIR", repo.join("policy"))
        .status()
        .expect("run matte-files");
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
fn a_drive_and_its_listing() {
    let p = render("listing", "right down");
    assert_eq!(pixel(&p, 10, 10), [0x0E, 0x0D, 0x0C], "ground");
    // The drive is current (surface-2 behind it), the second entry
    // focused (white): folders first, then the video.
    assert_eq!(
        pixel(&p, 1200, 16 + 54 + 34 + 150 + 96 + 40),
        [0xFF, 0xFF, 0xFF]
    );
}

#[test]
fn no_drives_has_focus() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("files-render-empty");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("empty.png");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let status = Command::new(env!("CARGO_BIN_EXE_matte-files"))
        .args(["--headless", "--data", &dir.join("data").to_string_lossy()])
        .args(["--script", &format!("shot:{}", out.display())])
        .env("MATTE_POLICY_DIR", repo.join("policy"))
        .status()
        .expect("run matte-files");
    assert!(status.success());
    assert_eq!(pixel(&out, 10, 10), [0x0E, 0x0D, 0x0C], "ground");
    // The "Back to Home" item in the left pane is focused (white).
    let has_focus = (160..320).any(|y| pixel(&out, 300, y) == [0xFF, 0xFF, 0xFF]);
    assert!(has_focus, "expected focused Back to Home item in left pane");
}
