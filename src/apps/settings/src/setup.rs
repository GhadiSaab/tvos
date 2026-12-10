//! The first setup (decision 0045): what a new box asks before Home, a
//! step at a time. Each step shows rows of the Settings pages themselves,
//! so every setting still lives in one place (decision 0019); OK on them
//! opens the same sub-pages and Choice screens. The shell opens Settings on
//! `settings:setup` and keeps Home away until `setup_version` is saved.

use crate::nav::*;
use crate::{icon, BtPage, SettingRow, Settings, SettingsWindow, SystemPage};
use matte_settings::SETUP_VERSION;

/// What opens setup.
pub const URI: &str = "settings:setup";

/// Setup's steps, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// What setup is, the devices that work already, and (optional)
    /// pairing a Bluetooth remote.
    Welcome,
    /// Only with a keyboard connected, before Network (its password).
    Keyboard,
    /// Wi-Fi or Ethernet; skippable: files and discs play without one.
    Network,
    TimeZone,
    /// The picture Auto chose, and whether waking the box takes the TV's
    /// input.
    Display,
    /// Where sound goes.
    Sound,
    /// What was chosen; then Home.
    Done,
}

impl Step {
    pub const ALL: [Step; 7] = [
        Step::Welcome,
        // Before Network: a Wi-Fi password is typed with that layout.
        Step::Keyboard,
        Step::Network,
        Step::TimeZone,
        Step::Display,
        Step::Sound,
        Step::Done,
    ];

    /// Its name in the list of steps.
    pub fn label(self) -> &'static str {
        match self {
            Step::Welcome => "Welcome",
            Step::Network => "Network",
            Step::TimeZone => "Time zone",
            Step::Keyboard => "Keyboard",
            Step::Display => "Display",
            Step::Sound => "Sound",
            Step::Done => "Done",
        }
    }

    /// Its title over its rows.
    pub fn title(self) -> &'static str {
        match self {
            Step::Welcome => "Welcome to Matte",
            Step::Network => "Connect to a network",
            Step::TimeZone => "Where are you?",
            Step::Keyboard => "Your keyboard",
            Step::Display => "Your TV",
            Step::Sound => "Your sound",
            Step::Done => "All set",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Step::Welcome => "remote",
            Step::Network => "wifi",
            Step::TimeZone => "info",
            Step::Keyboard => "keyboard",
            Step::Display => "tv",
            Step::Sound => "volume",
            Step::Done => "check-circle",
        }
    }

    /// The category whose sub-pages its rows open (Pair a new device, the
    /// Wi-Fi networks, the time zones...).
    pub fn category(self) -> usize {
        match self {
            Step::Welcome | Step::Keyboard => CAT_DEVICES,
            Step::Network => CAT_NETWORK,
            Step::TimeZone | Step::Done => CAT_SYSTEM,
            Step::Display => CAT_DISPLAY,
            Step::Sound => CAT_SOUND,
        }
    }
}

impl Settings {
    /// The steps this box goes through: Keyboard only with a keyboard
    /// connected (or the desktop window's), and always the one on screen.
    pub fn setup_steps(&self) -> Vec<Step> {
        let keyboard = match &self.input_devices {
            None => true,
            Some(list) => list
                .iter()
                .any(|d| d.kind == matte_input::DeviceKind::Keyboard),
        };
        Step::ALL
            .into_iter()
            .filter(|s| *s != Step::Keyboard || keyboard || self.setup == Some(*s))
            .collect()
    }

    /// Show step `step`, its own rows, focus on its first.
    pub fn setup_go(&mut self, step: Step) {
        log::info!("setup: step {}", step.label());
        self.setup = Some(step);
        self.audio_page = None;
        self.disabled_page = false;
        self.bt_page = None;
        self.system_pages.clear();
        self.app_page = None;
        self.choice = None;
        self.vpn.reset();
        self.nav.open_setup_step(step.category());
        // No time zone chosen yet: focus on the first region (after
        // Continue and UTC) rather than on Continue.
        if step == Step::TimeZone && self.store.get().time_zone.is_none() {
            self.nav.settings_row = 2;
        }
    }

    /// Continue: the next step, or, after the last, done.
    pub fn setup_next(&mut self) {
        let Some(now) = self.setup else { return };
        let steps = self.setup_steps();
        let i = steps.iter().position(|s| *s == now).unwrap_or(0);
        match steps.get(i + 1) {
            Some(next) => self.setup_go(*next),
            None => self.setup_finish(),
        }
    }

    /// Back on a step's own rows: the step before (none before the first).
    pub fn setup_back(&mut self) {
        let Some(now) = self.setup else { return };
        let steps = self.setup_steps();
        let i = steps.iter().position(|s| *s == now).unwrap_or(0);
        if i > 0 {
            self.setup_go(steps[i - 1]);
        }
    }

    /// The question's side of the screen: the step's icon, what the page
    /// is for (on a step's own page, its Continue row's description, taken
    /// off the row), and the progress.
    pub fn sync_setup(&self, ui: &SettingsWindow, step: Step, rows: &mut [SettingRow]) {
        let steps = self.setup_steps();
        let at = steps.iter().position(|s| *s == step).unwrap_or(0);
        ui.set_setup_steps(steps.len() as i32);
        ui.set_setup_step(at as i32);
        ui.set_setup_icon(icon(step.icon(), ui));
        let intro = if self.nav.sub_depth() == 0 {
            rows.first_mut()
                .map(|r| std::mem::take(&mut r.description).to_string())
                .unwrap_or_default()
        } else if self.bt_page == Some(BtPage::Pair) {
            "Put it in pairing mode, then OK.".into()
        } else if matches!(self.system_pages.last(), Some(SystemPage::Region(_))) {
            "The city whose time you keep.".into()
        } else {
            String::new()
        };
        ui.set_setup_intro(intro.into());
    }

    /// On Ethernet, Wi-Fi isn't needed: setup switches it off, once, before
    /// the Network step is passed, unless Wi-Fi is connected or the viewer
    /// used the switch. The switch stays on the Network step to turn it on.
    pub fn setup_wifi_check(&mut self) {
        let Some(step) = self.setup else { return };
        if self.setup_wifi_decided
            || !matches!(step, Step::Welcome | Step::Keyboard | Step::Network)
        {
            return;
        }
        let wifi_connected = self.net.as_ref().is_some_and(|n| {
            n.wifi
                .as_ref()
                .is_some_and(|w| matches!(w.state, matte_ipc::WifiState::Connected { .. }))
        });
        if self.connection().as_deref() != Some("Ethernet") || wifi_connected {
            return;
        }
        self.setup_wifi_decided = true;
        if !self.store.get().wifi_enabled {
            return;
        }
        log::info!("setup: on Ethernet, Wi-Fi off");
        if let Err(e) = self.store.update(|s| s.wifi_enabled = false) {
            self.save_failed(e);
        }
    }

    /// Setup is done: saved, so the shell shows Home once Settings closes.
    fn setup_finish(&mut self) {
        if let Err(e) = self.store.update(|s| s.setup_version = SETUP_VERSION) {
            return self.save_failed(e);
        }
        log::info!("setup: done");
        self.setup = None;
        self.nav.setup = false;
        self.app.close();
    }
}
