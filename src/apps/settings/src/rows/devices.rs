//! The Devices page: Bluetooth devices, pairing, batteries.

use super::*;

/// "65%", "Low · charging"; `None` while unknown.
fn battery_label(b: &Battery) -> Option<String> {
    let level = b.level?.label();
    Some(if b.charging {
        format!("{level} · charging")
    } else {
        level
    })
}

impl Settings {
    /// The connected devices that may have a battery.
    pub(super) fn all_batteries(&self) -> Vec<Battery> {
        batteries::merged(self.bt.as_ref(), &self.batteries)
    }

    /// The level of a Bluetooth device, from BlueZ or its driver.
    pub(super) fn bt_battery(&self, address: &str) -> Option<String> {
        self.all_batteries()
            .iter()
            .find(|b| {
                b.address
                    .as_ref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(address))
            })
            .and_then(battery_label)
    }

    /// The batteries of the devices that aren't connected over Bluetooth
    /// (those are with their device).
    pub(super) fn battery_rows(&self, rows: &mut Rows) {
        let over_bt = |b: &Battery| {
            self.bt.iter().flat_map(|s| &s.devices).any(|d| {
                d.connected
                    && b.address
                        .as_ref()
                        .is_some_and(|a| a.eq_ignore_ascii_case(&d.address))
            })
        };
        let mut header = Some("BATTERIES");
        for b in self.all_batteries().iter().filter(|b| !over_bt(b)) {
            let Some(label) = battery_label(b) else {
                continue;
            };
            let r = rows.info(&b.name, label);
            r.header = header.take().unwrap_or_default().into();
            r.description = bt_kind_label(b.kind).into();
            if batteries::is_low(b) {
                r.tone = tone::DANGER;
            }
        }
    }

    /// A paired device's page: its state, Auto connect, connect or
    /// disconnect, forget.
    pub(crate) fn bt_device_rows(&self, address: &str) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let Some(d) = self.bt_device(address).filter(|d| d.paired) else {
            let r = rows.info("Not paired", "");
            r.description = "Forgotten. Pair it again to use it.".into();
            return rows.finish();
        };
        let state = if d.busy {
            "Connecting…".to_string()
        } else if d.connected {
            match self.bt_battery(&d.address) {
                Some(b) => format!("Connected · battery {}", b.to_lowercase()),
                None => "Connected".into(),
            }
        } else {
            "Not connected".into()
        };
        let r = rows.info("Status", state);
        r.busy = d.busy;
        r.header = "DEVICE".into();
        r.tone = if d.connected {
            tone::SUCCESS
        } else {
            tone::NORMAL
        };
        r.description = format!("{} · {}", bt_kind_label(d.kind), d.address).into();

        let auto = !self.store.get().bt_auto_connect_off.contains(&d.address);
        let r = rows.push(RowId::BtAutoConnect, "Auto connect", "");
        r.kind = kind::SWITCH;
        r.on = auto;
        r.header = "CONNECTION".into();
        r.description = match (auto, d.audio) {
            (true, true) => "Connects when it's on and near.",
            (true, false) => "Connects by itself when it's on and in range.",
            (false, _) => "Connects only when you choose Connect here.",
        }
        .into();
        if d.connected {
            let r = rows.push(RowId::BtDisconnect, "Disconnect", "");
            r.kind = kind::ACTION;
            r.description = if auto {
                "Stays paired."
            } else {
                "Stays paired. It connects again when you choose Connect."
            }
            .into();
        } else {
            let r = rows.push(
                RowId::BtConnect,
                "Connect",
                if d.busy { "Connecting…" } else { "" },
            );
            r.kind = kind::ACTION;
            r.busy = d.busy;
            r.description = "Switch the device on first.".into();
        }
        // What it may use (decision 0021): only the profiles it offers.
        let off = self
            .store
            .get()
            .bt_profiles_off
            .get(&d.address)
            .cloned()
            .unwrap_or_default();
        for (i, p) in d.profiles.iter().enumerate() {
            let (label, what) = match p {
                BtProfile::Audio => ("Audio", "Plays the box's sound."),
                BtProfile::Calls => (
                    "Calls & microphone",
                    "Also gives most headphones' battery level.",
                ),
                BtProfile::Remote => (
                    "Remote control",
                    "Its play, pause and track buttons (AVRCP).",
                ),
            };
            let r = rows.push(RowId::BtProfile(*p), label, "");
            r.kind = kind::SWITCH;
            r.on = !off.iter().any(|x| x == p.as_str());
            r.description = if r.on {
                what.to_string()
            } else {
                format!("Off: disconnected whenever it connects. {what}")
            }
            .into();
            if i == 0 {
                r.header = "PROFILES".into();
            }
        }
        let r = rows.push(RowId::BtForget, "Forget this device", "");
        r.header = "PAIRING".into();
        r.kind = kind::ACTION;
        r.tone = tone::DANGER;
        r.description = "Removes the pairing.".into();
        rows.finish()
    }

    /// The code a keyboard being paired asks for, while it does.
    pub(super) fn bt_prompt_row(&self, rows: &mut Rows, ui: &SettingsWindow) {
        let Some(p) = self.bt.as_ref().and_then(|b| b.prompt.as_ref()) else {
            return;
        };
        let r = rows.info(&format!("Type {} on {}", p.code, p.name), "");
        r.header = "PAIRING".into();
        r.tone = tone::SUCCESS;
        r.description = "Then press Enter on it to finish pairing.".into();
        r.icon = icon("keyboard", ui);
    }

    /// Remotes & devices > Pair a new device: what the scan finds (it
    /// runs while this page is open), each paired by OK.
    pub(crate) fn bt_pair_rows(&self, ui: &SettingsWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let adapter = self.bt.as_ref().and_then(|b| b.adapter.as_ref());
        let Some(adapter) = adapter.filter(|a| a.powered && self.store.get().bluetooth_enabled)
        else {
            let r = rows.info("Bluetooth is off", "");
            r.description = "Turn Bluetooth on in Remotes & devices to pair a device.".into();
            return rows.finish();
        };
        self.bt_prompt_row(&mut rows, ui);
        let mut found = 0;
        for d in self
            .bt
            .iter()
            .flat_map(|b| &b.devices)
            .filter(|d| !d.paired)
        {
            let r = rows.push(
                RowId::BtPair(d.address.clone()),
                &d.name,
                if d.busy { "Pairing…" } else { "" },
            );
            r.icon = bt_device_icon(d, ui);
            r.busy = d.busy;
            r.description = match d.rssi {
                Some(dbm) => format!("{} · {}", bt_kind_label(d.kind), signal_label(dbm)),
                None => bt_kind_label(d.kind).into(),
            }
            .into();
            if found == 0 {
                r.header = "DEVICES FOUND".into();
            }
            found += 1;
        }
        let r = rows.push(
            RowId::BtScan,
            "Search for devices",
            if adapter.discovering {
                "Searching…"
            } else {
                ""
            },
        );
        r.busy = adapter.discovering;
        r.kind = kind::ACTION;
        r.icon = icon("search", ui);
        r.description = "Put the device in pairing mode first: on an Xbox controller, hold the pair button until the logo flashes fast; \
             on a PlayStation controller, hold Create (or Share) and PS; headphones: see their manual."
            .into();
        r.header = if found == 0 {
            "DEVICES FOUND"
        } else {
            "NOT IN THE LIST?"
        }
        .into();
        rows.finish()
    }

    /// Settings > Remotes & devices: Bluetooth first (pairing is what
    /// this page is opened for), then every input device read and its
    /// profile, then the keyboard layout, always last.
    pub(crate) fn devices_rows(&self, ui: &SettingsWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let accessories = |rows: &mut Rows| {
            self.battery_rows(rows);
            self.input_rows(rows)
        };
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
            r.description = "This box has no Bluetooth adapter that Matte supports.".into();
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
        let connected = bt
            .devices
            .iter()
            .filter(|d| d.paired && d.connected)
            .count();
        r.busy = want != adapter.powered;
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
        self.bt_prompt_row(&mut rows, ui);
        let mut paired = 0;
        for d in bt.devices.iter().filter(|d| d.paired) {
            let state = if d.busy {
                "Connecting…"
            } else if d.connected {
                "Connected"
            } else {
                "Not connected"
            };
            let value = match self.bt_battery(&d.address) {
                Some(b) if d.connected => format!("{state} · {b}"),
                _ => state.to_string(),
            };
            let r = rows.push(RowId::BtDevice(d.address.clone()), &d.name, value);
            r.tone = if d.connected {
                tone::SUCCESS
            } else {
                tone::NORMAL
            };
            r.icon = bt_device_icon(d, ui);
            r.busy = d.busy;
            r.description = bt_kind_label(d.kind).into();
            if paired == 0 {
                r.header = "PAIRED DEVICES".into();
            }
            paired += 1;
        }
        let r = rows.push(RowId::BtPairPage, "Pair a new device", "");
        r.icon = icon("bluetooth", ui);
        r.description = "Remotes, controllers, keyboards, headphones and speakers.".into();
        if paired == 0 {
            r.header = "PAIRED DEVICES".into();
        }
        let r = rows.info("This box", adapter.name.as_str());
        r.header = "ABOUT".into();
        r.description = format!("Bluetooth address {}", adapter.address).into();
        accessories(&mut rows);
        rows.finish()
    }
}
