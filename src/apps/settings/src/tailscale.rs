//! Tailscale in Network & internet > VPN (decision 0059): one of the VPNs
//! there, added from *Add a VPN* like a WireGuard one. Adding it downloads
//! it (netd does) and uses it; its page shows the code to sign in with a
//! phone, then the account, the box's address and the tailnet's devices.

use super::*;
use vpn::VpnPage;

/// What OK does on one of Tailscale's own rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailscaleAction {
    /// Download it (again, after a failure) and use it.
    Add,
    /// The row the sign-in code is shown above: OK does nothing.
    SignIn,
    Update,
    SignOut,
}

/// About how much it downloads, for the viewer.
const SIZE: &str = "45 MB";

/// "12 MB".
fn megabytes(n: u64) -> String {
    format!("{} MB", n / 1_000_000)
}

/// The sign-in address as a QR code: one pixel a module, with the white
/// border readers need; the screen enlarges it without smoothing.
fn qr_image(url: &str) -> Option<slint::Image> {
    let code = qrcode::QrCode::new(url.as_bytes()).ok()?;
    let (width, border) = (code.width(), 4);
    let size = width + 2 * border;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(size as u32, size as u32);
    let px = buf.make_mut_slice();
    px.fill(slint::Rgb8Pixel {
        r: 255,
        g: 255,
        b: 255,
    });
    for (i, c) in code.to_colors().into_iter().enumerate() {
        if c == qrcode::Color::Dark {
            px[(i / width + border) * size + i % width + border] =
                slint::Rgb8Pixel { r: 0, g: 0, b: 0 };
        }
    }
    Some(slint::Image::from_rgb8(buf))
}

impl Settings {
    pub(super) fn tailscale_status(&self) -> Option<&TailscaleStatus> {
        Some(&self.net.as_ref()?.vpn.as_ref()?.tailscale)
    }

    /// It is on the box.
    pub(super) fn tailscale_added(&self) -> bool {
        self.tailscale_status().is_some_and(|t| t.version.is_some())
    }

    /// The row the sign-in code goes above, and the code; `None` when no
    /// sign-in is asked.
    pub(super) fn tailscale_code(&mut self, ids: &[RowId]) -> Option<(usize, slint::Image)> {
        let row = ids
            .iter()
            .position(|id| *id == RowId::Tailscale(TailscaleAction::SignIn))?;
        let url = self.tailscale_status()?.login_url.clone()?;
        if self.vpn.code.as_ref().is_none_or(|(u, _)| *u != url) {
            self.vpn.code = qr_image(&url).map(|i| (url, i));
        }
        Some((row, self.vpn.code.as_ref()?.1.clone()))
    }

    /// Add a VPN > Tailscale.
    pub(super) fn tailscale_add_rows(&self, rows: &mut Rows, ui: &SettingsWindow) {
        let added = self.tailscale_added();
        let r = rows.push(
            RowId::Tailscale(TailscaleAction::Add),
            "Tailscale",
            if added { "Added" } else { "" },
        );
        r.header = "TAILSCALE".into();
        r.icon = icon("lock", ui);
        r.description = if added {
            "Already added.".into()
        } else {
            format!("Your own devices. About {SIZE}, once.").into()
        };
    }

    pub(super) fn tailscale_rows(&self, rows: &mut Rows, ui: &SettingsWindow) {
        let Some(t) = self.tailscale_status() else {
            rows.info("Not available", "").description =
                "The network service isn't running.".into();
            return;
        };
        if t.version.is_none() {
            return self.tailscale_download_rows(t, rows, ui);
        }
        let (value, tone, why) = self.vpn_state(TAILSCALE);
        let on = self.store.get().vpn_active.as_deref() == Some(TAILSCALE);
        let r = rows.push(RowId::VpnSwitch(TAILSCALE.into()), "Use this VPN", value);
        r.busy = value.ends_with('…');
        r.kind = kind::SWITCH;
        r.on = on;
        r.tone = tone;
        r.description = match (why, value) {
            // The code is right below.
            _ if on && t.login_url.is_some() => "Waiting for you to sign in.".into(),
            (Some(why), _) => why,
            (None, "Off") => "One VPN is used at a time.".into(),
            (None, v) => v.into(),
        }
        .into();
        if let Some(url) = t.login_url.as_ref().filter(|_| on) {
            let r = rows.push(
                RowId::Tailscale(TailscaleAction::SignIn),
                "Scan the code with your phone",
                "",
            );
            r.kind = kind::INFO;
            r.header = "SIGN IN".into();
            r.description = format!("Or open {url} on any device.").into();
        }
        self.vpn_at_startup_row(TAILSCALE, rows);
        if let Some(account) = &t.account {
            let r = rows.info("Account", account.clone());
            r.header = "YOUR TAILNET".into();
            if let Some(n) = &t.tailnet {
                rows.info("Tailnet", n.clone());
            }
            let r = rows.info("This box", t.addresses.first().cloned().unwrap_or_default());
            r.description = match t.addresses.get(1) {
                Some(v6) => format!("Also {v6}."),
                None => "".into(),
            }
            .into();
            let mut header = Some("DEVICES");
            for d in &t.devices {
                let r = rows.info(&d.name, if d.online { "Online" } else { "Offline" });
                r.header = header.take().unwrap_or_default().into();
                r.icon = icon(
                    match d.os.to_lowercase().as_str() {
                        "ios" | "android" => "phone",
                        "tvos" | "androidtv" => "tv",
                        _ => "monitor",
                    },
                    ui,
                );
                r.tone = if d.online {
                    tone::SUCCESS
                } else {
                    tone::NORMAL
                };
                r.description = [d.os.as_str(), d.address.as_str()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ")
                    .into();
            }
            if let Some(h) = header {
                let r = rows.info("No other devices", "");
                r.header = h.into();
                r.description = "Devices on your account show here.".into();
            }
        }
        let r = rows.info("Version", t.version.clone().unwrap_or_default());
        r.header = "TAILSCALE".into();
        match (t.download, &t.update, &t.download_error) {
            (Some(n), _, _) => {
                let r = rows.info("Downloading the update…", megabytes(n));
                r.busy = true;
            }
            (None, Some(v), error) => {
                let r = rows.push(
                    RowId::Tailscale(TailscaleAction::Update),
                    &format!("Update to {v}"),
                    "",
                );
                r.kind = kind::ACTION;
                r.icon = icon("download", ui);
                r.description = match error {
                    Some(e) => {
                        r.tone = tone::WARNING;
                        e.clone()
                    }
                    None => "It reconnects if in use.".into(),
                }
                .into();
            }
            _ => {}
        }
        if t.account.is_some() {
            let r = rows.push(RowId::Tailscale(TailscaleAction::SignOut), "Sign out", "");
            r.kind = kind::ACTION;
            r.description = "Until you sign in again.".into();
        }
        let r = rows.push(
            RowId::Choice(ChoiceKind::VpnRemove(TAILSCALE.into())),
            "Remove Tailscale",
            "",
        );
        r.kind = kind::ACTION;
        r.tone = tone::DANGER;
        r.description = "Signs out, and deletes Tailscale.".into();
    }

    /// Not on the box (yet): downloading, or failed.
    fn tailscale_download_rows(&self, t: &TailscaleStatus, rows: &mut Rows, ui: &SettingsWindow) {
        match (t.download, &t.download_error) {
            (Some(n), _) => {
                let r = rows.info("Downloading Tailscale…", megabytes(n));
                r.busy = true;
                r.description = format!("About {SIZE}, once.").into();
            }
            (None, error) => {
                let r = rows.push(
                    RowId::Tailscale(TailscaleAction::Add),
                    if error.is_some() {
                        "Try again"
                    } else {
                        "Download Tailscale"
                    },
                    "",
                );
                r.kind = kind::ACTION;
                r.icon = icon("download", ui);
                match error {
                    Some(e) => {
                        r.tone = tone::WARNING;
                        r.description = e.clone().into();
                    }
                    None => {
                        r.description =
                            format!("About {SIZE}. Then sign in with your phone.").into()
                    }
                }
            }
        }
    }

    pub(super) fn tailscale_activate(&mut self, a: TailscaleAction) -> std::io::Result<()> {
        match a {
            TailscaleAction::Add => {
                if !self.tailscale_added() {
                    self.net_request(NetRequest::TailscaleInstall);
                    // Used once it is on the box: as "Add and connect".
                    self.vpn.tailscale_connect = true;
                }
                if self.vpn_page() != Some(&VpnPage::Tailscale) {
                    self.vpn_open_tailscale();
                }
            }
            TailscaleAction::SignIn => {}
            TailscaleAction::Update => self.net_request(NetRequest::TailscaleInstall),
            TailscaleAction::SignOut => {
                self.net_request(NetRequest::TailscaleLogout);
                self.flash("Signed out", 0);
            }
        }
        Ok(())
    }

    /// netd's status changed: once downloaded for adding it, use it, and at
    /// startup too unless another VPN is chosen.
    pub(super) fn tailscale_status_changed(&mut self) {
        let Some(t) = self.tailscale_status() else {
            return;
        };
        // Until netd says how it went: a status sent before it started the
        // download has neither.
        let (added, failed) = (t.version.is_some(), t.download_error.is_some());
        if !self.vpn.tailscale_connect || t.download.is_some() || !(added || failed) {
            return;
        }
        self.vpn.tailscale_connect = false;
        if !added {
            return; // Failed: its page says why.
        }
        let r = self.store.update(|s| {
            s.vpn_active = Some(TAILSCALE.into());
            s.vpn_at_startup.get_or_insert_with(|| TAILSCALE.into());
        });
        match r {
            Ok(()) => self.flash("Tailscale added", 0),
            Err(e) => self.save_failed(e),
        }
    }
}

impl Settings {
    /// Made-up states, for screenshots: downloading, sign-in, connected.
    pub(super) fn tailscale_demo(&mut self, what: &str) {
        let mut net = self.net.clone().unwrap_or_default();
        let v = net.vpn.get_or_insert_with(Default::default);
        let mut t = TailscaleStatus {
            version: Some("1.106.5".into()),
            ..Default::default()
        };
        let device = |name: &str, os: &str, address: &str, online| TailscaleDevice {
            name: name.into(),
            os: os.into(),
            address: address.into(),
            online,
        };
        v.state = VpnState::Connecting;
        match what {
            "downloading" => (t.version, t.download) = (None, Some(18_400_000)),
            "sign-in" => t.login_url = Some("https://login.tailscale.com/a/1a2b3c4d5e6f7a".into()),
            _ => {
                v.state = VpnState::Connected;
                t.account = Some("sam@example.com".into());
                t.tailnet = Some("example.com".into());
                t.addresses = vec!["100.101.102.103".into(), "fd7a:115c:a1e0::1".into()];
                t.devices = vec![
                    device("laptop", "macOS", "100.71.12.4", true),
                    device("nas", "linux", "100.88.3.21", true),
                    device("phone", "iOS", "100.64.9.77", false),
                ];
                t.update = Some("1.108.0".into());
            }
        }
        *v.tailscale = t;
        if what != "downloading" {
            v.active = Some(TAILSCALE.into());
            let _ = self.store.update(|s| s.vpn_active = Some(TAILSCALE.into()));
        }
        self.update(Update::Net(Some(net)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_has_its_border() {
        let i = qr_image("https://login.tailscale.com/a/0123456789ab").unwrap();
        let s = i.size();
        // Version 3 (29 modules) and 4 on each side.
        assert_eq!((s.width, s.height), (37, 37));
        let px = i.to_rgb8().unwrap();
        let px = px.as_slice();
        assert!(px[..37].iter().all(|p| p.r == 255), "a white border");
        assert_eq!(px[4 * 37 + 4].r, 0, "a finder pattern's corner");
    }
}
