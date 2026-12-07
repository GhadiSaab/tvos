//! The TV OS app SDK (docs/apps/).
//!
//! An app is its own process, started by the shell. It draws its own UI
//! with Slint, and the shell shows it full screen; the shell keeps the
//! remote, the volume, Quick settings and the toasts, and hands the app
//! the actions meant for it, whatever device they came from.
//!
//! ```no_run
//! slint::slint! { export component Main inherits Window { in property <int> n; } }
//!
//! fn main() {
//!     let app = tvos_app::start().expect("started by the shell");
//!     let ui = Main::new().unwrap();
//!     let weak = ui.as_weak();
//!     let handle = app.clone();
//!     app.on_event(move |event| match event {
//!         tvos_app::Event::Action { action: tvos_app::Action::Back, .. } => handle.close(),
//!         tvos_app::Event::Action { action: tvos_app::Action::Ok, .. } => {
//!             let ui = weak.unwrap();
//!             ui.set_n(ui.get_n() + 1);
//!         }
//!         _ => {}
//!     });
//!     ui.show().unwrap();
//!     app.run().unwrap();
//! }
//! ```
//!
//! [`start`] must come before the first Slint component is made: it
//! installs the platform that draws for the shell.

pub mod audio;
pub mod manifest;
mod platform;
pub mod uri;

pub use platform::{headless, STAGE};

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tvos_ipc::app::*;

pub use tvos_ipc::app::{
    AppInfo, AppSource, AudioEvent, Channel, ChannelKind, ChannelRef, ChannelSource, Chapter,
    ContentItem, DisplayInfo, FeaturedDetails, InputDeviceInfo, LiveChannel, LiveStream, PlayAbout,
    PlayRequest, PlaybackProgress, PlaybackResult, PowerAction, Preferences, Programme, Rect,
    SystemEvent, SystemRequest, TextLayout, Tone, TrickplayImage, WireMode,
};
pub use tvos_ipc::Action;
pub use tvos_storage::{CacheStorage, LocalStorage};

/// What happens to the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Show this URI, or the start screen (`None`). The first event an app
    /// gets; again whenever the viewer opens a URI it handles.
    Open(Option<String>),
    /// A remote action: arrows, OK, Back, the media keys. The system keeps
    /// Home, Menu, volume and power. `repeat`: the key is held.
    Action { action: Action, repeat: bool },
    /// On screen, or covered by the player or the system keyboard.
    Visible(bool),
    /// The viewer's preferences changed (Reduce motion).
    Preferences(Preferences),
    /// Where what [`App::play`] started is: when it has opened, when it
    /// starts or pauses, and every 10 s while it plays.
    PlaybackProgress(PlaybackProgress),
    /// What [`App::play`] started has ended.
    PlaybackEnded(PlaybackResult),
    /// The system keyboard closed: what [`App::text_input`] asked for, or
    /// `None` if the viewer left without it.
    TextEntered { id: u32, text: Option<String> },
    /// The system API's news (system apps only, after
    /// `SystemRequest::Subscribe`).
    System(SystemEvent),
    /// The app's audio stream ([`App::audio_start`]) started or ended.
    Audio(AudioEvent),
    /// The app is being stopped: save now. [`App::run`] returns after this
    /// event's handler; the process is killed if it doesn't exit soon after.
    Stop,
    /// Channel providers (docs/apps/live-tv.md): where `channel` plays now.
    /// Answer with [`App::channel_resolved`] and the same `id`. A run
    /// started for it has no screen: it gets this instead of `Open`.
    ResolveChannel { id: u32, channel: String },
    /// Channel providers: publish the lineup and the guide again, then
    /// answer with [`App::lineup_refreshed`] and the same `id`. A run
    /// started for it has no screen.
    RefreshLineup { id: u32 },
}

/// Why the app couldn't start.
#[derive(Debug)]
pub enum Error {
    /// Not started by the shell (no socket on fd 3).
    NotStarted,
    Io(std::io::Error),
    /// The shell speaks another protocol version, or said something else.
    Protocol(String),
    Platform(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotStarted => f.write_str(
                "not started by the TV OS shell (run it from Home, or with --headless --script)",
            ),
            Error::Io(e) => write!(f, "talking to the shell: {e}"),
            Error::Protocol(e) => write!(f, "shell protocol: {e}"),
            Error::Platform(e) => write!(f, "Slint platform: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// The app's handle on the system. Cheap to clone; UI thread only.
#[derive(Clone)]
pub struct App {
    inner: Rc<Inner>,
}

struct Inner {
    link: platform::Link,
    app_id: String,
    data_dir: PathBuf,
    local: tvos_storage::LocalStorage,
    cache: tvos_storage::CacheStorage,
    preferences: RefCell<Preferences>,
    handler: RefCell<Option<Box<dyn FnMut(Event)>>>,
    script_steps: RefCell<Option<Box<dyn FnMut(&str) -> bool>>>,
    next_text_id: Cell<u32>,
    features: Vec<String>,
}

thread_local! {
    static CURRENT: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Connect to the shell and install the platform Slint draws with. Call it
/// once, first thing in `main`.
///
/// Run with `--headless --script "<steps>"` it needs no shell: it plays
/// the steps (remote actions by name, `wait:<ms>`, `open:<uri>`,
/// `event:<file.json>`, `shot:<file.png>`) with simulated time, for
/// screenshots and tests (docs/apps/testing.md).
pub fn start() -> Result<App, Error> {
    let exe = std::env::args()
        .next()
        .and_then(|a| {
            Path::new(&a)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "app".into());
    tvos_ipc::logger::init(Box::leak(exe.clone().into_boxed_str()));
    let (link, welcome) = platform::install(&exe)?;
    let data_dir = PathBuf::from(&welcome.data_dir);
    let cache_dir = cache_dir(&welcome);
    let app = App {
        inner: Rc::new(Inner {
            link,
            app_id: welcome.app_id.clone(),
            local: tvos_storage::LocalStorage::new(tvos_storage::local_dir(&data_dir)),
            cache: tvos_storage::CacheStorage::new(cache_dir),
            data_dir,
            preferences: RefCell::new(welcome.preferences.clone()),
            handler: RefCell::new(None),
            script_steps: RefCell::new(None),
            next_text_id: Cell::new(1),
            features: welcome.features.clone(),
        }),
    };
    CURRENT.with(|c| *c.borrow_mut() = Some(app.clone()));
    Ok(app)
}

/// The app's cache folder, as the shell says. A shell older than
/// CacheStorage doesn't: `<data>/app-cache/<id>`, `data_dir` being
/// `<data>/app-data/<id>`.
fn cache_dir(welcome: &Welcome) -> PathBuf {
    if !welcome.cache_dir.is_empty() {
        return PathBuf::from(&welcome.cache_dir);
    }
    let data_dir = Path::new(&welcome.data_dir);
    data_dir
        .parent()
        .and_then(Path::parent)
        .map(|data| tvos_storage::cache_dir(data, &welcome.app_id))
        .unwrap_or_else(|| data_dir.join("cache"))
}

/// A script step the SDK doesn't know, for the app's own test steps
/// (`App::on_script_step`): whether it knew it.
fn script_step(step: &str) -> bool {
    let Some(app) = CURRENT.with(|c| c.borrow().clone()) else {
        return false;
    };
    let taken = app.inner.script_steps.borrow_mut().take();
    let Some(mut f) = taken else { return false };
    let known = f(step);
    *app.inner.script_steps.borrow_mut() = Some(f);
    known
}

/// Hand an event to the app's handler (UI thread, from the platform).
fn deliver(event: Event) {
    let Some(app) = CURRENT.with(|c| c.borrow().clone()) else {
        return;
    };
    if let Event::Preferences(p) = &event {
        *app.inner.preferences.borrow_mut() = p.clone();
    }
    // Taken out while it runs: it may call back into the App (not into
    // `on_event` with a new handler, which then wins).
    let taken = app.inner.handler.borrow_mut().take();
    if let Some(mut h) = taken {
        h(event);
        let mut slot = app.inner.handler.borrow_mut();
        if slot.is_none() {
            *slot = Some(h);
        }
    }
}

impl App {
    /// The app's id, from its manifest.
    pub fn id(&self) -> &str {
        &self.inner.app_id
    }

    /// The app's own folder on the data partition: kept across restarts
    /// and updates, removed with the app.
    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    /// The LocalStorage API (docs/apps/storage.md): values the app keeps,
    /// by key, until it is removed. Every write reaches the disk before it
    /// returns.
    pub fn local_storage(&self) -> &LocalStorage {
        &self.inner.local
    }

    /// The CacheStorage API (docs/apps/storage.md): values the app can
    /// fetch or make again. The system may take any of them away when it
    /// needs the room, the least recently used first: be ready for a value
    /// to be gone.
    pub fn cache_storage(&self) -> &CacheStorage {
        &self.inner.cache
    }

    pub fn preferences(&self) -> Preferences {
        self.inner.preferences.borrow().clone()
    }

    /// Set what handles [`Event`]s (replacing any before).
    pub fn on_event(&self, f: impl FnMut(Event) + 'static) {
        *self.inner.handler.borrow_mut() = Some(Box::new(f));
    }

    /// Steps of its own a headless script may use (docs/apps/testing.md):
    /// `f` gets each step the SDK doesn't know and says whether it knew it
    /// (fake data for screenshots: a TV, a network...).
    pub fn on_script_step(&self, f: impl FnMut(&str) -> bool + 'static) {
        *self.inner.script_steps.borrow_mut() = Some(Box::new(f));
    }

    /// Run until the shell stops the app (or it closes). Show a window
    /// first.
    pub fn run(&self) -> Result<(), Error> {
        slint::run_event_loop().map_err(|e| Error::Platform(e.to_string()))
    }

    fn send(&self, req: AppRequest) {
        self.inner.link.send(&req);
    }

    /// The viewer is done with the app (Back on its first screen): the
    /// shell goes back to what was on screen before and stops the app.
    pub fn close(&self) {
        self.send(AppRequest::Close);
    }

    /// Open a URI with the app that handles it (docs/apps/uri.md).
    pub fn open_uri(&self, uri: impl Into<String>) {
        self.send(AppRequest::OpenUri { uri: uri.into() });
    }

    /// Play with the system player (docs/apps/player.md). The player takes
    /// the screen; [`Event::PlaybackEnded`] comes when it stops.
    pub fn play(&self, request: PlayRequest) {
        self.send(AppRequest::Play(request));
    }

    /// Show a channel on Home, replacing the app's channel with the same
    /// id (docs/apps/content.md).
    pub fn publish(&self, channel: Channel) {
        self.send(AppRequest::Publish { channel });
    }

    /// Take a channel off Home.
    pub fn unpublish(&self, id: impl Into<String>) {
        self.send(AppRequest::Unpublish { id: id.into() });
    }

    /// A toast for news the screen already shows, or for an answer to the
    /// key just pressed.
    pub fn flash(&self, text: impl Into<String>, tone: Tone) {
        self.send(AppRequest::Notify {
            text: text.into(),
            tone,
            history: false,
        });
    }

    /// A toast also kept in Quick settings' notifications: failures, and
    /// what the viewer may have missed.
    pub fn notify(&self, text: impl Into<String>, tone: Tone) {
        self.send(AppRequest::Notify {
            text: text.into(),
            tone,
            history: true,
        });
    }

    /// Ask for text with the system keyboard. Its `id` is set here and
    /// returned; [`Event::TextEntered`] answers with it.
    pub fn text_input(&self, mut request: TextRequest) -> u32 {
        let id = self.inner.next_text_id.get();
        self.inner.next_text_id.set(id.wrapping_add(1).max(1));
        request.id = id;
        self.send(AppRequest::TextInput(request));
        id
    }

    /// Channel providers (docs/apps/live-tv.md): the app's live channels,
    /// in place of all it published before. Needs `provides = ["live-tv"]`
    /// in the manifest.
    pub fn publish_lineup(&self, channels: Vec<LiveChannel>) {
        self.send(AppRequest::PublishLineup { channels });
    }

    /// What is on `channel`, in place of what was published for it before.
    pub fn publish_guide(&self, channel: impl Into<String>, programmes: Vec<Programme>) {
        self.send(AppRequest::PublishGuide {
            channel: channel.into(),
            programmes,
        });
    }

    /// The answer to [`Event::ResolveChannel`] `id`: the stream, or why the
    /// channel can't play (said to the viewer).
    pub fn channel_resolved(&self, id: u32, result: Result<LiveStream, String>) {
        let (stream, error) = match result {
            Ok(s) => (Some(s), None),
            Err(e) => (None, Some(e)),
        };
        self.send(AppRequest::ChannelResolved { id, stream, error });
    }

    /// The answer to [`Event::RefreshLineup`] `id`, once what had to be
    /// published was.
    pub fn lineup_refreshed(&self, id: u32, result: Result<(), String>) {
        self.send(AppRequest::LineupRefreshed {
            id,
            error: result.err(),
        });
    }

    /// The shell offers `feature` ([`audio::FEATURE`]...): an older one
    /// doesn't.
    pub fn has_feature(&self, feature: &str) -> bool {
        self.inner.features.iter().any(|f| f == feature)
    }

    /// Play sound the app makes itself while it stays on screen
    /// (docs/apps/audio.md): [`Event::Audio`] says where to write it
    /// ([`audio::Writer`]). Only where [`App::has_feature`]`(audio::FEATURE)`.
    pub fn audio_start(&self, rate: u32, channels: u16) {
        self.send(AppRequest::Audio(AudioRequest::Start { rate, channels }));
    }

    /// Hold the stream's sound where it is, silent until [`App::audio_resume`].
    pub fn audio_pause(&self) {
        self.send(AppRequest::Audio(AudioRequest::Pause));
    }

    pub fn audio_resume(&self) {
        self.send(AppRequest::Audio(AudioRequest::Resume));
    }

    /// End the audio stream.
    pub fn audio_stop(&self) {
        self.send(AppRequest::Audio(AudioRequest::Stop));
    }

    /// The system API (system apps only: the shell stops any other app
    /// that uses it).
    pub fn system(&self, request: SystemRequest) {
        self.send(AppRequest::System(request));
    }
}

pub use tvos_ipc::app::TextRequest;

/// Move `index` by `delta` within `0..len`: `None` at either end. The
/// usual focus step in a list.
pub fn step(index: usize, len: usize, delta: i32) -> Option<usize> {
    let next = index as i64 + delta as i64;
    (next >= 0 && (next as usize) < len).then_some(next as usize)
}

#[cfg(test)]
mod tests {
    #[test]
    fn step_stays_in_the_list() {
        assert_eq!(super::step(0, 3, -1), None);
        assert_eq!(super::step(0, 3, 1), Some(1));
        assert_eq!(super::step(2, 3, 1), None);
        assert_eq!(super::step(0, 0, 1), None);
    }

    #[test]
    fn the_cache_is_where_the_shell_says_else_next_to_the_data() {
        let w = |data_dir: &str, cache_dir: &str| tvos_ipc::app::Welcome {
            protocol: tvos_ipc::app::APP_PROTOCOL,
            app_id: "org.example.a".into(),
            width: 1920,
            height: 1080,
            scale: 1.0,
            surface_bytes: 0,
            data_dir: data_dir.into(),
            cache_dir: cache_dir.into(),
            preferences: Default::default(),
            features: vec![],
        };
        let p = |s: &str| std::path::PathBuf::from(s);
        assert_eq!(
            super::cache_dir(&w("/data/app-data/org.example.a", "/c")),
            p("/c")
        );
        // From a shell older than CacheStorage.
        assert_eq!(
            super::cache_dir(&w("/data/app-data/org.example.a", "")),
            p("/data/app-cache/org.example.a")
        );
    }
}
