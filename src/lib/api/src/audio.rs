//! `org.matte.audio.v1` (api/org.matte.audio.v1.varlink, decision 0041).

use serde::{Deserialize, Serialize};

pub const INTERFACE: &str = "org.matte.audio.v1";
pub const START: &str = "org.matte.audio.v1.Start";
pub const PAUSE: &str = "org.matte.audio.v1.Pause";
pub const RESUME: &str = "org.matte.audio.v1.Resume";
pub const STOP: &str = "org.matte.audio.v1.Stop";
pub const EVENTS: &str = "org.matte.audio.v1.Events";

pub const ERROR_BAD_FORMAT: &str = "org.matte.audio.v1.BadFormat";
pub const ERROR_ALREADY_LISTENING: &str = "org.matte.audio.v1.AlreadyListening";

/// The rates and channel counts a stream may have.
pub const RATES: std::ops::RangeInclusive<i64> = 8_000..=192_000;
pub const CHANNELS: std::ops::RangeInclusive<i64> = 1..=8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub rate: i64,
    pub channels: i64,
}

impl Start {
    /// Within [`RATES`] and [`CHANNELS`].
    pub fn valid(&self) -> bool {
        RATES.contains(&self.rate) && CHANNELS.contains(&self.channels)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Started,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub kind: EventKind,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventReply {
    pub event: Event,
}

/// A WAV header for a stream of unknown length: interleaved signed 16-bit
/// little-endian samples. What the pipe takes first.
pub fn wav_header(rate: u32, channels: u16) -> [u8; 44] {
    let mut h = [0u8; 44];
    let block = channels as u32 * 2;
    h[0..4].copy_from_slice(b"RIFF");
    // Lengths unknown: the most there can be.
    h[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * block).to_le_bytes());
    h[32..34].copy_from_slice(&(block as u16).to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    h
}
