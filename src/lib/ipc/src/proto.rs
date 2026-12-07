//! The message types every TV OS process agrees on.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------- input ----

/// A logical remote action. Physical keys (evdev codes, CEC user-control
/// codes, IR scancodes) are mapped to these by keymaps in `policy/keymaps/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Up,
    Down,
    Left,
    Right,
    Ok,
    Back,
    Home,
    Menu,
    PlayPause,
    Play,
    Pause,
    Stop,
    FastForward,
    Rewind,
    VolumeUp,
    VolumeDown,
    Mute,
    Power,
    /// The remote's Info key: what is playing and how.
    Info,
    /// The remote's Subtitle or Audio key: the player's audio and
    /// subtitle tracks.
    Tracks,
    /// The remote's Channel + and Channel − keys (Page Up and Page Down on
    /// a keyboard): the next and the previous channel while live TV plays.
    ChannelUp,
    ChannelDown,
    /// The remote's Guide (EPG) key: the channel list over live TV.
    Guide,
}

impl Action {
    pub const ALL: [Action; 23] = [
        Action::Up,
        Action::Down,
        Action::Left,
        Action::Right,
        Action::Ok,
        Action::Back,
        Action::Home,
        Action::Menu,
        Action::PlayPause,
        Action::Play,
        Action::Pause,
        Action::Stop,
        Action::FastForward,
        Action::Rewind,
        Action::VolumeUp,
        Action::VolumeDown,
        Action::Mute,
        Action::Power,
        Action::Info,
        Action::Tracks,
        Action::ChannelUp,
        Action::ChannelDown,
        Action::Guide,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Action::Up => "up",
            Action::Down => "down",
            Action::Left => "left",
            Action::Right => "right",
            Action::Ok => "ok",
            Action::Back => "back",
            Action::Home => "home",
            Action::Menu => "menu",
            Action::PlayPause => "play-pause",
            Action::Play => "play",
            Action::Pause => "pause",
            Action::Stop => "stop",
            Action::FastForward => "fast-forward",
            Action::Rewind => "rewind",
            Action::VolumeUp => "volume-up",
            Action::VolumeDown => "volume-down",
            Action::Mute => "mute",
            Action::Power => "power",
            Action::Info => "info",
            Action::Tracks => "tracks",
            Action::ChannelUp => "channel-up",
            Action::ChannelDown => "channel-down",
            Action::Guide => "guide",
        }
    }

    pub fn from_name(s: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.name() == s)
    }

    /// Directional actions repeat while held; everything else fires once.
    pub fn repeats(self) -> bool {
        matches!(
            self,
            Action::Up
                | Action::Down
                | Action::Left
                | Action::Right
                | Action::VolumeUp
                | Action::VolumeDown
                | Action::FastForward
                | Action::Rewind
        )
    }
}

/// Messages other processes send to the shell (`shell.sock`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ShellMessage {
    /// A remote action from a source the shell does not read itself (CEC).
    Action { action: Action },
    /// Show a toast. Toasts never take focus.
    Toast { text: String },
}

// --------------------------------------------------------------- player ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum PlayerCommand {
    /// Open media and stay paused on the first frame. Playback starts on
    /// `Play`, so the shell can switch display modes in between.
    /// `headers` go with every request when `uri` is http(s): credentials
    /// travel here, never in the URI (it is logged and shown).
    Open {
        input: PlayerInput,
        /// Where to start (ms): the playback seeks there before it reports
        /// `DisplayPlan` and `Progress`, so `Play` starts from it.
        #[serde(default, skip_serializing_if = "is_zero")]
        start_ms: u64,
        /// The consumer's id for this title, echoed in `Opened`,
        /// `DisplayPlan` and `Progress`: events of a title it already left
        /// (still on their way when it opened another) are told apart.
        #[serde(default, skip_serializing_if = "is_zero")]
        title: u64,
        /// No sound: none decoded, no device opened (live TV's preview,
        /// decision 0034).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        muted: bool,
    },
    /// A custom input's subtitle list is now this one (see `CustomInput`):
    /// tracks no longer listed go, new ones are read, the one shown stays if
    /// it is still listed (and still fits the audio in use). Answered with
    /// `PlayerEvent::Subtitles`. Without effect on a container.
    SetSubtitles {
        subtitles: Vec<SubtitleSpec>,
    },
    /// What the display can do, for `PlayerEvent::DisplayPlan`. Sent
    /// before `Open`, and again whenever it changes.
    DisplayCaps {
        caps: DisplayCaps,
    },
    /// The screen's size: video frames are scaled to it (letterboxed). Sent
    /// by the shell before `Play` and whenever the output mode changes.
    /// `signal`: what the TV gets. SDR: HDR video is tone-mapped into 8-bit
    /// BGRX frames. HDR10 or HLG: video in that transfer is sent as it is,
    /// in 10-bit frames (XRGB2101010, BT.2020).
    Output {
        width: u32,
        height: u32,
        #[serde(default)]
        signal: DynamicRange,
        /// The shell can show frames decoded on the GPU on a display
        /// plane, as they are (no copy): the player then sends those.
        #[serde(default)]
        planes: bool,
    },
    Play,
    Pause,
    Seek {
        position_ms: u64,
    },
    /// Live TV that can be paused (`PlayerEvent::Timeshift`): play this far
    /// behind live, within what is kept; 0 (or near enough) is live.
    SeekLive {
        behind_ms: u64,
    },
    Stop,
    SelectAudio {
        index: usize,
    },
    SelectSubtitle {
        index: Option<usize>,
    },
    /// The volume of output `output` (an `AudioOutput::id`) is now
    /// `percent`: sent as the user moves it, ahead of the settings file
    /// that the player also follows.
    Volume {
        output: String,
        percent: u32,
    },
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// What to play: where it comes from, and who says what is in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PlayerInput {
    /// A classic container (Matroska, MP4, MPEG-TS...), from wherever it
    /// comes (a file, an `http(s)` server, HLS): the file says what is in
    /// it, the tracks are its own. `headers` go with every request to a
    /// server: credentials travel here, never in the URI.
    Container {
        uri: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        headers: Vec<(String, String)>,
        /// A live stream (live TV, decision 0034): read as it comes, with
        /// no end and no seeking back further than what is buffered.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        live: bool,
    },
    /// The consumer says where the video, each audio track and each
    /// subtitle track come from, and which is what.
    Custom(CustomInput),
}

impl PlayerInput {
    pub fn container(uri: impl Into<String>, headers: Vec<(String, String)>) -> Self {
        Self::Container {
            uri: uri.into(),
            headers,
            live: false,
        }
    }

    /// A live stream at `uri` (an endless MPEG-TS over HTTP).
    pub fn live(uri: impl Into<String>, headers: Vec<(String, String)>) -> Self {
        Self::Container {
            uri: uri.into(),
            headers,
            live: true,
        }
    }

    /// What names it in logs and in `MediaInfo::uri`.
    pub fn uri(&self) -> String {
        match self {
            Self::Container { uri, .. } => uri.clone(),
            Self::Custom(c) => c
                .video
                .as_ref()
                .or(c.audio.first().map(|a| &a.source))
                .map(|s| s.uri.clone())
                .unwrap_or_default(),
        }
    }
}

/// An input assembled by the consumer. Everything is on one timeline that
/// starts at 0: each source's own start is taken off, then its
/// `offset_ms` added. A source is a container or a raw stream.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CustomInput {
    /// The name of the title, if the sources don't carry one.
    #[serde(default)]
    pub title: Option<String>,
    /// Its length when no source knows it (raw video has none): without
    /// one, and without a source that knows, it is a stream.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Samples are made in real time. The player keeps a short sound queue
    /// so controls and new samples reach the output promptly.
    #[serde(default, skip_serializing_if = "is_false")]
    pub live: bool,
    /// The video: its first video stream. Without, sound only.
    #[serde(default)]
    pub video: Option<SourceSpec>,
    /// The audio tracks, in the order they are offered (the track's `index`
    /// is its place here; subtitle indices are a set of their own). The
    /// first one marked `default`, else the first, plays first.
    #[serde(default)]
    pub audio: Vec<AudioSpec>,
    /// The subtitle tracks, which `SetSubtitles` can change while it plays.
    #[serde(default)]
    pub subtitles: Vec<SubtitleSpec>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Where one stream comes from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceSpec {
    /// A path, a `file://` URI, or an `http(s)` URL. A path is only ever
    /// read as a file (a playlist in it can't name a URL).
    pub uri: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    /// What it is when the bytes don't say: "hevc", "h264", "ac3", "srt"
    /// (an FFmpeg demuxer name). Containers don't need it.
    #[serde(default)]
    pub format: Option<String>,
    /// Added to its times: the source starts this late (negative: early).
    #[serde(default)]
    pub offset_ms: i64,
    /// The frame rate of raw video, which has no timestamps (default 25).
    #[serde(default)]
    pub frame_rate: Option<(u32, u32)>,
}

impl SourceSpec {
    pub fn new(uri: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            headers: vec![],
            format: None,
            offset_ms: 0,
            frame_rate: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioSpec {
    pub source: SourceSpec,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleSpec {
    /// Text subtitles: SRT, ASS, WebVTT, or a container with such a stream.
    /// Read whole (16 MiB at most) when it is added; one on a server is
    /// fetched in the background and listed once it is in.
    pub source: SourceSpec,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub forced: bool,
    #[serde(default)]
    pub hearing_impaired: bool,
    /// The audio tracks (`AudioSpec` places) it goes with: it is listed
    /// only while one of them plays. Empty: with all of them.
    #[serde(default)]
    pub audio: Vec<usize>,
}

/// What the display can do, as the shell (which owns it) knows it. The
/// playback decides from this, and the user's settings it reads itself,
/// what the display should do for a video (`DisplayPlan`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayCaps {
    /// Every mode the TV offers, and the one it is in.
    pub offered: Vec<crate::app::WireMode>,
    pub current: crate::app::WireMode,
    /// The VRR range usable now: declared by the TV and driven by the GPU.
    pub vrr: Option<(f64, f64)>,
    /// The TV declares a VRR range / the GPU can drive VRR (for the reason
    /// "Seamless only" does nothing).
    pub tv_vrr: bool,
    pub gpu_vrr: bool,
    /// What the TV takes.
    pub hdr_pq: bool,
    pub hdr_hlg: bool,
    /// Why the display can't be switched to HDR at all (the GPU, the
    /// driver), if it can't.
    #[serde(default)]
    pub hdr_unavailable: Option<String>,
}

/// What the display should do for the video that opened: decided by the
/// playback, done by the shell (which owns the display, decision 0002).
/// The playback waits for `Play`, so the TV is switched before sound starts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplayPlan {
    /// Switch to this mode (the content's refresh rate).
    #[serde(default)]
    pub mode: Option<crate::app::WireMode>,
    /// Seamless matching: turn VRR on, each frame shown `repeat` times at
    /// about `refresh` Hz.
    #[serde(default)]
    pub vrr: Option<VrrPlan>,
    /// Switch the TV to this HDR signal; None: SDR (HDR video is
    /// tone-mapped).
    #[serde(default)]
    pub hdr: Option<HdrPlan>,
    /// Why nothing is switched for the rate ("None", "None (setting Off)").
    #[serde(default)]
    pub rate_note: String,
    /// Why HDR video is shown in SDR.
    #[serde(default)]
    pub signal_note: String,
    /// Seconds to stay in the playback mode once the video ends, for a queue
    /// of titles to blank the TV once.
    #[serde(default)]
    pub linger_secs: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VrrPlan {
    pub refresh: f64,
    pub repeat: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HdrPlan {
    /// `Hdr10` or `Hlg`: as the video is.
    pub signal: DynamicRange,
    /// "HDR10", "HLG".
    pub name: String,
    pub mastering: HdrMastering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlaybackState {
    Idle,
    Opening,
    Paused,
    Playing,
    Ended,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DynamicRange {
    #[default]
    Sdr,
    Hdr10,
    Hlg,
}

/// HDR mastering metadata (SMPTE ST 2086) and light levels (CTA-861.3).
/// Zero fields are unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct HdrMastering {
    /// CIE xy of the mastering display's red, green and blue, and white.
    pub primaries: [(f64, f64); 3],
    pub white: (f64, f64),
    /// The mastering display's peak and black, in nits.
    pub max_nits: f64,
    pub min_nits: f64,
    /// The content's brightest pixel and brightest frame average, in nits.
    pub max_cll: u32,
    pub max_fall: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// What `SelectAudio` / `SelectSubtitle` take.
    pub index: usize,
    pub codec: String,
    /// As the file says: an ISO 639 code ("eng", "fr"), if any.
    pub language: Option<String>,
    pub channels: Option<u32>,
    /// The file's own name for it ("Director's commentary").
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub default: bool,
    /// Only the foreign-language parts (signs, a character speaking
    /// another language).
    #[serde(default)]
    pub forced: bool,
    /// For the deaf and hard of hearing (SDH).
    #[serde(default)]
    pub hearing_impaired: bool,
    /// Picture subtitles (PGS, DVD, DVB).
    #[serde(default)]
    pub bitmap: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub uri: String,
    pub title: String,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    /// Exact frame rate as a rational, e.g. 24000/1001.
    pub frame_rate_num: u32,
    pub frame_rate_den: u32,
    pub dynamic_range: DynamicRange,
    /// HDR mastering metadata, if the file has some: what the TV is told
    /// when it is switched to HDR.
    #[serde(default)]
    pub mastering: Option<HdrMastering>,
    pub audio_tracks: Vec<Track>,
    pub subtitle_tracks: Vec<Track>,
    /// How the video is decoded, e.g. "h264 (GPU)" or "hevc (software)";
    /// empty without video.
    #[serde(default)]
    pub decoder: String,
}

impl MediaInfo {
    pub fn frame_rate(&self) -> f64 {
        self.frame_rate_num as f64 / self.frame_rate_den.max(1) as f64
    }
}

/// Everything the player knows about what it plays and how: the player's
/// part of the information panel (the shell adds the display's).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlaybackStats {
    /// e.g. "Matroska / WebM".
    pub container: String,
    pub bitrate_kbps: Option<u32>,
    pub video: Option<VideoStats>,
    pub audio: Option<AudioStats>,
    pub audio_tracks: u32,
    pub subtitle_tracks: u32,
    /// What the clock follows: "sound" (the audio device) or "system".
    pub clock: String,
    /// Position of the clock, for a sanity check against the picture.
    pub position_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoStats {
    /// "hevc", "h264", ...
    pub codec: String,
    /// "Main 10", "High", ...
    pub profile: String,
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
    /// As coded, e.g. "yuv420p10le", and its bit depth.
    pub pixel_format: String,
    pub bit_depth: u32,
    /// Colour: primaries ("bt2020"), transfer ("smpte2084"), range.
    pub primaries: String,
    pub transfer: String,
    pub range: String,
    pub bitrate_kbps: Option<u32>,
    /// Decoded by the GPU (VA-API) rather than the CPU.
    pub gpu: bool,
    /// The VA-API driver ("Intel iHD driver ..."), and the kernel driver of
    /// the GPU ("i915"), when the GPU decodes.
    pub gpu_driver: String,
    pub kernel_driver: String,
    /// Software decoder threads.
    pub threads: u32,
    /// Format of decoded frames as copied out of the GPU ("p010le"), or as
    /// the software decoder makes them.
    pub frame_format: String,
    /// The size frames are scaled to (the screen).
    pub output_width: u32,
    pub output_height: u32,
    pub frames_decoded: u64,
    /// Frames decoded and waiting for their time.
    pub frames_queued: u32,
    /// Frames decoded too late to be shown: skipped before conversion (the
    /// conversion couldn't keep up), so sound keeps being fed.
    #[serde(default)]
    pub frames_skipped: u64,
    /// How HDR frames are tone-mapped for the SDR screen ("Natural · PQ
    /// peak 1000 nits"); empty for SDR video.
    #[serde(default)]
    pub tone_mapping: String,
    /// Frames go to the screen on a display plane as decoded (no copy,
    /// scaled and converted by the display), not converted by the CPU.
    #[serde(default)]
    pub plane: bool,
    /// Why they don't, when the shell could show them so ("subtitles are
    /// drawn into the picture"); empty otherwise.
    #[serde(default)]
    pub plane_note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioStats {
    pub codec: String,
    /// "DTS-HD MA", "LC", ...
    pub profile: String,
    pub channels: u32,
    /// "5.1(side)", "stereo", ...
    pub layout: String,
    pub sample_rate: u32,
    pub bitrate_kbps: Option<u32>,
    /// What reaches the device: decoded here to PCM with this many
    /// channels at this rate (passthrough isn't in this build).
    pub output_channels: u32,
    pub output_rate: u32,
    pub output_format: String,
    /// The ALSA device, e.g. "hw:0,3"; None without sound.
    pub device: Option<String>,
    /// Sound buffered in the device, and the device's lip-sync setting.
    pub device_delay_ms: u32,
    pub lipsync_ms: i32,
    /// Sound decoded and waiting.
    pub queued_ms: u32,
}

// Encoded and sent, never kept in bulk: the size gap is harmless.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum PlayerEvent {
    Opened {
        info: MediaInfo,
        /// `PlayerCommand::Open::title`.
        #[serde(default)]
        title: u64,
    },
    /// The subtitle tracks on offer changed (`SetSubtitles`, or another
    /// audio track with subtitles of its own): the whole list, as
    /// `MediaInfo::subtitle_tracks` was.
    Subtitles {
        tracks: Vec<Track>,
    },
    /// What the display should do for this video, once it has opened (after
    /// `Opened`, before anything plays): the shell does it, sends `Output`
    /// with the signal it got, then `Play`. Sent for sound-only titles too
    /// (an empty plan).
    DisplayPlan {
        plan: DisplayPlan,
        /// `PlayerCommand::Open::title`.
        #[serde(default)]
        title: u64,
    },
    /// Where it is, for whoever keeps the viewer's place: once it has
    /// opened (at `start_ms`), whenever it starts or pauses, and every 10 s
    /// while it plays.
    Progress {
        position_ms: u64,
        duration_ms: u64,
        paused: bool,
        /// `PlayerCommand::Open::title`.
        #[serde(default)]
        title: u64,
    },
    /// Video frames are in the ring at `path` (tvos_media::video), at the
    /// size given by `Output`.
    Video {
        path: String,
        width: u32,
        height: u32,
    },
    /// A frame went into the ring while the media clock is stopped (a seek
    /// while paused, the first frame before playing): no time makes it
    /// due, so the shell is told to look.
    Frame,
    /// Something the user should know that doesn't stop playback.
    Notice {
        message: String,
    },
    /// What the player is doing, for the information panel. Sent every
    /// second while something is open.
    Stats {
        stats: PlaybackStats,
    },
    State {
        state: PlaybackState,
    },
    Position {
        position_ms: u64,
    },
    Error {
        message: String,
    },
    /// The tracks in use (`Track::index`); after `Opened` and after every
    /// change.
    Tracks {
        audio: Option<usize>,
        subtitle: Option<usize>,
    },
    /// Live TV that can be paused (decision 0034): how far behind live it
    /// plays (0: live) and how much is kept to move in (`SeekLive`), in ms.
    /// Sent when it opens, pauses, plays and seeks, and every second.
    /// Never sent for a channel that can't be paused.
    Timeshift {
        behind_ms: u64,
        window_ms: u64,
    },
}

// ------------------------------------------------------------------ net ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum NetRequest {
    Status,
    /// Keep the connection open and receive a `Status` after every change.
    Subscribe,
    /// Look for Wi-Fi networks now (iwd also scans by itself while
    /// disconnected).
    WifiScan,
    /// Join a network. `passphrase` for a protected network netd hasn't
    /// joined before; `None` for open or saved networks. The answer only
    /// says the attempt started; the outcome arrives in `WifiStatus`.
    WifiConnect {
        ssid: String,
        passphrase: Option<String>,
    },
    WifiDisconnect,
    /// Delete a saved network (its password) and leave it if connected.
    WifiForget {
        ssid: String,
    },
    /// Save a WireGuard configuration (a `.conf` file's text). Answered
    /// with `VpnAdded`, or an error for the viewer. Holds keys: never logged.
    VpnImport {
        name: String,
        config: String,
    },
    /// Change a saved one; its tunnel is made again if it is the one in use.
    /// May hold keys: never logged.
    VpnEdit {
        id: String,
        changes: VpnChanges,
    },
    /// What the VPN in use has carried, now. Answered with `VpnStats`, or an
    /// error while it isn't connected.
    VpnStats,
    /// Delete a saved one; its tunnel closes if it is the one in use.
    VpnRemove {
        id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum NetResponse {
    Status(NetStatus),
    Ok,
    VpnAdded { id: String },
    VpnStats(VpnStats),
    Error { message: String },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NetStatus {
    pub interfaces: Vec<Interface>,
    /// `None` without a Wi-Fi adapter (or before iwd is up).
    #[serde(default)]
    pub wifi: Option<WifiStatus>,
    /// `None` where netd doesn't manage the network (desktop development).
    #[serde(default)]
    pub vpn: Option<VpnStatus>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VpnStatus {
    /// Saved configurations, by name.
    pub profiles: Vec<VpnProfile>,
    /// The one in use (the `vpn_active` setting, as netd applied it).
    pub active: Option<String>,
    pub state: VpnState,
    /// Its kill switch is in place.
    #[serde(default)]
    pub kill_switch: bool,
    /// What that blocks now.
    #[serde(default)]
    pub blocked: VpnBlocked,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VpnBlocked {
    #[default]
    Nothing,
    /// The networks that should go through the VPN.
    Networks,
    /// Everything but the local network.
    Internet,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum VpnState {
    #[default]
    Off,
    /// No Ethernet or Wi-Fi connection to go through.
    NoNetwork,
    Connecting,
    /// The server answered, and goes on doing so.
    Connected,
    /// It doesn't work; netd goes on trying.
    Failed {
        message: String,
    },
}

/// The VPN's tunnel, since it was last made.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VpnStats {
    pub id: String,
    /// How long it has been connected.
    pub connected_secs: u64,
    /// How long ago the server last answered a handshake.
    pub handshake_secs: u64,
    /// Bytes, with WireGuard's own.
    pub received: u64,
    pub sent: u64,
    /// The server's address, its name resolved.
    pub server: String,
}

/// What to change in a saved configuration; `None`: as it is. Its keys
/// never leave netd, so they are replaced without being read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnChanges {
    pub name: Option<String>,
    pub private_key: Option<String>,
    pub address: Option<String>,
    pub public_key: Option<String>,
    pub endpoint: Option<String>,
    /// The server's own networks (`server_routes`).
    pub allowed_ips: Option<String>,
    /// Empty: none.
    pub dns: Option<String>,
    /// Empty: none.
    pub preshared_key: Option<String>,
    /// Empty for these: netd's own choice.
    pub mtu: Option<String>,
    pub listen_port: Option<String>,
    pub keepalive: Option<String>,
}

/// A saved configuration, without its secrets.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VpnProfile {
    pub id: String,
    pub name: String,
    /// The box's address in the VPN.
    pub address: String,
    /// The server's address and public key.
    pub endpoint: String,
    pub public_key: String,
    /// Whether it has a preshared key.
    #[serde(default)]
    pub preshared_key: bool,
    /// What goes through it.
    pub routes: Vec<String>,
    /// Of these, what goes to the server: the others are for further peers.
    #[serde(default)]
    pub server_routes: Vec<String>,
    pub dns: Vec<String>,
    /// `None` for these: netd's own choice.
    #[serde(default)]
    pub mtu: Option<u16>,
    #[serde(default)]
    pub listen_port: Option<u16>,
    /// The server's, in seconds.
    #[serde(default)]
    pub keepalive: Option<u16>,
    /// What the file asks for and the box doesn't do.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WifiStatus {
    /// Kernel interface name, e.g. "wlan0".
    pub device: String,
    /// The radio is on (the `wifi_enabled` setting, as netd applied it).
    #[serde(default = "yes")]
    pub enabled: bool,
    pub state: WifiState,
    pub scanning: bool,
    /// Networks in range, strongest first.
    pub networks: Vec<WifiNetwork>,
    /// The last connection attempt that failed. `seq` grows with each
    /// failure so a client can tell a new one from one it has shown.
    pub last_error: Option<WifiError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum WifiState {
    Disconnected,
    Connecting { ssid: String },
    Connected { ssid: String },
    Disconnecting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WifiSecurity {
    Open,
    /// WPA2/WPA3 Personal (password).
    Psk,
    /// WPA2/WPA3 Enterprise (802.1X): not supported by the UI yet.
    Enterprise,
    Wep,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: String,
    pub security: WifiSecurity,
    /// Signal strength in dBm (e.g. -45 strong, -80 weak).
    pub signal_dbm: i16,
    /// Saved: iwd has its password and joins it by itself.
    pub known: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WifiError {
    pub ssid: String,
    pub message: String,
    pub seq: u32,
}

fn yes() -> bool {
    true
}

// ------------------------------------------------------------ bluetooth ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum BtRequest {
    Status,
    /// Keep the connection open and receive a `Status` after every change.
    Subscribe,
    /// Look for devices to pair (`on`), or stop looking.
    Scan {
        on: bool,
    },
    /// Pair, trust and connect a device found by a scan. The answer only
    /// says the attempt started; the outcome arrives in `BtStatus`.
    Pair {
        address: String,
    },
    Connect {
        address: String,
    },
    Disconnect {
        address: String,
    },
    /// Remove a paired device: it has to be paired again to be used.
    Forget {
        address: String,
    },
}

// Encoded and sent, never kept in bulk: the size gap is harmless.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum BtResponse {
    Status(BtStatus),
    Ok,
    Error { message: String },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BtStatus {
    /// `None` without a Bluetooth adapter (or before bluetoothd is up).
    pub adapter: Option<BtAdapter>,
    /// Paired devices first (by name), then devices found by the scan,
    /// strongest first.
    pub devices: Vec<BtDevice>,
    /// A pairing that needs the user: a code to type on the device.
    pub prompt: Option<BtPrompt>,
    /// The last pairing or connection that failed. `seq` grows with each
    /// failure so a client can tell a new one from one it has shown.
    pub last_error: Option<BtError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BtAdapter {
    /// What other devices see ("TV OS").
    pub name: String,
    pub address: String,
    pub powered: bool,
    pub discovering: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BtDeviceKind {
    Controller,
    Headphones,
    Speaker,
    Keyboard,
    Mouse,
    Remote,
    Phone,
    Computer,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BtDevice {
    pub address: String,
    pub name: String,
    pub kind: BtDeviceKind,
    pub paired: bool,
    pub connected: bool,
    /// Pairing or connecting right now.
    pub busy: bool,
    /// Signal strength in dBm, while the scan sees it.
    pub rssi: Option<i16>,
    /// Battery level in percent, if the device reports it.
    pub battery: Option<u8>,
    /// It plays sound (A2DP sink): it becomes an audio output when connected.
    pub audio: bool,
    /// The profiles it offers that can be switched off on its page.
    #[serde(default)]
    pub profiles: Vec<BtProfile>,
}

/// A Bluetooth profile a device's page can switch off (decision 0021).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BtProfile {
    /// A2DP: it plays the box's sound.
    Audio,
    /// HFP / HSP: calls and its microphone.
    Calls,
    /// AVRCP: its play, pause and volume buttons.
    Remote,
}

impl BtProfile {
    /// Its name in the settings file.
    pub fn as_str(self) -> &'static str {
        match self {
            BtProfile::Audio => "audio",
            BtProfile::Calls => "calls",
            BtProfile::Remote => "remote",
        }
    }

    /// The device-side UUIDs that make it up.
    pub fn uuids(self) -> &'static [&'static str] {
        match self {
            // A2DP sink.
            BtProfile::Audio => &["0000110b-0000-1000-8000-00805f9b34fb"],
            // HFP hands-free, HSP headset.
            BtProfile::Calls => &[
                "0000111e-0000-1000-8000-00805f9b34fb",
                "00001108-0000-1000-8000-00805f9b34fb",
            ],
            // AVRCP target and controller.
            BtProfile::Remote => &[
                "0000110c-0000-1000-8000-00805f9b34fb",
                "0000110e-0000-1000-8000-00805f9b34fb",
            ],
        }
    }

    pub const ALL: [BtProfile; 3] = [BtProfile::Audio, BtProfile::Calls, BtProfile::Remote];

    /// The profiles among a device's UUIDs.
    pub fn offered(uuids: &[String]) -> Vec<BtProfile> {
        Self::ALL
            .into_iter()
            .filter(|p| {
                p.uuids()
                    .iter()
                    .any(|u| uuids.iter().any(|x| x.eq_ignore_ascii_case(u)))
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BtPrompt {
    pub address: String,
    pub name: String,
    /// The code to type on the device (keyboards), then Enter.
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BtError {
    pub address: String,
    pub name: String,
    pub message: String,
    pub seq: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkKind {
    Ethernet,
    Wifi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkState {
    /// Interface exists but our policy keeps it down.
    Disabled,
    /// No cable / not associated.
    NoCarrier,
    /// Carrier present, DHCP in progress.
    Configuring,
    Connected,
    /// DHCP gave up; netd retries on its own schedule.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ipv4Config {
    pub address: String,
    pub prefix_len: u8,
    pub gateway: Option<String>,
    pub dns: Vec<String>,
    pub lease_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Interface {
    pub name: String,
    pub kind: LinkKind,
    pub mac: String,
    pub state: LinkState,
    pub ipv4: Option<Ipv4Config>,
}

// ----------------------------------------------------------------- init ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum InitRequest {
    Status,
    /// Keep the connection open and receive the services after every
    /// change (one started, exited or restarted).
    Subscribe,
    Restart {
        service: String,
    },
    Poweroff,
    Reboot,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub name: String,
    pub pid: Option<u32>,
    pub restarts: u32,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum InitResponse {
    Services { services: Vec<ServiceStatus> },
    Ok,
    Error { message: String },
}

// ---------------------------------------------------------------- audio ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum AudioRequest {
    Status,
    /// Keep the connection open and receive a `Status` after every change.
    Subscribe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputKind {
    Hdmi,
    Usb,
    /// The headphone jack, built-in speakers, a line out.
    Analog,
    Bluetooth,
}

/// How volume keys are handled for the active output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VolumeMethod {
    /// Send CEC volume commands to the TV / AV receiver.
    Cec,
    /// Scale samples in software: the output gets PCM only (no format
    /// passes through to it), whatever kind it is.
    Software,
    /// No volume control available.
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioOutput {
    /// Who the device is, stable across ports and reboots ("hdmi:<EDID
    /// maker+product>:<name>", "usb:<vid:pid>:<name>"): the key of its
    /// settings (`tvos_settings::Settings::audio_devices`).
    pub id: String,
    pub name: String,
    pub kind: OutputKind,
    pub connected: bool,
    /// Bitstream formats the device advertises AND our policy accepts.
    pub supported_passthrough: Vec<String>,
    /// Of those, the ones passed through with the device's settings
    /// (Surround sound Auto, format not turned off).
    pub passthrough: Vec<String>,
    /// PCM channels the device gets with its settings (2 for Stereo, or
    /// its Channels setting).
    pub max_pcm_channels: u32,
    /// What the device itself takes.
    pub device_max_channels: u32,
    /// Lip-sync delay from the device's settings, in milliseconds.
    pub delay_ms: i32,
    /// The ALSA device that plays to it, e.g. "hw:0,3".
    #[serde(default)]
    pub pcm: Option<String>,
    /// PCM settings it can be given: sample rates (Hz), sample sizes
    /// (bits) and channel counts it takes that audio-formats.toml allows.
    #[serde(default)]
    pub pcm_rates: Vec<u32>,
    #[serde(default)]
    pub pcm_bits: Vec<u32>,
    #[serde(default)]
    pub pcm_channels: Vec<u32>,
    /// The sample rate and size its settings fix; None: Auto.
    #[serde(default)]
    pub pcm_rate: Option<u32>,
    #[serde(default)]
    pub pcm_sample_bits: Option<u32>,
    /// Its volume in percent when sound is scaled here (it gets PCM only);
    /// None: full level, the receiver or TV has the volume.
    #[serde(default)]
    pub volume_percent: Option<u32>,
    /// What the device reports about itself, for Settings > Diagnostics.
    #[serde(default)]
    pub details: AudioDetails,
    /// Bluetooth: the codec in use (A2DP), and every codec this device and
    /// the box both take, in the order Auto prefers them
    /// (`bluetooth.toml`), for its Codec setting.
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default)]
    pub codecs: Vec<String>,
}

/// Everything an audio device reports: its ELD for HDMI, its USB stream
/// descriptors, its codec for analog outputs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioDetails {
    /// "HDMI", "DisplayPort", "USB", "Analog".
    pub connection: String,
    /// The sound card ("HDA Intel PCH") and the chip on it ("Realtek
    /// ALC269VC", "USB 0bda:4014").
    pub card: String,
    pub chip: Option<String>,
    /// Every format the device lists.
    pub formats: Vec<AudioFormatCaps>,
    /// Speakers the sink declares ("FL/FR", "LFE", "FC").
    pub speakers: Vec<String>,
    /// Audio latency the sink reports, in milliseconds.
    pub latency_ms: Option<u32>,
    /// PCM sample formats the device takes ("S16_LE", "S24_3LE").
    pub sample_formats: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioFormatCaps {
    pub name: String,
    pub channels: u32,
    pub rates: Vec<u32>,
    pub bits: Vec<u32>,
    pub max_kbps: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioStatus {
    pub outputs: Vec<AudioOutput>,
    /// The output sound goes to: the one chosen in Settings if connected,
    /// else the one plugged in last.
    pub active: Option<String>,
    pub volume_method: Option<VolumeMethod>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum AudioResponse {
    Status(AudioStatus),
    Ok,
    Error { message: String },
}

// ----------------------------------------------------------------- devd ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum DevRequest {
    Subscribe,
    /// Unmount the disc in this volume's drive (`Volume::optical`) and
    /// open the tray. Answered with `Ejected`; the volume goes from the
    /// list once the drive says the disc is out.
    Eject {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum DevEvent {
    /// A USB device was plugged in (`name`: what it calls itself).
    Connected {
        id: String,
        name: String,
    },
    Removed {
        id: String,
    },
    /// Every storage volume devd knows about. Sent on subscribe and after
    /// any change.
    Volumes {
        volumes: Vec<Volume>,
    },
    /// How an `Eject` went: `error` says why the disc stays in.
    Ejected {
        id: String,
        #[serde(default)]
        error: Option<String>,
    },
}

/// A filesystem on a drive that is not part of the system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Volume {
    /// Kernel block device name, e.g. "sda1". Stable while plugged in.
    pub id: String,
    /// Filesystem label, if it has one.
    pub label: Option<String>,
    /// Kernel filesystem name (vfat, exfat, ...) or what was detected.
    pub fstype: String,
    /// Display name of the format, e.g. "FAT32".
    pub format: String,
    pub size_bytes: u64,
    pub state: VolumeState,
    /// A disc in an optical drive (CD, DVD, Blu-ray): it can be ejected.
    #[serde(default)]
    pub optical: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum VolumeState {
    Mounted {
        path: String,
        read_only: bool,
        free_bytes: u64,
    },
    /// A format storage.toml doesn't list.
    Unsupported,
    /// devd runs without --manage and doesn't mount anything.
    NotMounted,
    Failed {
        message: String,
    },
}

// ------------------------------------------------------------------ cec ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum CecRequest {
    Status,
    /// Keep the connection open and receive a `Status` after every change.
    Subscribe,
    /// Wake the TV and switch it to our input ("One Touch Play").
    ActiveSource,
    /// Put the TV into standby.
    Standby,
    /// Volume step on the audio system (or TV) via User Control Pressed.
    Volume {
        up: bool,
    },
    Mute,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CecStatus {
    pub adapter: Option<String>,
    pub physical_address: Option<String>,
    pub logical_address: Option<u8>,
    pub tv_power_on: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum CecResponse {
    Status(CecStatus),
    Ok,
    Error { message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_names_round_trip() {
        for a in Action::ALL {
            assert_eq!(Action::from_name(a.name()), Some(a));
            let json = serde_json::to_string(&a).unwrap();
            assert_eq!(json, format!("\"{}\"", a.name()));
        }
    }

    #[test]
    fn wire_format_is_tagged() {
        let json = serde_json::to_string(&PlayerCommand::Seek { position_ms: 5 }).unwrap();
        assert_eq!(json, r#"{"type":"seek","position_ms":5}"#);
    }

    #[test]
    fn open_takes_a_container_or_a_custom_input() {
        let c = PlayerCommand::Open {
            input: PlayerInput::container("https://x/a.mkv", vec![("A".into(), "b".into())]),
            start_ms: 0,
            title: 0,
            muted: false,
        };
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(
            json,
            r#"{"type":"open","input":{"kind":"container","uri":"https://x/a.mkv","headers":[["A","b"]]}}"#
        );
        assert!(matches!(
            serde_json::from_str::<PlayerCommand>(&json).unwrap(),
            PlayerCommand::Open { start_ms: 0, .. }
        ));
        // The title's id goes there and comes back with its events.
        let json = serde_json::to_string(&PlayerCommand::Open {
            input: PlayerInput::container("/a.mkv", vec![]),
            start_ms: 0,
            title: 7,
            muted: false,
        })
        .unwrap();
        assert!(json.ends_with(r#""title":7}"#), "{json}");
        let json = serde_json::to_string(&PlayerCommand::Open {
            input: PlayerInput::live("http://x/live.ts", vec![]),
            start_ms: 0,
            title: 8,
            muted: true,
        })
        .unwrap();
        assert!(json.ends_with(r#""title":8,"muted":true}"#), "{json}");
        let ev: PlayerEvent = serde_json::from_str(
            r#"{"type":"progress","position_ms":1,"duration_ms":2,"paused":true,"title":7}"#,
        )
        .unwrap();
        assert!(matches!(ev, PlayerEvent::Progress { title: 7, .. }));
        let ev: PlayerEvent =
            serde_json::from_str(r#"{"type":"display-plan","plan":{},"title":7}"#).unwrap();
        assert!(matches!(ev, PlayerEvent::DisplayPlan { title: 7, .. }));
        // Everything but the sources' places is optional.
        let json = r#"{"type":"open","start_ms":5,"input":{"kind":"custom","video":{"uri":"/v.hevc","format":"hevc","frame_rate":[24000,1001]},
            "audio":[{"source":{"uri":"/a.ac3","offset_ms":-40},"language":"eng","default":true}],
            "subtitles":[{"source":{"uri":"/a.srt"},"audio":[0]}]}}"#;
        let PlayerCommand::Open {
            input: PlayerInput::Custom(c),
            start_ms: 5,
            ..
        } = serde_json::from_str(json).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            c.video.as_ref().and_then(|v| v.frame_rate),
            Some((24000, 1001))
        );
        assert_eq!(
            (c.audio[0].source.offset_ms, c.audio[0].default),
            (-40, true)
        );
        assert_eq!(
            (c.subtitles[0].audio.clone(), c.subtitles[0].forced),
            (vec![0], false)
        );
        assert_eq!(PlayerInput::Custom(c).uri(), "/v.hevc");
        let set: PlayerCommand =
            serde_json::from_str(r#"{"type":"set-subtitles","subtitles":[]}"#).unwrap();
        assert!(matches!(set, PlayerCommand::SetSubtitles { .. }));
    }

    #[test]
    fn live_custom_audio_is_opt_in() {
        let normal: PlayerInput = serde_json::from_str(r#"{"kind":"custom","audio":[]}"#).unwrap();
        let PlayerInput::Custom(normal) = normal else {
            panic!()
        };
        assert!(!normal.live);

        let live: PlayerInput =
            serde_json::from_str(r#"{"kind":"custom","live":true,"audio":[]}"#).unwrap();
        let PlayerInput::Custom(live) = live else {
            panic!()
        };
        assert!(live.live);
        assert!(!serde_json::to_string(&normal).unwrap().contains("\"live\""));
    }
}
