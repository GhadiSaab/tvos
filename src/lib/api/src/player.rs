//! `org.matte.player.v1` (api/org.matte.player.v1.varlink, decision 0040).

use serde::{Deserialize, Serialize};

pub const INTERFACE: &str = "org.matte.player.v1";
pub const PLAY: &str = "org.matte.player.v1.Play";
pub const EVENTS: &str = "org.matte.player.v1.Events";
pub const OPEN_STREAM: &str = "org.matte.player.v1.OpenStream";
pub const STREAM_BOUNDS: &str = "org.matte.player.v1.StreamBounds";
pub const STREAM_PLAY: &str = "org.matte.player.v1.StreamPlay";
pub const STREAM_PAUSE: &str = "org.matte.player.v1.StreamPause";
pub const CLOSE_STREAM: &str = "org.matte.player.v1.CloseStream";
pub const ERROR_STREAM_REFUSED: &str = "org.matte.player.v1.StreamRefused";
/// `Event::url` of a stream's events.
pub const STREAM_URL: &str = "stream";

pub const ERROR_BAD_URL: &str = "org.matte.player.v1.BadUrl";
pub const ERROR_BAD_PICTURE: &str = "org.matte.player.v1.BadPicture";
pub const ERROR_TOO_MUCH: &str = "org.matte.player.v1.TooMuch";
pub const ERROR_ALREADY_LISTENING: &str = "org.matte.player.v1.AlreadyListening";

/// Bounds on one Play: more is refused with `TooMuch`.
pub const MAX_HEADERS: usize = 16;
pub const MAX_CHAPTERS: usize = 512;
pub const MAX_TRICKPLAY: usize = 8192;
pub const MAX_AUDIO: usize = 32;
pub const MAX_SUBTITLES: usize = 128;
pub const MAX_SKIP: usize = 256;
/// Distinct picture files a Play may name (poster and trickplay sheets).
pub const MAX_PICTURE_FILES: usize = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credit {
    pub role: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct About {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub year: Option<i64>,
    #[serde(default)]
    pub runtime_min: Option<i64>,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub rating: Option<String>,
    #[serde(default)]
    pub genres: Option<Vec<String>>,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub credits: Option<Vec<Credit>>,
    #[serde(default)]
    pub poster: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chapter {
    #[serde(default)]
    pub title: Option<String>,
    pub start_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trickplay {
    pub start_ms: i64,
    pub picture: String,
    #[serde(default)]
    pub crop: Option<Vec<i64>>,
}

/// A sound track at a URL of its own (decision 0052).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audio {
    pub url: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub default: Option<bool>,
}

/// Text subtitles at a URL of their own (decision 0052).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subtitle {
    pub url: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub default: Option<bool>,
    #[serde(default)]
    pub forced: Option<bool>,
}

/// A part the player passes over by itself (decision 0052).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skip {
    pub start_ms: i64,
    pub end_ms: i64,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Play {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub start_ms: Option<i64>,
    #[serde(default)]
    pub headers: Option<Vec<Header>>,
    #[serde(default)]
    pub about: Option<About>,
    #[serde(default)]
    pub chapters: Option<Vec<Chapter>>,
    #[serde(default)]
    pub trickplay: Option<Vec<Trickplay>>,
    // Newer than the rest (decision 0052): left out when empty, so a call
    // without them still reaches a system older than them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<Vec<Audio>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitles: Option<Vec<Subtitle>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip: Option<Vec<Skip>>,
}

/// A stream the app feeds: its pipes are the call's fds.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenStream {
    #[serde(default)]
    pub video_fd: Option<i64>,
    #[serde(default)]
    pub audio_fd: Option<i64>,
    pub audio_offset_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Progress,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub kind: EventKind,
    pub url: String,
    pub position_ms: i64,
    pub duration_ms: i64,
    #[serde(default)]
    pub paused: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_frames: Option<i64>,
    #[serde(default)]
    pub finished: Option<bool>,
    #[serde(default)]
    pub error: Option<String>,
}
