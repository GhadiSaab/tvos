//! matte-audiod: audio outputs.
//!
//! Finds HDMI sinks through their ELD, USB audio devices (headsets, DACs)
//! and analog outputs (the headphone jack, built-in speakers, line out:
//! unmuted when their card appears, see `analog_volume_percent`), applies each device's own settings (`audio_devices` in the
//! settings file: surround mode, formats passed through, lip-sync delay,
//! volume for outputs that get PCM only),
//! and picks the output sound goes to: the one chosen in Settings if it's
//! connected, else the one plugged in last. The player asks audiod for
//! this before choosing between passthrough and PCM.
//!
//! Bluetooth headphones and speakers are outputs too, from bluez-alsa (see
//! `bluetooth`).
//!
//! Outputs are looked at again only when something says they changed: a
//! sound card or one of its controls (`events`: jacks, HDMI ELD),
//! bluez-alsa's D-Bus signals, or the settings file. Clients subscribe
//! (`AudioRequest::Subscribe`) and get the status after every change.
//!
//! A TV's ELD goes away for a moment while the display changes mode (a
//! refresh rate matched to a film, a resolution chosen in Settings): the
//! HDMI output it describes is kept for `HDMI_GRACE` after that, so sound
//! doesn't move to another output and Auto doesn't take the TV for one
//! plugged in again (see `Held`).
//!
//! Not in this build: UI sounds (there is no request for them yet).

mod bluetooth;
mod events;
mod receiver;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use matte_alsa::{
    analog_outputs, enabled_passthrough, fixed_bits, fixed_rate, hdmi_pins, max_channels,
    passthrough_formats, pcm_bit_choices, pcm_channel_choices, pcm_rate_choices, unmute_analog,
    usb_outputs, AnalogOutput, SinkCaps,
};
use matte_ipc::*;
use matte_policy::AudioPolicy;
use matte_settings::Settings;

/// Order in which outputs appeared: higher = plugged in later.
#[derive(Default)]
struct Arrivals {
    seq: HashMap<String, u64>,
    next: u64,
}

impl Arrivals {
    /// Note the outputs present now (in the order given) and forget the
    /// ones that went away.
    fn update(&mut self, ids: &[String]) {
        self.seq.retain(|id, _| ids.contains(id));
        for id in ids {
            if !self.seq.contains_key(id) {
                self.next += 1;
                self.seq.insert(id.clone(), self.next);
            }
        }
    }

    /// The output plugged in last among those `usable` accepts.
    fn latest(&self, usable: impl Fn(&str) -> bool) -> Option<&String> {
        self.seq
            .iter()
            .filter(|(id, _)| usable(id))
            .max_by_key(|(_, s)| **s)
            .map(|(id, _)| id)
    }
}

fn output(
    policy: &AudioPolicy,
    settings: &Settings,
    id: String,
    name: String,
    kind: OutputKind,
    caps: &SinkCaps,
    pcm: Option<String>,
) -> AudioOutput {
    let dev = settings.audio_device(&id);
    let passthrough = enabled_passthrough(policy, caps, &dev);
    AudioOutput {
        supported_passthrough: passthrough_formats(policy, caps),
        // PCM only: the volume is ours (decision 0015).
        volume_percent: passthrough
            .is_empty()
            .then(|| policy.volume.percent(dev.volume_percent, kind)),
        passthrough,
        max_pcm_channels: max_channels(policy, caps, &dev),
        device_max_channels: caps.pcm_max_channels.max(2),
        delay_ms: dev.delay_ms,
        id,
        name,
        kind,
        connected: true,
        pcm,
        pcm_rates: pcm_rate_choices(policy, caps),
        pcm_bits: pcm_bit_choices(caps),
        pcm_channels: pcm_channel_choices(policy, caps),
        pcm_rate: fixed_rate(policy, caps, &dev),
        pcm_sample_bits: fixed_bits(caps, &dev),
        details: AudioDetails {
            connection: caps.connection.clone(),
            card: caps.card.clone(),
            chip: caps.chip.clone(),
            formats: caps
                .formats
                .iter()
                .map(|f| AudioFormatCaps {
                    name: f.name.clone(),
                    channels: f.channels,
                    rates: f.rates.clone(),
                    bits: f.bits.clone(),
                    max_kbps: f.max_kbps,
                })
                .collect(),
            speakers: caps.speakers.clone(),
            latency_ms: caps.latency_ms,
            sample_formats: caps.sample_formats.clone(),
        },
        codec: None,
        codecs: vec![],
    }
}

/// How long an HDMI output whose ELD went away is still taken as there:
/// longer than a modeset (a few hundred ms, up to about 2 s for a TV that
/// re-syncs slowly), shorter than unplugging a cable and plugging it back.
const HDMI_GRACE: Duration = Duration::from_secs(4);

/// HDMI outputs seen lately, and since when each has been missing.
#[derive(Default)]
struct Held {
    seen: HashMap<String, (AudioOutput, Option<Instant>)>,
}

impl Held {
    /// Add to `outputs` the HDMI outputs missing for less than
    /// `HDMI_GRACE` (as they last were), remember the ones there, and
    /// forget the ones gone for longer. Returns when the next one should
    /// be let go, so the caller looks again then.
    fn keep(&mut self, outputs: &mut Vec<AudioOutput>, now: Instant) -> Option<Instant> {
        for o in outputs.iter().filter(|o| o.kind == OutputKind::Hdmi) {
            self.seen.insert(o.id.clone(), (o.clone(), None));
        }
        let mut next: Option<Instant> = None;
        self.seen.retain(|id, (o, since)| {
            if outputs.iter().any(|x| &x.id == id) {
                return true;
            }
            let since = *since.get_or_insert(now);
            let until = since + HDMI_GRACE;
            if now >= until {
                log::info!("output {id}: gone");
                return false;
            }
            outputs.push(o.clone());
            next = Some(next.map_or(until, |n| n.min(until)));
            true
        });
        next
    }
}

/// Cards whose analog outputs have been unmuted.
type Unmuted = std::collections::HashSet<String>;

fn scan(
    policy: &AudioPolicy,
    settings: &Settings,
    arrivals: &mut Arrivals,
    unmuted: &mut Unmuted,
    proc_asound: &Path,
    bluetooth: &[bluetooth::BtOutput],
    held: &mut Held,
    now: Instant,
) -> (AudioStatus, Option<Instant>) {
    let mut outputs: Vec<AudioOutput> = Vec::new();
    // Order of appearance decides Auto at boot (the last one wins): built-in
    // speakers and line outs, then HDMI, then headphones in the jack and USB
    // devices. So a TV beats the laptop's speakers, and a headset that is
    // already plugged in beats the TV.
    let analog = analog_outputs(proc_asound);
    for a in &analog {
        if unmuted.insert(a.card_id.clone()) {
            match unmute_analog(a.card, policy.analog_volume_percent) {
                Ok(set) => log::info!(
                    "card {} ({}): analog playback at {}%: {set:?}",
                    a.card,
                    a.card_id,
                    policy.analog_volume_percent
                ),
                Err(e) => log::warn!(
                    "card {} ({}): can't unmute analog playback: {e}",
                    a.card,
                    a.card_id
                ),
            }
        }
    }
    unmuted.retain(|id| analog.iter().any(|a| &a.card_id == id));
    let analog_caps: HashMap<u32, SinkCaps> = analog
        .iter()
        .map(|a| (a.card, matte_alsa::analog_caps(proc_asound, a.card)))
        .collect();
    let headphone = |a: &AnalogOutput| a.jack.starts_with("Headphone");
    for a in analog.iter().filter(|a| a.connected && !headphone(a)) {
        outputs.push(output(
            policy,
            settings,
            a.device_id(),
            a.name.clone(),
            OutputKind::Analog,
            &analog_caps[&a.card],
            Some(format!("hw:{},0", a.card)),
        ));
    }
    // Each card's connected HDMI pins (in ELD order) play through its
    // connected HDMI PCM devices (in number order).
    let mut hdmi_used: HashMap<u32, usize> = HashMap::new();
    let mut hdmi_pcms: HashMap<u32, Vec<u32>> = HashMap::new();
    for pin in hdmi_pins(proc_asound) {
        let name = if pin.caps.monitor_name.is_empty() {
            "HDMI".into()
        } else {
            pin.caps.monitor_name.clone()
        };
        let k = hdmi_used.entry(pin.card).or_default();
        let pcms = hdmi_pcms
            .entry(pin.card)
            .or_insert_with(|| matte_alsa::connected_hdmi_pcms(pin.card));
        let pcm = pcms.get(*k).map(|d| format!("hw:{},{d}", pin.card));
        *k += 1;
        outputs.push(output(
            policy,
            settings,
            pin.device_id(),
            name,
            OutputKind::Hdmi,
            &pin.caps,
            pcm,
        ));
    }
    for a in analog.iter().filter(|a| a.connected && headphone(a)) {
        outputs.push(output(
            policy,
            settings,
            a.device_id(),
            a.name.clone(),
            OutputKind::Analog,
            &analog_caps[&a.card],
            Some(format!("hw:{},0", a.card)),
        ));
    }
    for usb in usb_outputs(proc_asound) {
        outputs.push(output(
            policy,
            settings,
            usb.device_id(),
            usb.name.clone(),
            OutputKind::Usb,
            &usb.caps,
            Some(format!("hw:{},0", usb.card)),
        ));
    }
    // Bluetooth headphones and speakers, in the order they connected.
    for bt in bluetooth {
        outputs.push(AudioOutput {
            codec: Some(bt.codec.clone()),
            codecs: bt.codecs.clone(),
            ..output(
                policy,
                settings,
                bt.device_id(),
                bt.name.clone(),
                OutputKind::Bluetooth,
                &bt.caps,
                Some(bt.pcm.clone()),
            )
        });
    }
    // Two identical devices: the second gets a suffix so each has its own id.
    let mut seen: HashMap<String, u32> = HashMap::new();
    for o in &mut outputs {
        let n = seen.entry(o.id.clone()).or_default();
        *n += 1;
        if *n > 1 {
            o.id = format!("{}#{n}", o.id);
        }
    }
    // A TV changing mode: still there (and still where it was in Auto's
    // order) for a moment.
    let recheck = held.keep(&mut outputs, now);
    let ids: Vec<String> = outputs.iter().map(|o| o.id.clone()).collect();
    arrivals.update(&ids);
    // A device the user disabled is never used, chosen or not: with only
    // disabled ones connected, sound goes nowhere.
    let usable = |id: &str| !settings.audio_device_disabled(id);
    let active = settings
        .audio_output
        .as_ref()
        .filter(|p| ids.contains(p) && usable(p))
        .or_else(|| arrivals.latest(usable))
        .cloned();
    // Sound decoded here is scaled here; bitstreams leave the volume to
    // the receiver or TV, over HDMI-CEC.
    let volume_method = active
        .as_ref()
        .and_then(|a| outputs.iter().find(|o| &o.id == a))
        .map(|o| match (o.volume_percent, o.kind) {
            (Some(_), _) => VolumeMethod::Software,
            (None, OutputKind::Hdmi) => VolumeMethod::Cec,
            (None, _) => VolumeMethod::None,
        });
    (
        AudioStatus {
            outputs,
            active,
            volume_method,
        },
        recheck,
    )
}

fn main() {
    matte_ipc::logger::init("audiod");
    let policy = match AudioPolicy::load() {
        Ok(p) => p,
        Err(e) => {
            log::error!("{e}");
            std::process::exit(1);
        }
    };
    let shared = Arc::new(Mutex::new(Shared::default()));
    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let mut last: Option<AudioStatus> = None;
            let mut arrivals = Arrivals::default();
            let mut unmuted = Unmuted::new();
            let mut held = Held::default();
            let wake = Wake::new();
            events::spawn(wake.clone());
            // The system bus, for Bluetooth outputs (none without it); a
            // new connection after a D-Bus restart.
            static BUS: OnceLock<matte_dbus::SystemBus> = OnceLock::new();
            let bus = BUS.get_or_init(|| matte_dbus::SystemBus::new(|_| Ok(())));
            let w = wake.clone();
            let bluealsa =
                matte_dbus::Follower::start(bus, "org.bluealsa", "/org/bluealsa", move || w.wake());
            // The shell writes the settings.
            let w = wake.clone();
            let mut settings = matte_settings::Reader::watched(move || w.wake());
            // Codecs and their order (decision 0021); without it, each
            // device keeps the codec bluez-alsa agreed.
            let bt_policy = matte_policy::BluetoothPolicy::load()
                .map_err(|e| log::error!("{e}"))
                .ok();
            let mut asked = HashMap::new();
            let receive = bt_policy
                .as_ref()
                .is_some_and(|p| p.profiles.iter().any(|x| x == "a2dp-sink"));
            let mut receiver = receiver::Receiver::default();
            loop {
                let conn = bus.get();
                let objs = bluealsa.objects();
                let bt = match conn.as_ref().zip(objs.as_ref()) {
                    Some((c, o)) => {
                        let outs = bluetooth::outputs(c, o, bt_policy.as_ref());
                        bluetooth::apply_codecs(
                            c,
                            &outs,
                            settings.get(),
                            bt_policy.as_ref(),
                            &mut asked,
                        );
                        outs
                    }
                    None => vec![],
                };
                let (s, recheck) = scan(
                    &policy,
                    settings.get(),
                    &mut arrivals,
                    &mut unmuted,
                    Path::new("/proc/asound"),
                    &bt,
                    &mut held,
                    Instant::now(),
                );
                if last.as_ref() != Some(&s) {
                    for o in &s.outputs {
                        log::info!(
                            "output {} ({:?}, {}, {}){}: passthrough {:?} of {:?}, up to {} channels, PCM {} Hz {} bits, delay {} ms{}",
                            o.id,
                            o.kind,
                            o.name,
                            o.pcm.as_deref().unwrap_or("no PCM"),
                            if s.active.as_ref() == Some(&o.id) { " [active]" } else { "" },
                            o.passthrough,
                            o.supported_passthrough,
                            o.max_pcm_channels,
                            o.pcm_rate.map_or("auto".into(), |r| r.to_string()),
                            o.pcm_sample_bits.map_or("auto".into(), |b| b.to_string()),
                            o.delay_ms,
                            o.codec.as_ref().map_or(String::new(), |c| format!(", codec {c} of {:?}", o.codecs))
                        );
                    }
                    if s.outputs.is_empty() {
                        log::info!("no audio output connected");
                    }
                    last = Some(s.clone());
                    shared.lock().unwrap().set_status(s.clone());
                }
                let active_pcm = s
                    .active
                    .as_ref()
                    .and_then(|id| s.outputs.iter().find(|o| &o.id == id))
                    .and_then(|o| o.pcm.as_deref());
                receiver.update(receive, active_pcm);
                wake.wait(recheck);
            }
        });
    }
    let server = match Server::bind("audiod") {
        Ok(s) => s,
        Err(e) => {
            log::error!("cannot bind socket: {e}");
            std::process::exit(1);
        }
    };
    server.serve(move |mut c| {
        while let Ok(Some(req)) = c.recv::<AudioRequest>() {
            let resp = match req {
                AudioRequest::Status => {
                    AudioResponse::Status(shared.lock().unwrap().status.clone())
                }
                AudioRequest::Subscribe => {
                    let s = shared.lock().unwrap();
                    s.publisher
                        .subscribe(&c, &AudioResponse::Status(s.status.clone()));
                    continue;
                }
            };
            if c.send(&resp).is_err() {
                return;
            }
        }
    });
}

/// The status and who follows it.
#[derive(Default)]
struct Shared {
    status: AudioStatus,
    publisher: Publisher,
}

impl Shared {
    fn set_status(&mut self, s: AudioStatus) {
        if self.status != s {
            self.status = s;
            self.publisher
                .publish(&AudioResponse::Status(self.status.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdmi(id: &str) -> AudioOutput {
        AudioOutput {
            id: id.into(),
            name: "TV".into(),
            kind: OutputKind::Hdmi,
            connected: true,
            supported_passthrough: vec![],
            passthrough: vec![],
            max_pcm_channels: 2,
            device_max_channels: 2,
            delay_ms: 0,
            pcm: Some("hw:0,3".into()),
            pcm_rates: vec![],
            pcm_bits: vec![],
            pcm_channels: vec![],
            pcm_rate: None,
            pcm_sample_bits: None,
            volume_percent: None,
            details: AudioDetails::default(),
            codec: None,
            codecs: vec![],
        }
    }

    #[test]
    fn a_tv_changing_mode_stays_for_a_moment() {
        let mut held = Held::default();
        let t0 = Instant::now();
        let mut outs = vec![hdmi("hdmi:tv")];
        assert_eq!(held.keep(&mut outs, t0), None);
        // The ELD blinks during the modeset: the TV is still listed.
        let mut outs = vec![];
        let next = held.keep(&mut outs, t0 + Duration::from_millis(100));
        assert_eq!(outs.len(), 1);
        assert_eq!(next, Some(t0 + Duration::from_millis(100) + HDMI_GRACE));
        // Back before the grace ends: nothing held any more.
        let mut outs = vec![hdmi("hdmi:tv")];
        assert_eq!(held.keep(&mut outs, t0 + Duration::from_secs(1)), None);
        assert_eq!(outs.len(), 1);
        // Unplugged for good: gone once the grace is over.
        let t1 = t0 + Duration::from_secs(2);
        let mut outs = vec![];
        held.keep(&mut outs, t1);
        assert_eq!(outs.len(), 1);
        let mut outs = vec![];
        assert_eq!(held.keep(&mut outs, t1 + HDMI_GRACE), None);
        assert!(outs.is_empty());
    }

    #[test]
    fn auto_follows_the_device_plugged_in_last() {
        let mut a = Arrivals::default();
        a.update(&["hdmi:tv".into(), "usb:headset".into()]);
        assert_eq!(a.latest(|_| true).map(String::as_str), Some("usb:headset"));
        a.update(&["hdmi:tv".into()]);
        assert_eq!(a.latest(|_| true).map(String::as_str), Some("hdmi:tv"));
        a.update(&["hdmi:tv".into(), "usb:headset".into()]);
        assert_eq!(a.latest(|_| true).map(String::as_str), Some("usb:headset"));
        // A disabled headset is skipped: Auto falls back to the TV.
        assert_eq!(
            a.latest(|id| id != "usb:headset").map(String::as_str),
            Some("hdmi:tv")
        );
    }
}
