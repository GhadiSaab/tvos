//! The Display page.

use super::*;

impl Settings {
    pub(crate) fn display_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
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
        r.description = "From the ones your TV offers.".into();

        let value = match (&disp, s.ui_refresh_hz) {
            (Some(d), None) => format!("Auto · {}", d.ui_mode.rate_label()),
            (Some(d), Some(_)) => d.ui_mode.rate_label(),
            (None, None) => "Auto".into(),
            (None, Some(hz)) => Mode::new(0, 0, hz).rate_label(),
        };
        rows.push(RowId::RefreshRate, "Refresh rate", value)
            .description = "Video may switch to its own rate, then back.".into();

        let hdr = self.effective_hdr();
        let r = rows.push(RowId::Choice(ChoiceKind::Hdr), "HDR", hdr.label());
        r.header = "VIDEO".into();
        r.description = match hdr {
            HdrMode::Auto => "HDR only while HDR video plays. Menus stay SDR.",
            HdrMode::Off => "Never switch the TV to HDR; HDR video is tone-mapped.",
        }
        .into();
        let tone = self.store.get().tone_mapping;
        rows.push(
            RowId::Choice(ChoiceKind::ToneMapping),
            "Tone mapping",
            tone.label(),
        )
        .description = tone_mapping_description(tone).into();

        let matching = self.effective_frame_rate_matching();
        let at = disp
            .as_ref()
            .map(|d| d.ui_mode.rate_label())
            .unwrap_or_else(|| "the refresh rate above".into());
        rows.push(
            RowId::Choice(ChoiceKind::FrameRate),
            "Match content frame rate",
            matching.label(),
        )
        .description = match matching {
            FrameRateMatching::Always => {
                "The TV follows the video. It blanks for a moment.".to_string()
            }
            FrameRateMatching::SeamlessOnly => {
                "Follows the video with VRR, without blanking.".to_string()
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
                (Some((lo, hi)), false) => {
                    format!(" · VRR {lo:.0}–{hi:.0} Hz (not usable with this GPU)")
                }
                (None, _) => " · no VRR".into(),
            };
            let r = rows.info(
                "TV",
                d.tv_name.clone().unwrap_or_else(|| d.connector.clone()),
            );
            r.header = "TV".into();
            r.description = format!(
                "{} · {} modes offered · {hdr}{vrr}",
                d.connector,
                d.offered.len()
            )
            .into();
        }

        let r = rows.info(
            "HDMI-CEC",
            match &self.cec {
                Some(CecStatus {
                    adapter: Some(a),
                    physical_address,
                    ..
                }) => {
                    format!(
                        "{a} · {}",
                        physical_address
                            .clone()
                            .unwrap_or_else(|| "no address".into())
                    )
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
}
