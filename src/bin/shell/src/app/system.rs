//! What the system does whatever app is open: news about devices and
//! networks (toasts), the audio output list of Quick settings, trying a
//! new resolution or refresh rate with "Keep this?", and the system API
//! system apps use (decision 0022).

use super::*;
use matte_ipc::app::{
    DisplayInfo, InputDeviceInfo, PowerAction, SystemEvent, SystemRequest, WireMode,
};
use matte_settings::{batteries, outputs};

/// One output in Quick settings' list.
#[derive(Debug, Clone)]
pub(super) struct AudioOption {
    pub(super) label: String,
    /// Why it can't be chosen; shown instead of the description.
    pub(super) unavailable: Option<String>,
    /// `None`: Auto; else an index in `outputs::device_list`.
    pub(super) device: Option<usize>,
}

pub(super) struct AudioPage {
    pub(super) options: Vec<AudioOption>,
    /// The option in effect.
    pub(super) current: usize,
}

impl AudioPage {
    pub(super) fn enabled(&self) -> Vec<bool> {
        self.options
            .iter()
            .map(|o| o.unavailable.is_none())
            .collect()
    }

    pub(super) fn rows(&self) -> Vec<ChoiceRow> {
        self.options
            .iter()
            .enumerate()
            .map(|(i, o)| ChoiceRow {
                label: o.label.as_str().into(),
                description: o.unavailable.as_deref().unwrap_or("").into(),
                available: o.unavailable.is_none(),
                selected: i == self.current,
            })
            .collect()
    }
}

fn battery_icon(kind: BtDeviceKind) -> &'static str {
    match kind {
        BtDeviceKind::Controller => "gamepad",
        BtDeviceKind::Headphones => "headphones",
        BtDeviceKind::Speaker => "volume",
        BtDeviceKind::Keyboard => "keyboard",
        BtDeviceKind::Mouse => "mouse",
        BtDeviceKind::Remote => "remote",
        _ => "battery",
    }
}

/// A resolution or refresh-rate change waiting for "Keep".
#[derive(Debug, Clone)]
pub(super) struct ModeConfirm {
    pub(super) previous: Mode,
    pub(super) new_mode: Mode,
    /// Settings to save if kept (None = Auto): resolution, refresh rate.
    pub(super) new_size: Option<(u32, u32)>,
    pub(super) new_hz: Option<f64>,
    pub(super) deadline: Instant,
    /// The app that asked, to tell it how it went.
    pub(super) app: Option<u64>,
}

/// How long "Keep this refresh rate?" waits before going back.
pub(super) const MODE_CONFIRM_SECS: u64 = 15;

/// A mode change in words: the rate alone when only it changes ("50 Hz"),
/// else the whole mode ("2160p 60 Hz").
pub(super) fn mode_change_label(from: Mode, to: Mode) -> String {
    if from.size() == to.size() {
        to.rate_label()
    } else {
        to.label()
    }
}

pub(super) fn wire(m: Mode) -> WireMode {
    WireMode {
        width: m.width,
        height: m.height,
        refresh: m.refresh,
    }
}

impl Shell {
    // ------------------------------------------------------ audio list ----

    /// Quick settings' audio outputs: Auto, then every device known.
    pub(super) fn audio_page(&self) -> AudioPage {
        let s = self.store.get();
        let list = outputs::device_list(s, self.audio.as_ref());
        // What Auto picks: audiod's choice when no device is preferred.
        let latest = self.audio.as_ref().and_then(|a| {
            if s.audio_output.is_none() {
                a.active.clone()
            } else {
                None
            }
        });
        let auto_name = latest.and_then(|id| list.iter().find(|d| d.0 == id).map(|d| d.1.clone()));
        let mut options = vec![AudioOption {
            label: match auto_name {
                Some(n) => format!("Auto · {n}"),
                None => "Auto".into(),
            },
            unavailable: None,
            device: None,
        }];
        for (i, (id, name, out)) in list.iter().enumerate() {
            // A Bluetooth device that isn't connected can still be chosen:
            // choosing it connects it.
            // Only why one can't be chosen is said here.
            let unavailable = match (out, outputs::bt_connectable(s, self.bt.as_ref(), id)) {
                (Some(_), _) | (None, Some(Ok(()))) => None,
                (None, Some(Err(why))) => Some(why),
                (None, None) => Some("Not connected. Plug it in to choose it.".to_string()),
            };
            options.push(AudioOption {
                label: name.clone(),
                unavailable,
                device: Some(i),
            });
        }
        let current = s
            .audio_output
            .as_ref()
            .and_then(|p| list.iter().position(|d| &d.0 == p))
            .map_or(0, |i| i + 1);
        AudioPage { options, current }
    }

    /// Make device `index` of the device list the audio output (`None`:
    /// Auto). A Bluetooth device that isn't connected is connected too:
    /// sound goes to it as soon as it is.
    pub(super) fn set_audio_output(&mut self, index: Option<usize>) -> std::io::Result<()> {
        let s = self.store.get();
        let list = outputs::device_list(s, self.audio.as_ref());
        // (id, name, connected)
        let dev = index.and_then(|i| {
            list.get(i)
                .map(|d| (d.0.clone(), d.1.clone(), d.2.is_some()))
        });
        if let Some((id, name, false)) = &dev {
            if let (Some(Ok(())), Some(address)) = (
                outputs::bt_connectable(s, self.bt.as_ref(), id),
                outputs::bt_address(id),
            ) {
                let address = address.to_string();
                self.bt_request(BtRequest::Connect { address });
                self.flash(format!("Connecting to {name}…"), 1);
            }
        }
        let id = dev.map(|d| d.0);
        self.store.update(move |s| s.audio_output = id.clone())
    }

    /// A request to btd; only a refusal comes back here.
    pub(super) fn bt_request(&self, req: BtRequest) {
        self.request("btd", req, move |r| match r {
            Ok(BtResponse::Error { message }) => Some((message, 2)),
            Err(e) => {
                log::warn!("btd unreachable: {e}");
                Some((
                    "The Bluetooth service isn't responding. Try again.".to_string(),
                    2,
                ))
            }
            _ => None,
        });
    }

    // ------------------------------------------------------------ news ----

    /// New status from netd: say when a link becomes usable, and what
    /// failed.
    pub(super) fn net_changed(&mut self, n: Option<NetStatus>) {
        let connected = |s: &Option<NetStatus>, name: &str| {
            s.as_ref().is_some_and(|n| {
                n.interfaces
                    .iter()
                    .any(|i| i.name == name && i.state == LinkState::Connected)
            })
        };
        if let Some(new) = &n {
            for i in &new.interfaces {
                if i.state == LinkState::Connected
                    && self.net.is_some()
                    && !connected(&self.net, &i.name)
                {
                    let what = match (&i.kind, new.wifi.as_ref().map(|w| &w.state)) {
                        (LinkKind::Wifi, Some(WifiState::Connected { ssid })) => ssid.clone(),
                        (LinkKind::Wifi, _) => "Wi-Fi".into(),
                        _ => "Ethernet".into(),
                    };
                    self.flash(format!("Connected to {what}"), 0);
                }
            }
            // A failed attempt netd hasn't shown before.
            if let Some(e) = new.wifi.as_ref().and_then(|w| w.last_error.as_ref()) {
                if e.seq > self.wifi_error_seq {
                    self.wifi_error_seq = e.seq;
                    self.toast(format!("{}: {}", e.ssid, e.message), 2);
                }
            }
        }
        // The kill switch cut the internet off: said once, also over a film.
        let cut = |s: &Option<NetStatus>| {
            s.as_ref().and_then(|n| n.vpn.as_ref()).is_some_and(|v| {
                v.blocked == VpnBlocked::Internet && matches!(v.state, VpnState::Failed { .. })
            })
        };
        if cut(&n) && !cut(&self.net) {
            self.toast(
                "The VPN isn't connected: its kill switch blocks the internet",
                2,
            );
        }
        self.net = n;
    }

    /// New status from btd: say what connected, what failed, and what code
    /// to type.
    pub(super) fn bt_changed(&mut self, new: Option<BtStatus>) {
        let mut toasts = Vec::new();
        if let (Some(old), Some(new)) = (&self.bt, &new) {
            for d in new.devices.iter().filter(|d| d.paired) {
                let was = old.devices.iter().find(|o| o.address == d.address);
                match (was.map(|o| o.connected), d.connected) {
                    // Kept: a device dropping out is worth finding later.
                    (Some(false) | None, true) => {
                        toasts.push((format!("{} connected", d.name), 0, false))
                    }
                    (Some(true), false) => {
                        toasts.push((format!("{} disconnected", d.name), 1, true))
                    }
                    _ => {}
                }
            }
            if let Some(p) = &new.prompt {
                if old.prompt.as_ref() != Some(p) {
                    toasts.push((
                        format!("Type {} on {}, then press Enter", p.code, p.name),
                        1,
                        false,
                    ));
                }
            }
        }
        for (text, tone, keep) in toasts {
            if keep {
                self.toast(text, tone);
            } else {
                self.flash(text, tone);
            }
        }
        if let Some(e) = new.as_ref().and_then(|b| b.last_error.as_ref()) {
            if e.seq > self.bt_error_seq {
                // The first status after (re)connecting to btd: an old
                // failure, already shown or not worth showing now.
                if self.bt.is_some() {
                    self.toast(format!("{}: {}", e.name, e.message), 2);
                }
                self.bt_error_seq = e.seq;
            }
        }
        let first = self.bt.is_none();
        self.bt = new;
        self.batteries_changed(first);
    }

    /// The connected devices that may have a battery, the emptiest first.
    fn all_batteries(&self) -> Vec<Battery> {
        batteries::merged(
            self.bt.as_ref(),
            self.batteries.as_deref().unwrap_or_default(),
        )
    }

    /// New levels from devd or btd: say the one of a device that just
    /// connected, and which should be charged. `first`: the service's
    /// first word, about devices that were already there.
    pub(super) fn batteries_changed(&mut self, first: bool) {
        let news = self.battery_watch.update(&self.all_batteries(), first);
        let warns = news
            .iter()
            .any(|n| matches!(n, batteries::News::Warning(_)));
        // One toast shows at a time: the emptiest last, and a level never
        // over a warning.
        for n in news.into_iter().rev() {
            match n {
                batteries::News::Level(text) if !warns => self.flash(text, 1),
                batteries::News::Level(_) => {}
                batteries::News::Warning(text) => {
                    log::info!("battery warning: {text}");
                    self.toast(text, 2)
                }
            }
        }
    }

    /// The emptiest device that isn't charging, by Home's clock, if it is low.
    pub(super) fn sync_low_battery(&self, ui: &AppWindow) {
        let low = self.all_batteries().into_iter().find(batteries::is_low);
        let (picture, level) = match low.as_ref().and_then(|b| Some((b.kind, b.level?))) {
            Some((kind, level)) => (icon(battery_icon(kind), ui), level.label().into()),
            None => Default::default(),
        };
        ui.set_battery_low_icon(picture);
        ui.set_battery_low_level(level);
    }

    /// New audio status: remember devices seen for the first time (they
    /// keep their settings while unplugged) and say when sound moves to
    /// another device.
    pub(super) fn audio_changed(&mut self, a: Option<AudioStatus>) {
        let before = self.audio.as_ref().and_then(|a| a.active.clone());
        self.audio = a;
        let Some(st) = self.audio.clone() else { return };
        let fresh: Vec<(String, String)> = st
            .outputs
            .iter()
            .filter(|o| {
                self.store
                    .get()
                    .audio_devices
                    .get(&o.id)
                    .is_none_or(|d| d.name != o.name)
            })
            .map(|o| (o.id.clone(), o.name.clone()))
            .collect();
        if !fresh.is_empty() {
            let r = self.store.update(move |s| {
                for (id, name) in &fresh {
                    let d = s.new_audio_device(name);
                    s.audio_devices.entry(id.clone()).or_insert(d).name = name.clone();
                }
            });
            if let Err(e) = r {
                log::warn!("couldn't remember audio devices: {e}");
            }
        }
        if before.is_some() && st.active != before {
            if let Some(o) = st
                .active
                .as_ref()
                .and_then(|id| st.outputs.iter().find(|o| &o.id == id))
            {
                let name = self.store.get().audio_name(&o.id, &o.name);
                self.flash(format!("Sound on {name}"), 0);
            }
        }
    }

    /// devd's drives: say which came and went (not those already there at
    /// boot).
    pub(super) fn volumes_changed(&mut self, volumes: Vec<Volume>) {
        let name = |v: &Volume| match &v.label {
            Some(l) => l.clone(),
            None if v.optical => "A disc".into(),
            None => "A drive".into(),
        };
        if let Some(old) = &self.volumes {
            // One stick can carry several partitions: one toast for all.
            let names = |v: Vec<String>| match v.len() {
                1 => v[0].clone(),
                _ => format!("{} and {}", v[..v.len() - 1].join(", "), v[v.len() - 1]),
            };
            let added: Vec<&Volume> = volumes
                .iter()
                .filter(|v| !old.iter().any(|o| o.id == v.id))
                .collect();
            let (ejected, removed): (Vec<&Volume>, Vec<&Volume>) = old
                .iter()
                .filter(|o| !volumes.iter().any(|v| v.id == o.id))
                .partition(|v| v.optical);
            let removed: Vec<String> = removed.into_iter().map(name).collect();
            let ejected: Vec<String> = ejected.into_iter().map(name).collect();
            let (ok, bad): (Vec<&Volume>, Vec<&Volume>) = added
                .into_iter()
                .partition(|v| v.state != VolumeState::Unsupported);
            // A disc is inserted, a drive connected.
            let (discs, ok): (Vec<&Volume>, Vec<&Volume>) = ok.into_iter().partition(|v| v.optical);
            if !discs.is_empty() {
                self.flash(
                    format!(
                        "{} inserted",
                        names(discs.iter().map(|v| name(v)).collect())
                    ),
                    0,
                );
            }
            if !removed.is_empty() {
                let verb = if removed.len() == 1 { "was" } else { "were" };
                self.flash(format!("{} {verb} removed", names(removed)), 1);
            }
            if !ejected.is_empty() {
                let verb = if ejected.len() == 1 { "was" } else { "were" };
                self.flash(format!("{} {verb} ejected", names(ejected)), 1);
            }
            if let Some(v) = bad.first() {
                let what = if v.optical { "discs" } else { "drives" };
                self.toast(
                    format!("{}: {} {what} aren't supported", name(v), v.format),
                    2,
                );
            }
            if !ok.is_empty() {
                self.flash(
                    format!("{} connected", names(ok.iter().map(|v| name(v)).collect())),
                    0,
                );
            }
        }
        self.volumes = Some(volumes);
    }

    // ------------------------------------------------------- the mode ----

    /// The rate Auto gives at `size`: Auto's own at its resolution, else
    /// the TV's rate closest to it.
    fn auto_at(d: &DisplayState, size: (u32, u32)) -> Option<Mode> {
        if size == d.auto_mode.size() {
            Some(d.auto_mode)
        } else {
            matte_display::modes::closest_rate(&d.offered, size, d.auto_mode.refresh)
        }
    }

    /// The TV's mode for a resolution and refresh rate setting (`None`:
    /// Auto), as Settings > Display offers them.
    fn mode_for(&self, size: Option<(u32, u32)>, hz: Option<f64>) -> Option<Mode> {
        let d = self.display()?;
        let size = size.unwrap_or_else(|| d.auto_mode.size());
        let rates = matte_display::modes::rates_at(&d.offered, size);
        match hz.and_then(|hz| matte_display::modes::find_refresh(&rates, hz)) {
            Some(m) => Some(m),
            None => Self::auto_at(&d, size),
        }
    }

    /// Try a resolution and refresh rate (asked by `app`) and ask the
    /// viewer to keep it.
    pub(super) fn pick_mode(
        &mut self,
        size: Option<(u32, u32)>,
        hz: Option<f64>,
        app: Option<u64>,
    ) {
        let (Some(previous), Some(mode)) =
            (self.display().map(|d| d.ui_mode), self.mode_for(size, hz))
        else {
            log::warn!("display: no mode for {size:?} at {hz:?} Hz");
            return self.mode_result(app, false, "No display is owned here".into());
        };
        if mode == previous {
            // Same signal (e.g. Auto is 60 Hz and 60 Hz was picked): nothing
            // to confirm, just remember the choice.
            let saved = self.store.update(move |s| {
                s.ui_resolution = size;
                s.ui_refresh_hz = hz;
            });
            if let Err(e) = saved {
                self.save_failed(e);
            }
            return self.mode_result(app, true, String::new());
        }
        // Playback may have left the output at a content rate.
        self.revert_mode_at = None;
        self.mode_switched = false;
        match self.set_ui_mode(mode) {
            Ok(()) => {
                log::info!(
                    "display: trying {} (was {})",
                    mode.label(),
                    previous.label()
                );
                self.mode_confirm = Some(ModeConfirm {
                    previous,
                    new_mode: mode,
                    new_size: size,
                    new_hz: hz,
                    deadline: Instant::now() + Duration::from_secs(MODE_CONFIRM_SECS),
                    app,
                });
                self.nav.dialog = Some(Dialog {
                    kind: DialogKind::ConfirmMode,
                    focus: CONFIRM_REVERT,
                });
            }
            Err(e) => {
                log::warn!("display: can't switch to {}: {e}", mode.label());
                let text = format!(
                    "The TV couldn't switch to {}",
                    mode_change_label(previous, mode)
                );
                self.toast(text.clone(), 2);
                self.mode_result(app, false, text);
            }
        }
    }

    /// The viewer's answer to "Keep this?".
    pub(super) fn confirm_mode(&mut self, keep: bool) {
        if !keep {
            return self.mode_revert("not kept");
        }
        let Some(c) = self.mode_confirm.take() else {
            return;
        };
        let (size, hz) = (c.new_size, c.new_hz);
        let saved = self.store.update(move |s| {
            s.ui_resolution = size;
            s.ui_refresh_hz = hz;
        });
        let text = format!("Now {}", mode_change_label(c.previous, c.new_mode));
        match saved {
            Ok(()) => self.flash(text.clone(), 0),
            Err(e) => self.save_failed(e),
        }
        self.mode_result(c.app, true, text);
    }

    /// Go back to the mode from before the pending change.
    pub(super) fn mode_revert(&mut self, why: &str) {
        let Some(c) = self.mode_confirm.take() else {
            return;
        };
        if self
            .nav
            .dialog
            .is_some_and(|d| d.kind == DialogKind::ConfirmMode)
        {
            self.nav.dialog = None;
        }
        let text = match self.set_ui_mode(c.previous) {
            Ok(()) => {
                log::info!("display: back to {} ({why})", c.previous.label());
                let t = format!("Back to {}", mode_change_label(c.new_mode, c.previous));
                self.toast(t.clone(), 1);
                t
            }
            Err(e) => {
                log::warn!(
                    "display: can't go back to {} ({why}): {e}",
                    c.previous.label()
                );
                let t = format!(
                    "Couldn't go back to {}",
                    mode_change_label(c.new_mode, c.previous)
                );
                self.toast(t.clone(), 2);
                t
            }
        };
        self.mode_result(c.app, false, text);
    }

    fn mode_result(&mut self, app: Option<u64>, kept: bool, message: String) {
        if let Some(r) = app.and_then(|g| self.running(g)) {
            r.send(&AppEvent::System(SystemEvent::ModeResult { kept, message }));
        }
        self.system_news();
    }

    /// Why HDR can't work on this output, if it can't.
    pub(super) fn hdr_unavailable(&self) -> Option<String> {
        let d = self.display()?;
        let caps = matte_display::caps::Caps {
            offered: &d.offered,
            ui_mode: d.ui_mode,
            hdr_pq: d.hdr_pq,
            hdr_hlg: d.hdr_hlg,
            hdr_metadata: d.hdr_metadata,
            driver: &d.driver,
            max_bpc: d.max_bpc,
            tv_vrr: d.tv_vrr,
            vrr_capable: d.vrr_capable,
        };
        matte_display::caps::hdr_unavailable(&caps)
    }

    // ------------------------------------------------------ system API ----

    pub(super) fn display_info(&self) -> Option<DisplayInfo> {
        let d = self.display()?;
        Some(DisplayInfo {
            connector: d.connector.clone(),
            tv_name: d.tv_name.clone(),
            mode: wire(d.mode),
            ui_mode: wire(d.ui_mode),
            auto_mode: wire(d.auto_mode),
            offered: d.offered.iter().copied().map(wire).collect(),
            native: d.native,
            hdr_pq: d.hdr_pq,
            hdr_hlg: d.hdr_hlg,
            tv_vrr: d.tv_vrr,
            vrr_capable: d.vrr_capable,
            edid: d.edid.as_ref().map(|e| e.raw.clone()),
            driver: d.driver.clone(),
            max_bpc: d.max_bpc,
            hdr_metadata: d.hdr_metadata,
            video_planes: d.video_planes,
            ui_renderer: d.ui_renderer.clone(),
        })
    }

    pub(super) fn input_devices_info(&self) -> Option<Vec<InputDeviceInfo>> {
        use matte_input::{Bus, DeviceKind};
        self.input_devices.as_ref().map(|list| {
            list.iter()
                .map(|d| InputDeviceInfo {
                    key: d.key.clone(),
                    name: d.name.clone(),
                    kind: match d.kind {
                        DeviceKind::Keyboard => "keyboard",
                        DeviceKind::Gamepad => "gamepad",
                        DeviceKind::Remote => "remote",
                    }
                    .into(),
                    bus: match d.bus {
                        Bus::Usb => "usb",
                        Bus::Bluetooth => "bluetooth",
                        Bus::BuiltIn => "built-in",
                        Bus::Virtual => "virtual",
                        Bus::Other => "other",
                    }
                    .into(),
                })
                .collect()
        })
    }

    /// System apps that subscribed get the display, the input devices and
    /// the apps again at the next sync, whatever changed.
    pub(super) fn system_news(&mut self) {
        self.apps.news = None;
    }

    /// Send the system news to the apps that subscribed, if it changed
    /// since they last got it (called on every sync).
    pub(super) fn send_system_news(&mut self) {
        if !self.apps.running.iter().any(|r| r.system_events) {
            return;
        }
        let news = (
            self.display_info(),
            self.input_devices_info(),
            self.app_infos(),
            self.live_news(),
        );
        if self.apps.news.as_ref() == Some(&news) {
            return;
        }
        // What changed only (a guide published many times over doesn't
        // send the apps list each time).
        let old = self.apps.news.take();
        let mut events = Vec::new();
        if old.as_ref().is_none_or(|o| o.0 != news.0) {
            events.push(SystemEvent::Display {
                display: news.0.clone(),
            });
        }
        if old.as_ref().is_none_or(|o| o.1 != news.1) {
            events.push(SystemEvent::InputDevices {
                devices: news.1.clone(),
            });
        }
        if old.as_ref().is_none_or(|o| o.2 != news.2) {
            events.push(SystemEvent::Apps {
                apps: news.2.clone(),
            });
        }
        if old.as_ref().is_none_or(|o| o.3 != news.3) {
            events.push(SystemEvent::LiveTv {
                revision: news.3 .0,
                refreshing: news.3 .1.clone(),
            });
        }
        self.send_news(&events);
        self.apps.news = Some(news);
    }

    /// The system's news as it is now.
    pub(super) fn system_news_events(&self) -> [SystemEvent; 4] {
        let (revision, refreshing) = self.live_news();
        [
            SystemEvent::Display {
                display: self.display_info(),
            },
            SystemEvent::InputDevices {
                devices: self.input_devices_info(),
            },
            SystemEvent::Apps {
                apps: self.app_infos(),
            },
            SystemEvent::LiveTv {
                revision,
                refreshing,
            },
        ]
    }

    fn send_news(&self, events: &[SystemEvent]) {
        for r in self.apps.running.iter().filter(|r| r.system_events) {
            for e in events {
                r.send(&AppEvent::System(e.clone()));
            }
        }
    }

    /// A system API request from the app of run `generation`.
    pub(super) fn system_request(&mut self, generation: u64, req: SystemRequest) {
        let Some(r) = self
            .apps
            .running
            .iter_mut()
            .find(|r| r.generation == generation)
        else {
            return;
        };
        let system = self.apps.registry.get(&r.id).is_some_and(|a| a.system());
        if !system {
            log::warn!(
                "apps: {} isn't a system app and used the system API: stopped",
                r.id
            );
            r.kill();
            return;
        }
        log::info!("apps: {} asks {req:?}", r.id);
        match req {
            SystemRequest::Subscribe => {
                r.system_events = true;
                self.system_news();
            }
            SystemRequest::SetUiMode {
                resolution,
                refresh_hz,
            } => self.pick_mode(resolution, refresh_hz, Some(generation)),
            SystemRequest::PowerMenu { focus } => {
                self.nav.dialog = Some(Dialog {
                    kind: DialogKind::Power,
                    focus: match focus {
                        PowerAction::Sleep => POWER_SLEEP,
                        PowerAction::Restart => POWER_RESTART,
                        PowerAction::PowerOff => POWER_OFF,
                    },
                });
            }
            SystemRequest::ReloadApps => self.apps_reload(),
            SystemRequest::OpenApp { id } => self.launch(&id, None),
            SystemRequest::Watch { channel, zap } => {
                let top = self
                    .apps
                    .running
                    .last()
                    .is_some_and(|t| t.generation == generation);
                if top {
                    self.watch(generation, channel, zap);
                } else {
                    log::info!("apps: asked to watch while not on screen; ignored");
                }
            }
            SystemRequest::SetFavourite { channel, favourite } => {
                match self.live.store.set_favourite(&channel, favourite) {
                    Ok(true) => self.live_changed(),
                    Ok(false) => {}
                    Err(e) => self.save_failed(e),
                }
            }
            SystemRequest::RefreshLive => self.refresh_live(),
            SystemRequest::Preview { channel, rect } => {
                let top = self
                    .apps
                    .running
                    .last()
                    .is_some_and(|t| t.generation == generation);
                if top {
                    self.preview_request(generation, channel, rect);
                }
            }
        }
    }
}
