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
}

impl Action {
    pub const ALL: [Action; 20] = [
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
    Open { uri: String },
    OpenHdmi {
        input: HdmiInput,
        request_id: u64,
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
    Seek { position_ms: u64 },
    Stop,
    SelectAudio { index: usize },
    SelectSubtitle { index: Option<usize> },
    /// The volume of output `output` (an `AudioOutput::id`) is now
    /// `percent`: sent as the user moves it, ahead of the settings file
    /// that the player also follows.
    Volume { output: String, percent: u32 },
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
    /// A subtitle file next to the video.
    #[serde(default)]
    pub external: bool,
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
    /// Each attempt is identified by the shell so updates from a previous
    /// device or visit to the app can be discarded.
    HdmiStatus {
        request_id: u64,
        status: HdmiStatus,
    },
    HdmiVideo {
        request_id: u64,
        path: String,
    },
    Opened { info: MediaInfo },
    /// Video frames are in the ring at `path` (tvos_media::video), at the
    /// size given by `Output`.
    Video { path: String, width: u32, height: u32 },
    /// A frame went into the ring while the media clock is stopped (a seek
    /// while paused, the first frame before playing): no time makes it
    /// due, so the shell is told to look.
    Frame,
    /// Something the user should know that doesn't stop playback.
    Notice { message: String },
    /// What the player is doing, for the information panel. Sent every
    /// second while something is open.
    Stats { stats: PlaybackStats },
    State { state: PlaybackState },
    Position { position_ms: u64 },
    Error { message: String },
    /// The tracks in use (`Track::index`); after `Opened` and after every
    /// change.
    Tracks { audio: Option<usize>, subtitle: Option<usize> },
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
    WifiConnect { ssid: String, passphrase: Option<String> },
    WifiDisconnect,
    /// Delete a saved network (its password) and leave it if connected.
    WifiForget { ssid: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum NetResponse {
    Status(NetStatus),
    Ok,
    Error { message: String },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NetStatus {
    pub interfaces: Vec<Interface>,
    /// `None` without a Wi-Fi adapter (or before iwd is up).
    #[serde(default)]
    pub wifi: Option<WifiStatus>,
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
    Scan { on: bool },
    /// Pair, trust and connect a device found by a scan. The answer only
    /// says the attempt started; the outcome arrives in `BtStatus`.
    Pair { address: String },
    Connect { address: String },
    Disconnect { address: String },
    /// Remove a paired device: it has to be paired again to be used.
    Forget { address: String },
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
    Restart { service: String },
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum DevEvent {
    /// A USB device was plugged in (`name`: what it calls itself).
    Connected { id: String, name: String },
    Removed { id: String },
    /// Every storage volume devd knows about. Sent on subscribe and after
    /// any change.
    Volumes { volumes: Vec<Volume> },
    HdmiInputs {
        inputs: Vec<HdmiInput>,
    },
}

/// Capture formats that the live player can turn into SDR BGRX.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum CaptureFormat {
    Nv12,
    Mjpg,
    Yuyv,
    Rgb24,
    Bgrx,
}

impl CaptureFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nv12 => "NV12",
            Self::Mjpg => "MJPG",
            Self::Yuyv => "YUYV",
            Self::Rgb24 => "RGB24",
            Self::Bgrx => "BGRX",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HdmiInput {
    /// Sysfs topology and video interface index, stable while connected.
    pub id: String,
    pub node: String,
    pub name: String,
    pub driver: String,
    pub bus: String,
    pub connector: u32,
    pub formats: Vec<CaptureFormat>,
    pub multiplanar: bool,
    pub audio_pcm: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HdmiAudio {
    Unavailable,
    WaitingForOutput,
    Playing,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HdmiSignal {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub format: CaptureFormat,
    pub capture_buffers: u32,
    pub frames: u64,
    pub dropped: u64,
    /// Capture timestamp to ring publication, if the driver supplies a
    /// monotonic timestamp. Display refresh and source delay are extra.
    pub frame_age_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum HdmiStatus {
    Connecting,
    Waiting {
        message: String,
    },
    Live {
        signal: HdmiSignal,
        audio: HdmiAudio,
    },
    Disconnected,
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum VolumeState {
    Mounted { path: String, read_only: bool, free_bytes: u64 },
    /// A format storage.toml doesn't list.
    Unsupported,
    /// devd runs without --manage and doesn't mount anything.
    NotMounted,
    Failed { message: String },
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
    Volume { up: bool },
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
}

#[cfg(test)]
mod hdmi_tests {
    use super::*;

    #[test]
    fn live_input_inventory_round_trips() {
        let input = HdmiInput {
            id: "usb-port".into(),
            node: "/dev/video2".into(),
            name: "USB Capture".into(),
            driver: "uvcvideo".into(),
            bus: "usb-0000:00:14.0-2".into(),
            connector: 0,
            formats: vec![CaptureFormat::Mjpg, CaptureFormat::Yuyv],
            multiplanar: false,
            audio_pcm: Some("hw:2,0".into()),
        };
        let ev = DevEvent::HdmiInputs {
            inputs: vec![input.clone()],
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("\"type\":\"hdmi-inputs\""));
        assert_eq!(serde_json::from_str::<DevEvent>(&json).unwrap(), ev);
        let cmd = PlayerCommand::OpenHdmi {
            input: input.clone(),
            request_id: 17,
        };
        let json = serde_json::to_string(&cmd).unwrap();
        match serde_json::from_str::<PlayerCommand>(&json).unwrap() {
            PlayerCommand::OpenHdmi {
                input: found,
                request_id: 17,
            } => assert_eq!(found, input),
            other => panic!("unexpected command: {other:?}"),
        }
    }
}
