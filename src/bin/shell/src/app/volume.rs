//! The volume of an output that gets PCM only (decision 0015): the volume
//! keys change it here, saved per device and sent to the player at once,
//! and an indicator shows it for a moment. Outputs that take bitstreams keep their
//! volume on the receiver or TV, over HDMI-CEC.

use super::*;

/// How long the volume indicator stays after the last key.
const OSD_FOR: Duration = Duration::from_secs(2);

/// The output whose volume is ours.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct LocalVolume {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) percent: u32,
}

#[derive(Default)]
pub(super) struct VolumeView {
    pub(super) policy: Option<tvos_policy::VolumePolicy>,
    /// The indicator shows until then (after a volume key).
    pub(super) osd_until: Option<Instant>,
    /// The level Mute went down from, to come back to.
    pub(super) before_mute: Option<(String, u32)>,
}

impl Shell {
    /// The active output, when its volume is ours. The level comes from
    /// the settings (audiod's report lags them by a scan).
    pub(super) fn local_volume(&self) -> Option<LocalVolume> {
        let a = self.audio.as_ref()?;
        if a.volume_method != Some(VolumeMethod::Software) {
            return None;
        }
        let id = a.active.as_ref()?;
        let o = a.outputs.iter().find(|o| &o.id == id)?;
        let saved = self.store.get().audio_devices.get(id).and_then(|d| d.volume_percent);
        let percent = match &self.volume.policy {
            Some(p) => p.percent(saved, o.kind),
            None => saved.or(o.volume_percent)?,
        };
        Some(LocalVolume { id: id.clone(), name: self.store.get().audio_name(id, &o.name), percent })
    }

    /// A volume key: `steps` up or down.
    pub(super) fn volume_key(&mut self, steps: i32) {
        let Some(v) = self.local_volume() else {
            return self.cec(CecRequest::Volume { up: steps > 0 }, "");
        };
        let Some(policy) = &self.volume.policy else {
            log::error!("volume: audio-formats.toml has no [volume]");
            return self.flash("The volume can't be changed on this device", 2);
        };
        // Up from Mute goes back to where it was muted from.
        let to = match self.volume.before_mute.take() {
            Some((id, p)) if v.percent == 0 && steps > 0 && id == v.id => p,
            _ => policy.step(v.percent, steps),
        };
        self.set_volume(&v, to);
    }

    /// Mute, or back to the level before it.
    pub(super) fn mute_key(&mut self) {
        let Some(v) = self.local_volume() else {
            return self.cec(CecRequest::Mute, "");
        };
        let to = if v.percent > 0 {
            self.volume.before_mute = Some((v.id.clone(), v.percent));
            0
        } else {
            match self.volume.before_mute.take() {
                Some((id, p)) if id == v.id => p,
                _ => self.volume.policy.as_ref().map(|p| p.step(0, 1)).unwrap_or(0),
            }
        };
        self.set_volume(&v, to);
    }

    fn set_volume(&mut self, v: &LocalVolume, percent: u32) {
        self.volume.osd_until = Some(Instant::now() + OSD_FOR);
        if percent == v.percent {
            return;
        }
        // Written a moment after the last step (the shell's tick), not at
        // each of the 8 steps a second of a held key; the player hears of
        // it at once.
        self.store.update_later(|s| {
            let fresh = s.new_audio_device(&v.name);
            s.audio_devices.entry(v.id.clone()).or_insert(fresh).volume_percent = Some(percent);
        });
        if self.player.state.is_some_and(|s| s != PlaybackState::Idle)
            || self.hdmi.selected.is_some()
        {
            self.services.player(PlayerCommand::Volume {
                output: v.id.clone(),
                percent,
            });
        }
    }

    /// The indicator.
    pub(super) fn sync_volume(&self, ui: &AppWindow) {
        let v = self.local_volume();
        ui.set_volume_percent(v.as_ref().map(|v| v.percent as i32).unwrap_or(0));
        ui.set_volume_osd(v.is_some() && self.volume.osd_until.is_some());
    }
}
