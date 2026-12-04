//! HDMI video and PCM run independently at the live edge (decision 0021).

use super::{
    active_sink, output_bits, output_rate, scale, volume_now, ActiveOutput, AudioFormat, Emit,
    OutSize, SentVolume,
};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tvos_av::{CapturePcm, LiveVideo, Pcm};
use tvos_ipc::{HdmiAudio, HdmiInput, HdmiSignal, HdmiStatus, PlayerEvent, Wake};
use tvos_media::video::{mono_ns, Ring};
use tvos_policy::{valid_capture_pcm, AudioPolicy, HdmiPolicy};

struct Shared {
    stop: AtomicBool,
    wake: Wake,
    /// Odd while frames are arriving, even while the stream is closed.
    signal_epoch: AtomicU64,
    audio: Mutex<HdmiAudio>,
    volume: Mutex<Option<SentVolume>>,
    size: Arc<Mutex<Option<OutSize>>>,
}

pub struct Session {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Session {
    pub fn start(
        input: HdmiInput,
        request_id: u64,
        size: Arc<Mutex<Option<OutSize>>>,
        send: Emit,
        wake: Wake,
        settings: Arc<Mutex<tvos_settings::Settings>>,
    ) -> Result<Self, String> {
        let policy = Arc::new(HdmiPolicy::load().map_err(|e| e.to_string())?);
        let source = input
            .audio_pcm
            .as_deref()
            .filter(|pcm| policy.audio && valid_capture_pcm(pcm))
            .map(plug_pcm);
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            wake,
            signal_epoch: AtomicU64::new(0),
            audio: Mutex::new(if source.is_some() {
                HdmiAudio::WaitingForOutput
            } else {
                HdmiAudio::Unavailable
            }),
            volume: Mutex::new(None),
            size,
        });
        let mut session = Self {
            shared,
            threads: Vec::new(),
        };
        if let Some(source) = source {
            let sh = Arc::clone(&session.shared);
            let latency = policy.audio_latency_ms;
            session.threads.push(
                thread::Builder::new()
                    .name("hdmi-audio".into())
                    .spawn(move || audio_loop(&sh, &source, latency, &settings))
                    .map_err(|e| e.to_string())?,
            );
        }
        let sh = Arc::clone(&session.shared);
        session.threads.push(
            thread::Builder::new()
                .name("hdmi-video".into())
                .spawn(move || video_loop(&sh, &input, &policy, request_id, &send))
                .map_err(|e| e.to_string())?,
        );
        Ok(session)
    }

    pub fn volume(&self, output: String, percent: u32) {
        *self.shared.volume.lock().unwrap() = Some(SentVolume {
            output,
            percent,
            at: Instant::now(),
        });
        self.shared.wake.wake();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        self.shared.wake.wake();
        for t in &self.threads {
            t.thread().unpark();
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn set_audio(sh: &Shared, status: HdmiAudio) {
    *sh.audio.lock().unwrap() = status;
}

fn video_loop(sh: &Shared, input: &HdmiInput, policy: &HdmiPolicy, request_id: u64, send: &Emit) {
    let mut previous = None;
    let mut status = |status: HdmiStatus| {
        if previous.as_ref() != Some(&status) {
            send(PlayerEvent::HdmiStatus {
                request_id,
                status: status.clone(),
            });
            previous = Some(status);
        }
    };
    status(HdmiStatus::Connecting);
    let mut frames = 0;
    let mut dropped = 0;
    while !sh.stop.load(Relaxed) {
        let stream = tvos_v4l2::Stream::open(
            input,
            &policy.formats,
            policy.width,
            policy.height,
            policy.fps,
            policy.capture_buffers,
        );
        let failure = match stream {
            Ok(stream) => {
                let mut counters = Counters {
                    frames: &mut frames,
                    dropped: &mut dropped,
                };
                let result = capture(sh, stream, policy, &mut counters, |event| match event {
                    CaptureEvent::Status(s) => status(s),
                    CaptureEvent::Ring(path) => send(PlayerEvent::HdmiVideo { request_id, path }),
                });
                if !sh.signal_epoch.load(Relaxed).is_multiple_of(2) {
                    sh.signal_epoch.fetch_add(1, Relaxed);
                    sh.wake.wake();
                }
                result
            }
            Err(error) => Err(error),
        };
        let Err(error) = failure else { break };
        if sh.stop.load(Relaxed) {
            break;
        }
        let message = match error.raw_os_error() {
            Some(libc::ENOENT | libc::ENODEV | libc::ENXIO) => {
                status(HdmiStatus::Disconnected);
                break;
            }
            Some(libc::EPIPE) => "HDMI signal changed".into(),
            Some(libc::EBUSY) => "Capture device is busy".into(),
            Some(libc::ENOLINK | libc::ENOLCK | libc::ENODATA | libc::ETIMEDOUT) => {
                "Waiting for an HDMI signal".into()
            }
            Some(libc::ERANGE) => "Unsupported HDMI signal timings".into(),
            Some(libc::ENOTSUP) => "No supported HDMI capture format".into(),
            _ => format!("Capture unavailable: {error}"),
        };
        status(HdmiStatus::Waiting { message });
        thread::park_timeout(Duration::from_millis(300));
    }
}

struct Counters<'a> {
    frames: &'a mut u64,
    dropped: &'a mut u64,
}

enum CaptureEvent {
    Status(HdmiStatus),
    Ring(String),
}

fn capture(
    sh: &Shared,
    mut stream: tvos_v4l2::Stream,
    policy: &HdmiPolicy,
    counters: &mut Counters<'_>,
    mut emit: impl FnMut(CaptureEvent),
) -> io::Result<()> {
    let mode = stream.mode;
    let mut converter = LiveVideo::new(mode.format, (mode.width, mode.height), mode.color)
        .map_err(io::Error::other)?;
    let mut ring: Option<Ring> = None;
    let mut presented = false;
    let mut started = false;
    let mut sequence = None;
    let mut last_picture = Instant::now();
    let mut last_report = last_picture;
    let mut next_signal_check = last_picture;
    let mut last_audio = *sh.audio.lock().unwrap();
    let timeout = Duration::from_millis(policy.signal_timeout_ms.into());
    while !sh.stop.load(Relaxed) {
        if last_picture.elapsed() >= timeout {
            return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT));
        }
        if Instant::now() >= next_signal_check {
            stream.check_signal()?;
            next_signal_check = Instant::now() + timeout;
        }
        let Some(frame) = stream.next(50)? else {
            continue;
        };
        *counters.dropped += sequence_gap(sequence.replace(frame.sequence), frame.sequence);
        let size = sh
            .size
            .lock()
            .unwrap()
            .map(|(w, h, _, _)| (w, h))
            .unwrap_or((1920, 1080));
        if ring.as_ref().is_none_or(|r| r.size() != size) {
            if size.0 == 0 || size.1 == 0 || size.0 > 4096 || size.1 > 2160 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "unsupported display dimensions",
                ));
            }
            ring = Some(Ring::create_live(
                size.0,
                size.1,
                policy.live_frames as usize,
            )?);
            presented = false;
        }
        let r = ring.as_ref().unwrap();
        let Some(slot) = r.acquire() else {
            *counters.dropped += 1;
            continue;
        };
        let stride = r.stride();
        if converter
            .convert(frame.data, mode.stride, r.frame_mut(slot), size, stride)
            .is_err()
        {
            r.release(slot);
            *counters.dropped += 1;
            continue;
        }
        let now = mono_ns();
        *counters.dropped += u64::from(r.publish_live(slot, now));
        *counters.frames += 1;
        last_picture = Instant::now();
        if !presented {
            emit(CaptureEvent::Ring(r.path().display().to_string()));
            presented = true;
        }
        let audio = *sh.audio.lock().unwrap();
        if !started || last_report.elapsed() >= Duration::from_secs(1) || audio != last_audio {
            let signal = HdmiSignal {
                width: mode.width,
                height: mode.height,
                fps_num: mode.fps_num,
                fps_den: mode.fps_den,
                format: mode.format,
                capture_buffers: mode.buffers,
                frames: *counters.frames,
                dropped: *counters.dropped,
                frame_age_ms: frame
                    .mono_ns
                    .filter(|&ts| ts <= now)
                    .map(|ts| ((now - ts) / 1_000_000) as u32),
            };
            if !started {
                log::info!(
                    "HDMI live: {}x{} {} {}/{} fps",
                    mode.width,
                    mode.height,
                    mode.format.label(),
                    mode.fps_num,
                    mode.fps_den
                );
                sh.signal_epoch.fetch_add(1, Relaxed);
                sh.wake.wake();
            }
            emit(CaptureEvent::Status(HdmiStatus::Live { signal, audio }));
            started = true;
            last_audio = audio;
            last_report = last_picture;
        }
    }
    Ok(())
}

fn sequence_gap(previous: Option<u32>, next: u32) -> u64 {
    previous
        .map(|p| u64::from(next.wrapping_sub(p).saturating_sub(1)))
        .unwrap_or(0)
}

fn plug_pcm(pcm: &str) -> String {
    pcm.strip_prefix("hw:")
        .map_or_else(|| pcm.to_owned(), |d| format!("plughw:{d}"))
}

fn sink_format(output: &ActiveOutput, policy: Option<&AudioPolicy>) -> AudioFormat {
    AudioFormat {
        rate: output.fixed_rate.unwrap_or_else(|| {
            output_rate(48000, policy.map(|p| p.pcm_rates.as_slice()), &output.rates)
        }),
        channels: output.max_channels.clamp(1, 2),
        bits: output_bits(output.fixed_bits, "s16", &output.bits),
        passthrough: None,
    }
}

struct Audio {
    capture: CapturePcm,
    sink: Pcm,
    format: AudioFormat,
    samples: Vec<u8>,
    gain: f32,
}

impl Audio {
    fn open(
        source: &str,
        output: &ActiveOutput,
        policy: Option<&AudioPolicy>,
        latency: u32,
    ) -> Result<Self, String> {
        let format = sink_format(output, policy);
        let capture = CapturePcm::open(source, format.rate, format.channels, format.bits, latency)?;
        let sink = Pcm::open_live(
            &plug_pcm(&output.sink.pcm),
            format.rate,
            format.channels,
            format.bits,
            latency,
        )?;
        let samples = vec![0; (format.rate as usize / 100) * format.frame_bytes()];
        Ok(Self {
            capture,
            sink,
            format,
            samples,
            gain: 1.0,
        })
    }

    fn forward(&mut self, gain: f32) -> Result<bool, String> {
        let n = self.capture.read(&mut self.samples, 20)?;
        if n == 0 {
            return Ok(false);
        }
        let samples = &mut self.samples[..n];
        scale(
            samples,
            self.format.bits,
            self.format.channels as usize,
            self.gain,
            gain,
        );
        self.gain = gain;
        self.sink.write_live(samples).map(|written| written > 0)
    }
}

fn audio_loop(sh: &Shared, source: &str, latency: u32, settings: &Mutex<tvos_settings::Settings>) {
    let policy = AudioPolicy::load().ok();
    let mut output = None;
    let mut audio: Option<Audio> = None;
    let mut retry = Instant::now();
    let mut epoch = 0;
    while !sh.stop.load(Relaxed) {
        let now = Instant::now();
        let seen = sh.signal_epoch.load(Relaxed);
        if seen != epoch {
            audio = None;
            set_audio(sh, HdmiAudio::WaitingForOutput);
            epoch = seen;
            retry = now;
        }
        if epoch.is_multiple_of(2) {
            sh.wake.wait(None);
            continue;
        }
        if let Ok(current) = active_sink() {
            if output != current {
                audio = None;
                output = current;
                retry = now;
                set_audio(sh, HdmiAudio::WaitingForOutput);
            }
        }
        let Some(output) = &output else {
            sh.wake.wait(None);
            continue;
        };
        let saved = output.volume(
            &settings.lock().unwrap(),
            policy.as_ref().map(|p| &p.volume),
        );
        let volume = volume_now(saved, Some(&output.id), &mut sh.volume.lock().unwrap(), now);
        let gain = match (&policy, volume) {
            (Some(p), Some(percent)) if output.software_volume => p.volume.gain(percent),
            _ => 1.0,
        };
        if audio.is_none() && now >= retry {
            match Audio::open(source, output, policy.as_ref(), latency) {
                Ok(mut opened) => {
                    opened.gain = gain;
                    audio = Some(opened);
                }
                Err(error) => {
                    log::debug!("HDMI audio: {error}");
                    set_audio(sh, HdmiAudio::Error);
                    retry = now + Duration::from_secs(1);
                }
            }
        }
        let Some(pcm) = audio.as_mut() else {
            sh.wake.wait(Some(retry));
            continue;
        };
        match pcm.forward(gain) {
            Ok(true) => set_audio(sh, HdmiAudio::Playing),
            Ok(false) => {}
            Err(error) => {
                log::debug!("HDMI audio: {error}");
                audio = None;
                set_audio(sh, HdmiAudio::Error);
                retry = now + Duration::from_secs(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tvos_ipc::OutputKind;

    #[test]
    fn counts_skipped_driver_frames_across_sequence_wrap() {
        assert_eq!(sequence_gap(None, 12), 0);
        assert_eq!(sequence_gap(Some(12), 16), 3);
        assert_eq!(sequence_gap(Some(u32::MAX - 1), 1), 2);
    }

    #[test]
    fn live_audio_uses_sink_rate_and_stereo_pcm_even_with_passthrough_enabled() {
        let mut out = ActiveOutput {
            sink: super::super::Sink {
                pcm: "bluealsa".into(),
                delay_ms: 0,
            },
            max_channels: 8,
            rates: vec![44100],
            bits: vec![16],
            fixed_rate: None,
            fixed_bits: None,
            passthrough: vec!["ac3".into()],
            id: "output".into(),
            kind: OutputKind::Bluetooth,
            software_volume: false,
        };
        let f = sink_format(&out, None);
        assert_eq!(
            (f.rate, f.channels, f.bits, f.passthrough),
            (44100, 2, 16, None)
        );
        out.fixed_rate = Some(96000);
        out.fixed_bits = Some(24);
        assert_eq!(sink_format(&out, None).rate, 96000);
        assert_eq!(sink_format(&out, None).bits, 24);
        assert_eq!(plug_pcm(&out.sink.pcm), "bluealsa");
        assert_eq!(
            plug_pcm("hw:CARD=Capture,DEV=0"),
            "plughw:CARD=Capture,DEV=0"
        );
    }
}
