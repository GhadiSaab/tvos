use super::{invalid, parse, policy_dir, Result};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tvos_ipc::CaptureFormat;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HdmiPolicy {
    pub formats: Vec<CaptureFormat>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub capture_buffers: u32,
    pub live_frames: u32,
    pub signal_timeout_ms: u32,
    pub allow_generic_uvc: bool,
    pub extra_capture_buses: Vec<String>,
    pub audio: bool,
    pub audio_latency_ms: u32,
    pub audio_pcm: HashMap<String, String>,
}

impl HdmiPolicy {
    pub fn load() -> Result<Self> {
        let path = policy_dir().join("hdmi-input.toml");
        let text = std::fs::read_to_string(&path).map_err(|e| invalid(&path, e.to_string()))?;
        Self::parse(&path, &text)
    }

    pub fn parse(path: &Path, text: &str) -> Result<Self> {
        let p: Self = parse(path, text)?;
        if p.formats.is_empty() || p.formats.iter().collect::<HashSet<_>>().len() != p.formats.len()
        {
            return Err(invalid(path, "formats must be nonempty and unique"));
        }
        if !(16..=4096).contains(&p.width)
            || !(16..=2160).contains(&p.height)
            || !(1..=240).contains(&p.fps)
        {
            return Err(invalid(
                path,
                "capture target is outside 16×16 to 4096×2160 at 1–240 fps",
            ));
        }
        if !(2..=8).contains(&p.capture_buffers) || !(1..=2).contains(&p.live_frames) {
            return Err(invalid(
                path,
                "use 2–8 capture buffers and 1–2 queued live frames",
            ));
        }
        if !(100..=5000).contains(&p.signal_timeout_ms) || !(10..=150).contains(&p.audio_latency_ms)
        {
            return Err(invalid(
                path,
                "signal timeout must be 100–5000 ms and audio latency 10–150 ms",
            ));
        }
        let buses = p.extra_capture_buses.iter().collect::<HashSet<_>>();
        if buses.len() != p.extra_capture_buses.len()
            || buses.iter().any(|bus| bus.trim().is_empty())
        {
            return Err(invalid(
                path,
                "extra_capture_buses must contain distinct nonempty bus names",
            ));
        }
        if p.audio_pcm
            .iter()
            .any(|(bus, pcm)| bus.trim().is_empty() || !valid_capture_pcm(pcm))
        {
            return Err(invalid(
                path,
                "audio_pcm must map a V4L2 bus to hw:<card>,<device>",
            ));
        }
        Ok(p)
    }
}

pub fn valid_capture_pcm(pcm: &str) -> bool {
    let Some((card, device)) = pcm.strip_prefix("hw:").and_then(|v| v.split_once(',')) else {
        return false;
    };
    let card = card.strip_prefix("CARD=").unwrap_or(card);
    let device = device.strip_prefix("DEV=").unwrap_or(device);
    !card.is_empty()
        && card
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        && device.parse::<u32>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    const POLICY: &str = include_str!("../../../../policy/hdmi-input.toml");

    #[test]
    fn reads_live_limits_and_ordered_formats() {
        let p = HdmiPolicy::parse(Path::new("hdmi-input.toml"), POLICY).unwrap();
        assert_eq!(p.formats[0], CaptureFormat::Nv12);
        assert_eq!(p.capture_buffers, 4);
        assert_eq!(p.live_frames, 1);
    }

    #[test]
    fn rejects_duplicate_formats_and_unbounded_latency() {
        for text in [
            POLICY.replace("\"MJPG\"", "\"NV12\""),
            POLICY.replace("live_frames = 1", "live_frames = 30"),
            POLICY.replace("capture_buffers = 4", "capture_buffers = 0"),
            POLICY.replace("audio_latency_ms = 40", "audio_latency_ms = 4000"),
            POLICY.replace("fps = 60", "fps = 0"),
        ] {
            assert!(HdmiPolicy::parse(Path::new("hdmi-input.toml"), &text).is_err());
        }
    }
}
