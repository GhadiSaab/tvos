//! The Network page: Ethernet, Wi-Fi, VPN.

use super::*;

impl Settings {
    pub(crate) fn net_rows(&self, ui: &SettingsWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        self.net_rows_with(ui, true)
    }

    /// The Network page; without `with_ethernet`, Wi-Fi only (setup: the
    /// cable needs nothing, Continue says it is connected).
    pub(crate) fn net_rows_with(
        &self,
        ui: &SettingsWindow,
        with_ethernet: bool,
    ) -> (Vec<SettingRow>, Vec<RowId>) {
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
            rows.info("IP address", format!("{}/{}", c.address, c.prefix_len));
            rows.info("Router", c.gateway.clone().unwrap_or_else(|| "None".into()));
            self.dns_row(rows, iface);
            rows.info("MAC address", iface.mac.clone());
            if c.lease_secs > 0 {
                rows.info("Lease", format!("{} min", c.lease_secs / 60));
            }
        };
        let ethernet: Vec<&Interface> = net
            .interfaces
            .iter()
            .filter(|i| i.kind == LinkKind::Ethernet)
            .collect();
        let wifi_iface = net.interfaces.iter().find(|i| i.kind == LinkKind::Wifi);
        let up = |i: &&Interface| i.state == LinkState::Connected;

        // Wi-Fi first: the switch, the connection, the networks.
        match &net.wifi {
            None => {
                let r = rows.info("Wi-Fi", "No adapter");
                r.header = "WI-FI".into();
                r.icon = icon("wifi", ui);
                r.description = "This box has no Wi-Fi adapter that Matte supports.".into();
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
                r.busy =
                    want != w.enabled || (want && matches!(w.state, WifiState::Connecting { .. }));
                r.description = match (want, w.enabled, &w.state) {
                    (true, false, _) => "Turning on…".to_string(),
                    (false, true, _) => "Turning off…".into(),
                    (false, false, _) => "Off. Saved networks are kept.".into(),
                    (true, true, WifiState::Connected { ssid }) => format!("Connected to {ssid}"),
                    (true, true, WifiState::Connecting { ssid }) if !ssid.is_empty() => {
                        format!("Connecting to {ssid}…")
                    }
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
                        let signal = w
                            .networks
                            .iter()
                            .find(|n| n.connected)
                            .map(|n| signal_label(n.signal_dbm))
                            .unwrap_or("");
                        let r = rows.info(
                            "Network",
                            if signal.is_empty() {
                                ssid.clone()
                            } else {
                                format!("{ssid} · {signal}")
                            },
                        );
                        r.header = "CONNECTION".into();
                        if let Some(i) = wifi_iface {
                            if i.state == LinkState::Configuring {
                                rows.info("IP address", "Getting an address…").busy = true;
                            } else if i.state == LinkState::Failed {
                                rows.info("IP address", "No DHCP server answered").tone =
                                    tone::WARNING;
                            }
                            details(&mut rows, i);
                        }
                    }
                    for (n, net) in w.networks.iter().enumerate() {
                        let connecting =
                            matches!(&w.state, WifiState::Connecting { ssid } if *ssid == net.ssid);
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
                        r.busy = connecting;
                        r.tone = if net.connected {
                            tone::SUCCESS
                        } else {
                            tone::NORMAL
                        };
                        let security = match net.security {
                            WifiSecurity::Open => "Open network (no password)",
                            WifiSecurity::Psk => "Password protected",
                            WifiSecurity::Enterprise => "Enterprise (802.1X), not supported yet",
                            WifiSecurity::Wep => "WEP, not supported",
                        };
                        r.description =
                            format!("{security} · {}", signal_label(net.signal_dbm)).into();
                        if n == 0 {
                            r.header = "NETWORKS".into();
                        }
                    }
                    let r = rows.push(
                        RowId::WifiScan,
                        "Search for networks",
                        if w.scanning { "Searching…" } else { "" },
                    );
                    r.kind = kind::ACTION;
                    r.busy = w.scanning;
                    r.icon = icon("search", ui);
                    if w.networks.is_empty() {
                        r.header = "NETWORKS".into();
                        r.description = "No networks in range yet.".into();
                    }
                }
            }
        }

        // Ethernet: each port's status, and its connection under it.
        let shown = if with_ethernet { &ethernet[..] } else { &[] };
        for (n, iface) in shown.iter().enumerate() {
            let (status, t) = match iface.state {
                LinkState::Connected => (
                    format!(
                        "Connected · {}",
                        iface
                            .ipv4
                            .as_ref()
                            .map(|c| c.address.as_str())
                            .unwrap_or("")
                    ),
                    tone::SUCCESS,
                ),
                LinkState::Configuring => ("Getting an address…".into(), tone::NORMAL),
                LinkState::NoCarrier => ("No cable".into(), tone::NORMAL),
                LinkState::Disabled => ("Off".into(), tone::NORMAL),
                LinkState::Failed => ("No DHCP server answered".into(), tone::WARNING),
            };
            let name = if ethernet.len() > 1 {
                format!("Ethernet {}", n + 1)
            } else {
                "Ethernet".into()
            };
            let r = rows.info(&name, status);
            r.kind = kind::CARD;
            r.tone = t;
            r.icon = icon("ethernet", ui);
            r.busy = iface.state == LinkState::Configuring;
            if n == 0 {
                r.header = "ETHERNET".into();
            }
            details(&mut rows, iface);
        }
        self.vpn_row(&mut rows, ui);
        rows.finish()
    }

    /// A link's DNS servers: the ones typed for it, else the network's
    /// (its DHCP server's, then its IPv6 router's). OK types them.
    fn dns_row(&self, rows: &mut Rows, iface: &Interface) {
        let typed = self
            .store
            .get()
            .dns_servers
            .get(&iface.name)
            .cloned()
            .unwrap_or_default();
        let network: Vec<String> = iface
            .ipv4
            .iter()
            .flat_map(|c| c.dns.iter())
            .chain(&iface.ipv6_dns)
            .cloned()
            .collect();
        let shown = if typed.is_empty() { &network } else { &typed };
        let r = rows.push(
            RowId::Dns(iface.name.clone()),
            "DNS",
            if shown.is_empty() {
                "None".into()
            } else {
                shown.join(", ")
            },
        );
        r.description = if typed.is_empty() {
            "Automatic: the network's own. OK to type others."
        } else {
            "Typed, used instead of the network's own. Empty them for Automatic."
        }
        .into();
    }
}
