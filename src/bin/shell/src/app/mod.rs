//! Shell state: owns navigation, settings and service state, applies effects
//! and pushes everything into the Slint window.
//!
//! Split by area: `apps_view` (the apps: started, shown, asking; what they
//! publish for Home), `system` (news about devices and networks, Quick
//! settings' audio list, the menus' mode, the system API), `player`
//! (playback and its information panel), `keyboard_view` (the system
//! keyboard), `volume` (the volume of outputs that get PCM only),
//! `featured_view` (Home's featured titles).

use crate::data;
use crate::keyboard::{self, Key, Page};
use crate::nav::*;
use crate::services::{Services, Update};
use crate::{
    AppEntry, AppWindow, BarSegment, ChoiceRow, DialogOption, HomeRow, InfoRow, KeyCap,
    NotificationRow, PanelRow, QuickTileData,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use std::time::{Duration, Instant};
use matte_display::Mode;
use matte_ipc::app::AppEvent;
use matte_ipc::*;
use matte_settings::{KeyboardLayout, PowerButton, Store};

mod app_stream;
mod apps_view;
mod audio_stream;
mod featured_view;
mod home_apps;
mod installs;
mod host;
mod keyboard_view;
mod live_view;
mod music;
mod player;
mod preview;
mod setup;
mod sleep_timer;
mod stats;
mod system;
mod tracks;
mod trickplay;
mod volume;

use app_stream::*;
use apps_view::*;
use audio_stream::*;
use featured_view::*;
use home_apps::*;
pub use host::*;
use keyboard_view::*;
use live_view::*;
use music::*;
use player::*;
use preview::*;
use sleep_timer::*;
use stats::*;
use system::*;
use volume::*;

/// A deferred settings save that failed is tried again this often.
const SAVE_RETRY: Duration = Duration::from_secs(5);

/// How many notifications the history keeps.
const NOTIFICATIONS_KEPT: usize = 50;

/// A toast, kept in the history.
#[derive(Debug, Clone)]
struct Notification {
    text: String,
    /// 0 success, 1 info, 2 warning.
    tone: i32,
    /// Unix time it was shown.
    at: i64,
    read: bool,
    /// The icon of the app that sent it.
    icon: Option<slint::Image>,
}

/// Local time, in the zone chosen (decision 0035).
fn local_time(t: i64) -> libc::tm {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&(t as libc::time_t), &mut tm) };
    tm
}

fn unix_now() -> i64 {
    unsafe { libc::time(std::ptr::null_mut()) }
}

/// "14:05" today, "29 Nov 14:05" before.
fn notification_time(at: i64, today: &libc::tm) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let t = local_time(at);
    let hm = format!("{:02}:{:02}", t.tm_hour, t.tm_min);
    if (t.tm_year, t.tm_yday) == (today.tm_year, today.tm_yday) {
        hm
    } else {
        format!("{} {} {hm}", t.tm_mday, MONTHS[t.tm_mon as usize % 12])
    }
}

pub struct Shell {
    ui: slint::Weak<AppWindow>,
    pub nav: Nav,
    store: Store,
    services: Services,
    host: Rc<dyn Host>,
    /// The display as last read from the host: KmsHost builds it afresh,
    /// EDID included, on every call. Dropped when the shell changes the
    /// mode, and every tick.
    display_cache: std::cell::RefCell<Option<Option<Rc<DisplayState>>>>,

    net: Option<NetStatus>,
    audio: Option<AudioStatus>,
    volume: VolumeView,
    /// The system stats overlay, while Settings turns it on.
    stats: StatsView,
    /// The sleep timer, while one runs (decision 0049).
    sleep_timer: Option<SleepTimer>,
    featured: FeaturedView,
    m_featured: Rc<VecModel<crate::FeaturedItem>>,
    /// The featured titles apps published, as last loaded.
    apps_featured: Vec<(String, matte_ipc::app::ContentItem)>,
    cec: Option<CecStatus>,
    /// devd's drives, once it has said (for the toasts when they change).
    volumes: Option<Vec<Volume>>,
    /// The batteries devd reads, once it has said, and what the viewer was
    /// told about them and Bluetooth's (decision 0036).
    batteries: Option<Vec<Battery>>,
    battery_watch: matte_settings::batteries::Watch,
    apps: AppsView,
    /// Live TV (decision 0034).
    live: LiveView,
    /// The key of the action being handled is held (repeating).
    repeat: bool,
    /// Home's row of apps, by id (decision 0023).
    home_ids: Vec<String>,
    m_home_apps: Rc<VecModel<AppEntry>>,
    /// OK went down on an app tile then: released soon, it opens the app;
    /// held, its options.
    ok_held_since: Option<Instant>,
    /// Home went down then: released soon, it goes Home; held, quick
    /// settings open (decision 0025).
    home_held_since: Option<Instant>,
    /// The first setup, shown before Home (decision 0045).
    setup: setup::SetupGate,
    /// The app whose options are open.
    app_menu: Option<String>,
    /// Installs appd runs (decision 0060).
    installs: installs::Installs,
    /// A tile is being moved along Home's row.
    home_move: Option<Moving>,
    /// Remotes, keyboards and controllers read from evdev; `None` where
    /// keys come from a desktop window or a script instead.
    input_devices: Option<Vec<matte_input::InputDevice>>,

    player: PlayerView,
    /// The music that plays, and how it shows (decision 0061).
    music: MusicView,
    /// An app's audio stream (decision 0041).
    app_audio: Option<AudioStream>,
    /// An app-fed stream under its UI (`app_stream`).
    app_stream: Option<AppStream>,
    /// The player's title of the last app stream that ended: one it
    /// finishes opening after that is stopped (`stream_opened_late`).
    stream_left: Option<u64>,
    revert_mode_at: Option<Instant>,
    mode_switched: bool,
    /// VRR is on for the current video (seamless matching).
    vrr_on: bool,
    /// The TV is in an HDR signal for the video playing.
    hdr_on: bool,
    mode_confirm: Option<ModeConfirm>,
    /// The keyboard screen's text field.
    keyboard: KeyboardView,
    /// Last Wi-Fi failure already shown (netd's WifiError::seq).
    wifi_error_seq: u32,
    /// btd's view; `None` while btd isn't reachable.
    bt: Option<BtStatus>,
    bt_error_seq: u32,

    toast: Option<(String, i32, Instant)>,
    /// The icon of the app that sent the toast shown, if an app did.
    toast_icon: Option<slint::Image>,
    /// Everything shown as a toast, newest first (this boot only).
    notifications: std::collections::VecDeque<Notification>,
    /// Bumped on every change to `notifications`; the list in the window is
    /// rebuilt when it, or the minute, changes.
    notifications_version: u64,
    notifications_shown: Option<(u64, i64)>,
    asleep: bool,
    /// What `/run/matte/{asleep,playing}` say now (decision 0054: the
    /// update service restarts the box only when nobody is watching).
    markers: (bool, bool),
    /// The box sent the TV to standby when it went to sleep: waking wakes
    /// the TV again.
    tv_standby: bool,
    /// Writing the settings failed and the user was told; cleared when a
    /// write works again.
    save_error_shown: bool,
    /// A deferred save failed: tried again from then on.
    save_retry_at: Option<Instant>,
    last_input: Instant,

    /// Quick settings' audio list, built for the coming `sync` (see
    /// `ViewCache`).
    cache: Option<ViewCache>,
    m_quick: Rc<VecModel<QuickTileData>>,
    m_quick_list: Rc<VecModel<ChoiceRow>>,
    m_notifications: Rc<VecModel<NotificationRow>>,
    m_home_rows: Rc<VecModel<HomeRow>>,
    m_dialog: Rc<VecModel<DialogOption>>,
    m_keys: Rc<VecModel<KeyCap>>,
    m_player: PlayerModels,
    m_live_rows: Rc<VecModel<crate::LiveRow>>,
}

/// The player screen's lists, kept (changed row by row) between syncs.
#[derive(Default)]
struct PlayerModels {
    badges: Rc<VecModel<SharedString>>,
    segments: Rc<VecModel<BarSegment>>,
    buttons: Rc<VecModel<i32>>,
    list: Rc<VecModel<PanelRow>>,
    info_left: Rc<VecModel<InfoRow>>,
    info_right: Rc<VecModel<InfoRow>>,
    credits: Rc<VecModel<InfoRow>>,
    lyrics: Rc<VecModel<crate::LyricsRow>>,
}

/// What `counts` and `sync` both need and is slow to build (the audio
/// output list reads every device): built once by `fill_cache` after an
/// action or an update has changed the state, read by the `counts` that
/// clamps focus and by the `sync` right after (nothing changes in between
/// but focus indices, which none of it depends on), and dropped by that
/// `sync`. Anywhere else it is built afresh, as without it.
struct ViewCache {
    /// The audio outputs, while quick settings are open.
    quick_audio: Option<AudioPage>,
}

use matte_app::update_model;

/// Run `f` on the shell from any thread (on the UI thread, later), then
/// push the result to the window.
fn on_ui(f: impl FnOnce(&mut Shell) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        crate::with_shell(|s| {
            f(s);
            s.sync();
        });
    });
}

fn icon(name: &str, ui: &AppWindow) -> SharedString {
    let i = ui.global::<crate::Icons>();
    match name {
        "wifi" => i.get_wifi(),
        "monitor" => i.get_monitor(),
        "remote" => i.get_remote(),
        "accessibility" => i.get_accessibility(),
        "info" => i.get_info(),
        "activity" => i.get_activity(),
        "bluetooth" => i.get_bluetooth(),
        "gamepad" => i.get_gamepad(),
        "mouse" => i.get_mouse(),
        "battery" => i.get_battery(),
        "headphones" => i.get_headphones(),
        "keyboard" => i.get_keyboard(),
        "ethernet" => i.get_ethernet(),
        "volume" => i.get_volume(),
        "tv" => i.get_tv(),
        "alert" => i.get_alert(),
        "gear" => i.get_gear(),
        "folder" => i.get_folder(),
        "search" => i.get_search(),
        "film" => i.get_film(),
        "grid" => i.get_grid(),
        "moon" => i.get_moon(),
        _ => SharedString::new(),
    }
}

impl Shell {
    pub fn new(ui: &AppWindow, services: Services, host: Rc<dyn Host>, store: Store) -> Self {
        matte_settings::zones::apply(store.get().time_zone.as_deref());
        let s = Self {
            ui: ui.as_weak(),
            nav: Nav::new(),
            store,
            services,
            host,
            display_cache: Default::default(),
            net: None,
            audio: None,
            volume: VolumeView {
                policy: match matte_policy::AudioPolicy::load() {
                    Ok(p) => Some(p.volume),
                    Err(e) => {
                        log::error!("{e}");
                        None
                    }
                },
                ..Default::default()
            },
            stats: StatsView::default(),
            sleep_timer: None,
            featured: FeaturedView::default(),
            m_featured: Rc::new(VecModel::default()),
            apps_featured: Vec::new(),
            cec: None,
            volumes: None,
            batteries: None,
            battery_watch: Default::default(),
            apps: AppsView::default(),
            live: LiveView::default(),
            repeat: false,
            home_ids: Vec::new(),
            m_home_apps: Rc::new(VecModel::default()),
            ok_held_since: None,
            home_held_since: None,
            app_menu: None,
            installs: Default::default(),
            setup: Default::default(),
            home_move: None,
            input_devices: None,
            player: PlayerView::default(),
            music: MusicView::default(),
            app_audio: None,
            app_stream: None,
            stream_left: None,
            revert_mode_at: None,
            mode_switched: false,
            vrr_on: false,
            hdr_on: false,
            mode_confirm: None,
            keyboard: KeyboardView::default(),
            wifi_error_seq: 0,
            bt: None,
            bt_error_seq: 0,
            toast: None,
            toast_icon: None,
            notifications: Default::default(),
            notifications_version: 0,
            notifications_shown: None,
            asleep: false,
            markers: (false, false),
            tv_standby: false,
            save_error_shown: false,
            save_retry_at: None,
            last_input: Instant::now(),
            cache: None,
            m_quick: Rc::new(VecModel::default()),
            m_quick_list: Rc::new(VecModel::default()),
            m_notifications: Rc::new(VecModel::default()),
            m_home_rows: Rc::new(VecModel::default()),
            m_dialog: Rc::new(VecModel::default()),
            m_keys: Rc::new(VecModel::default()),
            m_player: PlayerModels::default(),
            m_live_rows: Rc::new(VecModel::default()),
        };
        ui.set_player_live_rows(ModelRc::from(s.m_live_rows.clone()));
        ui.set_kb_keys(ModelRc::from(s.m_keys.clone()));
        ui.set_dialog_options(ModelRc::from(s.m_dialog.clone()));
        ui.set_home_rows(ModelRc::from(s.m_home_rows.clone()));
        let m = &s.m_player;
        ui.set_player_badges(ModelRc::from(m.badges.clone()));
        ui.set_player_segments(ModelRc::from(m.segments.clone()));
        ui.set_player_buttons(ModelRc::from(m.buttons.clone()));
        ui.set_player_list_rows(ModelRc::from(m.list.clone()));
        ui.set_player_info_left(ModelRc::from(m.info_left.clone()));
        ui.set_player_info_right(ModelRc::from(m.info_right.clone()));
        ui.set_player_about_credits(ModelRc::from(m.credits.clone()));
        ui.set_player_lyrics(ModelRc::from(m.lyrics.clone()));
        ui.set_quick_tiles(ModelRc::from(s.m_quick.clone()));
        ui.set_quick_list_options(ModelRc::from(s.m_quick_list.clone()));
        ui.set_notifications(ModelRc::from(s.m_notifications.clone()));
        ui.set_featured(ModelRc::from(s.m_featured.clone()));
        let mut s = s;
        s.apps_init(ui);
        s.live_init();
        let order = s.app_order();
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        s.apps_featured = s
            .apps
            .content
            .featured(&order)
            .into_iter()
            .map(|(a, i)| (a.to_string(), i.clone()))
            .collect();
        s.load_featured();
        s
    }

    /// Build what `counts` and `sync` share, for the state as it is now
    /// (see `ViewCache`).
    fn fill_cache(&mut self) {
        self.cache = None;
        let quick_audio =
            (self.nav.quick_open || self.nav.quick_audio.is_some()).then(|| self.audio_page());
        self.cache = Some(ViewCache { quick_audio });
    }

    fn counts(&self) -> Counts {
        let cache = self.cache.as_ref();
        let apps = self.apps.registry.apps.len();
        Counts {
            home_apps: self.home_ids.len() + 1,
            all_apps: apps,
            home_rows: (0..self.m_home_rows.row_count())
                .map(|i| {
                    self.m_home_rows
                        .row_data(i)
                        .map_or(0, |r| r.cards.row_count())
                })
                .collect(),
            featured: self.featured.count,
            quick_audio: match self.nav.quick_audio {
                Some(_) => match cache.and_then(|c| c.quick_audio.as_ref()) {
                    Some(page) => page.enabled(),
                    None => self.audio_page().enabled(),
                },
                None => vec![],
            },
            quick_timer: self.sleep_timer_choices().0.len(),
            notifications: self.notifications.len(),
            player_buttons: self.player_buttons(),
            scrubbing: self.player.seeking.scrub.is_some(),
            lyrics: self.lyrics_lines(),
            music: self.music_on(),
            player_controls: self.player_controls_shown()
                && !self.music_look()
                && matches!(
                    self.player.state,
                    Some(PlaybackState::Playing | PlaybackState::Paused)
                ),
            player_rows: match self.nav.player_button {
                Some(b) if self.nav.player_panel => self.panel_lines(b).len(),
                _ => 0,
            },
            keyboard: self.keyboard.rows(),
            keyboard_symbols: self.keyboard.symbols,
            live: self.live_counts(),
            live_shift: self
                .live_span()
                .map(|(at, len)| at < len || self.player.state != Some(PlaybackState::Playing)),
        }
    }

    /// Replace the display host (headless renders with a simulated TV).
    pub fn set_host(&mut self, host: Rc<dyn Host>) {
        self.host = host;
        self.display_changed();
    }

    /// The output, if this backend owns one.
    fn display(&self) -> Option<Rc<DisplayState>> {
        self.display_cache
            .borrow_mut()
            .get_or_insert_with(|| self.host.display().map(Rc::new))
            .clone()
    }

    fn display_changed(&self) {
        *self.display_cache.borrow_mut() = None;
    }

    fn set_ui_mode(&self, mode: Mode) -> Result<(), String> {
        self.display_changed();
        self.host.set_ui_mode(mode)
    }

    fn switch_mode(&self, mode: Option<Mode>) -> Result<(), String> {
        self.display_changed();
        self.host.switch_mode(mode)
    }

    fn set_vrr(&self, on: bool) -> Result<(), String> {
        self.display_changed();
        self.host.set_vrr(on)
    }

    /// Another process (Settings) may have changed settings.toml: read it
    /// again.
    pub(super) fn settings_file_changed(&mut self) {
        let zone = self.store.get().time_zone.clone();
        let look_up = |s: &Store| {
            let s = s.get();
            (s.music_lookup_online, s.lyrics_lookup_online)
        };
        let before = look_up(&self.store);
        if !self.store.refresh() {
            return;
        }
        let now = look_up(&self.store);
        if (now.0 && !before.0) || (now.1 && !before.1) {
            self.music_look_again();
        }
        if self.store.get().time_zone != zone {
            matte_settings::zones::apply(self.store.get().time_zone.as_deref());
            // Their times too.
            self.notifications_shown = None;
        }
        self.home_changed();
        self.setup_check();
    }

    /// `asleep` and `playing` in the run directory, while they hold, for
    /// matte-updated (decision 0054).
    fn sync_markers(&mut self) {
        let now = (
            self.asleep,
            self.player.state == Some(PlaybackState::Playing),
        );
        if now == self.markers {
            return;
        }
        self.markers = now;
        let dir = matte_ipc::run_dir();
        for (name, on) in [("asleep", now.0), ("playing", now.1)] {
            let p = dir.join(name);
            let _ = if on {
                std::fs::write(&p, b"")
            } else {
                std::fs::remove_file(&p)
            };
        }
    }

    pub fn splash_done(&mut self) {
        // The UI is up: a system update's trial boot can be kept
        // (decision 0054).
        let _ = std::fs::write(matte_ipc::run_dir().join("home-shown"), b"");
        self.nav.splash_done();
        self.setup_check();
        self.sync();
    }

    /// Show a toast and keep it in the notification history: failures,
    /// and what happened while the viewer may not have been watching.
    pub fn toast(&mut self, text: impl Into<String>, tone: i32) {
        self.toast_with(text.into(), tone, None);
    }

    /// `toast`, with the icon of the app that sent it.
    fn toast_with(&mut self, text: String, tone: i32, icon: Option<slint::Image>) {
        self.notifications.push_front(Notification {
            text: text.clone(),
            tone,
            at: unix_now(),
            read: false,
            icon: icon.clone(),
        });
        self.notifications.truncate(NOTIFICATIONS_KEPT);
        self.notifications_version += 1;
        self.flash_with(text, tone, icon);
    }

    /// Show a toast only, not kept in the history: routine news the
    /// screen already reflects (connected, plugged in, sound moved) and
    /// answers to the key just pressed.
    pub fn flash(&mut self, text: impl Into<String>, tone: i32) {
        self.flash_with(text.into(), tone, None);
    }

    /// `flash`, with the icon of the app that sent it.
    fn flash_with(&mut self, text: String, tone: i32, icon: Option<slint::Image>) {
        self.toast = Some((text, tone, Instant::now() + Duration::from_secs(4)));
        self.toast_icon = icon;
    }

    /// A toast app `id` sent (kept in the history if `history`), beside its
    /// icon if it has one.
    pub fn app_toast(&mut self, id: &str, text: String, tone: i32, history: bool) {
        let icon = self.apps.icons.get(id).cloned();
        if history {
            self.toast_with(text, tone, icon)
        } else {
            self.flash_with(text, tone, icon)
        }
    }

    fn unread_notifications(&self) -> usize {
        self.notifications.iter().filter(|n| !n.read).count()
    }

    /// One remote action, from any source.
    /// Where the user is, in words, for development logs: "Home", "Player
    /// + Quick settings", "Settings + dialog PowerMenu".
    fn place(&self) -> String {
        let mut p = format!("{:?}", self.nav.screen);
        if self.nav.quick_open {
            p.push_str(" + Quick settings");
        }
        if let Some(d) = self.nav.dialog {
            p.push_str(&format!(" + dialog {:?}", d.kind));
        }
        p
    }

    pub fn action(&mut self, action: Action) {
        // Development builds log what the user does, to follow a session on
        // real hardware afterwards. Never on the keyboard screen: the keys
        // pressed there spell what is typed (a Wi-Fi password).
        let dev = matte_ipc::logger::development();
        let before = dev.then(|| self.place());
        if dev && self.nav.screen != Screen::Keyboard {
            log::info!(
                "input: {} on {}",
                action.name(),
                before.as_deref().unwrap_or_default()
            );
        }
        self.action_inner(action);
        if let Some(before) = before {
            let after = self.place();
            if after != before {
                log::info!("screen: {before} -> {after}");
                if self.nav.screen == Screen::Keyboard {
                    log::info!("input: typing on the keyboard screen (keys not logged)");
                }
            }
        }
    }

    fn action_inner(&mut self, action: Action) {
        self.last_input = Instant::now();
        // Whatever was built for the last sync is out of date by now.
        self.cache = None;
        if self.asleep {
            // The first key only wakes the screen.
            self.wake();
            self.sync();
            return;
        }
        self.navigate(|nav, counts| nav.handle(action, counts));
    }

    /// A change of place in `nav`, its effects applied and what follows
    /// from them, then the window.
    fn navigate(&mut self, f: impl FnOnce(&mut Nav, &Counts) -> Vec<Effect>) {
        let quick_was_open = self.nav.quick_open;
        let counts = self.counts();
        let effects = f(&mut self.nav, &counts);
        for e in effects {
            self.apply(e);
        }
        // Seen in quick settings: read once the panel closes.
        if quick_was_open && !self.nav.quick_open && self.notifications.iter().any(|n| !n.read) {
            self.notifications.iter_mut().for_each(|n| n.read = true);
            self.notifications_version += 1;
        }
        // Home or Power closed "Keep this refresh rate?" without an answer.
        if self.mode_confirm.is_some()
            && !matches!(self.nav.dialog, Some(d) if d.kind == DialogKind::ConfirmMode)
        {
            self.mode_revert("Refresh rate not kept");
        }
        self.fill_cache();
        let counts = self.counts();
        self.nav.clamp(&counts);
        self.sync();
    }

    fn apply(&mut self, effect: Effect) {
        // Effects change what the rows and pages show.
        self.cache = None;
        match effect {
            Effect::Moved => {}
            Effect::LaunchApp(i) => self.launch_index(i),
            Effect::LaunchHome(i) => {
                if let Some(id) = self.home_ids.get(i).cloned() {
                    if self.is_pending(&id) {
                        self.pending_pressed(&id);
                    } else {
                        self.launch(&id, None);
                    }
                }
            }
            Effect::AppOption(choice) => self.app_option(choice),
            Effect::MoveApp(d) => self.move_app(d),
            Effect::MoveDone(keep) => self.move_done(keep),
            Effect::MoveRemove => self.move_remove(),
            Effect::MoveUninstall => self.move_uninstall(),
            Effect::Uninstall => self.uninstall(),
            Effect::AppAction(a) => self.app_action(a),
            Effect::OpenUri(uri) => self.open_uri(uri),
            Effect::OpenCard { row, card } => self.open_card(row, card),
            Effect::FeaturedStep(d) => self.featured_step(d),
            Effect::Watch => self.featured_watch(),
            Effect::WentHome => {
                self.move_done(false);
                self.stop_all_apps();
            }
            Effect::ClearNotifications => {
                self.notifications.clear();
                self.notifications_version += 1;
            }
            Effect::QuickAudioOpen => {
                // Focus the device in use; a remembered one that isn't
                // connected can't be focused, so then the first that can.
                let page = self.audio_page();
                let available =
                    |i: usize| page.options.get(i).is_some_and(|o| o.unavailable.is_none());
                let focus = if available(page.current) {
                    page.current
                } else {
                    (0..page.options.len()).find(|&i| available(i)).unwrap_or(0)
                };
                self.nav.open_quick_audio(focus);
            }
            Effect::QuickAudioChoose(i) => {
                let page = self.audio_page();
                if let Some(AudioOption {
                    device,
                    unavailable: None,
                    ..
                }) = page.options.get(i)
                {
                    if let Err(e) = self.set_audio_output(*device) {
                        self.save_failed(e);
                    }
                }
            }
            Effect::QuickTimerOpen => {
                let (_, current) = self.sleep_timer_choices();
                self.nav.open_quick_timer(current);
            }
            Effect::QuickTimerChoose(i) => self.set_sleep_timer(i),
            Effect::SleepSoon(now) => self.sleep_soon(now),
            Effect::PlayPause => {
                let cmd = if self.player.state == Some(PlaybackState::Playing) {
                    PlayerCommand::Pause
                } else {
                    self.music_look_again();
                    PlayerCommand::Play
                };
                self.services.player(cmd);
                self.show_controls();
            }
            Effect::Play => {
                self.music_look_again();
                self.services.player(PlayerCommand::Play);
                self.show_controls();
            }
            Effect::Pause => {
                self.services.player(PlayerCommand::Pause);
                self.show_controls();
            }
            Effect::Seek(delta) => self.scrub(delta),
            Effect::ScrubCommit => self.scrub_commit(),
            Effect::ScrubCancel => self.scrub_cancel(),
            Effect::PlayerControls => self.show_controls(),
            Effect::HideControls => self.hide_controls(),
            Effect::PlayerPanel(b) => self.open_panel(b),
            Effect::PlayerPick(b, row) => self.pick(b, row),
            Effect::Zap(d) => self.zap(d),
            Effect::Tune(i) => self.tune(i),
            Effect::StopPlayback => self.stop_playback(),
            Effect::LeavePlayer => self.nav.leave_player(),
            Effect::OpenPlayer => self.nav.open_player(),
            Effect::LyricsFocus => self.lyrics_focus(),
            Effect::Skip(d) => self.music_skip(d),
            Effect::Sleep => self.sleep(true),
            Effect::PowerButton => match self.store.get().power_button {
                PowerButton::Sleep => self.apply(Effect::Sleep),
                PowerButton::PowerOff => self.apply(Effect::Poweroff),
                PowerButton::Menu => self.nav.open_power_dialog(),
            },
            Effect::Restart => {
                self.flush_settings();
                self.init_request(InitRequest::Reboot)
            }
            Effect::Poweroff => {
                self.flush_settings();
                self.init_request(InitRequest::Poweroff)
            }
            Effect::Volume(d) => self.volume_key(d),
            Effect::Mute => self.mute_key(),
            Effect::KeyPress(r, c) => {
                let rows = self.keyboard.rows();
                if let Some(&(key, _)) = rows.get(r).and_then(|row| row.get(c)) {
                    self.keyboard_edit(key);
                }
            }
            Effect::KeyboardLetters => self.keyboard_edit(Key::Page),
            // Leaving the screen drops the text: a password is never kept.
            Effect::KeyboardCancel => self.text_entered(None),
            Effect::ConfirmMode(keep) => self.confirm_mode(keep),
        }
    }

    fn dialog_content(&self, kind: DialogKind) -> (String, String, Vec<DialogOption>) {
        let opt = |label: String, danger: bool| DialogOption {
            label: label.into(),
            danger,
        };
        match kind {
            DialogKind::Power => (
                "Power".into(),
                "".into(),
                vec![
                    opt("Sleep".into(), false),
                    opt("Restart".into(), false),
                    opt("Power off".into(), true),
                    opt("Cancel".into(), false),
                ],
            ),
            DialogKind::AppOptions {
                from_home,
                on_home,
                uninstall,
            } => self.app_options_content(from_home, on_home, uninstall),
            DialogKind::Uninstall => self.uninstall_content(),
            DialogKind::ConfirmMode => {
                let Some(c) = &self.mode_confirm else {
                    return (String::new(), String::new(), vec![]);
                };
                let left = c
                    .deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f32()
                    .ceil() as u32;
                (
                    format!("Keep {}?", mode_change_label(c.previous, c.new_mode)),
                    format!(
                        "Going back to {} in {left} s.",
                        mode_change_label(c.new_mode, c.previous)
                    ),
                    vec![opt("Keep".into(), false), opt("Go back".into(), false)],
                )
            }
            DialogKind::SleepSoon => (
                "Sleep timer".into(),
                format!(
                    "Going to sleep in {} s. The TV turns off too.",
                    self.sleep_timer_seconds_left()
                ),
                vec![
                    opt("Keep watching".into(), false),
                    opt("Sleep now".into(), false),
                ],
            ),
        }
    }

    /// Screen off (`cec_standby`: the TV too, Power > Sleep; not for the
    /// screen saver). What plays pauses: nobody is watching. Music goes on
    /// with the screen saver: it is listened to.
    fn sleep(&mut self, cec_standby: bool) {
        // Music goes on with the screen saver.
        if cec_standby || !self.music_on() {
            self.pause_unwatched();
        }
        self.flush_settings();
        self.asleep = true;
        self.host.set_blank(true);
        self.cec_quiet(CecRequest::Power { on: false });
        if cec_standby {
            self.cec(CecRequest::Standby, "");
            self.tv_off();
        }
    }

    /// What plays pauses: nobody is watching (asleep, or the TV shows
    /// another input). Paused, with its controls, when they look again.
    fn pause_unwatched(&mut self) {
        if self.player.state == Some(PlaybackState::Playing) {
            self.services.player(PlayerCommand::Pause);
            self.show_controls();
        }
    }

    /// The TV is in standby (we sent it there, or it went): waking wakes
    /// it too.
    fn tv_off(&mut self) {
        self.tv_standby = true;
        // Asleep for good: the sleep timer has nothing left to do (the
        // screen saver leaves it running, the TV still on).
        self.sleep_timer = None;
        if self
            .nav
            .dialog
            .is_some_and(|d| d.kind == DialogKind::SleepSoon)
        {
            self.nav.dialog = None;
        }
    }

    /// The TV went to standby over HDMI-CEC: the box sleeps with it
    /// (`cec_follow_tv_standby`).
    fn tv_went_to_standby(&mut self) {
        if !self.store.get().cec_follow_tv_standby {
            return;
        }
        if !self.asleep {
            self.sleep(false);
        }
        self.tv_off();
    }

    /// Screen on again, and the TV over HDMI-CEC:
    /// - if sleeping sent the TV to standby, One Touch Play (Image View On
    ///   and Active Source) wakes it and shows our input, as it was when it
    ///   went: always, whatever the setting.
    /// - otherwise (the screen saver leaves the TV alone) the TV is on, and
    ///   perhaps on another input: "Wake switches TV input"
    ///   (`cec_take_over_input`) decides whether we take it.
    fn wake(&mut self) {
        self.asleep = false;
        self.host.set_blank(false);
        self.cec_quiet(CecRequest::Power { on: true });
        let standby = std::mem::take(&mut self.tv_standby);
        if standby || self.store.get().cec_take_over_input {
            // Quiet: a box without CEC (or a desktop) wakes all the same.
            self.request(
                "cecd",
                CecRequest::ActiveSource,
                |r: Result<CecResponse, String>| {
                    match r {
                        Ok(CecResponse::Error { message }) => {
                            log::warn!("cec: can't wake the TV: {message}")
                        }
                        Err(e) => log::info!("cec: can't wake the TV: {e}"),
                        Ok(_) => {}
                    }
                    None
                },
            );
        }
    }

    /// Settings changed and not written yet go to disk now (before sleep,
    /// restart, power off, and when the shell exits).
    pub fn flush_settings(&mut self) {
        if let Err(e) = self.store.flush() {
            log::error!("settings: can't save: {e}");
        }
    }

    /// Saving a setting failed: in words for the user, in full in the log.
    pub(super) fn save_failed(&mut self, e: impl std::fmt::Display) {
        log::error!("settings: can't save: {e}");
        self.toast("Couldn't save the change. Try again.", 2);
    }

    /// A CEC request whose failure only goes to the log: a box without
    /// CEC (or a desktop) works all the same.
    fn cec_quiet(&mut self, req: CecRequest) {
        self.request("cecd", req, |r: Result<CecResponse, String>| {
            match r {
                Ok(CecResponse::Error { message }) => log::debug!("cec: {message}"),
                Err(e) => log::debug!("cec: {e}"),
                Ok(_) => {}
            }
            None
        });
    }

    fn cec(&mut self, req: CecRequest, ok_text: &'static str) {
        self.request("cecd", req, move |r| match r {
            Ok(CecResponse::Ok) if !ok_text.is_empty() => Some((ok_text.to_string(), 0)),
            Ok(CecResponse::Error { message }) => Some((message, 2)),
            Ok(_) => None,
            Err(e) => {
                log::warn!("cec: cecd unreachable: {e}");
                Some(("No HDMI-CEC connection to the TV".to_string(), 2))
            }
        });
    }

    fn init_request(&mut self, req: InitRequest) {
        let what = match req {
            InitRequest::Reboot => "restart",
            InitRequest::Poweroff => "power off",
            _ => "do that",
        };
        self.request("init", req, move |r| match r {
            Ok(InitResponse::Error { message }) => {
                log::error!("init: can't {what}: {message}");
                Some((format!("The box couldn't {what}. Try again."), 2))
            }
            Ok(_) => None,
            Err(e) => {
                log::error!("init: unreachable, can't {what}: {e}");
                Some((format!("The box couldn't {what}. Try again."), 2))
            }
        });
    }

    /// A request to a service, answered on a worker thread; `toast` turns
    /// the answer into a toast, or none. Warnings (failures) are kept in
    /// the history, other answers only shown. Outcomes that arrive later
    /// (a connection, a pairing) come with the service's status instead.
    fn request<Req, Resp>(
        &self,
        service: &'static str,
        req: Req,
        toast: impl FnOnce(Result<Resp, String>) -> Option<(String, i32)> + Send + 'static,
    ) where
        Req: serde::Serialize + Send + 'static,
        Resp: serde::de::DeserializeOwned + Send + 'static,
    {
        self.services.request::<Req, Resp>(service, req, move |r| {
            if let Some((text, tone)) = toast(r) {
                on_ui(move |s| {
                    if tone == 2 {
                        s.toast(text, tone)
                    } else {
                        s.flash(text, tone)
                    }
                });
            }
        });
    }

    /// Updates from other processes.
    pub fn update(&mut self, u: Update) {
        // The player's position (4/s) and figures (1/s) only change the
        // player screen: no rebuilding the rest.
        let u = match u {
            Update::Player(ev) => match *ev {
                PlayerEvent::Position { position_ms } => {
                    self.player.position_ms = position_ms;
                    self.pass_skips();
                    return self.sync_player_light();
                }
                PlayerEvent::Stats { stats } => {
                    self.player.stats = Some(stats);
                    return self.sync_player_light();
                }
                // Its arrival woke the display loop, which takes the frame.
                PlayerEvent::Frame => return,
                ev => Update::Player(Box::new(ev)),
            },
            u => u,
        };
        // An app's frame changes nothing else.
        if let Update::AppFrame { generation, frame } = u {
            return self.app_frame(generation, frame);
        }
        if let Update::AppGpuFrame {
            generation,
            buffer,
            import,
        } = u
        {
            return self.app_gpu_frame(generation, buffer, import);
        }
        self.update_inner(u);
    }

    fn update_inner(&mut self, u: Update) {
        self.cache = None;
        match u {
            Update::Net(n) => self.net_changed(n),
            Update::Bt(b) => self.bt_changed(b),
            Update::Audio(a) => self.audio_changed(a),
            Update::Cec(c) => self.cec = c,
            Update::InputDevices(list) => {
                self.input_devices = Some(list);
                self.system_news();
            }
            Update::App { generation, req } => self.app_request(generation, *req),
            Update::AppFrame { generation, frame } => self.app_frame(generation, frame),
            Update::AppGpuFrame {
                generation,
                buffer,
                import,
            } => self.app_gpu_frame(generation, buffer, import),
            Update::AppExited {
                generation,
                ok,
                how,
            } => {
                self.host.forget_app_buffers(generation);
                self.app_exited(generation, ok, how)
            }
            Update::AppsInstalled => self.apps_reload(),
            Update::Jobs { jobs, all } => self.jobs_changed(jobs, all),
            Update::SettingsFile => self.settings_file_changed(),
            Update::Dev(ev) => match ev {
                DevEvent::Connected { name, .. } => self.flash(format!("{name} connected"), 0),
                DevEvent::Removed { .. } | DevEvent::Ejected { error: None, .. } => {}
                // Asked by an app or by the drive's button: said here
                // either way.
                DevEvent::Ejected { error: Some(e), .. } => self.toast(e, 2),
                DevEvent::Ejecting { id } => {
                    let v = self.volumes.iter().flatten().find(|v| v.id == id).cloned();
                    if let Some(v) = v {
                        self.music_volume_gone(&v);
                    }
                }
                DevEvent::Volumes { volumes } => self.volumes_changed(volumes),
                DevEvent::Batteries { batteries } => {
                    let first = self.batteries.replace(batteries).is_none();
                    self.batteries_changed(first);
                }
            },
            Update::DevLost => self.batteries = None,
            Update::Shell(ShellMessage::Action { action }) => return self.action(action),
            Update::Shell(ShellMessage::Key {
                action,
                repeat,
                release,
            }) => {
                return self.input(matte_input::InputEvent {
                    action: Some(action),
                    repeat,
                    release,
                    ..Default::default()
                })
            }
            Update::Shell(ShellMessage::TvStandby) => self.tv_went_to_standby(),
            Update::Shell(ShellMessage::SourceLost) => self.pause_unwatched(),
            Update::Shell(ShellMessage::SourceSelected) => {
                if self.asleep {
                    self.last_input = Instant::now();
                    self.wake();
                }
            }
            Update::Shell(ShellMessage::Toast { text }) => self.toast(text, 1),
            Update::PlayerConnected(c) => {
                self.player.connected = c;
                if !c && self.title_wanted() {
                    self.toast("Playback stopped: the player exited", 2);
                    self.player.state = None;
                    self.nav.leave_player();
                    self.music_over(Some("The player stopped".into()));
                    self.playback_ended(false, Some("The player stopped".into()));
                }
            }
            Update::Player(ev) => self.player_event(*ev),
        }
        self.fill_cache();
        let c = self.counts();
        self.nav.clamp(&c);
        self.sync();
    }

    /// Called four times a second.
    /// Deadlines: run by a timer set for the earliest one (`next_tick`),
    /// set again after every sync. Nothing here runs on a fixed period.
    pub fn tick(&mut self) {
        let now = Instant::now();
        self.display_changed();
        // Changes made many times a second (volume) are written a moment later.
        if self.save_retry_at.is_none_or(|t| now >= t) {
            match self.store.flush_due() {
                Ok(()) => {
                    self.save_retry_at = None;
                    if !self.store.pending() {
                        self.save_error_shown = false;
                    }
                }
                Err(e) => {
                    // Tried again every few seconds; said once.
                    self.save_retry_at = Some(now + SAVE_RETRY);
                    if !self.save_error_shown {
                        self.save_error_shown = true;
                        self.save_failed(e);
                    }
                }
            }
        }
        if self.hold_check(now) || self.home_hold_check(now) {
            return;
        }
        self.tick_rest(now);
    }

    /// When `tick` has something to do next: the earliest deadline.
    fn next_tick(&self) -> Option<Instant> {
        let now = Instant::now();
        let on = |c: bool, t: Option<Instant>| t.filter(|_| c);
        let saver = self.store.get().screen_saver_minutes;
        let playing = self.watching();
        // The clock (and the notifications' times) at the next minute.
        let secs = unix_now().max(0) as u64;
        let minute = now + Duration::from_secs(60 - secs % 60) + Duration::from_millis(20);
        let save = match (self.store.due_at(), self.save_retry_at) {
            (Some(due), Some(retry)) => Some(due.max(retry)),
            (due, _) => due,
        };
        let confirming = self
            .nav
            .dialog
            .is_some_and(|d| d.kind == DialogKind::ConfirmMode);
        [
            self.toast.as_ref().map(|t| t.2),
            save,
            self.featured.next_at,
            self.volume.osd_until,
            self.mode_confirm.as_ref().map(|c| c.deadline),
            // Its countdown, second by second.
            on(confirming, Some(now + Duration::from_secs(1))),
            self.revert_mode_at,
            on(
                saver > 0 && !self.asleep && !playing,
                Some(self.last_input + Duration::from_secs(saver as u64 * 60)),
            ),
            on(!self.asleep, Some(minute)),
            on(
                self.nav.screen == Screen::Player,
                self.player.controls_until,
            ),
            // The seek, once the viewer stops moving the playhead.
            self.player.seeking.scrub.map(|s| s.at),
            self.hold_due(),
            self.home_held_since.map(|t| t + HOME_HOLD),
            self.live_next_tick(),
            self.stats.next_at,
            self.sleep_timer_next(),
        ]
        .into_iter()
        .flatten()
        // One already past (its condition not met yet: a revert waiting for
        // the player to close) is looked at again at the next event.
        .filter(|t| *t > now)
        .min()
    }

    fn arm_tick(&self) {
        crate::arm_tick(self.next_tick());
    }

    /// The deadlines and screen-dependent duties of `tick`, after anything
    /// changed (a key, an update), then the timer for the next one.
    fn housekeeping(&mut self) {
        let now = Instant::now();
        self.featured_tick(now);
        self.sync_apps();
        self.sync_preview();
        self.stats_tick(now);
        self.arm_tick();
    }

    fn tick_rest(&mut self, now: Instant) {
        let mut changed = false;
        if self.toast.as_ref().is_some_and(|t| now >= t.2) {
            self.toast = None;
            changed = true;
        }
        self.featured_tick(now);
        if self.volume.osd_until.is_some_and(|t| now >= t) {
            self.volume.osd_until = None;
            changed = true;
        }
        if self
            .mode_confirm
            .as_ref()
            .is_some_and(|c| now >= c.deadline)
        {
            self.mode_revert("no answer");
            changed = true;
        }
        if self.revert_mode_at.is_some_and(|t| now >= t)
            && (self.nav.screen != Screen::Player || self.music_on())
        {
            self.revert_mode_at = None;
            self.mode_switched = false;
            if let Err(e) = self.switch_mode(None) {
                log::warn!("display: cannot return to UI mode: {e}");
            }
            changed = true;
        }
        if self.player.seeking.scrub.is_some_and(|s| now >= s.at) {
            self.scrub_commit();
            changed = true;
        }
        changed |= self.live_tick(now);
        changed |= self.sleep_timer_tick(now);
        self.stats_tick(now);
        let saver = self.store.get().screen_saver_minutes;
        let playing = self.watching();
        if saver > 0
            && !self.asleep
            && !playing
            && now.duration_since(self.last_input) >= Duration::from_secs(saver as u64 * 60)
        {
            self.sleep(false);
        }
        if self.asleep {
            // The screen is off: nothing to draw until a key wakes it.
            self.arm_tick();
        } else if changed {
            self.sync();
        } else {
            self.sync_tick();
        }
    }

    /// The VPN works: traffic goes through it (decision 0032).
    fn vpn_connected(&self) -> bool {
        self.net
            .as_ref()
            .and_then(|n| n.vpn.as_ref())
            .is_some_and(|v| v.state == VpnState::Connected)
    }

    /// The VPN's kill switch blocks the internet until it connects.
    fn vpn_blocked(&self) -> bool {
        self.net
            .as_ref()
            .and_then(|n| n.vpn.as_ref())
            .is_some_and(|v| v.blocked == VpnBlocked::Internet)
    }

    fn quick_tiles(&self, ui: &AppWindow, audio: &AudioPage) -> Vec<QuickTileData> {
        let connected = self.net.as_ref().and_then(|n| {
            n.interfaces
                .iter()
                .find(|i| i.state == LinkState::Connected)
        });
        let has_wifi = self
            .net
            .as_ref()
            .is_some_and(|n| n.interfaces.iter().any(|i| i.kind == LinkKind::Wifi));
        let wifi_ssid = match self
            .net
            .as_ref()
            .and_then(|n| n.wifi.as_ref())
            .map(|w| &w.state)
        {
            Some(WifiState::Connected { ssid }) => Some(ssid.clone()),
            _ => None,
        };
        let (net_label, net_value) = match connected {
            Some(i) if i.kind == LinkKind::Wifi => {
                ("Wi-Fi", wifi_ssid.unwrap_or_else(|| "Connected".into()))
            }
            Some(_) => ("Network", "Ethernet".to_string()),
            None if self.net.is_none() => ("Network", "Service not running".to_string()),
            None if has_wifi && !self.store.get().wifi_enabled => ("Wi-Fi", "Off".to_string()),
            None => (
                if has_wifi { "Wi-Fi" } else { "Network" },
                "Not connected".to_string(),
            ),
        };
        let net_value = if self.vpn_connected() {
            format!("{net_value} · VPN")
        } else if self.vpn_blocked() {
            "Blocked by VPN".to_string()
        } else {
            net_value
        };
        let audio_value = audio
            .options
            .get(audio.current)
            .map(|o| o.label.clone())
            .unwrap_or_else(|| "None".into());
        let tile = |label: &str, value: String, ic: &str, active: bool| QuickTileData {
            label: label.into(),
            value: value.into(),
            icon: icon(ic, ui),
            active,
        };
        vec![
            tile(
                net_label,
                net_value,
                if connected.is_some_and(|i| i.kind == LinkKind::Ethernet) {
                    "ethernet"
                } else {
                    "wifi"
                },
                connected.is_some(),
            ),
            tile("Audio output", audio_value, "volume", false),
            {
                let (value, running) = self.sleep_timer_label();
                tile("Sleep timer", value, "moon", running)
            },
        ]
    }

    /// What changes with time alone: the clock, the player controls
    /// hiding, the confirm countdown.
    fn sync_tick(&mut self) {
        self.arm_tick();
        let Some(ui) = self.ui.upgrade() else { return };
        self.sync_clock(&ui);
        self.sync_player_controls(&ui);
        if let Some(d) = self
            .nav
            .dialog
            .filter(|d| matches!(d.kind, DialogKind::ConfirmMode | DialogKind::SleepSoon))
        {
            let (_, body, _) = self.dialog_content(d.kind);
            ui.set_dialog_body(body.into());
        }
    }

    /// The clock and date, and the notifications list (its times are
    /// relative to today).
    fn sync_clock(&mut self, ui: &AppWindow) {
        const DAYS: [&str; 7] = [
            "Sunday",
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
        ];
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let now = unix_now();
        let tm = local_time(now);
        ui.set_clock(format!("{:02}:{:02}", tm.tm_hour, tm.tm_min).into());
        ui.set_date(
            format!(
                "{} {} {}",
                DAYS[tm.tm_wday as usize % 7],
                tm.tm_mday,
                MONTHS[tm.tm_mon as usize % 12]
            )
            .into(),
        );

        let unread = self.unread_notifications();
        ui.set_unread_notifications(match unread {
            0 => "".into(),
            1..=9 => unread.to_string().into(),
            _ => "9+".into(),
        });
        let key = (self.notifications_version, now / 60);
        if self.notifications_shown != Some(key) {
            self.notifications_shown = Some(key);
            let rows: Vec<NotificationRow> = self
                .notifications
                .iter()
                .map(|x| NotificationRow {
                    text: x.text.as_str().into(),
                    time: notification_time(x.at, &tm).into(),
                    tone: x.tone,
                    unread: !x.read,
                    has_icon: x.icon.is_some(),
                    icon: x.icon.clone().unwrap_or_default(),
                })
                .collect();
            update_model(&self.m_notifications, rows);
        }
    }

    /// Push the state into the window: everything that can be on screen
    /// now (lists of screens that aren't shown keep what they had).
    /// Push the state to the window, after anything changed; then the
    /// timer for the next deadline.
    pub fn sync(&mut self) {
        self.lyrics_follow();
        self.housekeeping();
        self.sync_markers();
        self.sync_window();
    }

    pub fn show_ui_fps(&self) -> bool {
        self.store.get().show_ui_fps
    }

    pub fn set_ui_fps(&self, fps: i32) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_ui_fps(fps);
        }
    }

    fn sync_window(&mut self) {
        // Built for this sync by `fill_cache`, or nothing: never kept past it.
        let cache = self.cache.take();
        let Some(ui) = self.ui.upgrade() else { return };
        let cached_quick = cache.and_then(|c| c.quick_audio);
        let n = &self.nav;
        ui.set_reduce_motion(self.store.get().reduce_motion);
        ui.set_screen(n.screen.index());
        ui.set_quick_open(n.quick_open);
        ui.set_dialog_open(n.dialog.is_some());
        ui.set_dialog_focus(n.dialog.map(|d| d.focus as i32).unwrap_or(0));
        if let Some(d) = n.dialog {
            let (title, body, options) = self.dialog_content(d.kind);
            ui.set_dialog_title(title.into());
            ui.set_dialog_body(body.into());
            update_model(&self.m_dialog, options);
        }
        let net_connected = self.net.as_ref().and_then(|n| {
            n.interfaces
                .iter()
                .find(|i| i.state == LinkState::Connected)
        });
        ui.set_network_icon(icon(
            match net_connected {
                Some(i) if i.kind == LinkKind::Ethernet => "ethernet",
                Some(_) => "wifi",
                None => "alert",
            },
            &ui,
        ));
        ui.set_vpn_connected(self.vpn_connected());
        ui.set_vpn_blocked(self.vpn_blocked());

        // Home and All apps (their list is filled once, in `new`)
        ui.set_home_zone(n.home_zone.index());
        ui.set_home_top(n.home_top as i32);
        ui.set_home_app(n.home_app as i32);
        ui.set_home_moving(n.home_moving);
        ui.set_home_can_uninstall(
            n.home_moving
                && self
                    .home_ids
                    .get(n.home_app)
                    .and_then(|id| self.apps.registry.get(id))
                    .is_some_and(|a| a.sandboxed),
        );
        ui.set_home_row(n.home_card.0 as i32);
        ui.set_home_card(n.home_card.1 as i32);
        ui.set_all_apps_focus(n.all_apps as i32);

        // Quick settings
        // Focus in the notifications: no tile or button has it.
        ui.set_quick_focus(if n.quick_notif.is_some() || n.quick_music.is_some() {
            -1
        } else {
            n.quick as i32
        });
        // The list open in the panel: the audio outputs or the sleep timer.
        let list = (n.quick_audio.map(|f| (f, "Audio output")))
            .or(n.quick_timer.map(|f| (f, "Sleep timer")));
        ui.set_quick_list_open(list.is_some());
        ui.set_quick_list_title(list.map_or("", |l| l.1).into());
        ui.set_quick_list_focus(list.map_or(-1, |l| l.0 as i32));
        ui.set_quick_music(self.music_on());
        if let Some(now) = self.player.now.as_ref().filter(|_| self.music_on()) {
            ui.set_quick_music_title(now.title.as_str().into());
            ui.set_quick_music_subtitle(now.subtitle.as_str().into());
            let art = self.music.art.as_ref();
            ui.set_quick_music_has_cover(art.is_some());
            ui.set_home_music_cover(art.map(|a| a.home.clone()).unwrap_or_default());
            ui.set_quick_music_cover(art.map(|a| a.quick.clone()).unwrap_or_default());
            ui.set_quick_music_backdrop(art.map(|a| a.card.clone()).unwrap_or_default());
        }
        self.sync_quick_music_progress(&ui);
        ui.set_quick_music_focus(n.quick_music.map(|i| i as i32).unwrap_or(-1));
        ui.set_quick_notif_focus(n.quick_notif.map(|i| i as i32).unwrap_or(-1));
        if n.quick_open {
            let page = cached_quick.unwrap_or_else(|| self.audio_page());
            update_model(&self.m_quick, self.quick_tiles(&ui, &page));
            let rows = match n.quick_timer {
                Some(_) => self.sleep_timer_rows(),
                None => page.rows(),
            };
            update_model(&self.m_quick_list, rows);
        }
        self.sync_low_battery(&ui);
        self.sync_volume(&ui);

        let screen = n.screen;
        if screen == Screen::Keyboard {
            self.sync_keyboard(&ui);
        }

        self.sync_player(&ui);
        self.sync_live(&ui);

        self.sync_clock(&ui);

        // Toast
        match &self.toast {
            Some((text, tone, _)) => {
                ui.set_toast_text(text.as_str().into());
                ui.set_toast_tone(*tone);
                ui.set_toast_has_icon(self.toast_icon.is_some());
                ui.set_toast_icon(self.toast_icon.clone().unwrap_or_default());
                ui.set_toast_visible(true);
            }
            None => ui.set_toast_visible(false),
        }
    }
}
