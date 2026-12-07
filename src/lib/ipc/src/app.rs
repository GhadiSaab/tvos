//! Messages between an app and the shell (decision 0022).
//!
//! The shell starts every app itself and talks to it over a socket pair it
//! made for that app: one JSON document per line, like every other TV OS
//! socket. The app never connects anywhere to reach the shell, so the
//! shell always knows which app a message comes from.
//!
//! What an app sends is an [`AppRequest`], what it receives an
//! [`AppEvent`]. Apps use them through the `tvos-app` crate, which is the
//! documented API (docs/apps/); these types are its wire format.

use crate::Action;
use serde::{Deserialize, Serialize};

/// Bumped when a change would break apps built against an older one. The
/// shell refuses an app that speaks another version.
pub const APP_PROTOCOL: u32 = 1;

/// The file descriptor the shell gives an app for its socket.
pub const APP_SOCKET_FD: i32 = 3;
/// The file descriptor of the app's surface: shared memory the app draws
/// its frames into (`Welcome::surface_bytes` long).
pub const APP_SURFACE_FD: i32 = 4;

// ------------------------------------------------------------ app → shell

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum AppRequest {
    /// First message: the protocol the app speaks.
    Hello { protocol: u32 },
    /// The surface holds a new frame: `width` x `height` premultiplied
    /// RGBA pixels, `stride` pixels per row, from its first byte. Only the
    /// `damage` rectangles changed since the last frame (all of it for the
    /// first). The app doesn't touch the surface again until `FrameDone`.
    Frame {
        width: u32,
        height: u32,
        stride: u32,
        damage: Vec<Rect>,
    },
    /// The viewer is done with the app (Back on its first screen): the
    /// shell shows what was on screen before and stops the app.
    Close,
    /// Open a URI with the app that handles it (this one included).
    OpenUri { uri: String },
    /// Play a video or a song with the system player. The shell takes the
    /// screen; `PlaybackEnded` says when and where it stopped.
    Play(PlayRequest),
    /// Show `channel` on Home, in place of the app's channel with the same
    /// id. Kept by the shell (on the data partition) until the app removes
    /// or replaces it, whether the app is running or not.
    Publish { channel: Channel },
    /// Remove one of the app's channels.
    Unpublish { id: String },
    /// A toast. `history`: also kept in Quick settings' notifications
    /// (for what the viewer may have missed), else shown only.
    Notify {
        text: String,
        tone: Tone,
        history: bool,
    },
    /// Ask the viewer for text with the system keyboard. Answered by
    /// `TextEntered` with the same `id`.
    TextInput(TextRequest),
    /// The system API: allowed to system apps only (decision 0022).
    System(SystemRequest),
    /// Sound the app makes itself, played by the system player while the
    /// app stays on screen (decision 0034). Only when `Welcome::features`
    /// has [`FEATURE_AUDIO_STREAM`].
    Audio(AudioRequest),
}

/// `Welcome::features`: the shell plays an app's own sound
/// ([`AppRequest::Audio`]).
pub const FEATURE_AUDIO_STREAM: &str = "audio-stream";

/// An app's audio stream (decision 0034). Tagged `call`: it travels inside
/// an `AppRequest`, whose tag is `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "kebab-case")]
pub enum AudioRequest {
    /// Open a stream: answered by `AudioEvent::Started` with the pipe to
    /// write it into (a WAV header, then interleaved signed 16-bit
    /// little-endian samples at `rate` and `channels`), or `Ended` with
    /// why not. A stream already open ends first. For the app on screen
    /// only; anything else that plays ends it.
    Start {
        rate: u32,
        channels: u16,
    },
    /// Hold what is queued and stay silent; `Resume` goes on from there.
    Pause,
    Resume,
    /// End the stream (closing the pipe does too).
    Stop,
}

/// What happens to an app's audio stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "news", rename_all = "kebab-case")]
pub enum AudioEvent {
    /// The stream is open: write it into the pipe at `path`.
    Started { path: String },
    /// It ended: the app stopped it or closed the pipe, something else
    /// plays, or it couldn't be played (`error`, in words for the viewer).
    Ended {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// A rectangle of the surface, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tone {
    Success,
    #[default]
    Info,
    Warning,
}

/// What to play, for the system player.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PlayRequest {
    /// What the player opens: `file:///…`, `http(s)://…`, anything FFmpeg
    /// reads; a disc's title, `dvd://…?title=N`, `bluray://…?title=N`
    /// (`tvos_disc::Location`).
    pub url: String,
    /// Shown by the player's controls and information panel.
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    /// Where to start, in ms from the beginning.
    #[serde(default)]
    pub start_ms: u64,
    /// Sent with every request for `url` when it is http(s): credentials
    /// (a token) travel here, never in the URL, which is logged and shown
    /// on the player's information panel. The shell never logs or shows
    /// them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    /// What the title is, for the player's About panel. None: the player
    /// has no About button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<PlayAbout>,
    /// The title's chapters, in order. None: the player has no Chapters
    /// button and its progress bar is one piece.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chapters: Vec<Chapter>,
    /// Pictures of the title over time, shown above the progress bar while
    /// the viewer seeks (decision 0030). Empty: the time alone is shown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trickplay: Vec<TrickplayImage>,
}

/// One trickplay picture: what the title shows from `start_ms` until the
/// next picture's start.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TrickplayImage {
    /// From when it shows the title, in ms from the beginning.
    pub start_ms: u64,
    /// An absolute path the shell can read (PNG, JPEG or WebP), in the
    /// app's data folder or its own files, like `PlayAbout::poster`. Read
    /// when it is needed, not before.
    pub path: String,
    /// The picture is only this part of the file, in its pixels: `[x, y,
    /// width, height]`. For sheets of tiles (Jellyfin's: 10 × 10 pictures
    /// a file), every tile of a sheet is an entry with the same `path`.
    /// None: the whole file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop: Option<[u32; 4]>,
}

/// What a title is, as the player's About panel shows it (decision 0026).
/// Every field is optional: what is missing isn't shown.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PlayAbout {
    /// The title's own name when it isn't `PlayRequest::title` (an
    /// episode's, under its show's).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_min: Option<u32>,
    /// What viewers think of it, out of 10 (shown "★ 6.8").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f32>,
    /// Age rating ("12", "PG-13").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub overview: String,
    /// Who made it: ("Director", "Sacha Goedegebure"), in this order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credits: Vec<(String, String)>,
    /// Poster, 2:3: an absolute path the shell can read (PNG, JPEG or
    /// WebP), in the app's data folder or its own files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
}

/// One chapter of a title.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Chapter {
    /// Its name; empty: "Chapter 3".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Where it starts, in ms from the beginning.
    pub start_ms: u64,
}

/// Where playback the app started is, while it plays: sent when the title
/// has opened, when it starts or pauses, and every 10 s while it plays,
/// for an app whose server keeps the viewer's place itself.
/// `PlaybackEnded` follows when it stops.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackProgress {
    pub url: String,
    pub position_ms: u64,
    /// The title's length; 0 when unknown (a stream).
    pub duration_ms: u64,
    /// Not playing: just opened, or paused.
    pub paused: bool,
}

/// Where playback stopped, sent to the app that asked for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackResult {
    pub url: String,
    /// The last position reached, in ms.
    pub position_ms: u64,
    /// The title's length; 0 when unknown (a stream).
    pub duration_ms: u64,
    /// It played to the end.
    pub finished: bool,
    /// It couldn't be played: why, in words for the viewer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A text field the system keyboard fills.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TextRequest {
    pub id: u32,
    /// "Wi-Fi password", "Name".
    pub title: String,
    /// Under the title: what it is for ("for TVOS-Test").
    #[serde(default)]
    pub subtitle: String,
    /// What the field holds when it opens.
    #[serde(default)]
    pub initial: String,
    /// Typed text is hidden and never logged (a password).
    #[serde(default)]
    pub secret: bool,
    /// Fewer characters than this can't be submitted (a WPA password: 8).
    #[serde(default)]
    pub min_len: u32,
    /// The most characters it takes; 0: no limit.
    #[serde(default)]
    pub max_len: u32,
    /// The key that submits it ("Join", "Save"); "Done" when empty.
    #[serde(default)]
    pub done_label: String,
    /// Under the field while it is empty ("Empty: its own name again").
    #[serde(default)]
    pub empty_hint: String,
    /// The keys the on-screen keyboard offers.
    #[serde(default, skip_serializing_if = "TextLayout::is_text")]
    pub layout: TextLayout,
}

/// Which keys the system keyboard shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextLayout {
    /// Letters, digits and a space bar.
    #[default]
    Text,
    /// A server's address: `.`, `:`, `/` and `_` next to the letters in
    /// place of the space bar, so it is typed without leaving them.
    Address,
}

impl TextLayout {
    fn is_text(&self) -> bool {
        *self == TextLayout::Text
    }
}

// ------------------------------------------------------------- content ----

/// A row of titles an app publishes for Home.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    /// Unique within the app.
    pub id: String,
    pub kind: ChannelKind,
    /// The row's heading on Home. Ignored for `Featured`.
    #[serde(default)]
    pub title: String,
    pub items: Vec<ContentItem>,
}

/// What a channel is: decides where Home shows it and in which order
/// (decision 0022).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChannelKind {
    /// Full screen, in turn with the other featured titles.
    Featured,
    /// Titles the viewer started and didn't finish.
    ContinueWatching,
    /// The next episode of something being watched.
    UpNext,
    Trending,
    /// Anything else, under the app's own title.
    Other,
}

/// One title in a channel.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ContentItem {
    /// Unique within the channel.
    pub id: String,
    pub title: String,
    /// Under the title on its card ("S2 · E4", "MOVIES · Holidays").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    /// Opened when the viewer picks it (with the app that handles it).
    pub uri: String,
    /// Card picture, 16:9: an absolute path the shell can read (PNG, JPEG
    /// or WebP), in the app's data folder or its own files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// How much was watched, 0 to 1 (Continue watching).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f32>,
    /// Featured only: what Home shows full screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub featured: Option<FeaturedDetails>,
}

/// A featured title's details, as Home shows them (decision 0016).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FeaturedDetails {
    /// "movie" or "series".
    pub kind: String,
    pub year: u32,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_min: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seasons: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<String>,
    pub overview: String,
    /// Full screen picture (absolute path, PNG, JPEG or WebP).
    pub backdrop: String,
    /// The title as a picture with a transparent background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
}

// ------------------------------------------------------------ shell → app

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum AppEvent {
    /// First message, answering `Hello`.
    Welcome(Welcome),
    /// Show `uri` (`None`: the app's start screen). Sent after `Welcome`,
    /// and again whenever the viewer opens a URI the app handles while it
    /// runs.
    Open { uri: Option<String> },
    /// A remote action for the app. Home, Menu, volume and power are the
    /// system's and never reach it. `repeat`: the key is held.
    Action { action: Action, repeat: bool },
    /// The shell has the last frame: the surface is the app's again.
    FrameDone,
    /// The scale changed (the screen's resolution did): frames are drawn
    /// at `width` x `height` from now on.
    Resize { width: u32, height: u32, scale: f32 },
    /// The app is on screen (`true`), or covered by the player or the
    /// system keyboard (`false`): nothing it draws is seen meanwhile.
    Visible { visible: bool },
    /// The viewer's preferences changed.
    Preferences(Preferences),
    /// Where playback started with `Play` is, while it plays.
    PlaybackProgress(PlaybackProgress),
    /// Playback started with `Play` ended.
    PlaybackEnded(PlaybackResult),
    /// The system keyboard closed: the text, or `None` if the viewer left.
    TextEntered { id: u32, text: Option<String> },
    /// The app is about to be stopped: save what must be kept now. It is
    /// killed a second later if it hasn't exited.
    Stop,
    /// The system API's events (system apps only).
    System(SystemEvent),
    /// The app's audio stream.
    Audio(AudioEvent),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Welcome {
    pub protocol: u32,
    /// Its id, from its manifest.
    pub app_id: String,
    /// The size to draw frames at: the 1920x1080 stage times `scale`.
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    /// How long the surface is, in bytes.
    pub surface_bytes: u64,
    /// The app's own folder on the data partition, created for it. Its
    /// local storage is in it (decision 0031).
    pub data_dir: String,
    /// The app's cache folder (`CacheStorage`, decision 0031), created for
    /// it: the system may empty it. Empty from a shell older than it: the
    /// app works it out from `data_dir` (`<data>/app-cache/<id>`).
    #[serde(default)]
    pub cache_dir: String,
    pub preferences: Preferences,
    /// What this shell offers beyond the protocol's first version
    /// ([`FEATURE_AUDIO_STREAM`]). Empty from an older shell.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Preferences {
    /// Accessibility: no movement, cross-fades only.
    pub reduce_motion: bool,
}

// --------------------------------------------------------------- system ----

/// What only system apps may ask (decision 0022). Tagged `call`: it
/// travels inside an `AppRequest`, whose tag is `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "kebab-case")]
pub enum SystemRequest {
    /// Send `Display`, `InputDevices` and `Apps` now and whenever they
    /// change.
    Subscribe,
    /// Run the menus at this resolution and refresh rate (`None`: Auto,
    /// the policy's choice), as Settings > Display offers them. The shell
    /// switches, asks the viewer to keep it (going back by itself if they
    /// can't answer) and saves it only if kept: `ModeResult` says how it
    /// went.
    SetUiMode {
        resolution: Option<(u32, u32)>,
        refresh_hz: Option<f64>,
    },
    /// Open the power menu (Sleep, Restart, Power off) with `focus`
    /// focused: the viewer confirms there.
    PowerMenu { focus: PowerAction },
    /// An app was installed into, updated in, or removed from the
    /// installed apps' folder (the App Store, which leaves running apps
    /// alone): read the folders again. Home, All apps and the `Apps` news
    /// follow.
    ReloadApps,
    /// Open app `id` at its start screen, over this one (Back comes back
    /// here), as Home would: the App Store's Open.
    OpenApp { id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerAction {
    Sleep,
    Restart,
    PowerOff,
}

/// Tagged `news`: it travels inside an `AppEvent`, whose tag is `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "news", rename_all = "kebab-case")]
pub enum SystemEvent {
    /// The output the shell drives; `None` when it owns none (a desktop
    /// window).
    Display { display: Option<DisplayInfo> },
    /// Remotes, keyboards and controllers the shell reads; `None` where
    /// keys come from a window or a script instead.
    InputDevices {
        devices: Option<Vec<InputDeviceInfo>>,
    },
    /// Every app the system knows.
    Apps { apps: Vec<AppInfo> },
    /// How `SetUiMode` went: `kept` if the viewer kept it; `message` says
    /// what happened, for a toast.
    ModeResult { kept: bool, message: String },
}

/// A display mode on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireMode {
    pub width: u32,
    pub height: u32,
    pub refresh: f64,
}

/// The output, as Settings shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub connector: String,
    pub tv_name: Option<String>,
    pub mode: WireMode,
    pub ui_mode: WireMode,
    pub auto_mode: WireMode,
    pub offered: Vec<WireMode>,
    pub native: Option<(u32, u32)>,
    pub hdr_pq: bool,
    pub hdr_hlg: bool,
    pub tv_vrr: Option<(f64, f64)>,
    pub vrr_capable: bool,
    /// The TV's EDID as read, for the app to parse.
    pub edid: Option<Vec<u8>>,
    pub driver: String,
    pub max_bpc: Option<(u64, u64)>,
    pub hdr_metadata: bool,
    pub video_planes: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDeviceInfo {
    pub name: String,
    /// "keyboard", "gamepad" or "remote".
    pub kind: String,
    /// "usb", "bluetooth", "built-in", "virtual" or "other".
    pub bus: String,
}

/// An app as Settings > Apps lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    /// Built into the system, or installed (and from where).
    pub source: AppSource,
    /// The folder its manifest is in.
    pub dir: String,
    /// Its icon: a square picture (absolute path), if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// The URIs it opens, as written in its manifest ("file", "tmdb://movie").
    pub handles: Vec<String>,
    /// The URI patterns it is the one to open (others may handle them too).
    pub default_for: Vec<String>,
    pub running: bool,
    /// Channels it shows on Home.
    pub channels: usize,
    /// What's wrong with its manifest, if it couldn't be loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppSource {
    /// Part of the system image (`/usr/share/tvos/apps`).
    System,
    /// Installed on the data partition (`/data/apps`).
    Installed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format() {
        let r = AppRequest::Frame {
            width: 1920,
            height: 1080,
            stride: 1920,
            damage: vec![Rect {
                x: 0,
                y: 0,
                w: 10,
                h: 10,
            }],
        };
        let line = serde_json::to_string(&r).unwrap();
        assert!(
            line.starts_with(r#"{"type":"frame","width":1920"#),
            "{line}"
        );
        assert_eq!(serde_json::from_str::<AppRequest>(&line).unwrap(), r);
        let e = AppEvent::Action {
            action: Action::Ok,
            repeat: false,
        };
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"type":"action","action":"ok","repeat":false}"#
        );
        let p = AppRequest::Play(PlayRequest {
            url: "file:///a.mkv".into(),
            title: "A".into(),
            start_ms: 5,
            ..Default::default()
        });
        let line = serde_json::to_string(&p).unwrap();
        assert!(
            !line.contains("headers")
                && !line.contains("about")
                && !line.contains("chapters")
                && !line.contains("trickplay"),
            "{line}"
        );
        assert_eq!(serde_json::from_str::<AppRequest>(&line).unwrap(), p);
    }

    #[test]
    fn every_kind_of_message_round_trips() {
        // Variants holding another tagged enum or a struct: their fields
        // must not clash with the outer tag.
        let requests = [
            AppRequest::System(SystemRequest::Subscribe),
            AppRequest::System(SystemRequest::SetUiMode {
                resolution: Some((3840, 2160)),
                refresh_hz: None,
            }),
            AppRequest::System(SystemRequest::PowerMenu {
                focus: PowerAction::Restart,
            }),
            AppRequest::System(SystemRequest::ReloadApps),
            AppRequest::TextInput(TextRequest {
                id: 3,
                title: "Name".into(),
                ..Default::default()
            }),
            AppRequest::Publish {
                channel: Channel {
                    id: "c".into(),
                    kind: ChannelKind::Trending,
                    title: String::new(),
                    items: vec![],
                },
            },
            AppRequest::Notify {
                text: "Hi".into(),
                tone: Tone::Warning,
                history: true,
            },
            AppRequest::Play(PlayRequest {
                url: "https://nas/Videos/1/stream".into(),
                title: "A".into(),
                headers: vec![("Authorization".into(), "MediaBrowser Token=\"t\"".into())],
                about: Some(PlayAbout {
                    year: Some(2008),
                    score: Some(6.8),
                    genres: vec!["Animation".into()],
                    credits: vec![("Director".into(), "Sacha Goedegebure".into())],
                    poster: Some("/data/app-data/x/poster.jpg".into()),
                    ..Default::default()
                }),
                chapters: vec![
                    Chapter {
                        title: "Intro".into(),
                        start_ms: 0,
                    },
                    Chapter {
                        title: String::new(),
                        start_ms: 15_000,
                    },
                ],
                trickplay: vec![
                    TrickplayImage {
                        start_ms: 0,
                        path: "/data/app-data/x/trickplay/0.jpg".into(),
                        crop: Some([0, 0, 320, 180]),
                    },
                    TrickplayImage {
                        start_ms: 10_000,
                        path: "/data/app-data/x/trickplay/0.jpg".into(),
                        crop: Some([320, 0, 320, 180]),
                    },
                ],
                ..Default::default()
            }),
            AppRequest::Audio(AudioRequest::Start {
                rate: 44_100,
                channels: 2,
            }),
            AppRequest::Audio(AudioRequest::Pause),
            AppRequest::Audio(AudioRequest::Stop),
            AppRequest::TextInput(TextRequest {
                id: 4,
                title: "Server address".into(),
                layout: TextLayout::Address,
                ..Default::default()
            }),
        ];
        for r in requests {
            let line = serde_json::to_string(&r).unwrap();
            assert_eq!(
                serde_json::from_str::<AppRequest>(&line).unwrap(),
                r,
                "{line}"
            );
        }
        let events = [
            AppEvent::System(SystemEvent::ModeResult {
                kept: true,
                message: "Now 50 Hz".into(),
            }),
            AppEvent::System(SystemEvent::Apps { apps: vec![] }),
            AppEvent::System(SystemEvent::Display { display: None }),
            AppEvent::Preferences(Preferences {
                reduce_motion: true,
            }),
            AppEvent::PlaybackEnded(PlaybackResult {
                url: "x".into(),
                position_ms: 1,
                duration_ms: 2,
                finished: false,
                error: None,
            }),
            AppEvent::Open {
                uri: Some("settings:network".into()),
            },
            AppEvent::Resize {
                width: 3840,
                height: 2160,
                scale: 2.0,
            },
            AppEvent::PlaybackProgress(PlaybackProgress {
                url: "x".into(),
                position_ms: 1,
                duration_ms: 2,
                paused: true,
            }),
            AppEvent::Audio(AudioEvent::Started {
                path: "/run/tvos/audio-3.wav".into(),
            }),
            AppEvent::Audio(AudioEvent::Ended {
                error: Some("No sound".into()),
            }),
        ];
        for e in events {
            let line = serde_json::to_string(&e).unwrap();
            assert_eq!(
                serde_json::from_str::<AppEvent>(&line).unwrap(),
                e,
                "{line}"
            );
        }
    }

    #[test]
    fn requests_of_older_apps_still_read() {
        // Written before `headers` and `layout` existed.
        let p: PlayRequest = serde_json::from_str(r#"{"url":"file:///a","title":"A"}"#).unwrap();
        assert!(p.headers.is_empty() && p.about.is_none() && p.chapters.is_empty());
        let t: TextRequest = serde_json::from_str(r#"{"id":1,"title":"Name"}"#).unwrap();
        assert_eq!(t.layout, TextLayout::Text);
        assert!(!serde_json::to_string(&t).unwrap().contains("layout"));
        let a = TextRequest {
            layout: TextLayout::Address,
            ..t
        };
        assert!(serde_json::to_string(&a)
            .unwrap()
            .contains(r#""layout":"address""#));
    }

    #[test]
    fn a_welcome_from_an_older_shell_offers_nothing_more() {
        let w: Welcome = serde_json::from_str(
            r#"{"protocol":1,"app_id":"a","width":1920,"height":1080,"scale":1.0,
               "surface_bytes":0,"data_dir":"/d","preferences":{"reduce_motion":false}}"#,
        )
        .unwrap();
        assert!(w.features.is_empty());
        let line = serde_json::to_string(&AppRequest::Audio(AudioRequest::Start {
            rate: 44_100,
            channels: 2,
        }))
        .unwrap();
        assert_eq!(
            line,
            r#"{"type":"audio","call":"start","rate":44100,"channels":2}"#
        );
    }

    #[test]
    fn content_items_omit_what_they_dont_have() {
        let i = ContentItem {
            id: "1".into(),
            title: "T".into(),
            uri: "file:///x".into(),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_string(&i).unwrap(),
            r#"{"id":"1","title":"T","uri":"file:///x"}"#
        );
    }
}
