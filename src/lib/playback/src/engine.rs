//! The engine behind the Video Playback API (see `control`): decoding, the
//! clock and A/V sync, sound, subtitles.
//!
//! Decoding is FFmpeg behind `tvos-av` (VA-API on the GPU when it can).
//! The playback owns the clock and the A/V sync:
//!
//! - the decode thread fills the video frame ring (`tvos_media::video`,
//!   frames scaled to the screen, each with its time) and an audio queue;
//! - the audio thread writes to the active output's ALSA device and is the
//!   master clock: the media time heard now is what was written minus what
//!   the device still holds, shifted by the device's lip-sync delay;
//! - whoever shows the frames takes, at each refresh, the frame due by that
//!   clock.
//!
//! Decoded sound (not a passthrough bitstream) is scaled to the output's
//! volume as it is written, when the output gets PCM only (decision 0015).
//!
//! Without sound (no audio stream, no output) the clock is the system's.
//! Play starts from what is already decoded (no seek): the sound thread
//! starts the clock from the sound it writes. Where there is no sound yet
//! (it starts later than the picture, or ended before it), the system clock
//! runs until sound is due and takes over. A pause takes back from the
//! device what it hadn't played yet, and plays it first on resume, so sound
//! and picture carry on together.

mod control;
mod pipeline;

pub use control::Playback;
use pipeline::Pipeline;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tvos_av::{Frame, Media, Pcm, Transfer};
use tvos_http::stream::{Cancel, Stream};
use tvos_http::timeshift::{self, Buffer as Timeshift};
use tvos_ipc::*;
use tvos_media::video::{
    mono_ns, ClockPoint, Encoding, Kind, PlaneFrame as RingPlaneFrame, Ring, SubtitleLayer,
    Surface as RingSurface,
};

/// Video frames buffered ahead, in memory: frames at the screen's size.
const RING_BUDGET_BYTES: usize = 160 << 20;
/// Audio decoded ahead of the device.
const AUDIO_AHEAD_US: i64 = 2_000_000;
/// A live app stream has no video clock to protect: keep enough for
/// scheduling jitter without making its controls feel seconds behind.
const LIVE_AUDIO_AHEAD_US: i64 = 250_000;
/// Decoded sound is queued in chunks of at least this long: some decoders
/// give tiny frames (TrueHD: 40 samples, 1200 a second), and each chunk
/// costs the sound thread locks, a write, a delay query and a clock update.
const MERGE_US: i64 = 20_000;
/// A piece further than this from where the chunk being gathered ends (a
/// jump in the timestamps) starts a new chunk.
const MERGE_GAP_US: i64 = 10_000;
/// Sound written to the device kept after it, at least as long as the
/// device can hold: a pause takes back what wasn't played yet.
const WRITTEN_KEEP_US: i64 = 600_000;
/// The shell saves the volume up to a second after sending it: its level
/// wins over the settings file's until the file agrees, for this long at
/// most.
const SENT_VOLUME_US: u64 = 5_000_000;

type Emit = Arc<dyn Fn(PlayerEvent) + Send + Sync>;

fn audio_ahead_us(input: &PlayerInput) -> i64 {
    match input {
        PlayerInput::Custom(c) if c.live => LIVE_AUDIO_AHEAD_US,
        _ => AUDIO_AHEAD_US,
    }
}

struct AudioQueue {
    /// (generation, pts in µs, samples in the output format as bytes).
    chunks: VecDeque<(u64, i64, Vec<u8>)>,
    /// Microseconds queued.
    queued_us: i64,
}

/// The screen frames are made for: its size, the signal the TV gets (an
/// HDR one takes HDR frames as they are, 10-bit), and whether the shell can
/// show GPU frames on a display plane as they are.
type OutSize = (u32, u32, DynamicRange, bool);

/// Plane frames ahead of the screen. Each keeps a decoder surface in use,
/// and the decoder has room for 10 such (`extra_hw_frames` in tav.c): two
/// rings' worth during a switch, plus the frame being decoded.
const PLANE_SLOTS: usize = 4;
/// The frames held for a ring's plane slots are numbered from bank * 8, the
/// bank alternating with each new ring: the old ring's frames stay held
/// (the screen may still show one) until the new ring's slots are reused.
const HOLD_BANK: usize = 8;

/// What sound is decoded to and sent as.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct AudioFormat {
    rate: u32,
    channels: u32,
    /// 16, 24 or 32 (24 travels as S32).
    bits: u32,
    /// Passthrough: the track sent as it is ("ac3", "eac3", "dts",
    /// "dtshd-ma", "truehd"), in IEC 61937 bursts carried as 16-bit
    /// frames at `rate` on `channels`.
    passthrough: Option<&'static str>,
}

impl AudioFormat {
    fn frame_bytes(&self) -> usize {
        self.channels as usize * tvos_av::sample_bytes(self.bits)
    }

    /// How long `bytes` of samples play, in µs.
    fn us(&self, bytes: usize) -> i64 {
        (bytes / self.frame_bytes().max(1)) as i64 * 1_000_000 / self.rate.max(1) as i64
    }

    /// What the information panel shows: "S16", "S32 (24-bit)",
    /// "IEC 61937 (TrueHD)".
    fn label(&self) -> String {
        if let Some(p) = self.passthrough {
            return format!("IEC 61937 ({})", passthrough_label(p));
        }
        match self.bits {
            16 => "S16".into(),
            b => format!("S32 ({b}-bit)"),
        }
    }
}

/// Where sound goes: the ALSA device and its lip-sync delay.
#[derive(Debug, Clone, PartialEq)]
struct Sink {
    pcm: String,
    delay_ms: i32,
}

struct Shared {
    send: Emit,
    /// The title was closed (`Stop`, another `Open`): reads fail from then
    /// on, and that is no error to show.
    closed: Cancel,
    ring: Mutex<Option<Arc<Ring>>>,
    /// Screen size and signal asked for by the shell.
    out_size: Mutex<Option<OutSize>>,
    clock: Mutex<ClockPoint>,
    playing: AtomicBool,
    generation: AtomicU64,
    seek_to: Mutex<Option<i64>>,
    stop: AtomicBool,
    eof: AtomicBool,
    audio_done: AtomicBool,
    /// The audio thread drives the clock (sound is playing).
    audio_clock: AtomicBool,
    last_video_pts: AtomicI64,
    audio: Mutex<AudioQueue>,
    audio_cv: Condvar,
    audio_ahead_us: i64,
    sink: Mutex<Option<Sink>>,
    /// The output as audiod last reported it: what decides the format.
    output: Mutex<Option<ActiveOutput>>,
    /// Audio format the decoder converts to (or passthrough); channels 0
    /// = no sound. Changed by the decode thread, before a seek.
    audio_format: Mutex<AudioFormat>,
    /// audio-formats.toml's PCM rates.
    pcm_rates: Option<Vec<u32>>,
    /// audio-formats.toml's volume scale.
    volume_policy: Option<tvos_policy::VolumePolicy>,
    /// The factor PCM samples are scaled by (an f32's bits): the output's
    /// volume, 1.0 when the receiver or TV has the volume.
    gain: AtomicU32,
    has_video: bool,
    /// A live stream (decision 0034): it starts at its first picture.
    live: bool,
    /// A live channel that can be paused: what it sends is kept there, and
    /// a seek (`seek_to`) is a byte offset in it.
    timeshift: Option<Arc<Timeshift>>,
    /// Where the clock is on the time-shift buffer's time line: a media
    /// time (µs) and its place on the line (ms). Set at the first picture
    /// after it opens and after every seek.
    anchor: Mutex<Option<(i64, f64)>>,
    /// The first anchor (or the first after the times jumped): the others
    /// follow from it by their times.
    anchor_base: Mutex<Option<(i64, f64)>>,
    /// Playing live: opened or sent back to live, and neither paused nor
    /// moved since.
    at_live: AtomicBool,
    /// The decoder's latest description (refreshed as it decodes: GPU or
    /// not is only known once frames come out).
    details: Mutex<Option<tvos_av::Info>>,
    /// Sound buffered in the device at the last write.
    pcm_delay_us: AtomicI64,
    /// A sound device is open: after a seek, it starts the clock.
    pcm_open: AtomicBool,
    /// How HDR frames are tone-mapped (Settings > Display), as a
    /// `tvos_av::ToneMapping`: followed while playing.
    tone_mapping: AtomicU8,
    /// Video frames skipped before conversion because they were late.
    frames_skipped: AtomicU64,
    /// Frames go to a display plane; else why not (when planes were
    /// offered), for the information panel.
    plane: Mutex<(bool, String)>,
    /// Track changes for the decode thread (it owns the media), applied
    /// just before the seek that follows them.
    track_req: Mutex<Vec<TrackReq>>,
    /// The level the shell last sent (`PlayerCommand::Volume`), until the
    /// settings file has it too.
    sent_volume: Mutex<Option<SentVolume>>,
}

/// A volume the shell sent for an output, and when.
#[derive(Debug, Clone, PartialEq)]
struct SentVolume {
    output: String,
    percent: u32,
    at: std::time::Instant,
}

/// The level to play an output at: the settings file's (`saved`; None:
/// not ours, full level), except one the shell sent for this output and
/// hasn't saved yet. The sent one is forgotten once the file agrees, the
/// output changes, or after SENT_VOLUME_US.
fn volume_now(
    saved: Option<u32>,
    output: Option<&str>,
    sent: &mut Option<SentVolume>,
    now: std::time::Instant,
) -> Option<u32> {
    if let Some(v) = sent {
        let stale = now.saturating_duration_since(v.at) > Duration::from_micros(SENT_VOLUME_US);
        if saved.is_none() || saved == Some(v.percent) || output != Some(v.output.as_str()) || stale
        {
            *sent = None;
        } else {
            return Some(v.percent);
        }
    }
    saved
}

enum TrackReq {
    /// Play this audio track; for a custom input, its source opened
    /// beforehand (`pipeline::open_audio`, off the decode thread).
    Audio(usize, Option<Result<Media, String>>),
    Subtitle(Option<usize>),
    /// A custom input's subtitle list is now this one: no seek follows.
    Subtitles(Vec<SubtitleSpec>),
    /// The output or its settings changed: choose the sound's format again.
    Output,
}

impl std::fmt::Debug for TrackReq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Audio(i, _) => write!(f, "Audio({i})"),
            Self::Subtitle(i) => write!(f, "Subtitle({i:?})"),
            Self::Subtitles(list) => write!(f, "Subtitles({} listed)", list.len()),
            Self::Output => write!(f, "Output"),
        }
    }
}

impl Shared {
    fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    /// Follow the output's volume: `percent` (None: full level).
    fn set_volume(&self, percent: Option<u32>) {
        let g = match (percent, &self.volume_policy) {
            (Some(p), Some(v)) => v.gain(p),
            _ => 1.0,
        };
        if self.gain.swap(g.to_bits(), Ordering::Relaxed) != g.to_bits() {
            log::info!(
                "sound: volume {}",
                percent
                    .map(|p| format!("{p}%"))
                    .unwrap_or_else(|| "full (not ours)".into())
            );
        }
    }

    fn fmt(&self) -> AudioFormat {
        *self.audio_format.lock().unwrap()
    }

    fn now_us(&self) -> i64 {
        self.clock.lock().unwrap().at(mono_ns()) / 1000
    }

    /// One writer at a time (decode, sound and command threads all set
    /// it): the ring's copy is written under the same lock.
    fn set_clock(&self, c: ClockPoint) {
        let mut clock = self.clock.lock().unwrap();
        self.publish_clock(&mut clock, c);
    }

    fn publish_clock(&self, clock: &mut ClockPoint, c: ClockPoint) {
        *clock = c;
        if let Some(r) = self.ring.lock().unwrap().as_ref() {
            r.set_clock(c);
        }
    }

    /// Run the clock from `make(current)`, only while playing, with no
    /// seek pending and (`gen`) the generation still this one: checked
    /// under the clock's lock, which a pause takes to stop it, so a clock
    /// set for sound written just before a pause can't start it again.
    /// `sound`: the sound thread drives it from now on.
    fn run_clock_if(
        &self,
        gen: Option<u64>,
        sound: bool,
        make: impl FnOnce(&ClockPoint) -> ClockPoint,
    ) -> bool {
        let mut clock = self.clock.lock().unwrap();
        if !self.playing.load(Ordering::Acquire)
            || gen.is_some_and(|g| self.generation.load(Ordering::Acquire) != g)
            || self.seeking()
        {
            return false;
        }
        let c = make(&clock);
        self.publish_clock(&mut clock, c);
        if sound {
            self.audio_clock.store(true, Ordering::Relaxed);
        }
        true
    }

    /// Run the system clock from where the clock stands (see run_clock_if).
    fn run_system_clock(&self, gen: Option<u64>) -> bool {
        self.run_clock_if(gen, false, |c| {
            let now = mono_ns();
            ClockPoint {
                media_ns: c.at(now),
                mono_ns: now,
                rate: 1,
            }
        })
    }

    /// Playing with a held clock and no sound about to move it (it starts
    /// later, or there is none from here on): the system clock runs until
    /// sound takes over.
    fn play_without_sound(&self, gen: u64) {
        if self.clock.lock().unwrap().rate == 0 && self.run_system_clock(Some(gen)) {
            log::info!(
                "sound: none yet at {} ms, the system clock runs",
                self.now_us() / 1000
            );
        }
    }

    fn seeking(&self) -> bool {
        self.seek_to.lock().unwrap().is_some()
    }

    fn interrupted(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.seeking()
    }
}

// ------------------------------------------------------------- decoding --

/// Decoded sound gathered into chunks of at least MERGE_US before it is
/// queued. Pieces are appended whole (a passthrough piece is whole bursts,
/// so a chunk never cuts one); a chunk's time is its first piece's, and a
/// piece that doesn't follow on (a jump in the timestamps) or another format
/// starts a new one. The sound thread sees the same times as before: each
/// chunk's end is its start plus what it holds.
struct Merger {
    fmt: AudioFormat,
    pts: i64,
    data: Vec<u8>,
}

impl Merger {
    fn new() -> Self {
        Self {
            fmt: AudioFormat::default(),
            pts: 0,
            data: Vec::new(),
        }
    }

    /// Add `samples` (at `pts`, in format `f`); `out` gets each chunk
    /// completed.
    fn push(
        &mut self,
        pts: i64,
        samples: &[u8],
        f: AudioFormat,
        mut out: impl FnMut(i64, Vec<u8>),
    ) {
        if !self.data.is_empty() {
            if f != self.fmt {
                self.data.clear(); // another format: a seek follows, nothing of it plays
            } else if (pts - (self.pts + f.us(self.data.len()))).abs() > MERGE_GAP_US {
                if let Some((p, d)) = self.take() {
                    out(p, d);
                }
            }
        }
        if self.data.is_empty() {
            self.fmt = f;
            self.pts = pts;
            if self.data.capacity() == 0 {
                // Room for two chunks' worth, so pieces rarely reallocate.
                let bytes = (MERGE_US * 2 * f.rate as i64 / 1_000_000) as usize * f.frame_bytes();
                self.data.reserve(bytes.max(samples.len()));
            }
        }
        self.data.extend_from_slice(samples);
        if f.us(self.data.len()) >= MERGE_US {
            if let Some((p, d)) = self.take() {
                out(p, d);
            }
        }
    }

    /// The chunk gathered so far, if any.
    fn take(&mut self) -> Option<(i64, Vec<u8>)> {
        (!self.data.is_empty()).then(|| (self.pts, std::mem::take(&mut self.data)))
    }

    /// Drop what is gathered (a seek).
    fn clear(&mut self) {
        self.data.clear();
    }
}

/// Queue a chunk of sound for the sound thread.
fn queue_audio(sh: &Shared, gen: u64, pts: i64, data: Vec<u8>, f: &AudioFormat) {
    let dur = f.us(data.len());
    let mut q = sh.audio.lock().unwrap();
    q.chunks.push_back((gen, pts, data));
    q.queued_us += dur;
    drop(q);
    sh.audio_cv.notify_all();
}

/// A new frame ring of `kind` for the screen `out` (so no frame made for
/// the old one is shown), keeping the generation and clock; the shell is
/// told to show it. False if it can't be made.
fn make_ring(
    sh: &Shared,
    media: &mut Pipeline,
    kind: Kind,
    out: OutSize,
    gen: u64,
    frame_us: i64,
) -> bool {
    let (w, h, signal, _) = out;
    let slots = match kind {
        Kind::Planes => PLANE_SLOTS,
        // Within the memory budget, but at least 100 ms ahead (a full ring
        // holds up the demuxer, and so the sound, too).
        Kind::Pixels => {
            let by_budget = RING_BUDGET_BYTES / (w as usize * h as usize * 4);
            let by_time = (100_000 / frame_us.max(1) as usize + 1).min(8);
            by_budget.max(by_time).clamp(3, 12)
        }
    };
    *sh.ring.lock().unwrap() = None;
    let made = match kind {
        Kind::Planes => Ring::create_planes(w, h, slots),
        Kind::Pixels => Ring::create(w, h, slots),
    };
    match made {
        Ok(r) => {
            let path = r.path().to_path_buf();
            let r = Arc::new(r);
            while r.generation() < gen {
                r.flush();
            }
            r.set_clock(*sh.clock.lock().unwrap());
            *sh.ring.lock().unwrap() = Some(r);
            media.set_video_output(w, h);
            media.set_hdr_output(match signal {
                DynamicRange::Sdr => Transfer::Sdr,
                DynamicRange::Hdr10 => Transfer::Pq,
                DynamicRange::Hlg => Transfer::Hlg,
            });
            log::info!("video: {w}x{h}, {slots} frames ahead, {signal:?} signal, {kind:?}");
            (sh.send)(PlayerEvent::Video {
                path: path.to_string_lossy().into(),
                width: w,
                height: h,
            });
            true
        }
        Err(e) => {
            log::error!("video: can't make the frame ring: {e}");
            false
        }
    }
}

fn decode_loop(sh: Arc<Shared>, mut media: Pipeline) {
    let mut out_size: Option<OutSize> = None;
    let mut preroll_us = i64::MIN;
    // A live stream joined between two keyframes starts at the first
    // picture: sound before it goes, and the clock starts there, rather
    // than show black over sound until the next keyframe.
    let mut wait_picture = sh.live && sh.has_video;
    // Paused live TV: where the first picture (sound, without video) is on
    // the time line, after it opens and after each seek, which starts
    // there.
    let mut anchor_due = sh.timeshift.is_some();
    let mut after_seek = false;
    let mut gen = sh.generation.load(Ordering::Relaxed);
    let fps = media.info().fps;
    let frame_us = if fps.0 > 0 {
        fps.1 as i64 * 1_000_000 / fps.0 as i64
    } else {
        40_000
    };
    let mut stats = (0u64, 0u64); // video frames, audio chunks
    let mut merger = Merger::new();
    let mut errors_logged = 0u64;
    let mut tone = u8::MAX; // set before the first frame
    let slot_wait = Duration::from_micros((frame_us / 4).clamp(2_000, 10_000) as u64);
    // The ring's kind, which hold bank its plane frames use, and the bank
    // to let go of once the new ring's slots come back (see HOLD_BANK).
    let mut kind = Kind::Pixels;
    let mut bank = 0usize;
    let mut stale_bank: Option<usize> = None;
    let mut used = [false; 16];
    // Plane rings: the subtitles last drawn (their layout's value and where
    // they are), and the rows drawn in each subtitle buffer (to clear).
    let mut subs: Option<(i64, Option<SubtitleLayer>)> = None;
    let mut sub_rows: Vec<(u32, u32)> = Vec::new();
    // Why frames can't go on a plane although the shell takes them (a
    // surface the driver can't export): for the whole title.
    let mut export_failed: Option<String> = None;
    *sh.details.lock().unwrap() = Some(media.info());
    let mut details_at = std::time::Instant::now();
    loop {
        if details_at.elapsed() > Duration::from_millis(900) {
            let info = media.info();
            // Corrupt packets are skipped (the decoder conceals them): said
            // at most once a refresh.
            let errors = info.details.decode_errors;
            if errors > errors_logged {
                log::warn!("decode: {errors} corrupt packets or frames skipped so far");
                errors_logged = errors;
            }
            *sh.details.lock().unwrap() = Some(info);
            details_at = std::time::Instant::now();
        }
        if sh.stop.load(Ordering::Relaxed) {
            return;
        }
        let reqs = std::mem::take(&mut *sh.track_req.lock().unwrap());
        // Subtitles fetched from servers meanwhile (a custom input's).
        let fetched = media.poll_subtitles();
        if !reqs.is_empty() || fetched {
            let mut rechoose = false;
            for r in reqs {
                let what = format!("{r:?}");
                let res = match r {
                    TrackReq::Audio(i, opened) => {
                        rechoose = true;
                        media.select_audio(i, opened)
                    }
                    TrackReq::Subtitle(i) => media.select_subtitle(i),
                    TrackReq::Subtitles(list) => {
                        media.set_subtitles(&list);
                        Ok(())
                    }
                    TrackReq::Output => {
                        rechoose = true;
                        continue;
                    }
                };
                match res {
                    Ok(()) => log::info!("tracks: {what}"),
                    Err(e) => {
                        log::warn!("tracks: {what} failed: {e}");
                        (sh.send)(PlayerEvent::Notice {
                            message: format!("Can't switch tracks: {e}"),
                        });
                    }
                }
            }
            // The track or the output changed: passthrough or PCM, and
            // which PCM, are decided again (the seek below starts afresh).
            if rechoose && sh.fmt().channels > 0 {
                let out = sh.output.lock().unwrap().clone();
                match choose_audio(&mut media, out.as_ref(), sh.pcm_rates.as_deref()) {
                    Ok(f) => {
                        if f != sh.fmt() {
                            log::info!(
                                "sound: now {} Hz, {} channels, {}",
                                f.rate,
                                f.channels,
                                f.label()
                            );
                        }
                        *sh.audio_format.lock().unwrap() = f;
                    }
                    Err(e) => log::warn!("sound: can't set the output up: {e}"),
                }
            }
            // A list that changed (and the track shown with it) is told
            // whole.
            if let Some(tracks) = media.take_subtitles() {
                (sh.send)(PlayerEvent::Subtitles {
                    tracks: tracks.iter().map(to_track).collect(),
                });
            }
            let (audio, subtitle) = media.selected();
            (sh.send)(PlayerEvent::Tracks { audio, subtitle });
        }
        // The request stays pending (the sound thread leaves the clock
        // alone) until the new generation is in place.
        let seek = *sh.seek_to.lock().unwrap();
        if let Some(to) = seek {
            // Live: a byte of what is kept, with no time to seek by.
            let live = sh.timeshift.is_some();
            let r = if live {
                media.seek_byte(to as u64)
            } else {
                media.seek(to)
            };
            if let Err(e) = r {
                if live {
                    log::warn!("live: a seek to byte {to} failed: {e}");
                } else {
                    log::warn!("seek to {} ms failed: {e}", to / 1000);
                }
                (sh.send)(PlayerEvent::Notice {
                    message: format!("Can't seek here: {e}"),
                });
            }
            gen = match sh.ring.lock().unwrap().as_ref() {
                Some(r) => r.flush(),
                None => sh.generation.load(Ordering::Relaxed) + 1,
            };
            sh.generation.store(gen, Ordering::Release);
            {
                let mut q = sh.audio.lock().unwrap();
                q.chunks.clear();
                q.queued_us = 0;
            }
            merger.clear();
            sh.audio_cv.notify_all();
            sh.eof.store(false, Ordering::Relaxed);
            sh.audio_done.store(false, Ordering::Relaxed);
            // The clock holds at the new position until sound moves it;
            // without a sound device, it runs from there.
            let rate =
                (sh.playing.load(Ordering::Relaxed) && !sh.pcm_open.load(Ordering::Relaxed)) as i64;
            if live {
                // From the next picture on, whatever its time: the clock
                // jumps there when it comes.
                preroll_us = i64::MIN;
                wait_picture = sh.has_video;
                anchor_due = true;
                after_seek = true;
                let mut clock = sh.clock.lock().unwrap();
                let now = mono_ns();
                let c = ClockPoint {
                    media_ns: clock.at(now),
                    mono_ns: now,
                    rate,
                };
                sh.publish_clock(&mut clock, c);
            } else {
                preroll_us = to;
                sh.last_video_pts.store(to, Ordering::Relaxed);
                sh.set_clock(ClockPoint {
                    media_ns: to * 1000,
                    mono_ns: mono_ns(),
                    rate,
                });
            }
            let mut pending = sh.seek_to.lock().unwrap();
            // A newer request made meanwhile is handled next time round.
            if *pending == Some(to) {
                *pending = None;
            }
        }
        // The shell's screen size and signal: (re)make the ring, so no
        // frame made for the old one is shown. Pixels until a frame shows
        // it can go on a plane.
        let want = *sh.out_size.lock().unwrap();
        if let Some(out) = want.filter(|_| sh.has_video && want != out_size) {
            if kind == Kind::Planes {
                stale_bank = Some(bank);
            }
            kind = Kind::Pixels;
            make_ring(&sh, &mut media, kind, out, gen, frame_us);
            used = [false; 16];
            (subs, sub_rows) = (None, vec![(0, 0); 16]);
            out_size = want;
        }
        if sh.eof.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        // Don't run further ahead of the sound than the queue allows.
        if sh.fmt().channels > 0 && sh.audio.lock().unwrap().queued_us > sh.audio_ahead_us {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        match media.next_frame() {
            Ok(Frame::Video(pts)) => {
                let pts = pts.unwrap_or(preroll_us.max(0));
                if pts + frame_us / 2 < preroll_us {
                    continue; // before the seek target: decoded only to get there
                }
                if wait_picture {
                    wait_picture = false;
                    preroll_us = pts;
                    log::info!(
                        "live: the first picture is at {} ms: starts there",
                        pts / 1000
                    );
                    if anchor_due {
                        anchor_due = false;
                        set_anchor(&sh, pts);
                    }
                    let mut clock = sh.clock.lock().unwrap();
                    let now = mono_ns();
                    if std::mem::take(&mut after_seek) || clock.at(now) < pts * 1000 {
                        let c = ClockPoint {
                            media_ns: pts * 1000,
                            mono_ns: now,
                            rate: clock.rate,
                        };
                        sh.publish_clock(&mut clock, c);
                    }
                }
                // Already late while playing: converting it would only make
                // the next ones later and starve the sound (the same thread
                // reads it). Skip it; the shell shows the next one in time.
                if sh.playing.load(Ordering::Relaxed)
                    && !sh.seeking()
                    && pts + frame_us < sh.now_us()
                {
                    let n = sh.frames_skipped.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n.is_multiple_of(100) {
                        log::warn!("video: {n} late frames skipped (conversion can't keep up)");
                    }
                    continue;
                }
                // The curve first: HDR for an SDR screen is tone-mapped on
                // the GPU (and goes on a plane) only with the GPU's curve.
                let t = sh.tone_mapping.load(Ordering::Relaxed);
                if t != tone {
                    tone = t;
                    media.set_tone_mapping(tone_mapping_from(t));
                }
                // A display plane when the shell takes one and nothing about
                // this frame needs the CPU; else pixels. The ring follows.
                if let Some(out) = out_size {
                    let blocker = if !out.3 {
                        None
                    } else {
                        export_failed.clone().or_else(|| media.plane_blocker())
                    };
                    let want_kind = if out.3 && blocker.is_none() {
                        Kind::Planes
                    } else {
                        Kind::Pixels
                    };
                    *sh.plane.lock().unwrap() = (
                        want_kind == Kind::Planes,
                        blocker.clone().unwrap_or_default(),
                    );
                    if want_kind != kind {
                        log::info!(
                            "video: {}",
                            match &blocker {
                                None => "frames go on a display plane".to_string(),
                                Some(why) => format!("frames converted by the CPU: {why}"),
                            }
                        );
                        if kind == Kind::Planes {
                            stale_bank = Some(bank);
                        }
                        kind = want_kind;
                        if kind == Kind::Planes {
                            bank ^= 1;
                        }
                        make_ring(&sh, &mut media, kind, out, gen, frame_us);
                        used = [false; 16];
                        (subs, sub_rows) = (None, vec![(0, 0); 16]);
                    }
                }
                let Some(ring) = sh.ring.lock().unwrap().clone() else {
                    continue;
                };
                // Wait for a free slot: the shell frees them as it shows frames.
                let slot = loop {
                    if let Some(i) = ring.acquire() {
                        break Some(i);
                    }
                    // A seek, a new ring, or new output settings (another ring
                    // to make): this frame won't go into this one.
                    if sh.interrupted()
                        || sh
                            .ring
                            .lock()
                            .unwrap()
                            .as_ref()
                            .is_none_or(|r| !Arc::ptr_eq(r, &ring))
                        || *sh.out_size.lock().unwrap() != out_size
                    {
                        break None;
                    }
                    // No sound to start the clock, and none can come while
                    // this thread waits here: the shell would never free one.
                    if sh.audio.lock().unwrap().chunks.is_empty() {
                        sh.play_without_sound(gen);
                    }
                    // The shell frees one a refresh: check a few times a frame.
                    std::thread::sleep(slot_wait);
                };
                let Some(slot) = slot else { continue };
                // A slot of this ring coming back means the screen has moved
                // on from the previous ring's frames: they can go.
                if used[slot] {
                    if let Some(b) = stale_bank.take() {
                        for i in 0..HOLD_BANK {
                            media.plane_release_one(b * HOLD_BANK + i);
                        }
                    }
                }
                used[slot] = true;
                if ring.kind() == Kind::Planes {
                    match media.video_plane(bank * HOLD_BANK + slot) {
                        Ok(Ok(pf)) => {
                            let (surfaces, table_gen) = media.plane_surfaces();
                            let table: Vec<RingSurface> = surfaces
                                .iter()
                                .map(|s| RingSurface {
                                    fd: s.fd,
                                    width: s.size.0,
                                    height: s.size.1,
                                    fourcc: s.fourcc,
                                    modifier: s.modifier,
                                    planes: s.planes,
                                    offsets: s.offsets,
                                    pitches: s.pitches,
                                })
                                .collect();
                            ring.set_surfaces(table_gen, &table);
                            // Subtitles: a layer of their own, drawn again
                            // only when they change, into a buffer no frame
                            // names; else the frames before carry on.
                            let sig = media.subtitle_sig();
                            let subtitles = match subs {
                                _ if sig == 0 => None,
                                Some((s, layer)) if s == sig => layer,
                                _ => match ring.free_subtitle_buffer(None) {
                                    Some(b) => {
                                        let buf = ring.subtitle_buffer_mut(b as usize);
                                        let stride = ring.stride();
                                        let (y0, y1) = sub_rows[b as usize];
                                        buf[y0 as usize * stride..y1 as usize * stride].fill(0);
                                        let layer = media
                                            .draw_subtitles(buf, stride)
                                            .map(|rows| SubtitleLayer { buffer: b, rows });
                                        sub_rows[b as usize] = layer.map_or((0, 0), |l| l.rows);
                                        subs = Some((sig, layer));
                                        layer
                                    }
                                    None => subs.and_then(|s| s.1),
                                },
                            };
                            if sig == 0 {
                                subs = None;
                            }
                            let f = RingPlaneFrame {
                                surface: pf.surface as u32,
                                src: pf.src,
                                dst: pf.dst,
                                encoding: match pf.encoding {
                                    tvos_av::YcbcrEncoding::Bt601 => Encoding::Bt601,
                                    tvos_av::YcbcrEncoding::Bt709 => Encoding::Bt709,
                                    tvos_av::YcbcrEncoding::Bt2020 => Encoding::Bt2020,
                                },
                                full_range: pf.full_range,
                                subtitles,
                            };
                            ring.publish_plane(slot, &f, pts * 1000, gen);
                            sh.last_video_pts.store(pts, Ordering::Relaxed);
                            stats.0 += 1;
                            if ring.clock().rate == 0 {
                                (sh.send)(PlayerEvent::Frame);
                            }
                        }
                        Ok(Err(why)) => {
                            // Can't be exported: pixels from the next frame on.
                            ring.release(slot);
                            log::warn!("video: no display plane: {why}");
                            export_failed = Some(why);
                        }
                        Err(e) => {
                            ring.release(slot);
                            log::warn!("video: {e}");
                        }
                    }
                    continue;
                }
                let stride = ring.stride();
                match media.video(ring.frame_mut(slot), stride) {
                    Ok(()) => {
                        ring.publish(slot, pts * 1000, gen);
                        sh.last_video_pts.store(pts, Ordering::Relaxed);
                        stats.0 += 1;
                        if ring.clock().rate == 0 {
                            (sh.send)(PlayerEvent::Frame);
                        }
                    }
                    Err(e) => {
                        ring.release(slot);
                        log::warn!("video: {e}");
                    }
                }
            }
            Ok(Frame::Audio(pts)) => {
                let f = sh.fmt();
                let Ok(samples) = media.audio() else { continue };
                if f.channels == 0 || samples.is_empty() || wait_picture {
                    continue;
                }
                let mut pts = pts.unwrap_or(preroll_us.max(0));
                let mut samples = samples;
                // Live sound alone: it starts at its first frame.
                if anchor_due && !sh.has_video {
                    anchor_due = false;
                    set_anchor(&sh, pts);
                    if std::mem::take(&mut after_seek) {
                        preroll_us = pts;
                        let mut clock = sh.clock.lock().unwrap();
                        let now = mono_ns();
                        let c = ClockPoint {
                            media_ns: pts * 1000,
                            mono_ns: now,
                            rate: clock.rate,
                        };
                        sh.publish_clock(&mut clock, c);
                    }
                }
                // What comes before the seek target goes.
                if pts < preroll_us {
                    if f.passthrough.is_some() {
                        // Bursts are never cut (the receiver would get
                        // noise): those ending before the target go, one
                        // across it plays whole.
                        if pts + f.us(samples.len()) <= preroll_us {
                            continue;
                        }
                    } else {
                        let skip = ((preroll_us - pts) * f.rate as i64 / 1_000_000) as usize
                            * f.frame_bytes();
                        if skip >= samples.len() {
                            continue;
                        }
                        samples = &samples[skip..];
                        pts = preroll_us;
                    }
                }
                merger.push(pts, samples, f, |p, d| {
                    queue_audio(&sh, gen, p, d, &f);
                    stats.1 += 1;
                });
            }
            Ok(Frame::End) => {
                if let Some((p, d)) = merger.take() {
                    queue_audio(&sh, gen, p, d, &merger.fmt);
                    stats.1 += 1;
                }
                log::info!(
                    "decoded to the end: {} video frames, {} audio chunks",
                    stats.0,
                    stats.1
                );
                sh.eof.store(true, Ordering::Relaxed);
                sh.audio_cv.notify_all();
            }
            Err(e) => {
                // The file can't be read further, or the decoder failed
                // everything for a long run (single corrupt packets are
                // skipped in tav.c).
                if !(sh.closed)() {
                    log::error!("decode error: {e}");
                    (sh.send)(PlayerEvent::Error {
                        message: format!("Can't play this: {e}"),
                    });
                }
                sh.eof.store(true, Ordering::Relaxed);
                sh.stop.store(true, Ordering::Relaxed);
                return;
            }
        }
    }
}

/// The first picture after the opening or a seek, at `pts`: where it is on
/// the time-shift buffer's time line. The first is live by definition (as
/// far behind the edge as live plays); the others are as far from it as
/// their times say, a channel's times running on. Where they jump (a
/// discontinuity), about where the demuxer reads, which is ahead of the
/// picture by what it and the decoder hold.
fn set_anchor(sh: &Shared, pts: i64) {
    let Some(ts) = &sh.timeshift else { return };
    let reader = ts.t_at_reader();
    let mut base = sh.anchor_base.lock().unwrap();
    let t = match *base {
        None => {
            let t = ts.window().edge_ms - ts.lag();
            *base = Some((pts, t));
            t
        }
        Some((p0, t0)) => {
            let by_time = t0 + (pts - p0) as f64 / 1000.0;
            if (by_time - reader).abs() <= ANCHOR_JUMP_MS {
                by_time
            } else {
                log::info!("live: the times jumped; placed by what is read");
                *base = Some((pts, reader));
                reader
            }
        }
    };
    *sh.anchor.lock().unwrap() = Some((pts, t));
}

/// One line of what the information panel shows: position, clock, how the
/// picture gets to the screen, how the sound leaves.
pub fn summary(s: &PlaybackStats) -> String {
    let t = s.position_ms / 1000;
    let mut parts = vec![
        format!("at {}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60),
        format!("clock {}", s.clock),
    ];
    if let Some(v) = &s.video {
        parts.push(format!(
            "{} {} {}x{} {:.3} fps, {}",
            v.codec,
            v.profile,
            v.width,
            v.height,
            v.frame_rate,
            if v.gpu {
                "GPU decode"
            } else {
                "software decode"
            }
        ));
        parts.push(if v.plane {
            format!("{} on a display plane", v.frame_format)
        } else if v.plane_note.is_empty() {
            format!(
                "{} converted by the CPU to {}x{}",
                v.frame_format, v.output_width, v.output_height
            )
        } else {
            format!(
                "{} converted by the CPU to {}x{} ({})",
                v.frame_format, v.output_width, v.output_height, v.plane_note
            )
        });
        parts.push(format!(
            "{} decoded, {} queued, {} skipped late",
            v.frames_decoded, v.frames_queued, v.frames_skipped
        ));
        if !v.tone_mapping.is_empty() {
            parts.push(format!("tone mapping {}", v.tone_mapping));
        }
    }
    if let Some(a) = &s.audio {
        parts.push(format!(
            "{} {}ch -> {} {}ch {} Hz on {} ({} ms queued, {} ms in the device, lip sync {} ms)",
            a.codec,
            a.channels,
            a.output_format,
            a.output_channels,
            a.output_rate,
            a.device.as_deref().unwrap_or("no device"),
            a.queued_ms,
            a.device_delay_ms,
            a.lipsync_ms
        ));
    }
    parts.join(" · ")
}

// ----------------------------------------------------------------- sound --

/// A chunk of sound: (generation, pts in µs, samples as bytes).
type Chunk = (u64, i64, Vec<u8>);

/// What a pause takes back from the device: the last `delay_us` of the
/// sound written (`written`, oldest first), which it hadn't played yet, to
/// write again on resume. PCM is cut at the frame; a passthrough chunk the
/// cut falls in comes back whole (bursts are never cut: a few ms are heard
/// twice, and the clock follows).
fn take_back(written: &mut VecDeque<Chunk>, delay_us: i64, f: &AudioFormat) -> VecDeque<Chunk> {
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

fn audio_loop(sh: Arc<Shared>) {
    let mut pcm: Option<(Sink, AudioFormat, Pcm)> = None;
    let mut failed: Option<(Sink, AudioFormat)> = None;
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
        if pcm.as_ref().map(|p| (&p.0, &p.1)) != want.as_ref().map(|w| (&w.0, &w.1))
            && failed != want
        {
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
                        log::warn!("sound: can't open {}: {e}", s.pcm);
                        (sh.send)(PlayerEvent::Notice {
                            message: format!("No sound: {e}"),
                        });
                        failed = want.clone();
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
            log::warn!("sound: {e}");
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

/// The font for text subtitles: the UI's (Inter), installed with the
/// player; `TVOS_FONT_DIR` in development.
fn subtitle_font() -> Option<String> {
    let dir = std::env::var("TVOS_FONT_DIR").unwrap_or_else(|_| "/usr/share/tvos/fonts".into());
    let f = std::path::Path::new(&dir).join("Inter-Variable.ttf");
    f.exists().then(|| f.to_string_lossy().into_owned())
}

/// Forced subtitles: flagged so, or named so (discs often only say it in
/// the title: "Sous-titres français forcés").
fn is_forced(t: &tvos_av::Track) -> bool {
    let title = t.title.as_deref().unwrap_or("").to_lowercase();
    t.forced
        || ["forced", "forcé", "forzad", "erzwungen", "forçad"]
            .iter()
            .any(|w| title.contains(w))
}

fn to_track(t: &tvos_av::Track) -> Track {
    Track {
        index: t.id,
        codec: t.codec.clone(),
        language: t.language.clone(),
        channels: t.channels,
        title: t.title.clone(),
        default: t.default,
        forced: is_forced(t),
        hearing_impaired: t.hearing_impaired,
        bitmap: t.bitmap,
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

fn passthrough_label(mode: &str) -> &'static str {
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
fn choose_audio(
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
fn hw_device(pcm: &str) -> Option<(u32, u32)> {
    let (c, d) = pcm.strip_prefix("hw:")?.split_once(',')?;
    Some((c.parse().ok()?, d.parse().ok()?))
}

/// The IEC958 control index of an HDMI PCM device: N in its name, "HDMI N"
/// (HD-Audio; 0 if it says otherwise).
fn iec958_index(card: u32, device: u32) -> u32 {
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
fn open_pcm(s: &Sink, f: &AudioFormat) -> Result<(Pcm, String), String> {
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

fn tone_mapping(t: tvos_settings::ToneMapping) -> tvos_av::ToneMapping {
    use tvos_settings::ToneMapping as S;
    match t {
        S::Natural => tvos_av::ToneMapping::Natural,
        S::Bright => tvos_av::ToneMapping::Bright,
        S::Filmic => tvos_av::ToneMapping::Filmic,
        S::Reference => tvos_av::ToneMapping::Reference,
    }
}

fn tone_mapping_from(v: u8) -> tvos_av::ToneMapping {
    use tvos_av::ToneMapping as T;
    [T::Natural, T::Bright, T::Filmic, T::Reference]
        .into_iter()
        .find(|t| *t as u8 == v)
        .unwrap_or(T::Natural)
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
struct ActiveOutput {
    sink: Sink,
    /// Channels it gets with its settings.
    max_channels: u32,
    /// PCM rates it takes (from its details); empty: unknown.
    rates: Vec<u32>,
    /// Sample sizes it can be given.
    bits: Vec<u32>,
    /// Rate and sample size fixed by its settings (None: Auto).
    fixed_rate: Option<u32>,
    fixed_bits: Option<u32>,
    /// Formats passed through to it, with its settings.
    passthrough: Vec<String>,
    /// Who it is (its settings' key) and what kind, for its volume.
    id: String,
    kind: OutputKind,
    /// The volume is ours: it gets PCM only.
    software_volume: bool,
}

impl ActiveOutput {
    /// Its volume now, from the settings file (fresher than audiod's
    /// report); None: full level.
    fn volume(
        &self,
        settings: &tvos_settings::Settings,
        policy: Option<&tvos_policy::VolumePolicy>,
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
    let width = tvos_av::sample_bytes(bits);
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
static AUDIOD: Mutex<Option<Option<ActiveOutput>>> = Mutex::new(None);
/// audiod said something new since the tick last looked.
static AUDIOD_NEW: AtomicBool = AtomicBool::new(false);

/// Follow audiod's status (subscribed: it says when outputs or their
/// settings change), forever, in its own thread.
fn follow_audiod() {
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
fn active_sink() -> Result<Option<ActiveOutput>, String> {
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
fn active_of(s: AudioStatus) -> Option<ActiveOutput> {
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

// --------------------------------------------------------------- session --

/// A title on a server, read by FFmpeg as if it were a file.
struct Remote {
    stream: Stream,
    error: Option<String>,
}

impl tvos_av::Source for Remote {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let r = self.stream.read(buf);
        self.error = r.as_ref().err().cloned();
        r
    }
    fn position(&self) -> u64 {
        self.stream.position()
    }
    fn seek(&mut self, pos: u64) {
        self.error = None;
        self.stream.seek(pos);
    }
    fn size(&self) -> Option<u64> {
        self.stream.size()
    }
    fn error(&self) -> Option<String> {
        self.error.clone()
    }
}

/// A live stream comes at its own pace: buffered this long before it
/// opens, so that frames aren't late from the start and a stall of the
/// network isn't one on screen (decision 0034).
const LIVE_PREROLL: Duration = Duration::from_millis(2000);
/// The times of pictures this far from where they are read have jumped.
const ANCHOR_JUMP_MS: f64 = 30_000.0;
/// A seek this close to live is one to live.
const LIVE_SNAP_MS: f64 = 1000.0;
/// Paused longer than what is kept: it plays from this far after the
/// oldest part kept (or a quarter of it), so as not to be pushed again.
const PUSHED_MARGIN_MS: f64 = 10_000.0;

/// Whether a live address answered an HLS playlist (`#EXTM3U`) rather
/// than the stream itself. Read from the start of what it sent, then back
/// there.
fn answers_playlist(s: &mut Stream) -> Result<bool, String> {
    let mut head = [0u8; 16];
    let mut n = 0;
    while n < head.len() {
        match s.read(&mut head[n..])? {
            0 => break,
            k => n += k,
        }
    }
    // Back to the start: it is within the buffer.
    s.seek(0);
    Ok(tvos_http::hls::is_playlist(&head[..n]))
}

/// An HLS playlist's segments, as one stream (decision 0034), and the
/// buffer they go into.
fn open_hls(
    uri: &str,
    headers: &[(String, String)],
    closed: &Cancel,
    keep: timeshift::Config,
) -> Result<(Box<dyn tvos_av::Source>, Arc<Timeshift>), String> {
    log::info!("live: HLS");
    let stream = tvos_http::hls::Stream::open(uri, headers.to_vec(), closed.clone(), keep)?;
    let ts = stream.timeshift();
    Ok((
        Box::new(RemoteHls {
            stream,
            error: None,
        }),
        ts,
    ))
}

/// How a live channel is kept for pausing (`live.toml`): None if it
/// can't be paused (the policy says so, or there is no room).
fn timeshift_config() -> Option<timeshift::Config> {
    use tvos_policy::TimeshiftStore;
    let p = match tvos_policy::LivePolicy::load() {
        Ok(p) => p.timeshift,
        Err(e) => {
            log::warn!("live: {e}; live TV can't be paused");
            return None;
        }
    };
    let max_age = Duration::from_secs(p.max_minutes * 60);
    let ram = || {
        let b = mem_available().and_then(|m| p.ram_bytes(m));
        if b.is_none() {
            log::warn!("live: too little memory to pause live TV");
        }
        Some(timeshift::Config {
            store: timeshift::Store::Ram,
            max_bytes: b?,
            max_age,
        })
    };
    match p.store {
        TimeshiftStore::Off => None,
        TimeshiftStore::Ram => ram(),
        TimeshiftStore::Disk => {
            let _ = std::fs::create_dir_all(&p.disk_dir);
            match free_bytes(&p.disk_dir).and_then(|f| p.disk_bytes(f)) {
                Some(b) => Some(timeshift::Config {
                    store: timeshift::Store::Disk(p.disk_dir.clone()),
                    max_bytes: b,
                    max_age,
                }),
                None => {
                    log::warn!(
                        "live: no room in {} to pause live TV; kept in memory",
                        p.disk_dir.display()
                    );
                    ram()
                }
            }
        }
    }
}

/// The memory the kernel says is available.
fn mem_available() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb << 10)
}

/// The space free for us on `dir`'s partition.
fn free_bytes(dir: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

struct RemoteHls {
    stream: tvos_http::hls::Stream,
    error: Option<String>,
}

impl tvos_av::Source for RemoteHls {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let r = self.stream.read(buf);
        self.error = r.as_ref().err().cloned();
        r
    }
    fn position(&self) -> u64 {
        self.stream.position()
    }
    fn seek(&mut self, pos: u64) {
        self.error = None;
        self.stream.seek(pos);
    }
    fn size(&self) -> Option<u64> {
        None
    }
    fn error(&self) -> Option<String> {
        self.error.clone()
    }
}

/// Let a live stream buffer (its thread reads meanwhile), unless the
/// title is closed.
fn live_preroll(closed: &Cancel) -> Result<(), String> {
    let until = std::time::Instant::now() + LIVE_PREROLL;
    while std::time::Instant::now() < until {
        if closed() {
            return Err("stopped".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn is_remote(uri: &str) -> bool {
    uri.starts_with("http://") || uri.starts_with("https://")
}

/// A title of a DVD or Blu-ray (`dvd://…`, `bluray://…`): its cells or
/// clips one after the other, as FFmpeg reads a file. The disc's own
/// tables name the tracks' languages and the length.
struct DiscTitle {
    reader: tvos_disc::Reader,
    described: tvos_av::Described,
    error: Option<String>,
}

impl tvos_av::Source for DiscTitle {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let r = self.reader.read(buf);
        self.error = r.as_ref().err().cloned();
        r
    }
    fn position(&self) -> u64 {
        self.reader.position()
    }
    fn seek(&mut self, pos: u64) {
        self.error = None;
        self.reader.seek(pos);
    }
    fn size(&self) -> Option<u64> {
        Some(self.reader.size())
    }
    fn error(&self) -> Option<String> {
        self.error.clone()
    }
    fn describe(&self) -> tvos_av::Described {
        self.described.clone()
    }
}

fn open_disc(at: &tvos_disc::Location) -> Result<Media, String> {
    let disc = tvos_disc::Disc::open(&at.root, at.kind)?;
    if disc.encrypted {
        return Err(format!(
            "This {} is copy-protected: TV OS can't play it",
            at.kind.name()
        ));
    }
    let title = disc
        .titles
        .iter()
        .find(|t| t.id == at.title)
        .ok_or_else(|| format!("This {} has no title {}", at.kind.name(), at.title))?;
    let described = tvos_av::Described {
        duration_us: (title.duration_ms > 0).then_some(title.duration_ms as i64 * 1000),
        languages: title
            .streams
            .iter()
            .filter_map(|s| Some((s.id, s.language.clone()?)))
            .collect(),
        dvd_palette: title.palette,
    };
    let reader = tvos_disc::Reader::open(at)?;
    log::info!(
        "{}: {} title {}, {} bytes",
        at.root.display(),
        at.kind.name(),
        at.title,
        reader.size()
    );
    Media::open_source_with(
        Box::new(DiscTitle {
            reader,
            described,
            error: None,
        }),
        &tvos_av::OpenOptions {
            hwaccel: true,
            format: Some(at.kind.format().into()),
            ..Default::default()
        },
    )
}

struct Session {
    sh: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    info: MediaInfo,
    duration_us: Option<i64>,
    ended: bool,
    /// Tracks in use at open (later changes come from the decode thread).
    selected: (Option<usize>, Option<usize>),
    /// The consumer's id for it (`PlayerCommand::Open::title`).
    title: u64,
    /// A custom input's audio sources, by track: opened before a switch
    /// is handed to the decode thread (`audio_source`).
    audio_sources: Vec<SourceSpec>,
    /// Raw video: a seek starts over from its first frame.
    no_timestamps: bool,
}

impl Session {
    /// `closed`: the title was closed meanwhile, give up.
    #[cfg(test)]
    fn open(input: &PlayerInput, closed: Cancel, send: Emit) -> Result<Self, String> {
        Self::open_muted(input, closed, send, false)
    }

    /// `muted`: no sound decoded nor played, no device opened; the clock
    /// is the system's (a preview, decision 0034).
    fn open_muted(
        input: &PlayerInput,
        closed: Cancel,
        send: Emit,
        muted: bool,
    ) -> Result<Self, String> {
        let keep = if muted { None } else { timeshift_config() };
        Self::open_kept(input, closed, send, muted, keep)
    }

    /// `keep`: how a live channel is kept to be paused (None: it can't be).
    fn open_kept(
        input: &PlayerInput,
        closed: Cancel,
        send: Emit,
        muted: bool,
        keep: Option<timeshift::Config>,
    ) -> Result<Self, String> {
        let uri = input.uri();
        let uri = uri.as_str();
        let remote = is_remote(uri);
        let path = uri.strip_prefix("file://").unwrap_or(uri);
        // HLS plays as live: from its first picture, seeking only in what
        // is kept.
        let mut live = matches!(input, PlayerInput::Container { live: true, .. });
        // How a live channel is kept: enough to be paused, unless it is a
        // preview or the policy says no (then a little, as any stream).
        let kept = keep.clone().unwrap_or_default();
        let mut timeshift = None;
        let mut media = match input {
            PlayerInput::Container { headers, .. } => {
                let media = if remote {
                    let source: Box<dyn tvos_av::Source> = if tvos_http::hls::is_playlist_url(uri) {
                        live = true;
                        let (source, ts) = open_hls(uri, headers, &closed, kept)?;
                        timeshift = Some(ts);
                        source
                    } else if live {
                        let mut s =
                            Stream::open_live(uri, headers.clone(), closed.clone(), kept.clone())?;
                        if answers_playlist(&mut s)? {
                            // A playlist at an address that doesn't say so.
                            drop(s);
                            let (source, ts) = open_hls(uri, headers, &closed, kept)?;
                            timeshift = Some(ts);
                            source
                        } else {
                            live_preroll(&closed)?;
                            timeshift = s.timeshift();
                            if let Some(ts) = &timeshift {
                                ts.set_lag(LIVE_PREROLL.as_millis() as f64);
                            }
                            Box::new(Remote {
                                stream: s,
                                error: None,
                            })
                        }
                    } else {
                        Box::new(Remote {
                            stream: Stream::open(uri, headers.clone(), closed.clone())?,
                            error: None,
                        })
                    };
                    Media::open_source(source, true)?
                } else if let Some(at) = tvos_disc::Location::parse(uri) {
                    open_disc(&at)?
                } else {
                    Media::open(path, true)?
                };
                Pipeline::container(media)
            }
            PlayerInput::Custom(c) => Pipeline::custom(c.clone(), closed.clone())?,
        };
        if let Some(font) = subtitle_font() {
            media.set_subtitle_font(&font);
        }
        let tracks = media.tracks();
        // Subtitles start off, except forced ones (foreign-language parts)
        // in the language of the sound.
        let audio_lang = media
            .selected()
            .0
            // Audio and subtitle ids are separate sets: look among the
            // audio tracks only.
            .and_then(|a| tracks.iter().find(|t| t.audio && t.id == a))
            .and_then(|t| t.language.clone())
            .unwrap_or_default();
        let forced = tracks
            .iter()
            .find(|t| {
                !t.audio
                    && is_forced(t)
                    && t.language
                        .as_deref()
                        .is_some_and(|l| tvos_media::lang::same(l, &audio_lang))
            })
            .map(|t| t.id);
        // A custom input's own choice wins.
        let forced = media.default_subtitle().or(forced);
        if forced.is_some() {
            if let Err(e) = media.select_subtitle(forced) {
                log::warn!("subtitles: {e}");
            }
        }
        let selected = media.selected();
        log::info!(
            "tracks: {} audio, {} subtitles; in use: audio {:?}, subtitles {:?}",
            tracks.iter().filter(|t| t.audio).count(),
            tracks.iter().filter(|t| !t.audio).count(),
            selected.0,
            selected.1
        );
        let policy = tvos_policy::AudioPolicy::load().ok();
        let volume_policy = policy.as_ref().map(|p| p.volume.clone());
        let pcm_rates = policy.map(|p| p.pcm_rates);
        let sink = match active_sink() {
            _ if muted => None,
            Ok(s) => s,
            Err(e) => {
                log::warn!("sound: audiod unavailable ({e})");
                None
            }
        };
        let audio_format = if muted {
            log::info!("sound: muted");
            AudioFormat::default()
        } else {
            choose_audio(&mut media, sink.as_ref(), pcm_rates.as_deref())?
        };
        if audio_format.channels > 0 && sink.is_none() {
            send(PlayerEvent::Notice {
                message: "No audio output: playing without sound".into(),
            });
        }
        let i = media.info();
        let duration_us = i.duration_us;
        let title = i
            .title
            .clone()
            .or_else(|| {
                std::path::Path::new(path)
                    .file_stem()
                    .filter(|_| !remote)
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "Untitled".into());
        let (fps_num, fps_den) = i.fps;
        let decoder = if i.video.is_some() {
            format!(
                "{} ({})",
                i.video_codec,
                if i.hw { "GPU" } else { "software" }
            )
        } else {
            String::new()
        };
        let info = MediaInfo {
            uri: uri.into(),
            title,
            duration_ms: duration_us.map(|d| d as u64 / 1000).unwrap_or(0),
            width: i.video.map(|v| v.0).unwrap_or(0),
            height: i.video.map(|v| v.1).unwrap_or(0),
            frame_rate_num: fps_num,
            frame_rate_den: fps_den.max(1),
            dynamic_range: match i.transfer {
                Transfer::Pq => DynamicRange::Hdr10,
                Transfer::Hlg => DynamicRange::Hlg,
                Transfer::Sdr => DynamicRange::Sdr,
            },
            mastering: i.mastering.map(|m| HdrMastering {
                primaries: m.primaries,
                white: m.white,
                max_nits: m.max_nits,
                min_nits: m.min_nits,
                max_cll: m.max_cll,
                max_fall: m.max_fall,
            }),
            audio_tracks: tracks.iter().filter(|t| t.audio).map(to_track).collect(),
            subtitle_tracks: tracks.iter().filter(|t| !t.audio).map(to_track).collect(),
            decoder,
        };
        let settings = tvos_settings::Reader::new().get().clone();
        let volume = sink
            .as_ref()
            .and_then(|o| o.volume(&settings, volume_policy.as_ref()));
        let gain = match (volume, &volume_policy) {
            (Some(p), Some(v)) => v.gain(p),
            _ => 1.0,
        };
        log::info!(
            "sound: volume {}",
            volume
                .map(|p| format!("{p}%"))
                .unwrap_or_else(|| "full (not ours)".into())
        );
        let sh = Arc::new(Shared {
            send,
            closed,
            ring: Mutex::new(None),
            out_size: Mutex::new(None),
            clock: Mutex::new(ClockPoint {
                media_ns: 0,
                mono_ns: mono_ns(),
                rate: 0,
            }),
            playing: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            seek_to: Mutex::new(None),
            stop: AtomicBool::new(false),
            eof: AtomicBool::new(false),
            audio_done: AtomicBool::new(false),
            audio_clock: AtomicBool::new(false),
            last_video_pts: AtomicI64::new(0),
            audio: Mutex::new(AudioQueue {
                chunks: VecDeque::new(),
                queued_us: 0,
            }),
            audio_cv: Condvar::new(),
            audio_ahead_us: audio_ahead_us(input),
            sink: Mutex::new(sink.as_ref().map(|s| s.sink.clone())),
            audio_format: Mutex::new(audio_format),
            pcm_rates,
            volume_policy,
            gain: AtomicU32::new(gain.to_bits()),
            output: Mutex::new(sink.clone()),
            has_video: i.video.is_some(),
            live,
            timeshift: timeshift.filter(|_| keep.is_some()),
            anchor: Mutex::new(None),
            anchor_base: Mutex::new(None),
            at_live: AtomicBool::new(true),
            details: Mutex::new(None),
            pcm_delay_us: AtomicI64::new(0),
            pcm_open: AtomicBool::new(false),
            frames_skipped: AtomicU64::new(0),
            plane: Mutex::new((false, String::new())),
            tone_mapping: AtomicU8::new(tone_mapping(settings.tone_mapping) as u8),
            track_req: Mutex::new(Vec::new()),
            sent_volume: Mutex::new(None),
        });
        let no_timestamps = media.video_has_no_timestamps();
        let audio_sources = match input {
            PlayerInput::Custom(c) => c.audio.iter().map(|a| a.source.clone()).collect(),
            PlayerInput::Container { .. } => Vec::new(),
        };
        let mut threads = Vec::new();
        {
            let sh = sh.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("decode".into())
                    .spawn(move || decode_loop(sh, media))
                    .unwrap(),
            );
        }
        if audio_format.channels > 0 {
            let sh = sh.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("sound".into())
                    .spawn(move || audio_loop(sh))
                    .unwrap(),
            );
        }
        Ok(Self {
            sh,
            threads,
            info,
            duration_us,
            ended: false,
            selected,
            title: 0,
            audio_sources,
            no_timestamps,
        })
    }

    /// The source of audio track `index` if it is a custom input's, and
    /// what tells that the title was closed: for the caller to open it
    /// (`pipeline::open_audio`) before `select`, without holding anything.
    fn audio_source(&self, index: usize) -> Option<(SourceSpec, Cancel)> {
        let spec = self.audio_sources.get(index)?.clone();
        Some((spec, self.sh.closed.clone()))
    }

    fn position_ms(&self) -> u64 {
        let p = self.sh.now_us().max(0) as u64 / 1000;
        match self.duration_us {
            Some(d) => p.min(d as u64 / 1000),
            None => p,
        }
    }

    /// Play from what is decoded already, without a seek: at open, the
    /// start of the title (or of a seek made while paused); after a pause,
    /// what the device hadn't played yet, then the queue. With sound, the
    /// sound thread starts the clock from what it writes; else the system
    /// clock runs from where it stands.
    fn play(&mut self) {
        if self.sh.playing.load(Ordering::Relaxed) {
            return;
        }
        self.pushed_forward();
        self.sh.playing.store(true, Ordering::Release);
        if self.ended {
            return;
        }
        let sound = self.sh.fmt().channels > 0
            && self.sh.sink.lock().unwrap().is_some()
            && self.sh.pcm_open.load(Ordering::Relaxed);
        if !sound {
            // (A seek pending sets it again, from its target.)
            self.sh.run_system_clock(None);
        }
        self.sh.audio_cv.notify_all();
    }

    /// Whether it can be paused: a live channel only with a time-shift
    /// buffer.
    fn can_pause(&self) -> bool {
        !self.sh.live || self.sh.timeshift.is_some()
    }

    /// Stop the clock where it is, under its lock so the sound thread
    /// can't start it again with what it was writing (see run_clock_if).
    /// Live, what comes from then on is kept.
    fn pause(&mut self) {
        if let Some(ts) = &self.sh.timeshift {
            ts.arm();
            self.sh.at_live.store(false, Ordering::Relaxed);
        }
        let mut clock = self.sh.clock.lock().unwrap();
        self.sh.playing.store(false, Ordering::Release);
        self.sh.audio_clock.store(false, Ordering::Relaxed);
        let now = mono_ns();
        let c = ClockPoint {
            media_ns: clock.at(now),
            mono_ns: now,
            rate: 0,
        };
        self.sh.publish_clock(&mut clock, c);
    }

    /// Switch a track; the decode thread does it, then picks up the
    /// position again so sound and subtitles start from there.
    ///
    /// Raw video would start over from its first frame for a seek: a
    /// switch that reads nothing again (subtitles off, or a subtitle read
    /// whole) doesn't seek it; the frames already made carry the old
    /// subtitles for a moment.
    fn select(&mut self, req: TrackReq) {
        let reads_nothing = match req {
            TrackReq::Subtitle(None) | TrackReq::Subtitles(_) => true,
            TrackReq::Subtitle(Some(id)) => id >= tvos_av::EXTERNAL,
            TrackReq::Audio(..) | TrackReq::Output => false,
        };
        // Live: nothing to seek back to; the new track follows from what is
        // decoded next.
        let seek = !(self.no_timestamps && reads_nothing) && !self.sh.live;
        self.sh.track_req.lock().unwrap().push(req);
        if seek {
            let pos = self.position_ms();
            self.seek(pos);
        }
    }

    fn seek(&mut self, ms: u64) {
        if self.sh.live {
            log::info!("live: seeks by time behind live only");
            return;
        }
        let to = match self.duration_us {
            Some(d) => (ms as i64 * 1000).min(d),
            None => ms as i64 * 1000,
        };
        self.ended = false;
        self.sh.audio_clock.store(false, Ordering::Relaxed);
        *self.sh.seek_to.lock().unwrap() = Some(to);
        let rate = self.sh.playing.load(Ordering::Relaxed) as i64;
        self.sh.set_clock(ClockPoint {
            media_ns: to * 1000,
            mono_ns: mono_ns(),
            rate: if self.sh.fmt().channels > 0 { 0 } else { rate },
        });
    }

    /// Live: play `behind_ms` behind live, within what is kept (0, or
    /// near enough: live). What is sent from then on is kept.
    fn seek_live(&mut self, behind_ms: u64) {
        let Some(ts) = self.sh.timeshift.clone() else {
            log::info!("live: this channel can't be paused");
            return;
        };
        ts.arm();
        let w = ts.window();
        let live_t = w.edge_ms - ts.lag();
        let want = live_t - behind_ms as f64;
        let to_live = want >= live_t - LIVE_SNAP_MS;
        let t = if to_live {
            live_t
        } else {
            want.max(w.start_ms)
        };
        self.seek_line(&ts, t, to_live);
    }

    /// To `t` on the time line (`to_live`: that is live).
    fn seek_line(&mut self, ts: &Timeshift, t: f64, to_live: bool) {
        let offset = ts.offset_at(t);
        log::info!(
            "live: {} (byte {offset})",
            if to_live {
                "back to live".to_string()
            } else {
                format!(
                    "to {:.1} s behind live",
                    (ts.window().edge_ms - ts.lag() - t) / 1000.0
                )
            }
        );
        self.sh.at_live.store(to_live, Ordering::Relaxed);
        self.sh.audio_clock.store(false, Ordering::Relaxed);
        // Until the first picture there: where the clock holds.
        *self.sh.anchor.lock().unwrap() = Some((self.sh.now_us(), t));
        *self.sh.seek_to.lock().unwrap() = Some(offset as i64);
        let playing = self.sh.playing.load(Ordering::Relaxed);
        let mut clock = self.sh.clock.lock().unwrap();
        let now = mono_ns();
        let c = ClockPoint {
            media_ns: clock.at(now),
            mono_ns: now,
            rate: if self.sh.fmt().channels > 0 {
                0
            } else {
                playing as i64
            },
        };
        self.sh.publish_clock(&mut clock, c);
    }

    /// Paused longer than what is kept, the reader was moved forward: it
    /// plays from a little after the oldest part kept, and says so.
    fn pushed_forward(&mut self) -> bool {
        let Some(ts) = self.sh.timeshift.clone() else {
            return false;
        };
        if !ts.take_pushed() {
            return false;
        }
        let w = ts.window();
        let span = (w.edge_ms - ts.lag() - w.start_ms).max(0.0);
        let t = w.start_ms + (span / 4.0).min(PUSHED_MARGIN_MS);
        log::info!("live: paused longer than what is kept");
        self.seek_line(&ts, t, false);
        (self.sh.send)(PlayerEvent::Notice {
            message: "Paused longer than TV OS keeps: playing from the oldest part kept".into(),
        });
        true
    }

    /// Live with a time-shift buffer: how far behind live it plays, and
    /// how much is kept to move in (ms).
    fn timeshift_status(&self) -> Option<(u64, u64)> {
        let ts = self.sh.timeshift.as_ref()?;
        let w = ts.window();
        let live_t = w.edge_ms - ts.lag();
        let window = (live_t - w.start_ms).max(0.0);
        let behind = match *self.sh.anchor.lock().unwrap() {
            _ if self.sh.at_live.load(Ordering::Relaxed) => 0.0,
            Some((pts, t)) => {
                let playhead = t + (self.sh.now_us() - pts) as f64 / 1000.0;
                (live_t - playhead).clamp(0.0, window)
            }
            None => 0.0,
        };
        Some((behind as u64, window as u64))
    }

    /// What the information panel shows from the player's side.
    fn stats(&self) -> PlaybackStats {
        let Some(i) = self.sh.details.lock().unwrap().clone() else {
            return PlaybackStats::default();
        };
        let d = &i.details;
        let kbps = |b: Option<u64>| b.map(|b| (b / 1000) as u32);
        let out = *self.sh.out_size.lock().unwrap();
        let queued = self
            .sh
            .ring
            .lock()
            .unwrap()
            .as_ref()
            .map(|r| r.queued() as u32)
            .unwrap_or(0);
        let sink = self.sh.sink.lock().unwrap().clone();
        // One lock, released at once: the decode thread takes it per frame.
        let plane = self.sh.plane.lock().unwrap().clone();
        let sound = self.sh.audio_clock.load(Ordering::Relaxed);
        PlaybackStats {
            container: d.container.clone(),
            bitrate_kbps: kbps(d.bitrate),
            video: i.video.map(|(w, h)| VideoStats {
                codec: i.video_codec.clone(),
                profile: d.video_profile.clone(),
                width: w,
                height: h,
                frame_rate: self.info.frame_rate(),
                pixel_format: d.pixel_format.clone(),
                bit_depth: d.bit_depth,
                primaries: d.primaries.clone(),
                transfer: d.transfer.clone(),
                range: d.range.clone(),
                bitrate_kbps: kbps(d.video_bitrate),
                gpu: i.hw,
                gpu_driver: d.hw_driver.clone(),
                kernel_driver: if i.hw {
                    gpu_kernel_driver()
                } else {
                    String::new()
                },
                threads: d.decode_threads,
                frame_format: if d.frame_format == "vaapi" {
                    d.frame_sw_format.clone()
                } else {
                    d.frame_format.clone()
                },
                output_width: out.map(|o| o.0).unwrap_or(0),
                output_height: out.map(|o| o.1).unwrap_or(0),
                frames_decoded: d.frames_decoded,
                frames_skipped: self.sh.frames_skipped.load(Ordering::Relaxed),
                frames_queued: queued,
                tone_mapping: d.tone_map.clone(),
                plane: plane.0,
                plane_note: plane.1,
            }),
            audio: i
                .audio
                .as_ref()
                .map(|(codec, channels, rate, _)| AudioStats {
                    codec: codec.clone(),
                    profile: d.audio_profile.clone(),
                    channels: *channels,
                    layout: d.audio_layout.clone(),
                    sample_rate: *rate,
                    bitrate_kbps: kbps(d.audio_bitrate),
                    output_channels: self.sh.fmt().channels,
                    output_rate: self.sh.fmt().rate,
                    output_format: self.sh.fmt().label(),
                    device: sink.as_ref().map(|s| s.pcm.clone()),
                    device_delay_ms: (self.sh.pcm_delay_us.load(Ordering::Relaxed).max(0) / 1000)
                        as u32,
                    lipsync_ms: sink.as_ref().map(|s| s.delay_ms).unwrap_or(0),
                    queued_ms: (self.sh.audio.lock().unwrap().queued_us.max(0) / 1000) as u32,
                }),
            audio_tracks: d.audio_tracks,
            subtitle_tracks: d.subtitle_tracks,
            clock: if sound { "sound" } else { "system" }.into(),
            position_ms: self.position_ms(),
        }
    }

    /// Ended: everything decoded, heard and shown.
    fn check_ended(&mut self) -> bool {
        if self.ended
            || !self.sh.eof.load(Ordering::Relaxed)
            || !self.sh.playing.load(Ordering::Relaxed)
        {
            return false;
        }
        let audio_ok = self.sh.fmt().channels == 0
            || self.sh.audio_done.load(Ordering::Relaxed)
            || self.sh.sink.lock().unwrap().is_none();
        let video_ok = !self.sh.has_video
            || self.sh.now_us() >= self.sh.last_video_pts.load(Ordering::Relaxed);
        if audio_ok && video_ok {
            self.ended = true;
            self.pause();
            return true;
        }
        false
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.sh.stop.store(true, Ordering::Relaxed);
        self.sh.audio_cv.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// The kernel driver of the GPU that VA-API uses (its first render node).
fn gpu_kernel_driver() -> String {
    std::fs::read_link("/sys/class/drm/renderD128/device/driver")
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{
        audio_ahead_us, hw_device, output_bits, output_rate, passthrough_mode, scale, summary,
        take_back, timeshift, volume_now, AudioFormat, Merger, SentVolume, Session, Sink,
        AUDIO_AHEAD_US, LIVE_AUDIO_AHEAD_US,
    };
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tvos_ipc::PlayerEvent;
    use tvos_ipc::{CustomInput, DynamicRange, PlaybackStats, PlayerInput, VideoStats};
    use tvos_media::video::{mono_ns, Pick};

    #[test]
    fn live_audio_has_a_short_decode_queue() {
        let normal = PlayerInput::container("film.mkv", vec![]);
        let live = PlayerInput::Custom(CustomInput {
            live: true,
            ..Default::default()
        });
        assert_eq!(audio_ahead_us(&normal), AUDIO_AHEAD_US);
        assert_eq!(audio_ahead_us(&live), LIVE_AUDIO_AHEAD_US);
    }

    /// A Blu-ray's folder made by tools/make-test-disc.py, in
    /// TVOS_TEST_BLURAY (skipped without): its film opens with the
    /// playlist's languages and length, plays, and seeks.
    #[test]
    fn plays_a_blu_ray_title() {
        let Ok(root) = std::env::var("TVOS_TEST_BLURAY") else {
            return;
        };
        let at = tvos_disc::Location {
            kind: tvos_disc::Kind::Bluray,
            root: root.into(),
            title: 800,
        };
        let mut m = super::open_disc(&at).unwrap();
        let info = m.info();
        assert_eq!(info.duration_us, Some(64_000_000));
        assert_eq!(info.video, Some((1280, 720)));
        let langs: Vec<_> = m
            .tracks()
            .into_iter()
            .filter(|t| t.audio)
            .map(|t| t.language)
            .collect();
        assert_eq!(langs, [Some("eng".to_string()), Some("fra".to_string())]);
        let mut video = 0;
        while video < 24 {
            if let tvos_av::Frame::Video(_) = m.next_frame().unwrap() {
                video += 1;
            }
        }
        m.seek(40_000_000).unwrap();
        let pts = loop {
            if let tvos_av::Frame::Video(Some(p)) = m.next_frame().unwrap() {
                break p;
            }
        };
        assert!((39_000_000..41_000_000).contains(&pts), "{pts}");
    }

    #[test]
    fn playback_summary_says_how_frames_get_to_the_screen() {
        let v = VideoStats {
            codec: "hevc".into(),
            profile: "Main 10".into(),
            width: 3840,
            height: 2160,
            frame_rate: 23.976,
            gpu: true,
            frame_format: "p010le".into(),
            output_width: 3840,
            output_height: 2160,
            frames_decoded: 240,
            frames_queued: 3,
            plane_note: "subtitles are drawn into the picture".into(),
            ..Default::default()
        };
        let s = PlaybackStats {
            position_ms: 3_725_000,
            clock: "sound".into(),
            video: Some(v),
            ..Default::default()
        };
        assert_eq!(
            summary(&s),
            "at 1:02:05 · clock sound · hevc Main 10 3840x2160 23.976 fps, GPU decode · p010le converted by the CPU to 3840x2160 (subtitles are drawn into the picture) · 240 decoded, 3 queued, 0 skipped late"
        );
    }

    #[test]
    fn volume_ramps_across_a_chunk() {
        // Stereo S16 at full scale, from 1.0 down to 0.5 over 4 frames.
        let mut s: Vec<u8> = [16000i16; 8].iter().flat_map(|v| v.to_le_bytes()).collect();
        scale(&mut s, 16, 2, 1.0, 0.5);
        let v: Vec<i16> = s
            .chunks(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert_eq!(v, [14000, 14000, 12000, 12000, 10000, 10000, 8000, 8000]);
        // S32, steady gain; full level leaves samples untouched.
        let mut s: Vec<u8> = [-1_000_000i32, 1_000_000]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        scale(&mut s, 24, 1, 0.25, 0.25);
        let v: Vec<i32> = s
            .chunks(4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(v, [-250_000, 250_000]);
        let mut s = vec![1u8, 2, 3, 4];
        scale(&mut s, 16, 2, 1.0, 1.0);
        assert_eq!(s, [1, 2, 3, 4]);
    }

    const PCM: AudioFormat = AudioFormat {
        rate: 48000,
        channels: 2,
        bits: 16,
        passthrough: None,
    };

    #[test]
    fn small_audio_frames_are_queued_in_chunks() {
        // TrueHD-sized pieces (40 samples, 833 µs) gathered into 20 ms
        // chunks, each stamped with its first piece's time.
        let mut m = Merger::new();
        let mut out = Vec::new();
        let piece = vec![1u8; 40 * 4];
        for i in 0..100i64 {
            m.push(i * 40 * 1_000_000 / 48000, &piece, PCM, |p, d| {
                out.push((p, d.len()))
            });
        }
        // 24 pieces (960 samples) make the first 20 ms.
        assert_eq!(out.len(), 4);
        assert_eq!(out[0], (0, 24 * 160));
        assert_eq!(out[1], (20_000, 24 * 160));
        assert_eq!(m.take(), Some((80_000, vec![1u8; 4 * 160])));
        assert_eq!(m.take(), None);

        // A jump in the timestamps ends the chunk; so does the end of a
        // passthrough burst that is long enough by itself, kept whole.
        let mut out = Vec::new();
        m.push(0, &piece, PCM, |p, d| out.push((p, d.len())));
        m.push(500_000, &piece, PCM, |p, d| out.push((p, d.len())));
        assert_eq!(out, [(0, 160)]);
        m.clear();
        let iec = AudioFormat {
            rate: 48000,
            channels: 2,
            bits: 16,
            passthrough: Some("ac3"),
        };
        let burst = vec![0u8; 1536 * 4]; // 32 ms
        let mut out = Vec::new();
        m.push(1_000_000, &burst, iec, |p, d| out.push((p, d.len())));
        assert_eq!(out, [(1_000_000, 1536 * 4)]);
        // Another format: what was gathered goes (a seek follows).
        m.push(0, &piece, PCM, |_, _| {});
        let mut out = Vec::new();
        m.push(2_000_000, &[0u8; 64], iec, |p, d| out.push((p, d.len())));
        assert!(out.is_empty());
        assert_eq!(m.take(), Some((2_000_000, vec![0u8; 64])));
    }

    #[test]
    fn a_pause_takes_back_what_the_device_had_not_played() {
        // Three 10 ms chunks written; the device still holds 15 ms.
        let chunk = |pts: i64| (1u64, pts, vec![0u8; 480 * 4]);
        let mut written: VecDeque<_> = [chunk(0), chunk(10_000), chunk(20_000)].into();
        let back = take_back(&mut written, 15_000, &PCM);
        // The last chunk whole, and the second half of the one before.
        let back: Vec<(i64, usize)> = back.iter().map(|c| (c.1, c.2.len())).collect();
        assert_eq!(back, [(15_000, 240 * 4), (20_000, 480 * 4)]);
        assert_eq!(written.back().map(|c| c.2.len()), Some(240 * 4));
        // A burst is never cut: the one the cut falls in comes back whole.
        let iec = AudioFormat {
            passthrough: Some("ac3"),
            ..PCM
        };
        let mut written: VecDeque<_> = [chunk(0), chunk(10_000), chunk(20_000)].into();
        let back: Vec<i64> = take_back(&mut written, 15_000, &iec)
            .iter()
            .map(|c| c.1)
            .collect();
        assert_eq!(back, [10_000, 20_000]);
        // More than was kept: all of it.
        let mut written: VecDeque<_> = [chunk(0)].into();
        assert_eq!(take_back(&mut written, 1_000_000, &PCM).len(), 1);
        assert!(take_back(&mut VecDeque::new(), 0, &PCM).is_empty());
    }

    #[test]
    fn a_sent_volume_wins_until_it_is_saved() {
        let t0 = Instant::now();
        let mut sent = Some(SentVolume {
            output: "hdmi".into(),
            percent: 40,
            at: t0,
        });
        // The file still has the old level: the sent one plays.
        assert_eq!(
            volume_now(
                Some(50),
                Some("hdmi"),
                &mut sent,
                t0 + Duration::from_millis(500)
            ),
            Some(40)
        );
        // Saved: the file's from now on.
        assert_eq!(
            volume_now(
                Some(40),
                Some("hdmi"),
                &mut sent,
                t0 + Duration::from_millis(900)
            ),
            Some(40)
        );
        assert!(sent.is_none());
        assert_eq!(volume_now(Some(55), Some("hdmi"), &mut sent, t0), Some(55));
        // Another output, not ours any more, or never saved: the file's.
        for (saved, out, at) in [
            (Some(50), Some("usb"), 0),
            (None, Some("hdmi"), 0),
            (Some(50), Some("hdmi"), 6000),
        ] {
            let mut sent = Some(SentVolume {
                output: "hdmi".into(),
                percent: 40,
                at: t0,
            });
            assert_eq!(
                volume_now(saved, out, &mut sent, t0 + Duration::from_millis(at)),
                saved
            );
            assert!(sent.is_none());
        }
    }

    #[test]
    fn passthrough_follows_what_the_output_takes() {
        let all: Vec<String> = ["ac3", "eac3", "dts", "dtshd-ma", "truehd"]
            .map(String::from)
            .to_vec();
        assert_eq!(passthrough_mode("truehd", "", &all), Some("truehd"));
        assert_eq!(
            passthrough_mode("dts", "DTS-HD MA + DTS:X", &all),
            Some("dtshd-ma")
        );
        assert_eq!(passthrough_mode("dts", "DTS", &all), Some("dts"));
        // DTS-HD turned off for the device: its core still passes.
        let core: Vec<String> = vec!["dts".into()];
        assert_eq!(passthrough_mode("dts", "DTS-HD MA", &core), Some("dts"));
        // Not taken, or not a bitstream format: decoded.
        assert_eq!(passthrough_mode("eac3", "", &core), None);
        assert_eq!(passthrough_mode("aac", "LC", &all), None);
        assert_eq!(hw_device("hw:0,3"), Some((0, 3)));
        assert_eq!(
            hw_device("bluealsa:DEV=00:11:22:33:44:55,PROFILE=a2dp"),
            None
        );
    }

    #[test]
    fn bit_depth_follows_content_and_device() {
        // Auto: 16-bit content stays 16; finer content gets 24 bits where
        // the device takes them (an HDMI receiver lists 16 20 24).
        assert_eq!(output_bits(None, "s16", &[16, 24]), 16);
        assert_eq!(output_bits(None, "fltp", &[16, 24]), 24);
        assert_eq!(output_bits(None, "s32", &[16, 24, 32]), 24);
        assert_eq!(output_bits(None, "s32", &[16, 32]), 32);
        // A device that takes only 16 bits (Bluetooth SBC).
        assert_eq!(output_bits(None, "fltp", &[16]), 16);
        // The Bit depth setting wins.
        assert_eq!(output_bits(Some(16), "s32", &[16, 24]), 16);
        assert_eq!(output_bits(Some(24), "s16", &[16, 24]), 24);
    }

    #[test]
    fn rate_follows_content_policy_and_device() {
        let policy = [44100, 48000, 96000];
        // HDMI receiver taking everything: the content's rate.
        assert_eq!(
            output_rate(44100, Some(&policy), &[32000, 44100, 48000, 96000]),
            44100
        );
        // Not allowed by the policy: 48 kHz.
        assert_eq!(output_rate(22050, Some(&policy), &[]), 48000);
        // A Bluetooth stream agreed at 48 kHz: 44.1 kHz content is resampled.
        assert_eq!(output_rate(44100, Some(&policy), &[48000]), 48000);
        // A device without 48 kHz: its highest rate.
        assert_eq!(output_rate(96000, Some(&policy), &[32000, 44100]), 44100);
    }

    /// Plays a clip made by the ffmpeg CLI (`args`) into ALSA's null device,
    /// with a thread showing frames as the shell does. None without the CLI.
    fn play_clip(name: &str, args: &[&str]) -> Option<(Session, Showing)> {
        let dir = std::env::temp_dir().join(format!("tvos-player-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let mut cmd = std::process::Command::new("ffmpeg");
        if !cmd
            .args(["-v", "error", "-y"])
            .args(args)
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success())
        {
            eprintln!("no ffmpeg CLI: skipped");
            return None;
        }
        let s = Session::open(
            &tvos_ipc::PlayerInput::container(path.to_string_lossy(), vec![]),
            Arc::new(|| false),
            Arc::new(|_| {}),
        )
        .unwrap();
        let _ = std::fs::remove_file(&path);
        Some(start(s))
    }

    /// Sound into ALSA's null device, a thread showing frames as the shell
    /// does, and play.
    fn start(mut s: Session) -> (Session, Showing) {
        let sh = s.sh.clone();
        *sh.sink.lock().unwrap() = Some(Sink {
            pcm: "null".into(),
            delay_ms: 0,
        });
        *sh.out_size.lock().unwrap() = Some((320, 240, DynamicRange::Sdr, false));
        // A device for the sound, if there is any.
        assert!(wait(|| (sh.pcm_open.load(Ordering::Relaxed)
            || sh.fmt().channels == 0)
            && sh.ring.lock().unwrap().is_some()));
        // The ring and the sound queue fill before Play.
        std::thread::sleep(Duration::from_millis(300));
        let shown = Arc::new(AtomicU64::new(0));
        let thread = {
            let shown = shown.clone();
            std::thread::spawn(move || {
                while !sh.stop.load(Ordering::Relaxed) {
                    let ring = sh.ring.lock().unwrap().clone().unwrap();
                    let c = ring.clock();
                    if let Pick::Show { .. } = ring.pick(c.at(mono_ns()), c.rate == 0) {
                        shown.fetch_add(1, Ordering::Relaxed);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        };
        s.play();
        (s, Showing { shown, thread })
    }

    struct Showing {
        shown: Arc<AtomicU64>,
        thread: std::thread::JoinHandle<()>,
    }

    impl Showing {
        fn stop(self, s: Session) {
            drop(s);
            self.thread.join().unwrap();
        }
    }

    /// Wait for `done`, 6 s at most.
    fn wait(mut done: impl FnMut() -> bool) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(6) {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    const LATE: [&str; 14] = [
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=24:duration=5",
        "-itsoffset",
        "1.5",
        "-f",
        "lavfi",
        "-i",
        "sine=duration=3",
        "-map",
        "0",
        "-map",
        "1",
    ];

    #[test]
    fn sound_that_starts_late_does_not_hold_the_picture() {
        // Later than the ring is long (12 frames at 24 fps): issue #23. And
        // within it: the picture before the sound isn't jumped over.
        for (name, offset, frames) in [("late.mkv", "1.5", 36), ("soon.mkv", "0.3", 7)] {
            let mut args = LATE;
            args[5] = offset;
            let Some((s, showing)) = play_clip(name, &args) else {
                return;
            };
            let start = Instant::now();
            assert!(
                wait(|| s.sh.audio_clock.load(Ordering::Relaxed)),
                "{name}: at {} ms, sound never started",
                s.position_ms()
            );
            let offset_ms = (offset.parse::<f64>().unwrap() * 1000.0) as u128;
            let at = start.elapsed().as_millis();
            assert!(
                (offset_ms - 80..offset_ms + 1000).contains(&at),
                "{name}: sound after {at} ms"
            );
            let shown = showing.shown.load(Ordering::Relaxed);
            assert!(
                shown + 3 >= frames,
                "{name}: {shown} frames shown before the sound"
            );
            showing.stop(s);
        }
    }

    #[test]
    fn a_seek_past_the_sound_plays_the_picture_to_its_end() {
        let mut args = LATE;
        args[5] = "0";
        // Sound ends at 3 s: from 3.2 s the ring fills, from 4.8 s it doesn't.
        for at in [3200, 4800] {
            let Some((mut s, showing)) = play_clip("short.mkv", &args) else {
                return;
            };
            s.seek(at);
            assert!(
                wait(|| s.check_ended()),
                "from {at} ms: stuck at {} ms",
                s.position_ms()
            );
            assert!(s.position_ms() >= 4900, "ended at {} ms", s.position_ms());
            showing.stop(s);
        }
    }

    #[test]
    fn late_sound_survives_a_pause_before_it() {
        let Some((mut s, showing)) = play_clip("paused.mkv", &LATE) else {
            return;
        };
        assert!(wait(|| s.position_ms() > 300));
        s.pause();
        let p = s.position_ms();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(s.position_ms(), p);
        assert!(!s.sh.audio_clock.load(Ordering::Relaxed));
        s.play();
        let start = Instant::now();
        assert!(wait(|| s.sh.audio_clock.load(Ordering::Relaxed)));
        assert!(start.elapsed().as_millis() as u64 + p >= 1400);
        showing.stop(s);
    }

    /// Serve `ts` as a live channel does: at its pace, no length, joined
    /// mid-stream. The first connection drops after `drop_after` bytes;
    /// the next goes on a second of the stream later (what aired meanwhile
    /// is missed).
    fn serve_live(ts: Vec<u8>, secs: f64, drop_after: usize) -> String {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/live.ts", l.local_addr().unwrap());
        let rate = (ts.len() as f64 / secs) as usize;
        std::thread::spawn(move || {
            // Joined a little after a keyframe, on a packet boundary.
            let mut at = 188 * 50;
            for (n, s) in l.incoming().enumerate() {
                let Ok(mut s) = s else { return };
                for line in BufReader::new(s.try_clone().unwrap()).lines() {
                    if line.map_or(true, |l| l.is_empty()) {
                        break;
                    }
                }
                if n > 0 {
                    at += rate / 188 * 188;
                }
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\n\r\n");
                let mut sent = 0;
                // A burst first, as a server's own buffer gives, then
                // tenths of a second at its pace.
                let chunk = rate / 10 / 188 * 188;
                while at < ts.len() {
                    let n = if sent == 0 { chunk * 5 } else { chunk };
                    let end = (at + n).min(ts.len());
                    if s.write_all(&ts[at..end]).is_err() {
                        return;
                    }
                    sent += end - at;
                    at = end;
                    if n > 0 && sent >= drop_after && drop_after > 0 && at < ts.len() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                if at >= ts.len() {
                    return;
                }
            }
        });
        url
    }

    #[test]
    fn a_live_stream_plays_as_it_comes_and_over_a_dropped_connection() {
        let dir = std::env::temp_dir().join(format!("tvos-player-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("live.ts");
        // Timestamps far from 0, as a channel's are. Video only: ALSA's
        // null device takes all the sound queued at once and says none is
        // left to play, which runs the clock ahead of a stream that comes
        // at its own pace (a real device says how much it holds).
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=320x240:rate=25:duration=8")
            // Its headers at every keyframe, as a broadcast has them: the
            // stream is joined in the middle.
            .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
            .args(["-x264-params", "repeat-headers=1"])
            .args(["-output_ts_offset", "3600", "-f", "mpegts"])
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg CLI with libx264: skipped");
            return;
        }
        let ts = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        // Dropped about 2.5 s in.
        let url = serve_live(ts.clone(), 8.0, ts.len() * 25 / 80);
        let s = Session::open(
            &tvos_ipc::PlayerInput::live(url, vec![]),
            Arc::new(|| false),
            Arc::new(|_| {}),
        )
        .unwrap();
        assert_eq!(s.info.duration_ms, 0, "a stream has no length");
        let (s, showing) = start(s);
        std::thread::sleep(Duration::from_millis(1500));
        let early = showing.shown.load(Ordering::Relaxed);
        assert!(early >= 20, "{early} frames shown in 1.5 s");
        // Past the dropped connection: it goes on.
        std::thread::sleep(Duration::from_millis(3000));
        let later = showing.shown.load(Ordering::Relaxed);
        assert!(
            later >= early + 40,
            "{later} frames shown after {early}: stuck after the connection dropped"
        );
        showing.stop(s);
    }

    /// An endless-looking MPEG-TS of `secs` (video only, see below), its
    /// timestamps far from 0 as a channel's are.
    fn live_ts(name: &str, secs: u32) -> Option<Vec<u8>> {
        let dir = std::env::temp_dir().join(format!("tvos-player-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("live.ts");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("testsrc2=size=320x240:rate=25:duration={secs}"))
            .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
            .args(["-x264-params", "repeat-headers=1"])
            .args(["-output_ts_offset", "3600", "-f", "mpegts"])
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        let ts = std::fs::read(&path).ok();
        let _ = std::fs::remove_dir_all(&dir);
        if !ok {
            eprintln!("no ffmpeg CLI with libx264: skipped");
            return None;
        }
        ts
    }

    /// A live channel at `url`, kept as `keep` says; the notices it gives
    /// are gathered.
    fn open_kept(url: String, keep: timeshift::Config) -> (Session, Arc<Mutex<Vec<String>>>) {
        let notices = Arc::new(Mutex::new(Vec::new()));
        let n = notices.clone();
        let s = Session::open_kept(
            &tvos_ipc::PlayerInput::live(url, vec![]),
            Arc::new(|| false),
            Arc::new(move |ev| {
                if let PlayerEvent::Notice { message } = ev {
                    n.lock().unwrap().push(message);
                }
            }),
            false,
            Some(keep),
        )
        .unwrap();
        (s, notices)
    }

    fn ram(max_bytes: u64, secs: u64) -> timeshift::Config {
        timeshift::Config {
            store: timeshift::Store::Ram,
            max_bytes,
            max_age: Duration::from_secs(secs),
        }
    }

    /// How far behind live it plays, in seconds.
    fn behind(s: &Session) -> f64 {
        s.timeshift_status().unwrap().0 as f64 / 1000.0
    }

    /// Frames shown over `ms`.
    fn shown_over(showing: &Showing, ms: u64) -> u64 {
        let a = showing.shown.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(ms));
        showing.shown.load(Ordering::Relaxed) - a
    }

    #[test]
    fn live_tv_pauses_rewinds_and_goes_back_to_live() {
        // Video only: see the test above about ALSA's null device.
        let Some(ts) = live_ts("pause", 30) else {
            return;
        };
        let url = serve_live(ts, 30.0, 0);
        let (s, _) = open_kept(url, ram(256 << 20, 600));
        let (mut s, showing) = start(s);
        std::thread::sleep(Duration::from_millis(2000));
        assert_eq!(behind(&s), 0.0, "live");
        // Paused 3 s: nothing shown, the channel still kept.
        s.pause();
        assert!(s.sh.timeshift.as_ref().unwrap().armed());
        std::thread::sleep(Duration::from_millis(300));
        assert!(shown_over(&showing, 2700) <= 1, "paused");
        s.play();
        assert!(
            shown_over(&showing, 1500) >= 25,
            "goes on from where it was"
        );
        let b = behind(&s);
        assert!((2.0..4.5).contains(&b), "about 3 s behind live: {b}");
        // 5 s further back, then forward again.
        s.seek_live(8000);
        assert!(shown_over(&showing, 1500) >= 25, "plays after a seek back");
        let b = behind(&s);
        assert!((6.5..9.5).contains(&b), "about 8 s behind live: {b}");
        s.seek_live(4000);
        assert!(
            shown_over(&showing, 1500) >= 25,
            "plays after a seek forward"
        );
        let b = behind(&s);
        assert!((2.5..5.5).contains(&b), "about 4 s behind live: {b}");
        // Back to live.
        s.seek_live(0);
        assert!(shown_over(&showing, 1500) >= 25, "plays at live");
        assert_eq!(behind(&s), 0.0);
        assert!(
            s.timeshift_status().unwrap().1 >= 8000,
            "kept since the pause"
        );
        showing.stop(s);
    }

    #[test]
    fn a_pause_longer_than_what_is_kept_plays_from_the_oldest_part() {
        let Some(ts) = live_ts("pushed", 30) else {
            return;
        };
        let url = serve_live(ts, 30.0, 0);
        // Three seconds kept.
        let (s, notices) = open_kept(url, ram(256 << 20, 3));
        let (mut s, showing) = start(s);
        std::thread::sleep(Duration::from_millis(1500));
        s.pause();
        std::thread::sleep(Duration::from_millis(6000));
        s.play();
        assert!(
            notices
                .lock()
                .unwrap()
                .iter()
                .any(|n| n.contains("Paused longer")),
            "{:?}",
            notices.lock().unwrap()
        );
        assert!(shown_over(&showing, 1500) >= 25, "plays on");
        let (b, w) = s.timeshift_status().unwrap();
        assert!(b <= w && w <= 4000, "within what is kept: {b} of {w}");
        showing.stop(s);
    }

    #[test]
    fn live_tv_paused_on_disk() {
        let Some(ts) = live_ts("disk", 20) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("tvos-player-ts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = serve_live(ts, 20.0, 0);
        let (s, _) = open_kept(
            url,
            timeshift::Config {
                store: timeshift::Store::Disk(dir.clone()),
                max_bytes: 64 << 20,
                max_age: Duration::from_secs(600),
            },
        );
        let (mut s, showing) = start(s);
        std::thread::sleep(Duration::from_millis(1500));
        let files = || std::fs::read_dir(&dir).map_or(0, |d| d.count());
        assert_eq!(files(), 0, "nothing on disk until paused");
        s.pause();
        std::thread::sleep(Duration::from_millis(2000));
        assert_eq!(files(), 1);
        s.play();
        assert!(shown_over(&showing, 1500) >= 25, "plays from the file");
        let b = behind(&s);
        assert!((1.0..3.5).contains(&b), "about 2 s behind live: {b}");
        showing.stop(s);
        assert_eq!(files(), 0, "removed with the session");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_muted_title_plays_its_picture_without_a_sound_device() {
        let dir = std::env::temp_dir().join(format!("tvos-player-muted-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("muted.mkv");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=320x240:rate=25:duration=4")
            .args(["-f", "lavfi", "-i", "sine=duration=4"])
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg CLI: skipped");
            return;
        }
        let s = Session::open_muted(
            &tvos_ipc::PlayerInput::container(path.to_string_lossy(), vec![]),
            Arc::new(|| false),
            Arc::new(|_| {}),
            true,
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!s.info.audio_tracks.is_empty(), "the file has sound");
        assert_eq!(s.sh.fmt().channels, 0, "none decoded for a device");
        assert!(s.sh.sink.lock().unwrap().is_none(), "no device");
        let (s, showing) = start(s);
        std::thread::sleep(Duration::from_millis(1500));
        let shown = showing.shown.load(Ordering::Relaxed);
        assert!(shown >= 25, "{shown} frames in 1.5 s, on the system clock");
        assert!(!s.sh.pcm_open.load(Ordering::Relaxed));
        showing.stop(s);
    }

    /// A live HLS channel as IPTV services serve it: ffmpeg's segments
    /// (AES-128, a second each) published one a second in a window of
    /// five, behind a master playlist at an address that doesn't end in
    /// .m3u8 and isn't sent as a playlist.
    fn serve_hls(dir: &std::path::Path) -> String {
        use std::io::{BufRead, BufReader, Write};
        let playlist = std::fs::read_to_string(dir.join("all.m3u8")).unwrap();
        let mut key_line = String::new();
        let mut segs: Vec<(String, String)> = Vec::new(); // (EXTINF line, file)
        let mut inf = String::new();
        for l in playlist.lines() {
            if l.starts_with("#EXT-X-KEY") {
                key_line = l.to_string();
            } else if l.starts_with("#EXTINF") {
                inf = l.to_string();
            } else if !l.starts_with('#') && !l.is_empty() {
                segs.push((inf.clone(), l.to_string()));
            }
        }
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/live/dir", l.local_addr().unwrap());
        let t0 = Instant::now();
        let dir = dir.to_path_buf();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                let mut path = String::new();
                for (i, line) in BufReader::new(s.try_clone().unwrap()).lines().enumerate() {
                    let Ok(line) = line else { return };
                    if line.is_empty() {
                        break;
                    }
                    if i == 0 {
                        path = line.split(' ').nth(1).unwrap_or("").to_string();
                    }
                }
                // Four segments out when joined, then one a second.
                let out = (t0.elapsed().as_secs() as usize + 4).min(segs.len());
                let first = out.saturating_sub(5);
                let body: Vec<u8> = match path.as_str() {
                    "/live/dir" => b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=320x240\nmedia/chunks\n".to_vec(),
                    "/live/media/chunks" => {
                        let mut p = format!(
                            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n{key_line}\n"
                        );
                        for (inf, f) in &segs[first..out] {
                            p.push_str(&format!("{inf}\n../{f}\n"));
                        }
                        p.into_bytes()
                    }
                    other => match std::fs::read(dir.join(other.trim_start_matches('/').trim_start_matches("live/"))) {
                        Ok(b) => b,
                        Err(_) => {
                            let _ = s.write_all(b"HTTP/1.1 404 No\r\nContent-Length: 0\r\n\r\n");
                            continue;
                        }
                    },
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(&body);
            }
        });
        url
    }

    #[test]
    fn a_live_hls_channel_plays_from_its_segments() {
        let dir = std::env::temp_dir().join(format!("tvos-player-hls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("key.bin"), [9u8; 16]).unwrap();
        std::fs::write(
            dir.join("keyinfo"),
            format!("/live/key.bin\n{}\n", dir.join("key.bin").display()),
        )
        .unwrap();
        let ok = std::process::Command::new("ffmpeg")
            .current_dir(&dir)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=320x240:rate=25:duration=20")
            // No sound: ALSA's null device would run the clock ahead of
            // a live stream (see the test above).
            .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
            .args(["-f", "hls", "-hls_time", "1", "-hls_list_size", "0"])
            .args([
                "-hls_key_info_file",
                "keyinfo",
                "-hls_segment_filename",
                "s%03d.ts",
            ])
            .arg("all.m3u8")
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg CLI with libx264: skipped");
            return;
        }
        let url = serve_hls(&dir);
        let s = Session::open(
            &tvos_ipc::PlayerInput::live(url, vec![]),
            Arc::new(|| false),
            Arc::new(|_| {}),
        )
        .unwrap();
        assert_eq!(s.info.duration_ms, 0, "live: no length");
        assert!(s.sh.live);
        assert_eq!(s.info.width, 320, "decrypted and demuxed");
        let (s, showing) = start(s);
        std::thread::sleep(Duration::from_millis(2000));
        let early = showing.shown.load(Ordering::Relaxed);
        assert!(early >= 25, "{early} frames shown in 2 s");
        // Past the segments there were when it was joined: the playlist
        // was reloaded, the new ones read.
        std::thread::sleep(Duration::from_millis(4000));
        let later = showing.shown.load(Ordering::Relaxed);
        assert!(
            later >= early + 60,
            "{later} frames shown after {early}: stuck"
        );
        // Paused: the segments still come, and it goes on from there.
        let mut s = s;
        s.pause();
        std::thread::sleep(Duration::from_millis(3000));
        s.play();
        assert!(shown_over(&showing, 1500) >= 25, "goes on after a pause");
        let b = behind(&s);
        assert!((1.5..5.0).contains(&b), "about 3 s behind live: {b}");
        s.seek_live(0);
        assert!(shown_over(&showing, 1500) >= 25, "plays at live");
        showing.stop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_custom_input_plays_and_changes_its_subtitles_without_a_seek() {
        use tvos_ipc::{AudioSpec, CustomInput, SourceSpec, SubtitleSpec};
        let dir = std::env::temp_dir().join(format!("tvos-player-custom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let make = |name: &str, args: &[&str]| -> Option<String> {
            let path = dir.join(name);
            let ok = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-y"])
                .args(args)
                .arg(&path)
                .status()
                .is_ok_and(|s| s.success());
            ok.then(|| path.to_string_lossy().into_owned())
        };
        let Some(v) = make(
            "v.hevc",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=25:duration=6",
                "-c:v",
                "libx265",
                "-f",
                "hevc",
            ],
        ) else {
            return;
        };
        let Some(a1) = make(
            "1.ac3",
            &["-f", "lavfi", "-i", "sine=duration=6", "-f", "ac3"],
        ) else {
            return;
        };
        let Some(a2) = make(
            "2.ac3",
            &[
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:duration=6",
                "-f",
                "ac3",
            ],
        ) else {
            return;
        };
        let srt = |name: &str| {
            let p = dir.join(name);
            std::fs::write(&p, "1\n00:00:01,000 --> 00:00:02,000\nTEXT\n\n").unwrap();
            p.to_string_lossy().into_owned()
        };
        let sub = |uri: String, lang: &str, audio: Vec<usize>| SubtitleSpec {
            source: SourceSpec {
                format: Some("srt".into()),
                ..SourceSpec::new(uri)
            },
            language: Some(lang.into()),
            title: None,
            default: false,
            forced: false,
            hearing_impaired: false,
            audio,
        };
        let aud = |uri: String, lang: &str| AudioSpec {
            source: SourceSpec {
                format: Some("ac3".into()),
                ..SourceSpec::new(uri)
            },
            language: Some(lang.into()),
            title: None,
            default: false,
        };
        let input = CustomInput {
            title: None,
            duration_ms: Some(6000),
            live: false,
            video: Some(SourceSpec {
                format: Some("hevc".into()),
                frame_rate: Some((25, 1)),
                ..SourceSpec::new(v)
            }),
            audio: vec![aud(a1, "eng"), aud(a2, "fra")],
            subtitles: vec![sub(srt("en.srt"), "eng", vec![0])],
        };
        let events = Arc::new(std::sync::Mutex::new(Vec::<tvos_ipc::PlayerEvent>::new()));
        let log = events.clone();
        let s = Session::open(
            &tvos_ipc::PlayerInput::Custom(input),
            Arc::new(|| false),
            Arc::new(move |e| log.lock().unwrap().push(e)),
        )
        .unwrap();
        assert_eq!(s.info.audio_tracks.len(), 2);
        assert_eq!(
            s.info
                .subtitle_tracks
                .iter()
                .map(|t| t.language.clone().unwrap())
                .collect::<Vec<_>>(),
            ["eng"]
        );
        let (mut s, showing) = start(s);
        let sh = s.sh.clone();
        assert!(
            wait(|| sh.audio_clock.load(Ordering::Relaxed)),
            "the sound never started"
        );
        let subtitles = || -> Vec<Vec<String>> {
            events
                .lock()
                .unwrap()
                .iter()
                .filter_map(|e| match e {
                    tvos_ipc::PlayerEvent::Subtitles { tracks } => {
                        Some(tracks.iter().map(|t| t.language.clone().unwrap()).collect())
                    }
                    _ => None,
                })
                .collect()
        };
        assert!(subtitles().is_empty());
        // The list changes while it plays: told, and the picture didn't seek.
        let generation = sh.generation.load(Ordering::Acquire);
        sh.track_req
            .lock()
            .unwrap()
            .push(super::TrackReq::Subtitles(vec![
                sub(srt("en.srt"), "eng", vec![0]),
                sub(srt("it.srt"), "ita", vec![0]),
            ]));
        assert!(
            wait(|| !subtitles().is_empty()),
            "the new list was never told"
        );
        assert_eq!(subtitles()[0], ["eng", "ita"]);
        assert_eq!(
            sh.generation.load(Ordering::Acquire),
            generation,
            "a subtitle change must not seek"
        );
        assert!(s.position_ms() < 5000 && sh.audio_clock.load(Ordering::Relaxed));
        // Another sound: it has its own list (none), and plays from here.
        s.select(super::TrackReq::Audio(1, None));
        assert!(
            wait(|| subtitles().len() == 2),
            "another sound, another list"
        );
        assert!(subtitles()[1].is_empty());
        assert!(
            wait(|| sh.audio_clock.load(Ordering::Relaxed)),
            "the other sound never started"
        );
        showing.stop(s);
    }
}
