//! Focus and navigation: a pure state machine.
//!
//! Every remote action goes through [`Nav::handle`], which updates focus and
//! returns the side effects to perform. The Slint views only *render* this
//! state, so all D-pad behaviour is defined, and tested, here.

mod home;
mod overlays;
mod player;
#[cfg(test)]
mod tests;

use crate::keyboard;
use matte_app::step;
use matte_ipc::Action;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Splash,
    Home,
    AllApps,
    /// An app, full screen: it gets the actions (decision 0022).
    App,
    Player,
    /// Text entry with the system keyboard, for an app.
    Keyboard,
}

impl Screen {
    pub fn index(self) -> i32 {
        match self {
            Screen::Splash => 0,
            Screen::Home => 1,
            Screen::AllApps => 2,
            Screen::App => 3,
            Screen::Player => 4,
            Screen::Keyboard => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeZone {
    Top,
    Apps,
    /// The rows of what apps publish, under the apps.
    Rows,
    /// Watch, under the featured title: Left and Right go through the
    /// titles.
    Featured,
}

impl HomeZone {
    pub fn index(self) -> i32 {
        match self {
            HomeZone::Top => 0,
            HomeZone::Apps => 1,
            HomeZone::Rows => 2,
            HomeZone::Featured => 3,
        }
    }
}

pub const TOP_QUICK: usize = 0;
pub const TOP_SETTINGS: usize = 1;
pub const TOP_COUNT: usize = 2;

/// Quick settings layout: two tiles side by side, the sleep timer's under
/// the first, then a row of buttons: power off, restart and sleep on the
/// left, Settings on the right.
pub const QS_NETWORK: usize = 0;
pub const QS_AUDIO: usize = 1;
pub const QS_TIMER: usize = 2;
pub const QS_POWER_OFF: usize = 3;
pub const QS_RESTART: usize = 4;
pub const QS_SLEEP: usize = 5;
pub const QS_SETTINGS: usize = 6;

pub const ALL_APPS_COLUMNS: usize = 6;

/// Scroll steps of the player's Info and About panels (the panels clamp
/// to their content).
pub const PLAYER_INFO_MAX_SCROLL: usize = 12;

/// The player's buttons, left to right (decision 0026). About and
/// Chapters are there only when the app that plays gave them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerButton {
    About,
    Subtitles,
    Audio,
    Chapters,
    Info,
    /// Live TV behind live: back to it (no panel).
    Live,
}

impl PlayerButton {
    /// Its panel is a list to choose from (OK picks a row); the others
    /// only scroll.
    pub fn is_list(self) -> bool {
        matches!(self, Self::Subtitles | Self::Audio | Self::Chapters)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    Power,
    /// "Keep this refresh rate?" after switching; reverts on its own.
    ConfirmMode,
    /// An app tile's options, after OK was held on it in All apps
    /// (decision 0023): Add to Home or Remove from Home, Cancel (`on_home`
    /// says which). On Home, holding OK picks the tile up instead, with no
    /// dialog (`from_home` is then never set by the shell).
    AppOptions {
        from_home: bool,
        on_home: bool,
    },
    /// The sleep timer's last minute (decision 0049): Keep watching or
    /// Sleep now; it sleeps on its own at zero.
    SleepSoon,
}

/// What was picked in an app tile's options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppChoice {
    /// Move it along Home's row.
    Move,
    /// Put it on Home, or take it off.
    ToggleHome,
}

/// Confirm dialog buttons. "Go back" is focused first: if the TV shows
/// nothing at the new rate, pressing OK blindly still gets the picture back.
pub const CONFIRM_KEEP: usize = 0;
pub const CONFIRM_REVERT: usize = 1;

/// The sleep timer's dialog buttons: keeping on, the safe choice, first.
pub const SLEEP_KEEP: usize = 0;
pub const SLEEP_NOW: usize = 1;

/// Power dialog buttons, safe choice first.
pub const POWER_SLEEP: usize = 0;
pub const POWER_RESTART: usize = 1;
pub const POWER_OFF: usize = 2;
/// The last button is Cancel.
pub const POWER_COUNT: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dialog {
    pub kind: DialogKind,
    pub focus: usize,
}

/// Sizes of the lists the focus moves through. Supplied by the shell,
/// since they depend on data (apps installed, what they publish, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counts {
    /// App tiles on Home, including the trailing "All apps" tile.
    pub home_apps: usize,
    pub all_apps: usize,
    /// Cards in each of Home's content rows.
    pub home_rows: Vec<usize>,
    /// Featured titles on Home (Watch is there only with one).
    pub featured: usize,
    /// Options of the quick settings' audio output list (`false` =
    /// unavailable), while it is open.
    pub quick_audio: Vec<bool>,
    /// Choices of the sleep timer's list.
    pub quick_timer: usize,
    /// Notifications in the history.
    pub notifications: usize,
    /// The player's buttons on screen, left to right.
    pub player_buttons: Vec<PlayerButton>,
    /// Rows of the player's open list panel (audio, subtitles, chapters).
    pub player_rows: usize,
    /// The viewer is moving the playhead (decision 0030): OK seeks there,
    /// Back leaves it.
    pub scrubbing: bool,
    /// The player's controls are up and Back hides them (a title still
    /// opening has none to hide: Back leaves it).
    pub player_controls: bool,
    /// The on-screen keyboard's current rows (they change with the page).
    pub keyboard: Vec<Vec<keyboard::Cap>>,
    /// It shows the symbols: Back goes to the letters first.
    pub keyboard_symbols: bool,
    /// Live TV plays (decision 0034): the channels zapped through, and the
    /// one on.
    pub live: Option<(usize, usize)>,
    /// Live TV can be paused: whether it is paused or behind live (None:
    /// it can't be).
    pub live_shift: Option<bool>,
}

/// Side effects requested by navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Focus moved; nothing else to do (UI sounds aren't implemented).
    Moved,
    /// Launch app `i` of All apps' list.
    LaunchApp(usize),
    /// Launch app `i` of Home's row.
    LaunchHome(usize),
    /// An option of an app tile's (decision 0023).
    AppOption(AppChoice),
    /// Moving a tile on Home: one place left (-1) or right (1).
    MoveApp(i32),
    /// Moving ends: the new place kept (OK), or the old one back (Back).
    MoveDone(bool),
    /// Down while moving: the tile goes back where it was and off Home
    /// (it stays in All apps).
    MoveRemove,
    /// An action for the app on screen.
    AppAction(Action),
    /// Open a URI with the app that handles it.
    OpenUri(&'static str),
    /// Left (-1) or Right (1) on Watch: the featured title before or after.
    FeaturedStep(i32),
    /// OK on Watch: open the featured title shown.
    Watch,
    /// OK on card `card` of Home's content row `row`.
    OpenCard {
        row: usize,
        card: usize,
    },
    /// Home: every app is left (and stopped).
    WentHome,
    /// OK on the Audio output tile: open its list of devices.
    QuickAudioOpen,
    /// Option `i` chosen in the quick settings' audio output list.
    QuickAudioChoose(usize),
    /// OK on the Sleep timer tile: open its list.
    QuickTimerOpen,
    /// Choice `i` of the sleep timer's list.
    QuickTimerChoose(usize),
    /// Answer to "Going to sleep in N s": sleep now (true), or keep
    /// watching (false: Back too, the timer is off).
    SleepSoon(bool),
    /// "Clear all" in the quick settings' notifications.
    ClearNotifications,
    /// Play if paused, pause if playing (OK, the Play/Pause key).
    PlayPause,
    /// The Play key: play (never pauses).
    Play,
    /// The Pause key: pause (never plays).
    Pause,
    /// Left or Right on the progress bar: move the playhead by this much
    /// (ms); the seek follows once the viewer stops (decision 0030).
    Seek(i64),
    /// OK while moving the playhead: seek there now.
    ScrubCommit,
    /// Back while moving the playhead: stay where it plays.
    ScrubCancel,
    StopPlayback,
    Sleep,
    Restart,
    Poweroff,
    /// The power button: sleep, power off or the power menu, as set.
    PowerButton,
    /// Show the player controls overlay.
    PlayerControls,
    /// Open this button's panel (the shell focuses the row in use,
    /// `open_player_panel`).
    PlayerPanel(PlayerButton),
    /// OK on row `i` of this button's list.
    PlayerPick(PlayerButton, usize),
    /// Live TV: the next channel (1) or the one before (-1).
    Zap(i32),
    /// Live TV: OK on channel `i` of the channel list.
    Tune(usize),
    Volume(i32),
    Mute,
    /// Answer to "Keep this refresh rate?" (Back and timeouts mean no).
    ConfirmMode(bool),
    /// OK on on-screen keyboard key (row, col).
    KeyPress(usize, usize),
    /// Back on the keyboard screen: leave without using the text.
    KeyboardCancel,
    /// Back on the on-screen keyboard's symbols: the letters again.
    KeyboardLetters,
    /// Back with the player's controls up: hide them, playing or paused.
    HideControls,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nav {
    pub screen: Screen,
    pub quick_open: bool,
    pub dialog: Option<Dialog>,
    pub home_zone: HomeZone,
    pub home_top: usize,
    pub home_app: usize,
    /// The focused app tile is being moved along Home's row.
    pub home_moving: bool,
    /// Focused card in Home's content rows: (row, card).
    pub home_card: (usize, usize),
    /// Focused tile in the All apps grid.
    pub all_apps: usize,
    pub quick: usize,
    /// The audio output list is open in quick settings, with this option
    /// focused.
    pub quick_audio: Option<usize>,
    /// The sleep timer's list is open in quick settings, with this choice
    /// focused.
    pub quick_timer: Option<usize>,
    /// Focus is in the quick settings' notifications: 0 = "Clear all",
    /// i + 1 = notification i (newest first).
    pub quick_notif: Option<usize>,
    /// Focus is on this player button; None: on the progress bar (Left
    /// and Right seek, OK plays or pauses).
    pub player_button: Option<PlayerButton>,
    /// The focused button's panel is open.
    pub player_panel: bool,
    /// In that panel: the focused row (lists) or the scroll step.
    pub player_row: usize,
    /// Live TV: the channel list is open over the picture, on this row.
    pub live_guide: Option<usize>,
    /// Focused on-screen keyboard key (row, col).
    pub keyboard_focus: (usize, usize),
    /// Screens to return to: Back out of an app, the player or the
    /// keyboard. One `App` here (and on screen) per app on the stack.
    back_stack: Vec<Screen>,
    /// The first setup is on screen (decision 0045): Home, Menu and a held
    /// Home do nothing until it is done.
    pub setup: bool,
}

impl Default for Nav {
    fn default() -> Self {
        Self::new()
    }
}

impl Nav {
    pub fn new() -> Self {
        Self {
            screen: Screen::Splash,
            quick_open: false,
            dialog: None,
            home_zone: HomeZone::Apps,
            home_top: TOP_QUICK,
            home_app: 0,
            home_moving: false,
            home_card: (0, 0),
            all_apps: 0,
            quick: QS_NETWORK,
            quick_audio: None,
            quick_timer: None,
            quick_notif: None,
            player_button: None,
            player_panel: false,
            player_row: 0,
            live_guide: None,
            keyboard_focus: (1, 0),
            back_stack: Vec::new(),
            setup: false,
        }
    }

    /// Boot animation finished.
    pub fn splash_done(&mut self) {
        if self.screen == Screen::Splash {
            self.screen = Screen::Home;
        }
    }

    fn go(&mut self, to: Screen) {
        if self.screen != to {
            self.back_stack.push(self.screen);
            self.screen = to;
        }
    }

    fn go_back(&mut self) {
        self.screen = self.back_stack.pop().unwrap_or(Screen::Home);
    }

    /// Home key: back to Home with focus on the apps row, from anywhere.
    pub fn go_home(&mut self) {
        self.back_stack.clear();
        self.quick_open = false;
        self.dialog = None;
        self.screen = Screen::Home;
        self.home_zone = HomeZone::Apps;
        self.home_moving = false;
    }

    pub fn open_all_apps(&mut self) {
        self.quick_open = false;
        self.all_apps = 0;
        self.go(Screen::AllApps);
    }

    /// An app comes on screen, over what was there (another app too).
    pub fn open_app(&mut self) {
        self.quick_open = false;
        self.back_stack.push(self.screen);
        self.screen = Screen::App;
    }

    /// The app on screen is gone: back to what was under it.
    pub fn close_app(&mut self) {
        if self.screen == Screen::App {
            self.go_back();
        }
    }

    /// How many apps are on the stack (on screen or under it).
    pub fn apps_open(&self) -> usize {
        self.back_stack
            .iter()
            .chain(std::iter::once(&self.screen))
            .filter(|s| **s == Screen::App)
            .count()
    }

    /// Back to the `n`th app on the stack (0: the first opened), dropping
    /// whatever was opened over it.
    pub fn back_to_app(&mut self, n: usize) {
        let mut seen = 0;
        let mut all = std::mem::take(&mut self.back_stack);
        all.push(self.screen);
        for (i, s) in all.iter().enumerate() {
            if *s == Screen::App {
                if seen == n {
                    all.truncate(i + 1);
                    break;
                }
                seen += 1;
            }
        }
        self.screen = all.pop().unwrap_or(Screen::Home);
        self.back_stack = all;
    }

    /// Open the keyboard screen with focus on the first letter.
    pub fn open_keyboard(&mut self) {
        self.keyboard_focus = (1, 0);
        self.go(Screen::Keyboard);
    }

    /// Leave the keyboard screen (text submitted or cancelled).
    pub fn close_keyboard(&mut self) {
        if self.screen == Screen::Keyboard {
            self.go_back();
        }
    }

    /// Open a player button's panel, on `row`.
    pub fn open_player_panel(&mut self, button: PlayerButton, row: usize) {
        self.player_button = Some(button);
        self.player_panel = true;
        self.player_row = row;
    }

    /// Back to the button the panel belongs to.
    pub fn close_player_panel(&mut self) {
        self.player_panel = false;
        self.player_row = 0;
    }

    pub fn open_player(&mut self) {
        self.quick_open = false;
        self.player_button = None;
        self.live_guide = None;
        self.close_player_panel();
        self.go(Screen::Player);
    }

    pub fn leave_player(&mut self) {
        self.live_guide = None;
        if self.screen == Screen::Player {
            self.go_back();
        }
    }

    /// Open quick settings with focus on the first tile.
    pub fn open_quick(&mut self) {
        self.quick_open = true;
        self.quick = QS_NETWORK;
        self.quick_audio = None;
        self.quick_timer = None;
        self.quick_notif = None;
    }

    /// Home held (decision 0025): quick settings over whatever is on
    /// screen, the player and apps included. A dialog closes, a tile being
    /// moved goes back to its place.
    pub fn home_held(&mut self) -> Vec<Effect> {
        if self.screen == Screen::Splash || self.setup {
            return vec![];
        }
        self.dialog = None;
        let moving = std::mem::take(&mut self.home_moving);
        self.open_quick();
        vec![if moving {
            Effect::MoveDone(false)
        } else {
            Effect::Moved
        }]
    }

    /// Open the audio output list in quick settings, focus on `focus`.
    pub fn open_quick_audio(&mut self, focus: usize) {
        self.quick_audio = Some(focus);
    }

    /// Open the sleep timer's list in quick settings, focus on `focus`.
    pub fn open_quick_timer(&mut self, focus: usize) {
        self.quick_timer = Some(focus);
    }

    /// "Going to sleep in N s", focus on Keep watching. Over whatever is
    /// on screen; quick settings close.
    pub fn open_sleep_soon(&mut self) {
        self.quick_open = false;
        self.dialog = Some(Dialog {
            kind: DialogKind::SleepSoon,
            focus: SLEEP_KEEP,
        });
    }

    pub fn open_power_dialog(&mut self) {
        self.dialog = Some(Dialog {
            kind: DialogKind::Power,
            focus: POWER_SLEEP,
        });
    }

    /// Keep focus valid after list sizes change (e.g. a network disappears).
    pub fn clamp(&mut self, c: &Counts) {
        let clamp = |i: &mut usize, len: usize| *i = (*i).min(len.saturating_sub(1));
        // A button that went (the title changed): back to the progress bar.
        if self
            .player_button
            .is_some_and(|b| !c.player_buttons.contains(&b))
        {
            self.player_button = None;
            self.close_player_panel();
        }
        if self.player_panel && self.player_button.is_some_and(PlayerButton::is_list) {
            clamp(&mut self.player_row, c.player_rows);
        }
        match c.live {
            Some((n, _)) if n > 0 => {
                if let Some(i) = self.live_guide.as_mut() {
                    clamp(i, n);
                }
            }
            _ => self.live_guide = None,
        }
        clamp(&mut self.home_app, c.home_apps);
        clamp(&mut self.all_apps, c.all_apps);
        if c.featured == 0 && self.home_zone == HomeZone::Featured {
            self.home_zone = HomeZone::Apps;
        }
        let rows = c.home_rows.len();
        if rows == 0 {
            self.home_card = (0, 0);
            if self.home_zone == HomeZone::Rows {
                self.home_zone = HomeZone::Apps;
            }
        } else {
            let row = self.home_card.0.min(rows - 1);
            self.home_card = (
                row,
                self.home_card.1.min(c.home_rows[row].saturating_sub(1)),
            );
        }
    }

    pub fn handle(&mut self, action: Action, c: &Counts) -> Vec<Effect> {
        // Global keys first.
        match action {
            // Setup stays until it is done: no Home, no quick settings.
            Action::Home | Action::Menu if self.setup => return vec![],
            Action::Home => {
                // Leaving the player stops what plays, as Back does; the
                // apps are left too.
                let playing = self.screen == Screen::Player;
                self.go_home();
                return if playing {
                    vec![Effect::StopPlayback, Effect::WentHome]
                } else {
                    vec![Effect::WentHome]
                };
            }
            Action::VolumeUp => return vec![Effect::Volume(1)],
            Action::VolumeDown => return vec![Effect::Volume(-1)],
            Action::Mute => return vec![Effect::Mute],
            // What it does is the viewer's setting (power_button).
            Action::Power => return vec![Effect::PowerButton],
            _ => {}
        }
        if self.screen == Screen::Splash {
            return vec![];
        }
        if let Some(d) = self.dialog {
            return self.handle_dialog(d, action);
        }
        if self.home_moving && self.screen == Screen::Home {
            return self.handle_moving(action, c);
        }
        if self.quick_open {
            return self.handle_quick(action, c);
        }
        // Menu opens quick settings over any screen except the player,
        // where it goes to the player's buttons instead.
        if action == Action::Menu && self.screen != Screen::Player {
            self.open_quick();
            return vec![Effect::Moved];
        }
        match self.screen {
            Screen::Splash => vec![],
            Screen::Home => self.handle_home(action, c),
            Screen::AllApps => self.handle_all_apps(action, c),
            Screen::App => vec![Effect::AppAction(action)],
            Screen::Player => self.handle_player(action, c),
            Screen::Keyboard => self.handle_keyboard(action, c),
        }
    }
}
