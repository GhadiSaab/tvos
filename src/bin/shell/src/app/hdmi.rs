use super::*;

#[derive(Default)]
pub(super) struct HdmiView {
    pub inputs: Vec<HdmiInput>,
    pub selected: Option<HdmiInput>,
    pub status: Option<HdmiStatus>,
    pub last_signal: Option<(String, HdmiSignal, HdmiAudio)>,
    pub video: bool,
    request_id: u64,
    retry_at: Option<Instant>,
    output_size: Option<(u32, u32)>,
    pub options: Rc<VecModel<ChoiceRow>>,
    pub info: Rc<VecModel<crate::InfoRow>>,
}

impl Shell {
    pub(super) fn hdmi_inputs_changed(&mut self, inputs: Vec<HdmiInput>) {
        let was_empty = self.hdmi.inputs.is_empty();
        let focused = self
            .hdmi
            .inputs
            .get(self.nav.hdmi_focus)
            .map(|i| i.id.clone());
        self.hdmi.inputs = inputs;
        if let Some(index) = focused.and_then(|id| self.hdmi.inputs.iter().position(|i| i.id == id))
        {
            self.nav.hdmi_focus = index;
        }
        if self.nav.screen != Screen::Hdmi || self.asleep {
            return;
        }
        if let Some(selected) = &self.hdmi.selected {
            match self.hdmi.inputs.iter().position(|i| i.id == selected.id) {
                Some(index) if self.hdmi.inputs[index] != *selected => self.select_hdmi(index),
                Some(_) => {}
                None => self.stop_hdmi(),
            }
        } else if was_empty {
            self.auto_hdmi();
        }
    }

    pub(super) fn auto_hdmi(&mut self) {
        if self.hdmi.inputs.len() == 1 && self.hdmi.selected.is_none() {
            self.select_hdmi(0);
        }
    }

    pub(super) fn select_hdmi(&mut self, index: usize) {
        let Some(input) = self.hdmi.inputs.get(index).cloned() else {
            return;
        };
        if self.mode_switched {
            self.mode_switched = false;
            self.revert_mode_at = None;
            if let Err(e) = self.switch_mode(None) {
                log::warn!("display: cannot return to UI mode for HDMI input: {e}");
            }
        }
        self.clear_hdmi_picture();
        self.hdmi.selected = Some(input);
        self.nav.hdmi_selected = true;
        self.start_hdmi();
    }

    fn start_hdmi(&mut self) {
        let Some(input) = self.hdmi.selected.clone() else {
            return;
        };
        self.hdmi.request_id = self.hdmi.request_id.wrapping_add(1);
        self.hdmi.status = Some(HdmiStatus::Connecting);
        self.hdmi.output_size = None;
        self.hdmi.retry_at = None;
        self.send_hdmi_output();
        self.services.player(PlayerCommand::OpenHdmi {
            input,
            request_id: self.hdmi.request_id,
        });
    }

    pub(super) fn stop_hdmi(&mut self) {
        if self.hdmi.selected.take().is_some() {
            self.services.player(PlayerCommand::Stop);
            self.clear_hdmi_picture();
        }
        self.hdmi.status = None;
        self.hdmi.retry_at = None;
        self.hdmi.output_size = None;
        self.nav.hdmi_info = false;
        self.nav.hdmi_selected = false;
    }

    fn clear_hdmi_picture(&mut self) {
        if self.hdmi.video {
            self.host.video(None);
            self.hdmi.video = false;
        }
    }

    fn hdmi_request_is_current(&self, id: u64) -> bool {
        self.nav.screen == Screen::Hdmi
            && self.hdmi.selected.is_some()
            && self.hdmi.request_id == id
    }

    pub(super) fn hdmi_video(&mut self, id: u64, path: &str) {
        if self.hdmi_request_is_current(id) {
            self.host.video(Some(path));
            self.hdmi.video = true;
        }
    }

    pub(super) fn hdmi_status(&mut self, id: u64, status: HdmiStatus) {
        if !self.hdmi_request_is_current(id) {
            return;
        }
        self.hdmi.retry_at = None;
        if let HdmiStatus::Live { signal, audio } = &status {
            if let Some(input) = &self.hdmi.selected {
                self.hdmi.last_signal = Some((input.name.clone(), signal.clone(), *audio));
            }
        } else {
            self.clear_hdmi_picture();
        }
        self.hdmi.status = Some(status);
    }

    pub(super) fn hdmi_player_lost(&mut self) {
        if self.hdmi.selected.is_some() {
            self.clear_hdmi_picture();
            self.hdmi.status = Some(HdmiStatus::Waiting {
                message: "Waiting for the player".into(),
            });
            self.hdmi.retry_at = Some(Instant::now() + Duration::from_secs(1));
        }
    }

    fn send_hdmi_output(&mut self) {
        let size = self
            .display()
            .map(|d| d.mode.size())
            .unwrap_or((1920, 1080));
        if self.hdmi.output_size != Some(size) {
            self.services.player(PlayerCommand::Output {
                width: size.0,
                height: size.1,
                signal: DynamicRange::Sdr,
                planes: false,
            });
            self.hdmi.output_size = Some(size);
        }
    }

    pub(super) fn hdmi_tick(&mut self, now: Instant) {
        if self.asleep || self.nav.screen != Screen::Hdmi || self.hdmi.selected.is_none() {
            return;
        }
        if self.hdmi.retry_at.is_some_and(|t| now >= t) {
            if self.try_player() {
                self.start_hdmi();
                self.sync();
            }
        } else {
            self.send_hdmi_output();
        }
    }

    pub(super) fn next_hdmi_tick(&self) -> Option<Instant> {
        self.hdmi.retry_at.filter(|_| {
            !self.asleep && self.nav.screen == Screen::Hdmi && self.hdmi.selected.is_some()
        })
    }

    pub(super) fn sync_hdmi(&self, ui: &AppWindow) {
        let selected = self.hdmi.selected.as_ref();
        let live = matches!(self.hdmi.status, Some(HdmiStatus::Live { .. })) && self.hdmi.video;
        let status = match &self.hdmi.status {
            Some(HdmiStatus::Waiting { message }) => message.as_str(),
            Some(HdmiStatus::Disconnected) => "Capture device disconnected",
            Some(HdmiStatus::Connecting | HdmiStatus::Live { .. }) => "Opening HDMI input",
            None => "Connect an HDMI capture device",
        };
        ui.set_hdmi_selected(selected.is_some());
        ui.set_hdmi_live(live);
        ui.set_hdmi_info_open(self.nav.hdmi_info);
        ui.set_hdmi_focus(self.nav.hdmi_focus as i32);
        ui.set_hdmi_name(selected.map(|i| i.name.as_str()).unwrap_or("").into());
        ui.set_hdmi_status(status.into());
        update_model(
            &self.hdmi.options,
            self.hdmi
                .inputs
                .iter()
                .map(|i| ChoiceRow {
                    label: i.name.as_str().into(),
                    description: format!("{} · {}", i.driver, i.node).into(),
                    available: true,
                    selected: false,
                })
                .collect(),
        );
        let rows = if self.nav.hdmi_info {
            selected
                .map(|i| {
                    let mut lines = crate::diagnostics::hdmi_device_lines(i);
                    match &self.hdmi.status {
                        Some(HdmiStatus::Live { signal, audio }) => {
                            lines.extend(crate::diagnostics::hdmi_signal_lines(signal, *audio))
                        }
                        _ => lines.push(crate::diagnostics::Line {
                            label: "Signal".into(),
                            value: status.into(),
                            ..Default::default()
                        }),
                    }
                    lines
                        .into_iter()
                        .map(|l| crate::InfoRow {
                            header: l.header.into(),
                            label: l.label.into(),
                            value: l.value.into(),
                            warn: l.tone == 2,
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        update_model(&self.hdmi.info, rows);
    }

    pub(crate) fn render_hdmi_signal(&mut self, signal: HdmiSignal) {
        let id = self.hdmi.request_id;
        self.hdmi_video(id, "");
        self.hdmi_status(
            id,
            HdmiStatus::Live {
                signal,
                audio: HdmiAudio::Playing,
            },
        );
        self.sync();
    }
}
