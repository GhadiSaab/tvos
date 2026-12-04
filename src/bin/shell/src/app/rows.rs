use super::*;

pub(super) const CATEGORIES: [(&str, &str); CAT_COUNT] = [
    ("Network & internet", "wifi"),
    ("Display", "monitor"),
    ("Sound", "volume"),
    ("Remotes & devices", "remote"),
    ("Accessibility", "accessibility"),
    ("System", "info"),
    ("Diagnostics", "activity"),
];

/// What OK on a settings row does.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum RowId {
    Info,
    /// Opens the Choice screen for this setting.
    Choice(ChoiceKind),
    ReduceMotion,
    /// The Wi-Fi switch.
    WifiEnabled,
    /// The Bluetooth switch.
    BtEnabled,
    TakeOverInput,
    Resolution,
    RefreshRate,
    /// Opens this device's settings page.
    AudioDevice(String),
    DevicePassthrough(String),
    DeviceForget,
    /// The open audio device's name: opens the keyboard.
    DeviceRename,
    WifiNetwork(String),
    WifiScan,
    /// A paired Bluetooth device (its address): opens its page.
    BtDevice(String),
    /// On the open device's page.
    BtAutoConnect,
    BtConnect,
    BtDisconnect,
    BtForget,
    /// A device found by the scan: pairs it.
    BtPair(String),
    BtScan,
    RestartService(String),
    Restart,
    Poweroff,
}

pub(super) fn surround_description(m: SurroundMode) -> &'static str {
    match m {
        SurroundMode::Auto => "Passes through the formats this device decodes and that are on below, decodes the rest.",
        SurroundMode::Pcm => "Decodes everything here and sends multichannel PCM. Never a bitstream.",
        SurroundMode::Stereo => "Decodes everything to two channels.",
    }
}

pub(super) fn tone_mapping_description(t: ToneMapping) -> &'static str {
    match t {
        ToneMapping::Natural => "HDR video as mastered in the shadows and mid-tones, highlights rolled off smoothly (BT.2390).",
        ToneMapping::Bright => "Lifts the whole HDR picture, for a bright room. Highlights are compressed more.",
        ToneMapping::Filmic => "A film-like curve for HDR video: deeper shadows, soft highlights.",
        ToneMapping::Reference => "HDR video exactly as mastered up to diffuse white; brighter highlights are clipped.",
    }
}

/// A PCM setting as it applies to a device: the saved value if the device
/// takes it, else Auto (0).
pub(super) fn pcm_effective(saved: u32, choices: &[u32]) -> u32 {
    if choices.contains(&saved) { saved } else { 0 }
}

pub(super) fn pcm_rate_label(r: u32) -> String {
    if r == 0 { "Auto".into() } else { crate::labels::rate(r) }
}

pub(super) fn pcm_bits_label(b: u32) -> String {
    if b == 0 { "Auto".into() } else { format!("{b}-bit") }
}

pub(super) fn pcm_channels_label(c: u32) -> String {
    if c == 0 { "Auto".into() } else { crate::labels::channels(c) }
}

pub(super) fn pcm_rate_description(r: u32) -> String {
    match r {
        0 => "The content's own rate where the device takes it, else 48 kHz.".into(),
        r => format!("Everything is resampled to {}.", crate::labels::rate(r)),
    }
}

pub(super) fn pcm_bits_description(b: u32) -> String {
    match b {
        0 => "24-bit for high-resolution and decoded surround sound, 16-bit for 16-bit content.".into(),
        16 => "Finer sound is dithered down to 16 bits.".into(),
        b => format!("Sent with {b} bits. 16-bit content is padded, without loss."),
    }
}

pub(super) fn delay_label(ms: i32) -> String {
    match ms {
        0 => "0 ms".into(),
        ms if ms > 0 => format!("+{ms} ms"),
        ms => format!("−{} ms", -ms),
    }
}

/// How a settings row looks and what OK does on it (ListRow's `kind`).
pub(super) mod kind {
    /// Opens something (a chevron).
    pub const NAV: i32 = 0;
    /// An on/off switch.
    pub const SWITCH: i32 = 1;
    /// A value, nothing to do.
    pub const INFO: i32 = 2;
    /// Does something (a chevron, no value).
    pub const ACTION: i32 = 3;
    /// A larger card with an icon (network interfaces).
    pub const CARD: i32 = 4;
}

/// Colour of a row's value (ListRow's `tone`).
pub(super) mod tone {
    pub const NORMAL: i32 = 0;
    pub const SUCCESS: i32 = 1;
    pub const WARNING: i32 = 2;
    pub const DANGER: i32 = 3;
}

/// A category's rows being built, each with what OK does on it.
#[derive(Default)]
pub(super) struct Rows {
    rows: Vec<SettingRow>,
    ids: Vec<RowId>,
}

impl Rows {
    /// A row OK acts on (`kind::NAV` unless changed).
    pub(super) fn push(&mut self, id: RowId, label: &str, value: impl Into<String>) -> &mut SettingRow {
        self.rows.push(SettingRow { label: label.into(), value: value.into().into(), kind: kind::NAV, ..Default::default() });
        self.ids.push(id);
        self.rows.last_mut().unwrap()
    }

    /// A row that only shows a value.
    pub(super) fn info(&mut self, label: &str, value: impl Into<String>) -> &mut SettingRow {
        let r = self.push(RowId::Info, label, value);
        r.kind = kind::INFO;
        r
    }

    pub(super) fn finish(self) -> (Vec<SettingRow>, Vec<RowId>) {
        (self.rows, self.ids)
    }
}

impl Shell {
    /// A paired device's page: its state, Auto connect, connect or
    /// disconnect, forget.
    pub(super) fn bt_device_rows(&self, address: &str) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let Some(d) = self.bt_device(address).filter(|d| d.paired) else {
            let r = rows.info("Not paired", "");
            r.description = "This device was forgotten. To use it again, pair it from the list.".into();
            return rows.finish();
        };
        let state = if d.busy {
            "Connecting…".to_string()
        } else if d.connected {
            match d.battery {
                Some(b) => format!("Connected · battery {b}%"),
                None => "Connected".into(),
            }
        } else {
            "Not connected".into()
        };
        let r = rows.info("Status", state);
        r.header = "DEVICE".into();
        r.tone = if d.connected { tone::SUCCESS } else { tone::NORMAL };
        r.description = format!("{} · {}", bt_kind_label(d.kind), d.address).into();

        let auto = !self.store.get().bt_auto_connect_off.contains(&d.address);
        let r = rows.push(RowId::BtAutoConnect, "Auto connect", "");
        r.kind = kind::SWITCH;
        r.on = auto;
        r.header = "CONNECTION".into();
        r.description = match (auto, d.audio) {
            (true, true) => "Connects by itself when it's on and in range. Sound moves to it when it does.",
            (true, false) => "Connects by itself when it's on and in range.",
            (false, _) => "Connects only when you choose Connect here.",
        }
        .into();
        if d.connected {
            let r = rows.push(RowId::BtDisconnect, "Disconnect", "");
            r.kind = kind::ACTION;
            r.description = if auto {
                "Stays paired. It connects again when it's switched on, or when you choose Connect."
            } else {
                "Stays paired. It connects again when you choose Connect."
            }
            .into();
        } else {
            let r = rows.push(RowId::BtConnect, "Connect", if d.busy { "Connecting…" } else { "" });
            r.kind = kind::ACTION;
            r.description = "Switch the device on first.".into();
        }
        let r = rows.push(RowId::BtForget, "Forget this device", "");
        r.kind = kind::ACTION;
        r.tone = tone::DANGER;
        r.description = "Removes the pairing. To use it again, pair it again from the list.".into();
        rows.finish()
    }

    /// Settings > Remotes & devices: Bluetooth first (pairing is what
    /// this page is opened for), then every input device read and its
    /// profile, then the keyboard layout, always last.
    pub(super) fn devices_rows(&self, ui: &AppWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let accessories = |rows: &mut Rows| self.input_rows(rows);
        let Some(bt) = &self.bt else {
            let r = rows.info("Bluetooth", "Service not running");
            r.header = "BLUETOOTH".into();
            r.tone = tone::DANGER;
            r.description = "btd isn't reachable, so Bluetooth devices can't be paired.".into();
            accessories(&mut rows);
            return rows.finish();
        };
        let Some(adapter) = &bt.adapter else {
            let r = rows.info("Bluetooth", "No adapter");
            r.header = "BLUETOOTH".into();
            r.description = "This box has no Bluetooth adapter that TV OS supports.".into();
            accessories(&mut rows);
            return rows.finish();
        };
        // The switch first; off, nothing else of Bluetooth.
        let want = self.store.get().bluetooth_enabled;
        let r = rows.push(RowId::BtEnabled, "Bluetooth", "");
        r.kind = kind::SWITCH;
        r.on = want;
        r.header = "BLUETOOTH".into();
        r.icon = icon("bluetooth", ui);
        let connected = bt.devices.iter().filter(|d| d.paired && d.connected).count();
        r.description = match (want, adapter.powered) {
            (true, false) => "Turning on…".to_string(),
            (false, true) => "Turning off…".into(),
            (false, false) => "Off. Paired devices are kept, but can't connect.".into(),
            (true, true) if connected == 1 => "On · 1 device connected".into(),
            (true, true) if connected > 1 => format!("On · {connected} devices connected"),
            (true, true) => "On".into(),
        }
        .into();
        if !(want && adapter.powered) {
            accessories(&mut rows);
            return rows.finish();
        }
        if let Some(p) = &bt.prompt {
            let r = rows.info(&format!("Type {} on {}", p.code, p.name), "");
            r.header = "PAIRING".into();
            r.tone = tone::SUCCESS;
            r.description = "Then press Enter on it to finish pairing.".into();
            r.icon = icon("keyboard", ui);
        }
        let device_icon = |d: &BtDevice| {
            icon(
                match d.kind {
                    BtDeviceKind::Controller => "gamepad",
                    BtDeviceKind::Headphones => "headphones",
                    BtDeviceKind::Speaker => "volume",
                    BtDeviceKind::Keyboard => "keyboard",
                    BtDeviceKind::Remote => "remote",
                    _ => "bluetooth",
                },
                ui,
            )
        };
        for (n, d) in bt.devices.iter().filter(|d| d.paired).enumerate() {
            let state = if d.busy {
                "Connecting…"
            } else if d.connected {
                "Connected"
            } else {
                "Not connected"
            };
            let value = match d.battery {
                Some(b) if d.connected => format!("{state} · {b}%"),
                _ => state.to_string(),
            };
            let r = rows.push(RowId::BtDevice(d.address.clone()), &d.name, value);
            r.tone = if d.connected { tone::SUCCESS } else { tone::NORMAL };
            r.icon = device_icon(d);
            r.description = bt_kind_label(d.kind).into();
            if n == 0 {
                r.header = "PAIRED DEVICES".into();
            }
        }
        let mut found = 0;
        for d in bt.devices.iter().filter(|d| !d.paired) {
            let r = rows.push(RowId::BtPair(d.address.clone()), &d.name, if d.busy { "Pairing…" } else { "" });
            r.icon = device_icon(d);
            r.description = match d.rssi {
                Some(dbm) => format!("{} · {}", bt_kind_label(d.kind), signal_label(dbm)),
                None => bt_kind_label(d.kind).into(),
            }
            .into();
            if found == 0 {
                r.header = "PAIR A NEW DEVICE".into();
            }
            found += 1;
        }
        let r = rows.push(RowId::BtScan, "Search for devices", if adapter.discovering { "Searching…" } else { "" });
        r.kind = kind::ACTION;
        r.icon = icon("search", ui);
        r.description = "Put the device in pairing mode first: on an Xbox controller, hold the pair button until the logo flashes fast; \
             on a PlayStation controller, hold Create (or Share) and PS; headphones: see their manual."
            .into();
        if found == 0 {
            r.header = "PAIR A NEW DEVICE".into();
        }
        let r = rows.info("This box", adapter.name.as_str());
        r.header = "ABOUT".into();
        r.description = format!("Bluetooth address {}", adapter.address).into();
        accessories(&mut rows);
        rows.finish()
    }

    pub(super) fn activate_row(&mut self, row: usize) {
        let Some(id) = self.rows.get(row).cloned() else { return };
        let res = match id {
            RowId::Info => Ok(()),
            RowId::Choice(kind) => {
                self.open_choice(kind);
                Ok(())
            }
            RowId::AudioDevice(id) => {
                self.audio_page = Some(id.clone());
                self.nav.open_sub_page();
                Ok(())
            }
            RowId::DevicePassthrough(fmt) => {
                let Some(id) = self.audio_page.clone() else { return };
                if self.store.get().audio_device(&id).surround != SurroundMode::Auto {
                    self.flash("Passthrough needs Surround sound set to Auto", 1);
                    Ok(())
                } else {
                    self.update_audio_device(|d| {
                        if let Some(i) = d.passthrough_off.iter().position(|f| f == &fmt) {
                            d.passthrough_off.remove(i);
                        } else {
                            d.passthrough_off.push(fmt.clone());
                        }
                    })
                }
            }
            RowId::DeviceRename => {
                let Some(id) = self.audio_page.clone() else { return };
                let reported = self.audio_reported_name(&id);
                let given = self.store.get().audio_device(&id).display_name;
                self.keyboard = KeyboardView {
                    purpose: KeyboardFor::AudioName { id, reported },
                    text: given.unwrap_or_default(),
                    ..Default::default()
                };
                self.nav.open_keyboard();
                Ok(())
            }
            RowId::DeviceForget => {
                let Some(id) = self.audio_page.take() else { return };
                let name = self.store.get().audio_name(&id, "");
                let r = self.store.update(|s| {
                    s.audio_devices.remove(&id);
                    if s.audio_output.as_ref() == Some(&id) {
                        s.audio_output = None;
                    }
                });
                self.nav.settings_row = self.nav.settings_sub.take().unwrap_or(0);
                self.flash(format!("{name} forgotten"), 1);
                r
            }
            // btd applies it at its next poll (within a second).
            RowId::BtAutoConnect => {
                let Some(address) = self.bt_page.clone() else { return };
                self.store.update(|s| {
                    let off = &mut s.bt_auto_connect_off;
                    match off.iter().position(|a| *a == address) {
                        Some(i) => {
                            off.remove(i);
                        }
                        None => off.push(address),
                    }
                })
            }
            RowId::BtConnect => {
                let Some(address) = self.bt_page.clone() else { return };
                self.bt_request(BtRequest::Connect { address });
                Ok(())
            }
            RowId::BtDisconnect => {
                let Some(address) = self.bt_page.clone() else { return };
                self.bt_request(BtRequest::Disconnect { address });
                Ok(())
            }
            RowId::BtForget => {
                let Some(address) = self.bt_page.take() else { return };
                let name = self.bt_device(&address).map(|d| d.name.clone()).unwrap_or(address.clone());
                self.bt_request(BtRequest::Forget { address: address.clone() });
                self.nav.settings_row = self.nav.settings_sub.take().unwrap_or(0);
                self.flash(format!("{name} forgotten"), 1);
                self.store.update(|s| s.bt_auto_connect_off.retain(|a| *a != address))
            }
            RowId::ReduceMotion => self.store.update(|s| s.reduce_motion = !s.reduce_motion),
            // netd applies it at its next poll (within a second).
            RowId::WifiEnabled => self.store.update(|s| s.wifi_enabled = !s.wifi_enabled),
            // btd applies it at its next poll (within a second).
            RowId::BtEnabled => self.store.update(|s| s.bluetooth_enabled = !s.bluetooth_enabled),
            RowId::TakeOverInput => self.store.update(|s| s.cec_take_over_input = !s.cec_take_over_input),
            RowId::WifiNetwork(ssid) => {
                self.wifi_pick(&ssid);
                Ok(())
            }
            RowId::WifiScan => {
                self.net_request(NetRequest::WifiScan);
                Ok(())
            }
            RowId::BtDevice(address) => {
                self.bt_page = Some(address);
                self.nav.open_sub_page();
                Ok(())
            }
            RowId::BtPair(address) => {
                let name = self.bt_device(&address).map(|d| d.name.clone()).unwrap_or(address.clone());
                self.bt_request(BtRequest::Pair { address });
                self.flash(format!("Pairing with {name}…"), 1);
                Ok(())
            }
            RowId::BtScan => {
                self.bt_scan = Some(Instant::now());
                self.bt_request(BtRequest::Scan { on: true });
                Ok(())
            }
            RowId::Resolution | RowId::RefreshRate => {
                if self.display().is_none() {
                    self.flash("Display settings aren't available here", 1);
                } else if id == RowId::Resolution {
                    self.open_choice(ChoiceKind::Resolution);
                } else {
                    self.open_choice(ChoiceKind::RefreshRate);
                }
                Ok(())
            }
            RowId::RestartService(name) => {
                self.init_request(InitRequest::Restart { service: name.clone() });
                self.flash(format!("Restarting {name}"), 1);
                Ok(())
            }
            RowId::Restart => {
                self.nav.dialog = Some(Dialog { kind: DialogKind::Power, focus: POWER_RESTART });
                Ok(())
            }
            RowId::Poweroff => {
                self.nav.dialog = Some(Dialog { kind: DialogKind::Power, focus: POWER_OFF });
                Ok(())
            }
        };
        if let Err(e) = res {
            self.save_failed(e);
        }
    }

    // ------------------------------------------------------------ rows ----

    pub(super) fn net_rows(&self, ui: &AppWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let Some(net) = &self.net else {
            let r = rows.info("Network service", "Not running");
            r.tone = tone::DANGER;
            r.description = "netd isn't reachable, so no network is configured.".into();
            return rows.finish();
        };
        // A link's address, router, DNS...: under its status.
        let details = |rows: &mut Rows, iface: &Interface| {
            let Some(c) = &iface.ipv4 else { return };
            let mut d = vec![
                ("IP address", format!("{}/{}", c.address, c.prefix_len)),
                ("Router", c.gateway.clone().unwrap_or_else(|| "None".into())),
                ("DNS", if c.dns.is_empty() { "None".into() } else { c.dns.join(", ") }),
                ("MAC address", iface.mac.clone()),
            ];
            if c.lease_secs > 0 {
                d.push(("Lease", format!("{} min", c.lease_secs / 60)));
            }
            for (label, value) in d {
                rows.info(label, value);
            }
        };
        let ethernet: Vec<&Interface> = net.interfaces.iter().filter(|i| i.kind == LinkKind::Ethernet).collect();
        let wifi_iface = net.interfaces.iter().find(|i| i.kind == LinkKind::Wifi);
        let up = |i: &&Interface| i.state == LinkState::Connected;

        // Wi-Fi first: the switch, the connection, the networks.
        match &net.wifi {
            None => {
                let r = rows.info("Wi-Fi", "No adapter");
                r.header = "WI-FI".into();
                r.icon = icon("wifi", ui);
                r.description = "This box has no Wi-Fi adapter that TV OS supports.".into();
            }
            Some(w) => {
                let want = self.store.get().wifi_enabled;
                let connected_to = match &w.state {
                    WifiState::Connected { ssid } if w.enabled => Some(ssid.clone()),
                    _ => None,
                };
                let r = rows.push(RowId::WifiEnabled, "Wi-Fi", "");
                r.kind = kind::SWITCH;
                r.on = want;
                r.header = "WI-FI".into();
                r.icon = icon("wifi", ui);
                r.description = match (want, w.enabled, &w.state) {
                    (true, false, _) => "Turning on…".to_string(),
                    (false, true, _) => "Turning off…".into(),
                    (false, false, _) => "Off. Saved networks are kept.".into(),
                    (true, true, WifiState::Connected { ssid }) => format!("Connected to {ssid}"),
                    (true, true, WifiState::Connecting { ssid }) if !ssid.is_empty() => format!("Connecting to {ssid}…"),
                    (true, true, WifiState::Connecting { .. }) => "Connecting…".into(),
                    (true, true, _) => "Not connected".into(),
                }
                .into();
                if want && w.enabled {
                    if let Some(ssid) = &connected_to {
                        if ethernet.iter().any(up) {
                            let r = rows.info("Ethernet is used first", "");
                            r.icon = icon("info", ui);
                            r.description = "Both are connected: while the cable is plugged in, everything goes over Ethernet. \
                                Wi-Fi stays connected and takes over if the cable is unplugged."
                                .into();
                        }
                        let signal = w.networks.iter().find(|n| n.connected).map(|n| signal_label(n.signal_dbm)).unwrap_or("");
                        let r = rows.info("Network", if signal.is_empty() { ssid.clone() } else { format!("{ssid} · {signal}") });
                        r.header = "CONNECTION".into();
                        if let Some(i) = wifi_iface {
                            if i.state == LinkState::Configuring {
                                rows.info("IP address", "Getting an address…");
                            } else if i.state == LinkState::Failed {
                                rows.info("IP address", "No DHCP server answered").tone = tone::WARNING;
                            }
                            details(&mut rows, i);
                        }
                    }
                    for (n, net) in w.networks.iter().enumerate() {
                        let connecting = matches!(&w.state, WifiState::Connecting { ssid } if *ssid == net.ssid);
                        let value = if net.connected {
                            "Connected"
                        } else if connecting {
                            "Connecting…"
                        } else if net.known {
                            "Saved"
                        } else {
                            ""
                        };
                        let r = rows.push(RowId::WifiNetwork(net.ssid.clone()), &net.ssid, value);
                        r.icon = icon("wifi", ui);
                        r.tone = if net.connected { tone::SUCCESS } else { tone::NORMAL };
                        let security = match net.security {
                            WifiSecurity::Open => "Open network (no password)",
                            WifiSecurity::Psk => "Password protected",
                            WifiSecurity::Enterprise => "Enterprise (802.1X), not supported yet",
                            WifiSecurity::Wep => "WEP, not supported",
                        };
                        r.description = format!("{security} · {}", signal_label(net.signal_dbm)).into();
                        if n == 0 {
                            r.header = "NETWORKS".into();
                        }
                    }
                    let r = rows.push(RowId::WifiScan, "Search for networks", if w.scanning { "Searching…" } else { "" });
                    r.kind = kind::ACTION;
                    r.icon = icon("search", ui);
                    if w.networks.is_empty() {
                        r.header = "NETWORKS".into();
                        r.description = "No networks in range yet.".into();
                    }
                }
            }
        }

        // Ethernet: each port's status, and its connection under it.
        for (n, iface) in ethernet.iter().enumerate() {
            let (status, t) = match iface.state {
                LinkState::Connected => (
                    format!("Connected · {}", iface.ipv4.as_ref().map(|c| c.address.as_str()).unwrap_or("")),
                    tone::SUCCESS,
                ),
                LinkState::Configuring => ("Getting an address…".into(), tone::NORMAL),
                LinkState::NoCarrier => ("No cable".into(), tone::NORMAL),
                LinkState::Disabled => ("Off".into(), tone::NORMAL),
                LinkState::Failed => ("No DHCP server answered".into(), tone::WARNING),
            };
            let name = if ethernet.len() > 1 { format!("Ethernet {}", n + 1) } else { "Ethernet".into() };
            let r = rows.info(&name, status);
            r.kind = kind::CARD;
            r.tone = t;
            r.icon = icon("ethernet", ui);
            if n == 0 {
                r.header = "ETHERNET".into();
            }
            details(&mut rows, iface);
        }
        rows.finish()
    }

    pub(super) fn display_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let s = self.store.get();
        let disp = self.display();
        let mut rows = Rows::default();

        let value = match (&disp, s.ui_resolution) {
            (Some(d), None) => format!("Auto · {}", d.ui_mode.size_label()),
            (Some(d), Some(_)) => d.ui_mode.size_label(),
            (None, None) => "Auto".into(),
            (None, Some((w, h))) => Mode::new(w, h, 0.0).size_label(),
        };
        let r = rows.push(RowId::Resolution, "Resolution", value);
        r.header = "PICTURE".into();
        r.description = "What the box and its menus run at, from the resolutions your TV offers.".into();

        let value = match (&disp, s.ui_refresh_hz) {
            (Some(d), None) => format!("Auto · {}", d.ui_mode.rate_label()),
            (Some(d), Some(_)) => d.ui_mode.rate_label(),
            (None, None) => "Auto".into(),
            (None, Some(hz)) => Mode::new(0, 0, hz).rate_label(),
        };
        rows.push(RowId::RefreshRate, "Refresh rate", value).description =
            "What the box and its menus run at. With Match content frame rate on, video switches to its own rate and comes back to this one."
                .into();

        let hdr = self.effective_hdr();
        let r = rows.push(RowId::Choice(ChoiceKind::Hdr), "HDR", hdr.label());
        r.header = "VIDEO".into();
        r.description = match hdr {
            HdrMode::Auto => "HDR only while HDR video plays. Menus stay SDR.",
            HdrMode::Off => "Never switch the TV to HDR; HDR video is tone-mapped.",
        }
        .into();
        let tone = self.store.get().tone_mapping;
        rows.push(RowId::Choice(ChoiceKind::ToneMapping), "Tone mapping", tone.label()).description = tone_mapping_description(tone).into();

        let matching = self.effective_frame_rate_matching();
        let at = disp.as_ref().map(|d| d.ui_mode.rate_label()).unwrap_or_else(|| "the refresh rate above".into());
        rows.push(RowId::Choice(ChoiceKind::FrameRate), "Match content frame rate", matching.label()).description =
            match matching {
                FrameRateMatching::Always => {
                    "Switches the output to the video's frame rate, whatever it is, if the TV offers it. The screen goes black for a moment.".to_string()
                }
                FrameRateMatching::SeamlessOnly => {
                    "Follows the video's frame rate with variable refresh rate (VRR), without a blackout. Never switches modes.".to_string()
                }
                FrameRateMatching::Off => format!("Video plays at {at}, the refresh rate above."),
            }
            .into();

        if let Some(d) = &disp {
            let hdr = match (d.hdr_pq, d.hdr_hlg) {
                (true, true) => "HDR10, HLG",
                (true, false) => "HDR10",
                (false, true) => "HLG",
                _ => "SDR only",
            };
            let vrr = match (d.tv_vrr, d.vrr_capable) {
                (Some((lo, hi)), true) => format!(" · VRR {lo:.0}–{hi:.0} Hz"),
                (Some((lo, hi)), false) => format!(" · VRR {lo:.0}–{hi:.0} Hz (not usable with this GPU)"),
                (None, _) => " · no VRR".into(),
            };
            let r = rows.info("TV", d.tv_name.clone().unwrap_or_else(|| d.connector.clone()));
            r.header = "TV".into();
            r.description = format!("{} · {} modes offered · {hdr}{vrr}", d.connector, d.offered.len()).into();
        }

        let r = rows.info(
            "HDMI-CEC",
            match &self.cec {
                Some(CecStatus { adapter: Some(a), physical_address, .. }) => {
                    format!("{a} · {}", physical_address.clone().unwrap_or_else(|| "no address".into()))
                }
                Some(_) => "No CEC adapter".into(),
                None => "Service not running".into(),
            },
        );
        if disp.is_none() {
            r.header = "TV".into();
        }
        r.description = "The link that lets the TV's remote and power reach the box.".into();
        let r = rows.push(RowId::TakeOverInput, "Wake switches TV input", "");
        r.kind = kind::SWITCH;
        r.on = s.cec_take_over_input;
        r.description = "When the box wakes, also switch the TV to this input.".into();
        rows.finish()
    }

    // ----------------------------------------------------------- sound ----

    /// The Bluetooth device whose page is open, while it is.
    pub(super) fn bt_sub_page(&self) -> Option<String> {
        self.nav.settings_sub.and(self.bt_page.clone()).filter(|_| self.nav.settings_cat == CAT_DEVICES)
    }

    /// The audio device whose page is open, while it is.
    pub(super) fn sub_page_device(&self) -> Option<String> {
        self.nav.settings_sub.and(self.audio_page.clone()).filter(|_| self.nav.settings_cat == CAT_SOUND)
    }

    /// Every audio device the box knows: the connected ones (in use first),
    /// then the remembered ones that aren't plugged in, by name. (id, name,
    /// its output while connected).
    pub(super) fn audio_device_list(&self) -> Vec<(String, String, Option<&AudioOutput>)> {
        let s = self.store.get();
        let mut out: Vec<(String, String, Option<&AudioOutput>)> = Vec::new();
        if let Some(a) = &self.audio {
            let mut outs: Vec<&AudioOutput> = a.outputs.iter().collect();
            outs.sort_by_key(|o| a.active.as_ref() != Some(&o.id));
            for o in outs {
                out.push((o.id.clone(), s.audio_name(&o.id, &o.name), Some(o)));
            }
        }
        let mut unplugged: Vec<(String, String, Option<&AudioOutput>)> = s
            .audio_devices
            .iter()
            .filter(|(id, _)| !out.iter().any(|o| &o.0 == *id))
            .map(|(id, d)| (id.clone(), d.display_name.clone().unwrap_or_else(|| d.name.clone()), None))
            .collect();
        unplugged.sort_by(|a, b| a.1.cmp(&b.1));
        out.extend(unplugged);
        out
    }

    /// Make device `index` of `audio_device_list()` the audio output
    /// (`None`: Auto).
    /// A Bluetooth device that isn't connected is connected too: sound goes
    /// to it as soon as it is.
    pub(super) fn set_audio_output(&mut self, index: Option<usize>) -> std::io::Result<()> {
        // (id, name, connected)
        let dev = index.and_then(|i| self.audio_device_list().get(i).map(|d| (d.0.clone(), d.1.clone(), d.2.is_some())));
        if let Some((id, name, false)) = &dev {
            if let (Some(Ok(())), Some(address)) = (self.bt_audio_connectable(id), bt_audio_address(id)) {
                self.bt_request(BtRequest::Connect { address: address.to_string() });
                self.flash(format!("Connecting to {name}…"), 1);
            }
        }
        self.store.update(|s| s.audio_output = dev.map(|d| d.0))
    }

    /// The name audio device `id` gives itself: what it reports while
    /// connected, else what it last reported.
    pub(super) fn audio_reported_name(&self, id: &str) -> String {
        match self.audio.as_ref().and_then(|a| a.outputs.iter().find(|o| o.id == id)) {
            Some(o) => o.name.clone(),
            None => self.store.get().audio_device(id).name,
        }
    }

    /// Change the open device's settings.
    pub(super) fn update_audio_device(&mut self, f: impl FnOnce(&mut tvos_settings::AudioDevice)) -> std::io::Result<()> {
        let Some(id) = self.audio_page.clone() else { return Ok(()) };
        self.store.update(|s| {
            let mut d = s.audio_device(&id);
            f(&mut d);
            s.audio_devices.insert(id, d);
        })
    }

    /// New audio status: remember devices seen for the first time (they
    /// keep their settings while unplugged) and say when sound moves to
    /// another device.
    pub(super) fn audio_changed(&mut self, a: Option<AudioStatus>) {
        let before = self.audio.as_ref().and_then(|a| a.active.clone());
        self.audio = a;
        let Some(st) = self.audio.clone() else { return };
        let fresh: Vec<&AudioOutput> = st
            .outputs
            .iter()
            .filter(|o| self.store.get().audio_devices.get(&o.id).is_none_or(|d| d.name != o.name))
            .collect();
        if !fresh.is_empty() {
            let r = self.store.update(|s| {
                for o in fresh {
                    let d = s.new_audio_device(&o.name);
                    s.audio_devices.entry(o.id.clone()).or_insert(d).name = o.name.clone();
                }
            });
            if let Err(e) = r {
                log::warn!("couldn't remember audio devices: {e}");
            }
        }
        if before.is_some() && st.active != before {
            if let Some(o) = st.active.as_ref().and_then(|id| st.outputs.iter().find(|o| &o.id == id)) {
                let name = self.store.get().audio_name(&o.id, &o.name);
                self.flash(format!("Sound on {name}"), 0);
            }
        }
    }

    pub(super) fn sound_rows(&self, ui: &AppWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        let s = self.store.get();
        let list = self.audio_device_list();
        let mut rows = Rows::default();
        if list.is_empty() {
            rows.info("No audio device", "").description =
                "Connect a TV or AV receiver over HDMI, or a USB headset or DAC. Each one keeps its own settings.".into();
            return rows.finish();
        }
        let active = self.audio.as_ref().and_then(|a| a.active.clone());
        let name_of = |id: &str| list.iter().find(|d| d.0 == id).map(|d| d.1.clone());
        let value = match (&s.audio_output, &active) {
            (None, Some(a)) => format!("Auto · {}", name_of(a).unwrap_or_default()),
            (None, None) => "Auto".into(),
            (Some(p), a) if a.as_ref() == Some(p) => name_of(p).unwrap_or_default(),
            (Some(p), _) => format!("{} (not connected)", name_of(p).unwrap_or_else(|| "A device".into())),
        };
        rows.push(RowId::Choice(ChoiceKind::AudioOutput), "Audio output", value).description =
            "Where sound goes. Auto: the device plugged in last.".into();
        for (i, (id, name, out)) in list.iter().enumerate() {
            let dev = s.audio_device(id);
            let status = match out {
                Some(_) if active.as_ref() == Some(id) => "In use",
                Some(_) => "Connected",
                None => "Not connected",
            };
            let mut summary = vec![dev.surround.label().to_string()];
            // From the saved settings, so a change shows at once (audiod
            // reports it on its next scan).
            if let Some(o) = out.filter(|_| dev.surround == SurroundMode::Auto) {
                let on: Vec<&str> = o
                    .supported_passthrough
                    .iter()
                    .filter(|f| !dev.passthrough_off.contains(f))
                    .map(|f| crate::labels::passthrough_short(f))
                    .collect();
                if !on.is_empty() {
                    summary.push(format!("passes through {}", on.join(", ")));
                }
            }
            if dev.pcm_rate != 0 {
                summary.push(crate::labels::rate(dev.pcm_rate));
            }
            if dev.pcm_bits != 0 {
                summary.push(pcm_bits_label(dev.pcm_bits));
            }
            if dev.pcm_channels != 0 && dev.surround != SurroundMode::Stereo {
                summary.push(format!("up to {}", crate::labels::channels(dev.pcm_channels)));
            }
            if dev.delay_ms != 0 {
                summary.push(format!("delay {}", delay_label(dev.delay_ms)));
            }
            let r = rows.push(RowId::AudioDevice(id.clone()), name, status);
            if i == 0 {
                r.header = "DEVICES".into();
            }
            r.icon = icon(if id.starts_with("hdmi:") { "tv" } else { "volume" }, ui);
            r.description = summary.join(" · ").into();
        }
        rows.finish()
    }

    /// One device's own settings page.
    pub(super) fn audio_device_rows(&self, id: &str) -> (Vec<SettingRow>, Vec<RowId>) {
        let s = self.store.get();
        let dev = s.audio_device(id);
        let out = self.audio.as_ref().and_then(|a| a.outputs.iter().find(|o| o.id == id));
        let in_use = self.audio.as_ref().is_some_and(|a| a.active.as_deref() == Some(id));
        let mut rows = Rows::default();

        // The device's id says how it is connected (audiod's prefixes).
        let connection = match id.split(':').next() {
            Some("hdmi") => "HDMI",
            Some("analog") => "Analog",
            Some("bt") => "Bluetooth",
            _ => "USB",
        };
        let value = match (out, in_use) {
            (Some(_), true) => format!("{connection} · in use"),
            (Some(_), false) => format!("{connection} · connected"),
            (None, _) => "Not connected".into(),
        };
        rows.info("Connection", value).description = match out {
            Some(o) => format!("Takes up to {} channels of PCM.", o.device_max_channels),
            None => "These settings apply when it's plugged in again.".into(),
        }
        .into();
        let reported = self.audio_reported_name(id);
        let r = rows.push(RowId::DeviceRename, "Name", s.audio_name(id, &reported));
        r.description = match &dev.display_name {
            Some(_) => format!("Its own name: {reported}"),
            None => "Give it a name of your own.".into(),
        }
        .into();

        let r = rows.push(RowId::Choice(ChoiceKind::Surround), "Surround sound", dev.surround.label());
        r.header = "SOUND".into();
        r.description = surround_description(dev.surround).into();

        rows.push(RowId::Choice(ChoiceKind::AudioDelay), "Audio delay", delay_label(dev.delay_ms)).description =
            "Lip sync for this device: sound later (+) or earlier (−) than the picture.".into();

        // PCM, for a device that gets decoded sound only: what it gets.
        // From the saved settings, so a change shows at once.
        if let Some(o) = out {
            let passes = dev.surround == SurroundMode::Auto && o.supported_passthrough.iter().any(|f| !dev.passthrough_off.contains(f));
            if !passes {
                Self::pcm_rows(&mut rows, &dev, o);
            }
        }

        match out {
            Some(o) if !o.supported_passthrough.is_empty() => {
                for (i, f) in o.supported_passthrough.iter().enumerate() {
                    let r = rows.push(RowId::DevicePassthrough(f.clone()), crate::labels::passthrough_full(f), "");
                    if i == 0 {
                        r.header = "PASSTHROUGH".into();
                    }
                    r.kind = kind::SWITCH;
                    r.on = dev.surround == SurroundMode::Auto && !dev.passthrough_off.contains(f);
                    // What on/off means is said once, by the section's first row.
                    r.description = if dev.surround != SurroundMode::Auto {
                        format!("Off while Surround sound is {}.", dev.surround.label()).into()
                    } else if i == 0 {
                        "On: sent untouched for the device to decode. Off: decoded here.".into()
                    } else {
                        "".into()
                    };
                }
            }
            Some(_) => {
                let r = rows.info("Passthrough", "None");
                r.header = "PASSTHROUGH".into();
                r.description = "This device decodes no compressed formats that audio-formats.toml allows: everything is decoded here.".into();
            }
            None => {
                let r = rows.info("Passthrough", "Shown when connected");
                r.header = "PASSTHROUGH".into();
                r.description = "The formats come from the device itself.".into();
            }
        }

        let r = rows.push(RowId::DeviceForget, "Forget this device", "");
        r.header = " ".into();
        r.kind = kind::ACTION;
        r.tone = tone::DANGER;
        r.description = "Removes its settings. It starts with the defaults when it's plugged in again.".into();
        rows.finish()
    }

    /// Sample rate, bit depth and channels of a device's PCM. A setting the
    /// device offers one value for is shown, not offered.
    fn pcm_rows(rows: &mut Rows, dev: &tvos_settings::AudioDevice, o: &AudioOutput) {
        let only = |v: &[u32]| (v.len() <= 1).then(|| v.first().copied()).flatten();
        let only_one = "The only one this device takes.";

        let rate = pcm_effective(dev.pcm_rate, &o.pcm_rates);
        let r = match only(&o.pcm_rates) {
            Some(r) => {
                let row = rows.info("Sample rate", crate::labels::rate(r));
                row.description = only_one.into();
                row
            }
            None => {
                let row = rows.push(RowId::Choice(ChoiceKind::PcmRate), "Sample rate", pcm_rate_label(rate));
                row.description = pcm_rate_description(rate).into();
                row
            }
        };
        r.header = "PCM".into();

        let bits = pcm_effective(dev.pcm_bits, &o.pcm_bits);
        match only(&o.pcm_bits) {
            Some(b) => rows.info("Bit depth", pcm_bits_label(b)).description = only_one.into(),
            None => {
                rows.push(RowId::Choice(ChoiceKind::PcmBits), "Bit depth", pcm_bits_label(bits)).description =
                    pcm_bits_description(bits).into()
            }
        }

        let channels = pcm_effective(dev.pcm_channels, &o.pcm_channels);
        let max = o.pcm_channels.last().copied().unwrap_or(2);
        if dev.surround == SurroundMode::Stereo {
            rows.info("Channels", "Stereo").description = "Set by Surround sound.".into();
        } else if o.pcm_channels.len() <= 1 {
            rows.info("Channels", crate::labels::channels(max)).description = only_one.into();
        } else {
            rows.push(RowId::Choice(ChoiceKind::PcmChannels), "Channels", pcm_channels_label(channels)).description = match channels {
                0 => format!("As many as the content has, up to {}.", crate::labels::channels(max)),
                c => format!("Up to {}: content with more channels is mixed down.", crate::labels::channels(c)),
            }
            .into();
        }
    }

    pub(super) fn system_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        rows.info("Version", format!("TV OS {}", env!("CARGO_PKG_VERSION"))).header = "ABOUT".into();
        rows.info("Kernel", self.kernel.as_str());
        let up = std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
            .unwrap_or(0.0) as u64;
        rows.info("Uptime", format!("{}h {:02}m", up / 3600, (up / 60) % 60));

        let minutes = self.store.get().screen_saver_minutes;
        let saver = if minutes == 0 { "Never".to_string() } else { format!("After {minutes} min") };
        rows.push(RowId::Choice(ChoiceKind::ScreenSaver), "Screen saver", saver).header = "STANDBY".into();

        let r = rows.push(RowId::Restart, "Restart", "");
        r.header = "POWER".into();
        r.kind = kind::ACTION;
        let r = rows.push(RowId::Poweroff, "Power off", "");
        r.kind = kind::ACTION;
        r.tone = tone::DANGER;
        rows.finish()
    }

    /// Diagnostics, after what the devices report: init's services, each
    /// restartable.
    fn service_rows(&self, rows: &mut Rows) {
        match &self.init_services {
            Some(list) => {
                for (n, svc) in list.iter().enumerate() {
                    let (value, t) = match (svc.running, svc.restarts) {
                        (true, 0) => ("Running".to_string(), tone::SUCCESS),
                        (true, r) => (format!("Running · restarted {r}×"), tone::WARNING),
                        (false, _) => ("Stopped".to_string(), tone::DANGER),
                    };
                    let r = rows.push(RowId::RestartService(svc.name.clone()), &svc.name, value);
                    r.tone = t;
                    r.description = "OK restarts this service.".into();
                    if n == 0 {
                        r.header = "SERVICES".into();
                    }
                }
            }
            None => rows.info("Services", "init isn't reachable").header = "SERVICES".into(),
        }
    }

    /// Remotes & devices, after Bluetooth: every input device read with
    /// the profile it uses, the profiles, and the keyboard layout.
    fn input_rows(&self, rows: &mut Rows) {
        use tvos_input::{Bus, DeviceKind};
        let layout = self.keyboard_layout().label();

        let cec = self.cec.as_ref().and_then(|c| c.adapter.as_ref());
        match &self.input_devices {
            None => {
                let r = rows.info("Desktop window", "Keyboard · host layout");
                r.header = "DEVICES".into();
                r.description = "Keys come from the window, typed in the computer's own layout.".into();
            }
            Some(devices) if devices.is_empty() && cec.is_none() => {
                let r = rows.info("No devices", "");
                r.header = "DEVICES".into();
                r.description = "Plug in a USB remote, keyboard or controller, or pair one with Bluetooth above.".into();
            }
            Some(devices) => {
                let mut header = Some("DEVICES");
                for d in devices {
                    let profile = match d.kind {
                        DeviceKind::Keyboard => format!("Keyboard · {layout}"),
                        DeviceKind::Gamepad => "Controller buttons".into(),
                        DeviceKind::Remote => "Remote buttons".into(),
                    };
                    let bus = match d.bus {
                        Bus::Usb => "USB",
                        Bus::Bluetooth => "Bluetooth",
                        Bus::BuiltIn => "Built in",
                        Bus::Virtual => "Virtual",
                        Bus::Other => "Other connection",
                    };
                    let kind = match d.kind {
                        DeviceKind::Keyboard => "Keyboard",
                        DeviceKind::Gamepad => "Game controller",
                        DeviceKind::Remote => "Remote",
                    };
                    let r = rows.info(&d.name, profile);
                    if let Some(h) = header.take() {
                        r.header = h.into();
                    }
                    r.description = format!("{kind} · {bus}").into();
                }
                if let Some(adapter) = cec {
                    let r = rows.info("TV remote", "Remote over HDMI-CEC");
                    if let Some(h) = header.take() {
                        r.header = h.into();
                    }
                    r.description = format!("Keys the TV forwards, through {adapter}.").into();
                }
            }
        }

        let r = rows.info("Remotes", "Remote buttons");
        r.header = "BUTTONS".into();
        r.description = "Navigation and media buttons, from policy/keymaps/evdev.toml. USB remotes work as soon as they're plugged in.".into();
        let r = rows.info("Game controllers", "Controller buttons");
        r.description = "D-pad, hat and left stick move; buttons from policy/keymaps/gamepad.toml.".into();

        let r = rows.push(RowId::Choice(ChoiceKind::KeyboardLayout), "Keyboard layout", layout);
        r.header = "KEYBOARD".into();
        r.description = "For every physical keyboard, USB or Bluetooth.".into();
    }

    /// Title, rows and row actions for a category.
    pub(super) fn build_rows(&self, cat: usize) -> (String, Vec<SettingRow>, Vec<RowId>) {
        let title = match (self.sub_page_device().filter(|_| cat == CAT_SOUND), self.bt_sub_page().filter(|_| cat == CAT_DEVICES)) {
            (Some(id), _) => self.store.get().audio_name(&id, ""),
            (_, Some(address)) => self.bt_device(&address).map(|d| d.name.clone()).unwrap_or(address),
            _ => CATEGORIES[cat].0.to_string(),
        };
        let Some(ui) = self.ui.upgrade() else { return (title, vec![], vec![]) };
        let (rows, ids) = match cat {
            CAT_NETWORK => self.net_rows(&ui),
            CAT_DISPLAY => self.display_rows(),
            CAT_SOUND => match self.sub_page_device() {
                Some(id) => self.audio_device_rows(&id),
                None => self.sound_rows(&ui),
            },
            CAT_DEVICES => match self.bt_sub_page() {
                Some(address) => self.bt_device_rows(&address),
                None => self.devices_rows(&ui),
            },
            CAT_ACCESSIBILITY => {
                let mut rows = Rows::default();
                let r = rows.push(RowId::ReduceMotion, "Reduce motion", "");
                r.kind = kind::SWITCH;
                r.on = self.store.get().reduce_motion;
                r.description = "Crossfades only: no scaling or sliding.".into();
                rows.finish()
            }
            CAT_DIAGNOSTICS => {
                let display = self.display();
                let mut rows = Rows::default();
                let lines = crate::diagnostics::display_lines(display.as_deref())
                    .into_iter()
                    .chain(crate::diagnostics::audio_lines(self.audio.as_ref()))
                    .chain(crate::diagnostics::bt_lines(self.bt.as_ref()))
                    .chain(crate::diagnostics::hdmi_lines(
                        &self.hdmi.inputs,
                        self.hdmi.last_signal.as_ref(),
                    ));
                for l in lines {
                    let r = rows.info(&l.label, l.value);
                    r.header = l.header.into();
                    r.description = l.description.into();
                    r.tone = l.tone;
                }
                self.service_rows(&mut rows);
                rows.finish()
            }
            CAT_SYSTEM => self.system_rows(),
            _ => (vec![], vec![]),
        };
        (title, rows, ids)
    }
}
