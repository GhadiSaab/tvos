//! The sound thread, the master clock: the active output, its format, passthrough and volume.

use super::*;
use std::time::Instant;

/// How long after a failed open the output is tried again.
const REOPEN_AFTER: Duration = Duration::from_millis(500);

/// A chunk of sound: (generation, pts in µs, samples as bytes).
pub(super) type Chunk = (u64, i64, Vec<u8>);

/// What a pause takes back from the device: the last `delay_us` of the
/// sound written (`written`, oldest first), which it hadn't played yet, to
/// write again on resume. PCM is cut at the frame; a passthrough chunk the
/// cut falls in comes back whole (bursts are never cut: a few ms are heard
/// twice, and the clock follows).
pub(super) fn take_back(
    written: &mut VecDeque<Chunk>,
    delay_us: i64,
    f: &AudioFormat,
) -> VecDeque<Chunk> {
    let mut back = VecDeque::new();
    let mut left = (delay_us.max(0) * f.rate as i64 / 1_000_000) as usize * f.frame_bytes();
    while left > 0 {
        let Some((g, pts, mut data)) = written.pop_back() else {
            break;
        };
        if data.len() <= left || f.passthrough.is_some() {
            left = left.saturating_sub(data.len());
            back.push_front((g, pts, data));
        } else {
            let played = data.len() - left;
            let tail = data.split_off(played);
            back.push_front((g, pts + f.us(played), tail));
            written.push_back((g, pts, data));
            left = 0;
        }
    }
    back
}

pub(super) fn audio_loop(sh: Arc<Shared>) {
    let mut pcm: Option<(Sink, AudioFormat, Pcm)> = None;
    // The output and format that couldn't be opened, and when to try
    // again: an HDMI device is busy or gone for a moment while the display
    // changes mode, then plays again (issue #96).
    let mut failed: Option<((Sink, AudioFormat), Instant)> = None;
    let mut gen = sh.generation.load(Ordering::Relaxed);
    let mut was_playing = false;
    // The gain the last chunk ended at: a change ramps over the next one.
    let mut gain = sh.gain();
    // Sound written to the device lately (oldest first) and how long it
    // plays: a pause takes back what the device hadn't played yet...
    let mut written: VecDeque<Chunk> = VecDeque::new();
    let mut written_us = 0i64;
    // ...which is written first on resume (already at its volume).
    let mut replay: VecDeque<Chunk> = VecDeque::new();
    // The sound queued starts later than the picture: it waits its time.
    let mut held = false;
    loop {
        sh.pcm_open.store(pcm.is_some(), Ordering::Relaxed);
        if sh.stop.load(Ordering::Relaxed) {
            return;
        }
        // Follow the active output (headphones plugged in, ...) and the
        // format (passthrough or not, chosen again when either changes).
        let f = sh.fmt();
        let want = sh.sink.lock().unwrap().clone().map(|s| (s, f));
        let retry = match &failed {
            Some((f, at)) => want.as_ref() != Some(f) || Instant::now() >= *at,
            None => true,
        };
        if pcm.as_ref().map(|p| (&p.0, &p.1)) != want.as_ref().map(|w| (&w.0, &w.1)) && retry {
            pcm = None;
            sh.audio_clock.store(false, Ordering::Relaxed);
            written.clear();
            written_us = 0;
            replay.clear();
            if let Some((s, f)) = &want {
                match open_pcm(s, f) {
                    Ok((p, dev)) => {
                        log::info!(
                            "sound: {dev}, {} Hz, {} channels, {}, lip-sync delay {} ms",
                            f.rate,
                            f.channels,
                            f.label(),
                            s.delay_ms
                        );
                        pcm = Some((s.clone(), *f, p));
                        failed = None;
                    }
                    Err(e) => {
                        // Said once per output, then tried again quietly.
                        let again = failed
                            .as_ref()
                            .is_some_and(|(w, _)| Some(w) == want.as_ref());
                        if !again {
                            log::warn!("sound: can't open {}: {e}", s.pcm);
                            (sh.send)(PlayerEvent::Notice {
                                message: format!("No sound: {e}"),
                            });
                        }
                        failed = want.clone().map(|w| (w, Instant::now() + REOPEN_AFTER));
                    }
                }
            }
            if pcm.is_none() {
                // The system clock takes over from where sound was.
                sh.run_system_clock(None);
            }
        }
        let g = sh.generation.load(Ordering::Acquire);
        if g != gen {
            gen = g;
            if let Some((_, _, p)) = &mut pcm {
                p.drop_buffered();
            }
            written.clear();
            written_us = 0;
            replay.clear();
            held = false;
        }
        let playing = sh.playing.load(Ordering::Relaxed);
        if !playing {
            // Paused: silence at once, then wait. What the device hadn't
            // played yet comes back first on resume.
            if was_playing {
                if let Some((_, pf, p)) = &mut pcm {
                    let mut back = take_back(&mut written, p.delay_us(), pf);
                    back.append(&mut replay);
                    replay = back;
                    p.drop_buffered();
                }
                written.clear();
                written_us = 0;
            }
            was_playing = false;
            let q = sh.audio.lock().unwrap();
            let _ = sh.audio_cv.wait_timeout(q, Duration::from_millis(20));
            continue;
        }
        was_playing = true;
        let (chunk, replayed) = match replay.pop_front() {
            Some(c) => (Some(c), true),
            None => {
                let mut q = sh.audio.lock().unwrap();
                // Nothing is in the device yet and this sound is ahead of
                // the clock: writing it now would jump over the picture
                // before it. (The lip-sync delay alone holds nothing.)
                let first = q
                    .chunks
                    .front()
                    .filter(|c| c.0 == gen && written.is_empty() && sh.has_video)
                    .map(|c| c.1);
                if let (Some(pts), Some((sink, _, _))) = (first, &pcm) {
                    let due = pts + sink.delay_ms as i64 * 1000;
                    let ahead = if held { due } else { due.min(pts) } - sh.now_us();
                    if ahead > 0 {
                        held = true;
                        drop(q);
                        sh.play_without_sound(gen);
                        std::thread::sleep(Duration::from_micros(ahead.min(20_000) as u64));
                        continue;
                    }
                    held = false;
                }
                let c = match q.chunks.pop_front() {
                    Some(c) => {
                        q.queued_us -= f.us(c.2.len());
                        Some(c)
                    }
                    None => {
                        if sh.eof.load(Ordering::Relaxed) && !sh.audio_done.load(Ordering::Relaxed)
                        {
                            drop(q);
                            if let Some((_, _, p)) = &mut pcm {
                                p.drain();
                            }
                            sh.audio_done.store(true, Ordering::Relaxed);
                            continue;
                        }
                        let _ = sh.audio_cv.wait_timeout(q, Duration::from_millis(20));
                        // Decoded to the end, all sound written: what
                        // picture is left plays by the system clock.
                        if sh.eof.load(Ordering::Relaxed) && sh.audio_done.load(Ordering::Relaxed) {
                            sh.play_without_sound(gen);
                        }
                        None
                    }
                };
                (c, false)
            }
        };
        let Some((cgen, pts, mut samples)) = chunk else {
            continue;
        };
        if cgen != gen {
            continue;
        }
        let Some((sink, _, p)) = &mut pcm else {
            continue; // no device: the system clock runs, samples are dropped
        };
        if f.passthrough.is_none() && !replayed {
            let to = sh.gain();
            scale(&mut samples, f.bits, f.channels as usize, gain, to);
            gain = to;
        }
        if let Err(e) = p.write(&samples) {
            // Opened again on the next turn (the display changing mode
            // takes an HDMI device away for a moment).
            log::warn!("sound: {e}; opening the output again");
            pcm = None;
            continue;
        }
        let dur = f.us(samples.len());
        let end = pts + dur;
        let delay = p.delay_us();
        sh.pcm_delay_us.store(delay, Ordering::Relaxed);
        let heard = end - delay + sink.delay_ms as i64 * 1000;
        // Not after a pause or while a seek is pending (this chunk is from
        // the old position): checked under the clock's lock.
        sh.run_clock_if(Some(gen), true, |_| ClockPoint {
            media_ns: heard * 1000,
            mono_ns: mono_ns(),
            rate: 1,
        });
        written.push_back((cgen, pts, samples));
        written_us += dur;
        while written.len() > 1 && written_us - f.us(written[0].2.len()) >= WRITTEN_KEEP_US {
            let (_, _, old) = written.pop_front().unwrap();
            written_us -= f.us(old.len());
        }
    }
}

/// The rate to open the output at: the content's if the policy allows it
/// and the device takes it, else 48 kHz, else the device's highest. A
/// Bluetooth stream runs at the one rate agreed when it connected; HDMI,
/// USB and analog devices list theirs. Empty: unknown, anything goes.
pub fn output_rate(content: u32, policy_rates: Option<&[u32]>, device_rates: &[u32]) -> u32 {
    let mut rate = match policy_rates {
        Some(p) if p.contains(&content) => content,
        _ => 48000,
    };
    if !device_rates.is_empty() && !device_rates.contains(&rate) {
        rate = if device_rates.contains(&48000) {
            48000
        } else {
            device_rates.iter().copied().max().unwrap_or(48000)
        };
    }
    rate
}

/// How the selected track is passed through to an output that takes these
/// formats (audiod's list, with the device's settings applied), if it is:
/// DTS-HD whole if allowed, else its DTS core.
pub fn passthrough_mode(codec: &str, profile: &str, allowed: &[String]) -> Option<&'static str> {
    let on = |f: &str| allowed.iter().any(|a| a == f);
    match codec {
        "ac3" if on("ac3") => Some("ac3"),
        "eac3" if on("eac3") => Some("eac3"),
        "truehd" if on("truehd") => Some("truehd"),
        // DTS-HD (MA or HRA): the whole stream at high bit rate.
        "dts" if profile.starts_with("DTS-HD") && on("dtshd-ma") => Some("dtshd-ma"),
        "dts" if on("dts") => Some("dts"),
        _ => None,
    }
}

pub(super) fn passthrough_label(mode: &str) -> &'static str {
    match mode {
        "ac3" => "Dolby Digital",
        "eac3" => "Dolby Digital Plus",
        "truehd" => "Dolby TrueHD",
        "dts" => "DTS",
        "dtshd-ma" => "DTS-HD MA",
        _ => "bitstream",
    }
}

/// The sound's format for the selected track on this output: passed
/// through if the output takes it, else PCM with as many channels as it
/// takes (Stereo setting: 2), at the content's rate if audio-formats.toml
/// allows it, unless its PCM settings fix the rate or the sample size.
pub(super) fn choose_audio(
    media: &mut Pipeline,
    out: Option<&ActiveOutput>,
    pcm_rates: Option<&[u32]>,
) -> Result<AudioFormat, String> {
    let i = media.info();
    let Some((codec, ch, src_rate, _)) = &i.audio else {
        return Ok(AudioFormat::default());
    };
    if let Some(mode) =
        out.and_then(|o| passthrough_mode(codec, &i.details.audio_profile, &o.passthrough))
    {
        match media.set_passthrough(Some(mode)) {
            Ok(Some((rate, channels))) => {
                return Ok(AudioFormat {
                    rate,
                    channels,
                    bits: 16,
                    passthrough: Some(mode),
                })
            }
            Ok(None) => {}
            Err(e) => log::warn!("sound: can't pass {mode} through, decoding it: {e}"),
        }
    }
    media.set_passthrough(None)?;
    let max_ch = out.map(|s| s.max_channels).unwrap_or(2);
    let rate = match out {
        Some(ActiveOutput {
            fixed_rate: Some(r),
            ..
        }) => *r,
        s => output_rate(
            *src_rate,
            pcm_rates,
            s.map(|s| s.rates.as_slice()).unwrap_or(&[]),
        ),
    };
    let bits = match out {
        Some(s) => output_bits(s.fixed_bits, &i.details.audio_sample_format, &s.bits),
        None => 16,
    };
    let used = media.set_audio_output(rate, (*ch).min(max_ch), bits)?;
    Ok(AudioFormat {
        rate,
        channels: used,
        bits,
        passthrough: None,
    })
}

/// Card and device of an ALSA "hw:C,D" name.
pub(super) fn hw_device(pcm: &str) -> Option<(u32, u32)> {
    let (c, d) = pcm.strip_prefix("hw:")?.split_once(',')?;
    Some((c.parse().ok()?, d.parse().ok()?))
}

/// The IEC958 control index of an HDMI PCM device: N in its name, "HDMI N"
/// (HD-Audio; 0 if it says otherwise).
pub(super) fn iec958_index(card: u32, device: u32) -> u32 {
    std::fs::read_to_string(format!("/proc/asound/card{card}/pcm{device}p/info"))
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                l.strip_prefix("id: ")?
                    .trim()
                    .strip_prefix("HDMI ")?
                    .parse()
                    .ok()
            })
        })
        .unwrap_or(0)
}

/// Open the sink for this format: passthrough bit for bit on hw: with the
/// output marked non-audio, PCM through plughw: (it converts if it must).
pub(super) fn open_pcm(s: &Sink, f: &AudioFormat) -> Result<(Pcm, String), String> {
    if f.passthrough.is_some() {
        let (card, device) =
            hw_device(&s.pcm).ok_or_else(|| format!("{} can't take a bitstream", s.pcm))?;
        let ctl = iec958_index(card, device);
        let p = Pcm::open_iec(card, device, ctl, f.rate, f.channels)?;
        return Ok((p, format!("{} (IEC958 #{ctl}, non-audio)", s.pcm)));
    }
    let dev = s.pcm.replacen("hw:", "plughw:", 1);
    Ok((Pcm::open(&dev, f.rate, f.channels, f.bits)?, dev))
}

/// The sample size to send: the device's Bit depth setting, else (Auto)
/// 24 bits for content finer than 16 (24-bit lossless, and the float that
/// lossy decoders give) where the device takes it, else 16.
pub fn output_bits(fixed: Option<u32>, content_format: &str, device_bits: &[u32]) -> u32 {
    if let Some(b) = fixed {
        return b;
    }
    let fine = !matches!(content_format, "u8" | "u8p" | "s16" | "s16p" | "");
    match [24, 32].into_iter().find(|b| device_bits.contains(b)) {
        Some(b) if fine => b,
        _ => 16,
    }
}

/// The active output as audiod reports it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ActiveOutput {
    pub(super) sink: Sink,
    /// Channels it gets with its settings.
    pub(super) max_channels: u32,
    /// PCM rates it takes (from its details); empty: unknown.
    pub(super) rates: Vec<u32>,
    /// Sample sizes it can be given.
    pub(super) bits: Vec<u32>,
    /// Rate and sample size fixed by its settings (None: Auto).
    pub(super) fixed_rate: Option<u32>,
    pub(super) fixed_bits: Option<u32>,
    /// Formats passed through to it, with its settings.
    pub(super) passthrough: Vec<String>,
    /// Who it is (its settings' key) and what kind, for its volume.
    pub(super) id: String,
    pub(super) kind: OutputKind,
    /// The volume is ours: it gets PCM only.
    pub(super) software_volume: bool,
}

impl ActiveOutput {
    /// Its volume now, from the settings file (fresher than audiod's
    /// report); None: full level.
    pub(super) fn volume(
        &self,
        settings: &matte_settings::Settings,
        policy: Option<&matte_policy::VolumePolicy>,
    ) -> Option<u32> {
        let v = policy?;
        self.software_volume.then(|| {
            v.percent(
                settings
                    .audio_devices
                    .get(&self.id)
                    .and_then(|d| d.volume_percent),
                self.kind,
            )
        })
    }
}

/// Scale interleaved S16 or S32 samples by a gain going from `from` to
/// `to` across them (no step, so no click), rounding to nearest.
pub fn scale(samples: &mut [u8], bits: u32, channels: usize, from: f32, to: f32) {
    if from == 1.0 && to == 1.0 {
        return;
    }
    let width = matte_av::sample_bytes(bits);
    let frame = channels.max(1) * width;
    let frames = samples.len() / frame;
    for (i, fr) in samples.chunks_exact_mut(frame).enumerate() {
        let g = (from + (to - from) * (i + 1) as f32 / frames as f32) as f64;
        for x in fr.chunks_exact_mut(width) {
            if width == 2 {
                let v = i16::from_le_bytes([x[0], x[1]]) as f64 * g;
                x.copy_from_slice(
                    &(v.round().clamp(i16::MIN as f64, i16::MAX as f64) as i16).to_le_bytes(),
                );
            } else {
                let v = i32::from_le_bytes([x[0], x[1], x[2], x[3]]) as f64 * g;
                x.copy_from_slice(
                    &(v.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32).to_le_bytes(),
                );
            }
        }
    }
}

/// The active output, as audiod last said; `None` until it has, or while
/// it isn't running. Kept by `follow_audiod`.
pub(super) static AUDIOD: Mutex<Option<Option<ActiveOutput>>> = Mutex::new(None);
/// audiod said something new since the tick last looked.
pub(super) static AUDIOD_NEW: AtomicBool = AtomicBool::new(false);

/// Follow audiod's status (subscribed: it says when outputs or their
/// settings change), forever, in its own thread.
pub(super) fn follow_audiod() {
    let spawned = std::thread::Builder::new()
        .name("audiod".into())
        .spawn(|| loop {
            let Ok(mut c) = Connection::connect_wait("audiod", None) else {
                continue;
            };
            if c.send(&AudioRequest::Subscribe).is_ok() {
                while let Ok(Some(AudioResponse::Status(s))) = c.recv::<AudioResponse>() {
                    *AUDIOD.lock().unwrap() = Some(active_of(s));
                    AUDIOD_NEW.store(true, Ordering::Release);
                }
            }
            // Gone: what it said is kept (as when it was asked and didn't
            // answer) until it is back.
            log::warn!("sound: lost audiod; waiting for it");
        });
    if let Err(e) = spawned {
        log::error!("sound: can't follow audiod: {e}");
    }
}

/// The active output now: audiod's last word, or asked once if it hasn't
/// said anything yet (just started).
pub(super) fn active_sink() -> Result<Option<ActiveOutput>, String> {
    if let Some(known) = AUDIOD.lock().unwrap().clone() {
        return Ok(known);
    }
    let mut c = Connection::connect("audiod").map_err(|e| e.to_string())?;
    c.set_read_timeout(Some(Duration::from_secs(1))).ok();
    match c
        .call::<_, AudioResponse>(&AudioRequest::Status)
        .map_err(|e| e.to_string())?
    {
        AudioResponse::Status(s) => Ok(active_of(s)),
        _ => Ok(None),
    }
}

/// What the player needs of audiod's active output.
pub(super) fn active_of(s: AudioStatus) -> Option<ActiveOutput> {
    s.active
        .and_then(|id| s.outputs.into_iter().find(|o| o.id == id))
        .and_then(|o| {
            let f = &o.details.formats;
            let rates = f
                .iter()
                .find(|f| f.name == "LPCM")
                .or(f.first())
                .map(|f| f.rates.clone())
                .unwrap_or_default();
            Some(ActiveOutput {
                sink: Sink {
                    pcm: o.pcm?,
                    delay_ms: o.delay_ms,
                },
                max_channels: o.max_pcm_channels,
                rates,
                bits: o.pcm_bits,
                fixed_rate: o.pcm_rate,
                fixed_bits: o.pcm_sample_bits,
                passthrough: o.passthrough,
                software_volume: o.volume_percent.is_some(),
                id: o.id,
                kind: o.kind,
            })
        })
}
