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
    /// A channel provider's channels (decision 0034), in place of all it
    /// published before: those no longer listed go, with their guide.
    /// Kept by the shell like Home's channels. Only for apps whose
    /// manifest `provides` "live-tv".
    PublishLineup { channels: Vec<LiveChannel> },
    /// What is on one of the provider's channels, in place of what it
    /// published for it before. Programmes that have ended are dropped by
    /// the shell.
    PublishGuide {
        channel: String,
        programmes: Vec<Programme>,
    },
    /// The answer to `ResolveChannel` with the same `id`: where the
    /// channel plays now, or why it can't.
    ChannelResolved {
        id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream: Option<LiveStream>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The answer to `RefreshLineup` with the same `id`: what had to be
    /// published was (`error`: why not).
    LineupRefreshed {
        id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Sound the app makes itself, played by the system player while the
    /// app stays on screen (decision 0041). Only when `Welcome::features`
    /// has [`FEATURE_AUDIO_STREAM`].
    Audio(AudioRequest),
}

/// `Welcome::features`: the shell plays an app's own sound
/// ([`AppRequest::Audio`]).
pub const FEATURE_AUDIO_STREAM: &str = "audio-stream";

/// An app's audio stream (decision 0041). Tagged `call`: it travels inside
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

// ------------------------------------------------------------ live TV ----

/// A live channel, as a channel provider publishes it (decision 0034).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LiveChannel {
    /// Unique within the provider, and stable: favourites and the guide
    /// are kept by it.
    pub id: String,
    /// Its number on the provider's list ("1", "5.1"); the channels are
    /// listed by it. Empty: after the numbered ones, by name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub number: String,
    pub name: String,
    /// The channel's logo: an absolute path the shell can read (PNG, JPEG
    /// or WebP), in the app's data folder or its own files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    /// What kind of channel it is ("News", "Sports"): the TV app filters
    /// by them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    pub source: ChannelSource,
}

/// Where a channel plays from.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ChannelSource {
    /// Always this stream.
    Stream(LiveStream),
    /// Ask the provider each time it is tuned to (`ResolveChannel`): a
    /// token that expires, an address that changes. The provider is
    /// started without a screen for it if it isn't running.
    #[default]
    Resolve,
}

/// A live stream: an endless MPEG-TS over HTTP(S) for now.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LiveStream {
    pub url: String,
    /// Sent with every request for it (credentials), as `PlayRequest`'s:
    /// never logged nor shown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
}

/// One programme on a channel.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Programme {
    /// When it starts and ends, in seconds since 1970 (UTC).
    pub start: i64,
    pub end: i64,
    pub title: String,
    /// The episode's own name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subtitle: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// "Film", "News", "Sports".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// "S2 E4".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub episode: String,
    /// Age rating ("12", "TV-PG").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rating: String,
    /// A picture of it, 16:9: an absolute path, as the channel's logo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

/// A channel of a provider, anywhere on the system.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChannelRef {
    /// The provider's app id.
    pub provider: String,
    /// The channel's id within it.
    pub channel: String,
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
    /// Channel providers: where `channel` plays now. Answer with
    /// `ChannelResolved` and the same `id`, within 10 s. A run started for
    /// it has no screen: it gets this instead of `Open`, and is stopped
    /// once it has answered.
    ResolveChannel { id: u32, channel: String },
    /// Channel providers: publish the lineup and the guide again (the TV
    /// app is open and what the provider published is getting old), then
    /// answer with `LineupRefreshed` and the same `id`, within 60 s. A run
    /// started for it has no screen, as for `ResolveChannel`.
    RefreshLineup { id: u32 },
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
    /// Live TV (decision 0034): play `channel` with the system player.
    /// Channel up and down go through `zap`, in its order (the list the
    /// viewer tuned from); `channel` should be in it. `PlaybackEnded`
    /// says when it stops, its `url` the `tv://` URI of the channel last
    /// watched.
    Watch {
        channel: ChannelRef,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        zap: Vec<ChannelRef>,
    },
    /// Mark a channel as a favourite, or not.
    SetFavourite {
        channel: ChannelRef,
        favourite: bool,
    },
    /// Ask the channel providers whose lineup or guide is getting old to
    /// publish them again, one after the other, without a screen.
    RefreshLive,
    /// Play `channel` muted in `rect` of the app's stage (1920x1080), over
    /// what the app draws, while the app is on screen and nothing else
    /// plays (`None`: no preview). Live TV's guide.
    Preview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<ChannelRef>,
        rect: Rect,
    },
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
    /// Live TV: what the channel providers published, the favourites or
    /// the channels watched changed (read them with `tvos_live::Store`);
    /// `refreshing`, the providers publishing again right now.
    LiveTv {
        revision: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        refreshing: Vec<String>,
    },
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
    /// It is a channel provider (its manifest `provides` "live-tv").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub live_tv: bool,
    /// Live channels it published.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub live_channels: usize,
    /// What's wrong with its manifest, if it couldn't be loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppSource {
    /// Part of the system image (`/usr/share/tvos/apps`).
    System,
    /// Installed on the data partition (`/data/apps`).
    Installed,
    /// Installed by appd from a signed OCI artifact, run in its sandbox
    /// (`/data/appd/apps`, decisions 0035 to 0038).
    Sandboxed,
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
    fn live_tv_messages_round_trip() {
        let tf1 = ChannelRef {
            provider: "tvos.iptv".into(),
            channel: "tf1".into(),
        };
        let requests = [
            AppRequest::PublishLineup {
                channels: vec![
                    LiveChannel {
                        id: "tf1".into(),
                        number: "1".into(),
                        name: "TF1".into(),
                        logo: Some("/data/app-data/tvos.iptv/logos/tf1.png".into()),
                        groups: vec!["General".into()],
                        source: ChannelSource::Stream(LiveStream {
                            url: "http://tuner/auto/v1".into(),
                            headers: vec![("X-Key".into(), "k".into())],
                        }),
                    },
                    LiveChannel {
                        id: "news".into(),
                        name: "News".into(),
                        ..Default::default()
                    },
                ],
            },
            AppRequest::PublishGuide {
                channel: "tf1".into(),
                programmes: vec![Programme {
                    start: 1_765_000_000,
                    end: 1_765_003_600,
                    title: "Le 20h".into(),
                    categories: vec!["News".into()],
                    ..Default::default()
                }],
            },
            AppRequest::ChannelResolved {
                id: 7,
                stream: Some(LiveStream {
                    url: "https://x/live.ts".into(),
                    headers: vec![],
                }),
                error: None,
            },
            AppRequest::LineupRefreshed {
                id: 8,
                error: Some("offline".into()),
            },
            AppRequest::System(SystemRequest::Watch {
                channel: tf1.clone(),
                zap: vec![tf1.clone()],
            }),
            AppRequest::System(SystemRequest::SetFavourite {
                channel: tf1,
                favourite: true,
            }),
            AppRequest::System(SystemRequest::RefreshLive),
            AppRequest::System(SystemRequest::Preview {
                channel: None,
                rect: Rect {
                    x: 1344,
                    y: 96,
                    w: 480,
                    h: 270,
                },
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
            AppEvent::ResolveChannel {
                id: 1,
                channel: "tf1".into(),
            },
            AppEvent::RefreshLineup { id: 2 },
            AppEvent::System(SystemEvent::LiveTv {
                revision: 3,
                refreshing: vec!["tvos.iptv".into()],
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
        // The source says what it is.
        let s = serde_json::to_string(&ChannelSource::Resolve).unwrap();
        assert_eq!(s, r#"{"kind":"resolve"}"#);
        let s = serde_json::to_string(&ChannelSource::Stream(LiveStream {
            url: "u".into(),
            headers: vec![],
        }))
        .unwrap();
        assert_eq!(s, r#"{"kind":"stream","url":"u"}"#);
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
