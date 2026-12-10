use super::{
    audio_ahead_us, hw_device, output_bits, output_rate, passthrough_mode, scale, summary,
    take_back, timeshift, volume_now, AudioFormat, Merger, OutSize, SentVolume, Session, Sink,
    AUDIO_AHEAD_US, LIVE_AUDIO_AHEAD_US,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use matte_ipc::PlayerEvent;
use matte_ipc::{CustomInput, DynamicRange, PlaybackStats, PlayerInput, VideoStats};
use matte_media::video::{mono_ns, Pick};

#[test]
fn live_audio_has_a_short_decode_queue() {
    let normal = PlayerInput::container("film.mkv", vec![]);
    let live = PlayerInput::Custom(CustomInput {
        live: true,
        ..Default::default()
    });
    assert_eq!(audio_ahead_us(&normal), AUDIO_AHEAD_US);
    assert_eq!(audio_ahead_us(&live), LIVE_AUDIO_AHEAD_US);
}

/// A Blu-ray's folder made by tools/make-test-disc.py, in
/// MATTE_TEST_BLURAY (skipped without): its film opens with the
/// playlist's languages and length, plays, and seeks.
#[test]
fn plays_a_blu_ray_title() {
    let Ok(root) = std::env::var("MATTE_TEST_BLURAY") else {
        return;
    };
    let at = matte_disc::Location {
        kind: matte_disc::Kind::Bluray,
        root: root.into(),
        title: 800,
    };
    let mut m = super::open_disc(&at).unwrap();
    let info = m.info();
    assert_eq!(info.duration_us, Some(64_000_000));
    assert_eq!(info.video, Some((1280, 720)));
    let langs: Vec<_> = m
        .tracks()
        .into_iter()
        .filter(|t| t.audio)
        .map(|t| t.language)
        .collect();
    assert_eq!(langs, [Some("eng".to_string()), Some("fra".to_string())]);
    let mut video = 0;
    while video < 24 {
        if let matte_av::Frame::Video(_) = m.next_frame().unwrap() {
            video += 1;
        }
    }
    m.seek(40_000_000).unwrap();
    let pts = loop {
        if let matte_av::Frame::Video(Some(p)) = m.next_frame().unwrap() {
            break p;
        }
    };
    assert!((39_000_000..41_000_000).contains(&pts), "{pts}");
}

#[test]
fn playback_summary_says_how_frames_get_to_the_screen() {
    let v = VideoStats {
        codec: "hevc".into(),
        profile: "Main 10".into(),
        width: 3840,
        height: 2160,
        frame_rate: 23.976,
        gpu: true,
        frame_format: "p010le".into(),
        output_width: 3840,
        output_height: 2160,
        frames_decoded: 240,
        frames_queued: 3,
        plane_note: "subtitles are drawn into the picture".into(),
        ..Default::default()
    };
    let s = PlaybackStats {
        position_ms: 3_725_000,
        clock: "sound".into(),
        video: Some(v),
        ..Default::default()
    };
    assert_eq!(
        summary(&s),
        "at 1:02:05 · clock sound · hevc Main 10 3840x2160 23.976 fps, GPU decode · p010le converted by the CPU to 3840x2160 (subtitles are drawn into the picture) · 240 decoded, 3 queued, 0 skipped late"
    );
}

#[test]
fn volume_ramps_across_a_chunk() {
    // Stereo S16 at full scale, from 1.0 down to 0.5 over 4 frames.
    let mut s: Vec<u8> = [16000i16; 8].iter().flat_map(|v| v.to_le_bytes()).collect();
    scale(&mut s, 16, 2, 1.0, 0.5);
    let v: Vec<i16> = s
        .chunks(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    assert_eq!(v, [14000, 14000, 12000, 12000, 10000, 10000, 8000, 8000]);
    // S32, steady gain; full level leaves samples untouched.
    let mut s: Vec<u8> = [-1_000_000i32, 1_000_000]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    scale(&mut s, 24, 1, 0.25, 0.25);
    let v: Vec<i32> = s
        .chunks(4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    assert_eq!(v, [-250_000, 250_000]);
    let mut s = vec![1u8, 2, 3, 4];
    scale(&mut s, 16, 2, 1.0, 1.0);
    assert_eq!(s, [1, 2, 3, 4]);
}

const PCM: AudioFormat = AudioFormat {
    rate: 48000,
    channels: 2,
    bits: 16,
    passthrough: None,
};

#[test]
fn small_audio_frames_are_queued_in_chunks() {
    // TrueHD-sized pieces (40 samples, 833 µs) gathered into 20 ms
    // chunks, each stamped with its first piece's time.
    let mut m = Merger::new();
    let mut out = Vec::new();
    let piece = vec![1u8; 40 * 4];
    for i in 0..100i64 {
        m.push(i * 40 * 1_000_000 / 48000, &piece, PCM, |p, d| {
            out.push((p, d.len()))
        });
    }
    // 24 pieces (960 samples) make the first 20 ms.
    assert_eq!(out.len(), 4);
    assert_eq!(out[0], (0, 24 * 160));
    assert_eq!(out[1], (20_000, 24 * 160));
    assert_eq!(m.take(), Some((80_000, vec![1u8; 4 * 160])));
    assert_eq!(m.take(), None);

    // A jump in the timestamps ends the chunk; so does the end of a
    // passthrough burst that is long enough by itself, kept whole.
    let mut out = Vec::new();
    m.push(0, &piece, PCM, |p, d| out.push((p, d.len())));
    m.push(500_000, &piece, PCM, |p, d| out.push((p, d.len())));
    assert_eq!(out, [(0, 160)]);
    m.clear();
    let iec = AudioFormat {
        rate: 48000,
        channels: 2,
        bits: 16,
        passthrough: Some("ac3"),
    };
    let burst = vec![0u8; 1536 * 4]; // 32 ms
    let mut out = Vec::new();
    m.push(1_000_000, &burst, iec, |p, d| out.push((p, d.len())));
    assert_eq!(out, [(1_000_000, 1536 * 4)]);
    // Another format: what was gathered goes (a seek follows).
    m.push(0, &piece, PCM, |_, _| {});
    let mut out = Vec::new();
    m.push(2_000_000, &[0u8; 64], iec, |p, d| out.push((p, d.len())));
    assert!(out.is_empty());
    assert_eq!(m.take(), Some((2_000_000, vec![0u8; 64])));
}

#[test]
fn a_pause_takes_back_what_the_device_had_not_played() {
    // Three 10 ms chunks written; the device still holds 15 ms.
    let chunk = |pts: i64| (1u64, pts, vec![0u8; 480 * 4]);
    let mut written: VecDeque<_> = [chunk(0), chunk(10_000), chunk(20_000)].into();
    let back = take_back(&mut written, 15_000, &PCM);
    // The last chunk whole, and the second half of the one before.
    let back: Vec<(i64, usize)> = back.iter().map(|c| (c.1, c.2.len())).collect();
    assert_eq!(back, [(15_000, 240 * 4), (20_000, 480 * 4)]);
    assert_eq!(written.back().map(|c| c.2.len()), Some(240 * 4));
    // A burst is never cut: the one the cut falls in comes back whole.
    let iec = AudioFormat {
        passthrough: Some("ac3"),
        ..PCM
    };
    let mut written: VecDeque<_> = [chunk(0), chunk(10_000), chunk(20_000)].into();
    let back: Vec<i64> = take_back(&mut written, 15_000, &iec)
        .iter()
        .map(|c| c.1)
        .collect();
    assert_eq!(back, [10_000, 20_000]);
    // More than was kept: all of it.
    let mut written: VecDeque<_> = [chunk(0)].into();
    assert_eq!(take_back(&mut written, 1_000_000, &PCM).len(), 1);
    assert!(take_back(&mut VecDeque::new(), 0, &PCM).is_empty());
}

#[test]
fn a_sent_volume_wins_until_it_is_saved() {
    let t0 = Instant::now();
    let mut sent = Some(SentVolume {
        output: "hdmi".into(),
        percent: 40,
        at: t0,
    });
    // The file still has the old level: the sent one plays.
    assert_eq!(
        volume_now(
            Some(50),
            Some("hdmi"),
            &mut sent,
            t0 + Duration::from_millis(500)
        ),
        Some(40)
    );
    // Saved: the file's from now on.
    assert_eq!(
        volume_now(
            Some(40),
            Some("hdmi"),
            &mut sent,
            t0 + Duration::from_millis(900)
        ),
        Some(40)
    );
    assert!(sent.is_none());
    assert_eq!(volume_now(Some(55), Some("hdmi"), &mut sent, t0), Some(55));
    // Another output, not ours any more, or never saved: the file's.
    for (saved, out, at) in [
        (Some(50), Some("usb"), 0),
        (None, Some("hdmi"), 0),
        (Some(50), Some("hdmi"), 6000),
    ] {
        let mut sent = Some(SentVolume {
            output: "hdmi".into(),
            percent: 40,
            at: t0,
        });
        assert_eq!(
            volume_now(saved, out, &mut sent, t0 + Duration::from_millis(at)),
            saved
        );
        assert!(sent.is_none());
    }
}

#[test]
fn passthrough_follows_what_the_output_takes() {
    let all: Vec<String> = ["ac3", "eac3", "dts", "dtshd-ma", "truehd"]
        .map(String::from)
        .to_vec();
    assert_eq!(passthrough_mode("truehd", "", &all), Some("truehd"));
    assert_eq!(
        passthrough_mode("dts", "DTS-HD MA + DTS:X", &all),
        Some("dtshd-ma")
    );
    assert_eq!(passthrough_mode("dts", "DTS", &all), Some("dts"));
    // DTS-HD turned off for the device: its core still passes.
    let core: Vec<String> = vec!["dts".into()];
    assert_eq!(passthrough_mode("dts", "DTS-HD MA", &core), Some("dts"));
    // Not taken, or not a bitstream format: decoded.
    assert_eq!(passthrough_mode("eac3", "", &core), None);
    assert_eq!(passthrough_mode("aac", "LC", &all), None);
    assert_eq!(hw_device("hw:0,3"), Some((0, 3)));
    assert_eq!(
        hw_device("bluealsa:DEV=00:11:22:33:44:55,PROFILE=a2dp"),
        None
    );
}

#[test]
fn bit_depth_follows_content_and_device() {
    // Auto: 16-bit content stays 16; finer content gets 24 bits where
    // the device takes them (an HDMI receiver lists 16 20 24).
    assert_eq!(output_bits(None, "s16", &[16, 24]), 16);
    assert_eq!(output_bits(None, "fltp", &[16, 24]), 24);
    assert_eq!(output_bits(None, "s32", &[16, 24, 32]), 24);
    assert_eq!(output_bits(None, "s32", &[16, 32]), 32);
    // A device that takes only 16 bits (Bluetooth SBC).
    assert_eq!(output_bits(None, "fltp", &[16]), 16);
    // The Bit depth setting wins.
    assert_eq!(output_bits(Some(16), "s32", &[16, 24]), 16);
    assert_eq!(output_bits(Some(24), "s16", &[16, 24]), 24);
}

#[test]
fn rate_follows_content_policy_and_device() {
    let policy = [44100, 48000, 96000];
    // HDMI receiver taking everything: the content's rate.
    assert_eq!(
        output_rate(44100, Some(&policy), &[32000, 44100, 48000, 96000]),
        44100
    );
    // Not allowed by the policy: 48 kHz.
    assert_eq!(output_rate(22050, Some(&policy), &[]), 48000);
    // A Bluetooth stream agreed at 48 kHz: 44.1 kHz content is resampled.
    assert_eq!(output_rate(44100, Some(&policy), &[48000]), 48000);
    // A device without 48 kHz: its highest rate.
    assert_eq!(output_rate(96000, Some(&policy), &[32000, 44100]), 44100);
}

/// Plays a clip made by the ffmpeg CLI (`args`) into ALSA's null device,
/// with a thread showing frames as the shell does. None without the CLI.
fn play_clip(name: &str, args: &[&str]) -> Option<(Session, Showing)> {
    play_clip_on(name, args, OUT)
}

/// A 320x240 SDR screen, no planes, the CPU composing.
const OUT: OutSize = (320, 240, DynamicRange::Sdr, false, false);

/// As [`play_clip`], for the screen `out`.
fn play_clip_on(name: &str, args: &[&str], out: OutSize) -> Option<(Session, Showing)> {
    let dir = std::env::temp_dir().join(format!("matte-player-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let mut cmd = std::process::Command::new("ffmpeg");
    if !cmd
        .args(["-v", "error", "-y"])
        .args(args)
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success())
    {
        eprintln!("no ffmpeg CLI: skipped");
        return None;
    }
    let s = Session::open(
        &matte_ipc::PlayerInput::container(path.to_string_lossy(), vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
    )
    .unwrap();
    let _ = std::fs::remove_file(&path);
    Some(start_on(s, out))
}

/// Sound into ALSA's null device, a thread showing frames as the shell
/// does, and play.
fn start(s: Session) -> (Session, Showing) {
    start_on(s, OUT)
}

/// As [`start`], for the screen `out`. The shell's thread counts the frames
/// it shows, and those in Y'CbCr for its GPU among them.
fn start_on(mut s: Session, out: OutSize) -> (Session, Showing) {
    let sh = s.sh.clone();
    *sh.sink.lock().unwrap() = Some(Sink {
        pcm: "null".into(),
        delay_ms: 0,
    });
    *sh.out_size.lock().unwrap() = Some(out);
    // A device for the sound, if there is any.
    assert!(wait(|| (sh.pcm_open.load(Ordering::Relaxed)
        || sh.fmt().channels == 0)
        && sh.ring.lock().unwrap().is_some()));
    // The ring and the sound queue fill before Play.
    std::thread::sleep(Duration::from_millis(300));
    let shown = Arc::new(AtomicU64::new(0));
    let yuv = Arc::new(AtomicU64::new(0));
    let thread = {
        let (shown, yuv) = (shown.clone(), yuv.clone());
        std::thread::spawn(move || {
            while !sh.stop.load(Ordering::Relaxed) {
                let ring = sh.ring.lock().unwrap().clone().unwrap();
                let c = ring.clock();
                if let Pick::Show { slot, .. } = ring.pick(c.at(mono_ns()), c.rate == 0) {
                    shown.fetch_add(1, Ordering::Relaxed);
                    if ring.yuv_pixels(slot).is_some() {
                        yuv.fetch_add(1, Ordering::Relaxed);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };
    s.play();
    (s, Showing { shown, yuv, thread })
}

struct Showing {
    shown: Arc<AtomicU64>,
    yuv: Arc<AtomicU64>,
    thread: std::thread::JoinHandle<()>,
}

impl Showing {
    fn stop(self, s: Session) {
        drop(s);
        self.thread.join().unwrap();
    }
}

/// Wait for `done`, 6 s at most.
fn wait(mut done: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(6) {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

/// HDR10 for an SDR screen whose GPU composes (decision 0044): frames not
/// on a plane are left in Y'CbCr for its shader to tone-map, whether
/// decoded in software or copied out of the GPU.
#[test]
fn hdr_for_a_gpu_composing_shell_is_left_in_ycbcr() {
    let args = [
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=24:duration=2",
        "-pix_fmt",
        "yuv420p10le",
        "-c:v",
        "libx265",
        "-x265-params",
        "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc",
        "-preset",
        "ultrafast",
    ];
    let out = (320, 240, DynamicRange::Sdr, false, true);
    let Some((s, showing)) = play_clip_on("hdr10.mkv", &args, out) else {
        return;
    };
    assert!(wait(|| showing.shown.load(Ordering::Relaxed) >= 10));
    let (shown, yuv) = (
        showing.shown.load(Ordering::Relaxed),
        showing.yuv.load(Ordering::Relaxed),
    );
    assert_eq!(yuv, shown, "every frame for the shell's GPU");
    // The information panel says so (its details are refreshed each 0.9 s).
    let tone = || {
        s.sh.details
            .lock()
            .unwrap()
            .clone()
            .unwrap()
            .details
            .tone_map
    };
    assert!(
        wait(|| tone().ends_with("by the shell's GPU")),
        "{}",
        tone()
    );
    showing.stop(s);
}

const LATE: [&str; 14] = [
    "-f",
    "lavfi",
    "-i",
    "testsrc2=size=320x240:rate=24:duration=5",
    "-itsoffset",
    "1.5",
    "-f",
    "lavfi",
    "-i",
    "sine=duration=3",
    "-map",
    "0",
    "-map",
    "1",
];

#[test]
fn sound_that_starts_late_does_not_hold_the_picture() {
    // Later than the ring is long (12 frames at 24 fps): issue #23. And
    // within it: the picture before the sound isn't jumped over.
    for (name, offset, frames) in [("late.mkv", "1.5", 36), ("soon.mkv", "0.3", 7)] {
        let mut args = LATE;
        args[5] = offset;
        let Some((s, showing)) = play_clip(name, &args) else {
            return;
        };
        let start = Instant::now();
        assert!(
            wait(|| s.sh.audio_clock.load(Ordering::Relaxed)),
            "{name}: at {} ms, sound never started",
            s.position_ms()
        );
        let offset_ms = (offset.parse::<f64>().unwrap() * 1000.0) as u128;
        let at = start.elapsed().as_millis();
        assert!(
            (offset_ms - 80..offset_ms + 1000).contains(&at),
            "{name}: sound after {at} ms"
        );
        let shown = showing.shown.load(Ordering::Relaxed);
        assert!(
            shown + 3 >= frames,
            "{name}: {shown} frames shown before the sound"
        );
        showing.stop(s);
    }
}

#[test]
fn a_seek_past_the_sound_plays_the_picture_to_its_end() {
    let mut args = LATE;
    args[5] = "0";
    // Sound ends at 3 s: from 3.2 s the ring fills, from 4.8 s it doesn't.
    for at in [3200, 4800] {
        let Some((mut s, showing)) = play_clip("short.mkv", &args) else {
            return;
        };
        s.seek(at);
        assert!(
            wait(|| s.check_ended()),
            "from {at} ms: stuck at {} ms",
            s.position_ms()
        );
        assert!(s.position_ms() >= 4900, "ended at {} ms", s.position_ms());
        showing.stop(s);
    }
}

#[test]
fn late_sound_survives_a_pause_before_it() {
    let Some((mut s, showing)) = play_clip("paused.mkv", &LATE) else {
        return;
    };
    assert!(wait(|| s.position_ms() > 300));
    s.pause();
    let p = s.position_ms();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.position_ms(), p);
    assert!(!s.sh.audio_clock.load(Ordering::Relaxed));
    s.play();
    let start = Instant::now();
    assert!(wait(|| s.sh.audio_clock.load(Ordering::Relaxed)));
    assert!(start.elapsed().as_millis() as u64 + p >= 1400);
    showing.stop(s);
}

/// Serve `ts` as a live channel does: at its pace, no length, joined
/// mid-stream. The first connection drops after `drop_after` bytes;
/// the next goes on a second of the stream later (what aired meanwhile
/// is missed).
fn serve_live(ts: Vec<u8>, secs: f64, drop_after: usize) -> String {
    use std::io::{BufRead, BufReader, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/live.ts", l.local_addr().unwrap());
    let rate = (ts.len() as f64 / secs) as usize;
    std::thread::spawn(move || {
        // Joined a little after a keyframe, on a packet boundary.
        let mut at = 188 * 50;
        for (n, s) in l.incoming().enumerate() {
            let Ok(mut s) = s else { return };
            for line in BufReader::new(s.try_clone().unwrap()).lines() {
                if line.map_or(true, |l| l.is_empty()) {
                    break;
                }
            }
            if n > 0 {
                at += rate / 188 * 188;
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\n\r\n");
            let mut sent = 0;
            // A burst first, as a server's own buffer gives, then
            // tenths of a second at its pace.
            let chunk = rate / 10 / 188 * 188;
            while at < ts.len() {
                let n = if sent == 0 { chunk * 5 } else { chunk };
                let end = (at + n).min(ts.len());
                if s.write_all(&ts[at..end]).is_err() {
                    return;
                }
                sent += end - at;
                at = end;
                if n > 0 && sent >= drop_after && drop_after > 0 && at < ts.len() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if at >= ts.len() {
                return;
            }
        }
    });
    url
}

#[test]
fn a_live_stream_plays_as_it_comes_and_over_a_dropped_connection() {
    let dir = std::env::temp_dir().join(format!("matte-player-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("live.ts");
    // Timestamps far from 0, as a channel's are. Video only: ALSA's
    // null device takes all the sound queued at once and says none is
    // left to play, which runs the clock ahead of a stream that comes
    // at its own pace (a real device says how much it holds).
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=25:duration=8")
        // Its headers at every keyframe, as a broadcast has them: the
        // stream is joined in the middle.
        .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
        .args(["-x264-params", "repeat-headers=1"])
        .args(["-output_ts_offset", "3600", "-f", "mpegts"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no ffmpeg CLI with libx264: skipped");
        return;
    }
    let ts = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    // Dropped about 2.5 s in.
    let url = serve_live(ts.clone(), 8.0, ts.len() * 25 / 80);
    let s = Session::open(
        &matte_ipc::PlayerInput::live(url, vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert_eq!(s.info.duration_ms, 0, "a stream has no length");
    let (s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(1500));
    let early = showing.shown.load(Ordering::Relaxed);
    assert!(early >= 20, "{early} frames shown in 1.5 s");
    // Past the dropped connection: it goes on.
    std::thread::sleep(Duration::from_millis(3000));
    let later = showing.shown.load(Ordering::Relaxed);
    assert!(
        later >= early + 40,
        "{later} frames shown after {early}: stuck after the connection dropped"
    );
    showing.stop(s);
}

/// An endless-looking MPEG-TS of `secs` (video only, see below), its
/// timestamps far from 0 as a channel's are.
fn live_ts(name: &str, secs: u32) -> Option<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("matte-player-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("live.ts");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc2=size=320x240:rate=25:duration={secs}"))
        .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
        .args(["-x264-params", "repeat-headers=1"])
        .args(["-output_ts_offset", "3600", "-f", "mpegts"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    let ts = std::fs::read(&path).ok();
    let _ = std::fs::remove_dir_all(&dir);
    if !ok {
        eprintln!("no ffmpeg CLI with libx264: skipped");
        return None;
    }
    ts
}

/// A live channel at `url`, kept as `keep` says; the notices it gives
/// are gathered.
fn open_kept(url: String, keep: timeshift::Config) -> (Session, Arc<Mutex<Vec<String>>>) {
    let notices = Arc::new(Mutex::new(Vec::new()));
    let n = notices.clone();
    let s = Session::open_kept(
        &matte_ipc::PlayerInput::live(url, vec![]),
        Arc::new(|| false),
        Arc::new(move |ev| {
            if let PlayerEvent::Notice { message } = ev {
                n.lock().unwrap().push(message);
            }
        }),
        false,
        Some(keep),
    )
    .unwrap();
    (s, notices)
}

fn ram(max_bytes: u64, secs: u64) -> timeshift::Config {
    timeshift::Config {
        store: timeshift::Store::Ram,
        max_bytes,
        max_age: Duration::from_secs(secs),
    }
}

/// How far behind live it plays, in seconds.
fn behind(s: &Session) -> f64 {
    s.timeshift_status().unwrap().0 as f64 / 1000.0
}

/// Frames shown over `ms`.
fn shown_over(showing: &Showing, ms: u64) -> u64 {
    let a = showing.shown.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(ms));
    showing.shown.load(Ordering::Relaxed) - a
}

#[test]
fn live_tv_pauses_rewinds_and_goes_back_to_live() {
    // Video only: see the test above about ALSA's null device.
    let Some(ts) = live_ts("pause", 30) else {
        return;
    };
    let url = serve_live(ts, 30.0, 0);
    let (s, _) = open_kept(url, ram(256 << 20, 600));
    let (mut s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(2000));
    assert_eq!(behind(&s), 0.0, "live");
    // Paused 3 s: nothing shown, the channel still kept.
    s.pause();
    assert!(s.sh.timeshift.as_ref().unwrap().armed());
    std::thread::sleep(Duration::from_millis(300));
    assert!(shown_over(&showing, 2700) <= 1, "paused");
    s.play();
    assert!(
        shown_over(&showing, 1500) >= 25,
        "goes on from where it was"
    );
    let b = behind(&s);
    assert!((2.0..4.5).contains(&b), "about 3 s behind live: {b}");
    // 5 s further back, then forward again.
    s.seek_live(8000);
    assert!(shown_over(&showing, 1500) >= 25, "plays after a seek back");
    let b = behind(&s);
    assert!((6.5..9.5).contains(&b), "about 8 s behind live: {b}");
    s.seek_live(4000);
    assert!(
        shown_over(&showing, 1500) >= 25,
        "plays after a seek forward"
    );
    let b = behind(&s);
    assert!((2.5..5.5).contains(&b), "about 4 s behind live: {b}");
    // Back to live.
    s.seek_live(0);
    assert!(shown_over(&showing, 1500) >= 25, "plays at live");
    assert_eq!(behind(&s), 0.0);
    assert!(
        s.timeshift_status().unwrap().1 >= 8000,
        "kept since the pause"
    );
    showing.stop(s);
}

#[test]
fn a_pause_longer_than_what_is_kept_plays_from_the_oldest_part() {
    let Some(ts) = live_ts("pushed", 30) else {
        return;
    };
    let url = serve_live(ts, 30.0, 0);
    // Three seconds kept.
    let (s, notices) = open_kept(url, ram(256 << 20, 3));
    let (mut s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(1500));
    s.pause();
    std::thread::sleep(Duration::from_millis(6000));
    s.play();
    assert!(
        notices
            .lock()
            .unwrap()
            .iter()
            .any(|n| n.contains("Paused longer")),
        "{:?}",
        notices.lock().unwrap()
    );
    assert!(shown_over(&showing, 1500) >= 25, "plays on");
    let (b, w) = s.timeshift_status().unwrap();
    assert!(b <= w && w <= 4000, "within what is kept: {b} of {w}");
    showing.stop(s);
}

#[test]
fn live_tv_paused_on_disk() {
    let Some(ts) = live_ts("disk", 20) else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("matte-player-ts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let url = serve_live(ts, 20.0, 0);
    let (s, _) = open_kept(
        url,
        timeshift::Config {
            store: timeshift::Store::Disk(dir.clone()),
            max_bytes: 64 << 20,
            max_age: Duration::from_secs(600),
        },
    );
    let (mut s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(1500));
    let files = || std::fs::read_dir(&dir).map_or(0, |d| d.count());
    assert_eq!(files(), 0, "nothing on disk until paused");
    s.pause();
    std::thread::sleep(Duration::from_millis(2000));
    assert_eq!(files(), 1);
    s.play();
    assert!(shown_over(&showing, 1500) >= 25, "plays from the file");
    let b = behind(&s);
    assert!((1.0..3.5).contains(&b), "about 2 s behind live: {b}");
    showing.stop(s);
    assert_eq!(files(), 0, "removed with the session");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_muted_title_plays_its_picture_without_a_sound_device() {
    let dir = std::env::temp_dir().join(format!("matte-player-muted-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("muted.mkv");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=25:duration=4")
        .args(["-f", "lavfi", "-i", "sine=duration=4"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no ffmpeg CLI: skipped");
        return;
    }
    let s = Session::open_muted(
        &matte_ipc::PlayerInput::container(path.to_string_lossy(), vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
        true,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!s.info.audio_tracks.is_empty(), "the file has sound");
    assert_eq!(s.sh.fmt().channels, 0, "none decoded for a device");
    assert!(s.sh.sink.lock().unwrap().is_none(), "no device");
    let (s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(1500));
    let shown = showing.shown.load(Ordering::Relaxed);
    assert!(shown >= 25, "{shown} frames in 1.5 s, on the system clock");
    assert!(!s.sh.pcm_open.load(Ordering::Relaxed));
    showing.stop(s);
}

/// A live HLS channel as IPTV services serve it: ffmpeg's segments
/// (AES-128, a second each) published one a second in a window of
/// five, behind a master playlist at an address that doesn't end in
/// .m3u8 and isn't sent as a playlist.
fn serve_hls(dir: &std::path::Path) -> String {
    use std::io::{BufRead, BufReader, Write};
    let playlist = std::fs::read_to_string(dir.join("all.m3u8")).unwrap();
    let mut key_line = String::new();
    let mut segs: Vec<(String, String)> = Vec::new(); // (EXTINF line, file)
    let mut inf = String::new();
    for l in playlist.lines() {
        if l.starts_with("#EXT-X-KEY") {
            key_line = l.to_string();
        } else if l.starts_with("#EXTINF") {
            inf = l.to_string();
        } else if !l.starts_with('#') && !l.is_empty() {
            segs.push((inf.clone(), l.to_string()));
        }
    }
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/live/dir", l.local_addr().unwrap());
    let t0 = Instant::now();
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { return };
            let mut path = String::new();
            for (i, line) in BufReader::new(s.try_clone().unwrap()).lines().enumerate() {
                let Ok(line) = line else { return };
                if line.is_empty() {
                    break;
                }
                if i == 0 {
                    path = line.split(' ').nth(1).unwrap_or("").to_string();
                }
            }
            // Four segments out when joined, then one a second.
            let out = (t0.elapsed().as_secs() as usize + 4).min(segs.len());
            let first = out.saturating_sub(5);
            let body: Vec<u8> = match path.as_str() {
                "/live/dir" => b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=320x240\nmedia/chunks\n".to_vec(),
                "/live/media/chunks" => {
                    let mut p = format!(
                        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n{key_line}\n"
                    );
                    for (inf, f) in &segs[first..out] {
                        p.push_str(&format!("{inf}\n../{f}\n"));
                    }
                    p.into_bytes()
                }
                other => match std::fs::read(dir.join(other.trim_start_matches('/').trim_start_matches("live/"))) {
                    Ok(b) => b,
                    Err(_) => {
                        let _ = s.write_all(b"HTTP/1.1 404 No\r\nContent-Length: 0\r\n\r\n");
                        continue;
                    }
                },
            };
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(&body);
        }
    });
    url
}

#[test]
fn a_live_hls_channel_plays_from_its_segments() {
    let dir = std::env::temp_dir().join(format!("matte-player-hls-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("key.bin"), [9u8; 16]).unwrap();
    std::fs::write(
        dir.join("keyinfo"),
        format!("/live/key.bin\n{}\n", dir.join("key.bin").display()),
    )
    .unwrap();
    let ok = std::process::Command::new("ffmpeg")
        .current_dir(&dir)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=25:duration=20")
        // No sound: ALSA's null device would run the clock ahead of
        // a live stream (see the test above).
        .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
        .args(["-f", "hls", "-hls_time", "1", "-hls_list_size", "0"])
        .args([
            "-hls_key_info_file",
            "keyinfo",
            "-hls_segment_filename",
            "s%03d.ts",
        ])
        .arg("all.m3u8")
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no ffmpeg CLI with libx264: skipped");
        return;
    }
    let url = serve_hls(&dir);
    let s = Session::open(
        &matte_ipc::PlayerInput::live(url, vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert_eq!(s.info.duration_ms, 0, "live: no length");
    assert!(s.sh.live);
    assert_eq!(s.info.width, 320, "decrypted and demuxed");
    let (s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(2000));
    let early = showing.shown.load(Ordering::Relaxed);
    assert!(early >= 25, "{early} frames shown in 2 s");
    // Past the segments there were when it was joined: the playlist
    // was reloaded, the new ones read.
    std::thread::sleep(Duration::from_millis(4000));
    let later = showing.shown.load(Ordering::Relaxed);
    assert!(
        later >= early + 60,
        "{later} frames shown after {early}: stuck"
    );
    // Paused: the segments still come, and it goes on from there.
    let mut s = s;
    s.pause();
    std::thread::sleep(Duration::from_millis(3000));
    s.play();
    assert!(shown_over(&showing, 1500) >= 25, "goes on after a pause");
    let b = behind(&s);
    assert!((1.5..5.0).contains(&b), "about 3 s behind live: {b}");
    s.seek_live(0);
    assert!(shown_over(&showing, 1500) >= 25, "plays at live");
    showing.stop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_custom_input_plays_and_changes_its_subtitles_without_a_seek() {
    use matte_ipc::{AudioSpec, CustomInput, SourceSpec, SubtitleSpec};
    let dir = std::env::temp_dir().join(format!("matte-player-custom-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let make = |name: &str, args: &[&str]| -> Option<String> {
        let path = dir.join(name);
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y"])
            .args(args)
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        ok.then(|| path.to_string_lossy().into_owned())
    };
    let Some(v) = make(
        "v.hevc",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=25:duration=6",
            "-c:v",
            "libx265",
            "-f",
            "hevc",
        ],
    ) else {
        return;
    };
    let Some(a1) = make(
        "1.ac3",
        &["-f", "lavfi", "-i", "sine=duration=6", "-f", "ac3"],
    ) else {
        return;
    };
    let Some(a2) = make(
        "2.ac3",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:duration=6",
            "-f",
            "ac3",
        ],
    ) else {
        return;
    };
    let srt = |name: &str| {
        let p = dir.join(name);
        std::fs::write(&p, "1\n00:00:01,000 --> 00:00:02,000\nTEXT\n\n").unwrap();
        p.to_string_lossy().into_owned()
    };
    let sub = |uri: String, lang: &str, audio: Vec<usize>| SubtitleSpec {
        source: SourceSpec {
            format: Some("srt".into()),
            ..SourceSpec::new(uri)
        },
        language: Some(lang.into()),
        title: None,
        default: false,
        forced: false,
        hearing_impaired: false,
        audio,
    };
    let aud = |uri: String, lang: &str| AudioSpec {
        source: SourceSpec {
            format: Some("ac3".into()),
            ..SourceSpec::new(uri)
        },
        language: Some(lang.into()),
        title: None,
        default: false,
    };
    let input = CustomInput {
        title: None,
        duration_ms: Some(6000),
        live: false,
        video: Some(SourceSpec {
            format: Some("hevc".into()),
            frame_rate: Some((25, 1)),
            ..SourceSpec::new(v)
        }),
        audio: vec![aud(a1, "eng"), aud(a2, "fra")],
        subtitles: vec![sub(srt("en.srt"), "eng", vec![0])],
    };
    let events = Arc::new(std::sync::Mutex::new(Vec::<matte_ipc::PlayerEvent>::new()));
    let log = events.clone();
    let s = Session::open(
        &matte_ipc::PlayerInput::Custom(input),
        Arc::new(|| false),
        Arc::new(move |e| log.lock().unwrap().push(e)),
    )
    .unwrap();
    assert_eq!(s.info.audio_tracks.len(), 2);
    assert_eq!(
        s.info
            .subtitle_tracks
            .iter()
            .map(|t| t.language.clone().unwrap())
            .collect::<Vec<_>>(),
        ["eng"]
    );
    let (mut s, showing) = start(s);
    let sh = s.sh.clone();
    assert!(
        wait(|| sh.audio_clock.load(Ordering::Relaxed)),
        "the sound never started"
    );
    let subtitles = || -> Vec<Vec<String>> {
        events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                matte_ipc::PlayerEvent::Subtitles { tracks } => {
                    Some(tracks.iter().map(|t| t.language.clone().unwrap()).collect())
                }
                _ => None,
            })
            .collect()
    };
    assert!(subtitles().is_empty());
    // The list changes while it plays: told, and the picture didn't seek.
    let generation = sh.generation.load(Ordering::Acquire);
    sh.track_req
        .lock()
        .unwrap()
        .push(super::TrackReq::Subtitles(vec![
            sub(srt("en.srt"), "eng", vec![0]),
            sub(srt("it.srt"), "ita", vec![0]),
        ]));
    assert!(
        wait(|| !subtitles().is_empty()),
        "the new list was never told"
    );
    assert_eq!(subtitles()[0], ["eng", "ita"]);
    assert_eq!(
        sh.generation.load(Ordering::Acquire),
        generation,
        "a subtitle change must not seek"
    );
    assert!(s.position_ms() < 5000 && sh.audio_clock.load(Ordering::Relaxed));
    // Another sound: it has its own list (none), and plays from here.
    s.select(super::TrackReq::Audio(1, None));
    assert!(
        wait(|| subtitles().len() == 2),
        "another sound, another list"
    );
    assert!(subtitles()[1].is_empty());
    assert!(
        wait(|| sh.audio_clock.load(Ordering::Relaxed)),
        "the other sound never started"
    );
    showing.stop(s);
}
