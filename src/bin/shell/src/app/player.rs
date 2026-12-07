use super::*;

/// What the player screen says about what plays.
#[derive(Debug, Clone, Default)]
pub(super) struct NowPlaying {
    pub(super) title: String,
    pub(super) subtitle: String,
    /// The app's About for it: the About button and panel.
    pub(super) about: Option<tvos_ipc::app::PlayAbout>,
    /// Its chapters: the Chapters button and panel, the progress bar in
    /// pieces.
    pub(super) chapters: Vec<tvos_ipc::app::Chapter>,
    /// Its trickplay pictures, in time order: shown while seeking.
    pub(super) trickplay: Vec<tvos_ipc::app::TrickplayImage>,
}

/// The About panel's poster: 2:3, at its size on the stage.
const POSTER: (f32, f32) = (208.0, 312.0);

#[derive(Debug, Default)]
pub(super) struct PlayerView {
    pub(super) now: Option<NowPlaying>,
    /// The About panel's poster, once decoded (None meanwhile, or without one).
    pub(super) poster: Option<slint::Image>,
    /// Video frames are on screen (the player sent its frame ring).
    pub(super) video: bool,
    /// The player's latest report, for the information panel.
    pub(super) stats: Option<PlaybackStats>,
    /// What the display did for this video, in words.
    pub(super) display_note: String,
    /// The signal the TV gets for this video, for the information panel.
    pub(super) signal_note: String,
    pub(super) info: Option<MediaInfo>,
    pub(super) state: Option<PlaybackState>,
    pub(super) position_ms: u64,
    pub(super) controls_until: Option<Instant>,
    /// Back hid them: they stay away while paused too, until a key brings
    /// them up.
    pub(super) controls_hidden: bool,
    pub(super) connected: bool,
    /// Tracks in use (`Track::index`): audio, subtitles.
    pub(super) tracks: (Option<usize>, Option<usize>),
    /// The signal frames are made for (sent to the player with the size).
    pub(super) signal: DynamicRange,
    /// The display refused this title's frames on a plane: why.
    pub(super) plane_refused: String,
    /// The app that asked for it (its run) and the URL: told where
    /// playback stopped.
    pub(super) owner: Option<(u64, String)>,
    /// Seconds to stay in the playback mode once it ends, as the playback
    /// said for this title (None: not told yet).
    pub(super) linger_secs: Option<u32>,
    /// Why it stopped, when it failed: for the app that asked.
    pub(super) error: Option<String>,
    /// The id of the title asked for last (`PlayerCommand::Open::title`):
    /// the playback's events for any other are of a title already left.
    pub(super) title: u64,
    /// Seeking on the progress bar, and its pictures (decision 0030).
    pub(super) seeking: super::trickplay::ScrubView,
    /// Live TV that can be paused: the player's last word on it.
    pub(super) timeshift: Option<Timeshift>,
}

/// Live TV kept for pausing (`PlayerEvent::Timeshift`), in ms.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Timeshift {
    /// How far behind live it plays (0: live).
    pub(super) behind_ms: u64,
    /// How much is kept to move in.
    pub(super) window_ms: u64,
}

/// One line of the player's information panel.
#[derive(Debug, Clone, PartialEq)]
pub struct InfoLine {
    pub header: &'static str,
    pub label: &'static str,
    pub value: String,
    /// Something isn't as good as it could be (late frames, HDR shown as SDR...).
    pub warn: bool,
}

/// A codec's usual name.
pub(super) fn codec_name(c: &str) -> String {
    match c {
        "hevc" => "HEVC".into(),
        "h264" => "H.264".into(),
        "av1" => "AV1".into(),
        "vp9" => "VP9".into(),
        "vp8" => "VP8".into(),
        "mpeg2video" => "MPEG-2".into(),
        "mpeg4" => "MPEG-4".into(),
        "vc1" => "VC-1".into(),
        "wrapped_avframe" | "rawvideo" => "Raw video".into(),
        "aac" => "AAC".into(),
        "ac3" => "AC-3".into(),
        "eac3" => "E-AC-3".into(),
        "truehd" | "mlp" => "TrueHD".into(),
        "dts" => "DTS".into(),
        "flac" => "FLAC".into(),
        "opus" => "Opus".into(),
        "vorbis" => "Vorbis".into(),
        "mp3" => "MP3".into(),
        c if c.starts_with("pcm_") => "PCM".into(),
        "hdmv_pgs_subtitle" => "PGS".into(),
        "dvd_subtitle" => "DVD".into(),
        "dvb_subtitle" => "DVB".into(),
        "subrip" | "srt" => "SRT".into(),
        "ass" | "ssa" => "ASS".into(),
        "webvtt" => "WebVTT".into(),
        "mov_text" => "MP4 text".into(),
        other => other.to_uppercase(),
    }
}

/// The passthrough format name audiod uses for a codec, if it has one.
pub(super) fn passthrough_format(codec: &str, profile: &str) -> Option<&'static str> {
    match codec {
        "ac3" => Some("ac3"),
        "eac3" => Some("eac3"),
        "truehd" | "mlp" => Some("truehd"),
        "dts" if profile.contains("MA") || profile.contains("HRA") => Some("dtshd-ma"),
        "dts" => Some("dts"),
        _ => None,
    }
}

pub(super) fn kbps_text(k: u32) -> String {
    if k >= 1000 {
        format!("{:.1} Mb/s", k as f64 / 1000.0)
    } else {
        format!("{k} kb/s")
    }
}

impl Shell {
    pub(super) fn show_controls(&mut self) {
        self.player.controls_until = Some(Instant::now() + Duration::from_secs(4));
        self.player.controls_hidden = false;
    }

    pub(super) fn hide_controls(&mut self) {
        self.player.controls_until = None;
        self.player.controls_hidden = true;
    }

    /// Everything that plays goes through here: one player, one screen.
    /// Whether it could start. `headers` go to the server `uri` is on
    /// (credentials): never logged nor shown.
    pub(super) fn start_playback(
        &mut self,
        uri: String,
        headers: Vec<(String, String)>,
        start_ms: u64,
        now: NowPlaying,
    ) -> bool {
        self.start_playback_input(PlayerInput::container(uri, headers), start_ms, now)
    }

    /// `start_playback`, for any input (live TV's).
    pub(super) fn start_playback_input(
        &mut self,
        input: PlayerInput,
        start_ms: u64,
        now: NowPlaying,
    ) -> bool {
        if !self.player.connected && !self.try_player() {
            self.toast("The player service isn't running", 2);
            return false;
        }
        // Full screen now: the preview gives up the player.
        self.preview_yield();
        // One player: an app's sound stops for this.
        self.audio_stop(Some("Something else is playing".into()));
        self.load_poster(now.about.as_ref().and_then(|a| a.poster.clone()));
        self.player.now = Some(now);
        self.player.stats = None;
        self.player.display_note = String::new();
        self.player.signal_note = String::new();
        self.player.info = None;
        self.player.tracks = (None, None);
        self.player.state = Some(PlaybackState::Opening);
        self.player.position_ms = 0;
        self.player.signal = DynamicRange::Sdr;
        self.player.plane_refused = String::new();
        self.player.linger_secs = None;
        self.player.seeking.reset();
        self.player.timeshift = None;
        // Never 0: events without an id aren't this title's.
        self.player.title = self.player.title.wrapping_add(1).max(1);
        // Frames are made at the screen's size, SDR until an HDR video opens.
        self.send_output();
        self.services.player(PlayerCommand::Open {
            input,
            start_ms,
            title: self.player.title,
            muted: false,
        });
        self.revert_mode_at = None;
        // Zapping: the player is up already, its buttons and panels close.
        if self.nav.screen == Screen::Player {
            self.nav.player_button = None;
            self.nav.close_player_panel();
        } else {
            self.nav.open_player();
        }
        self.show_controls();
        true
    }

    /// The window's scale changed: the poster shown is made again for it.
    pub(super) fn reload_poster(&mut self) {
        if self.player.poster.is_none() {
            return;
        }
        let path = self
            .player
            .now
            .as_ref()
            .and_then(|n| n.about.as_ref())
            .and_then(|a| a.poster.clone());
        self.load_poster(path);
    }

    /// Decode the About panel's poster on a thread; it shows once ready.
    fn load_poster(&mut self, path: Option<String>) {
        self.player.poster = None;
        let Some(path) = path else { return };
        let scale = self.picture_scale();
        std::thread::Builder::new()
            .name("poster".into())
            .spawn(move || {
                let Some(img) = fill_picture(&path, POSTER, scale) else {
                    return;
                };
                on_ui(move |s| {
                    // Still the title it was for.
                    if s.player
                        .now
                        .as_ref()
                        .and_then(|n| n.about.as_ref())
                        .and_then(|a| a.poster.as_deref())
                        == Some(path.as_str())
                    {
                        s.player.poster = Some(slint::Image::from_rgb8(img));
                        s.sync();
                    }
                });
            })
            .ok();
    }

    /// The About panel's poster is in (headless renders wait for it).
    pub fn poster_ready(&self) -> bool {
        self.player.poster.is_some()
    }

    /// Go to `to_ms` in what plays (not past its end). Live TV that is
    /// kept: `to_ms` in what is kept (its end: live).
    pub(super) fn seek_to(&mut self, to_ms: u64) {
        // Nothing to seek in until the title has opened.
        self.player.seeking.scrub = None;
        if let Some((_, len)) = self.live_span() {
            let behind_ms = len.saturating_sub(to_ms);
            if let Some(t) = self.player.timeshift.as_mut() {
                t.behind_ms = behind_ms;
            }
            self.services.player(PlayerCommand::SeekLive { behind_ms });
            self.live_programmes_at_playhead();
            self.show_controls();
            return;
        }
        if let Some(info) = &self.player.info {
            // A length of 0 is unknown (a stream): no end to stop at.
            let to = if info.duration_ms > 0 {
                to_ms.min(info.duration_ms)
            } else {
                to_ms
            };
            self.player.position_ms = to;
            self.services
                .player(PlayerCommand::Seek { position_ms: to });
        }
        self.show_controls();
    }

    /// Tell the player the screen its frames are for: size, signal, and
    /// whether GPU frames can go on a display plane as they are.
    fn send_output(&self) {
        if let Some(caps) = self.display_caps() {
            self.services.player(PlayerCommand::DisplayCaps { caps });
        }
        if let Some(d) = self.display() {
            self.services.player(PlayerCommand::Output {
                width: d.mode.width,
                height: d.mode.height,
                signal: self.player.signal,
                planes: d.video_planes,
            });
        }
    }

    /// What the display can do, for the playback to decide what it should do
    /// for a video (`PlayerEvent::DisplayPlan`).
    fn display_caps(&self) -> Option<DisplayCaps> {
        let d = self.display()?;
        Some(DisplayCaps {
            offered: d.offered.iter().copied().map(wire).collect(),
            current: wire(d.mode),
            vrr: d.vrr(),
            tv_vrr: d.tv_vrr.is_some(),
            gpu_vrr: d.vrr_capable,
            hdr_pq: d.hdr_pq,
            hdr_hlg: d.hdr_hlg,
            hdr_unavailable: self.hdr_unavailable(),
        })
    }

    /// The display refused a frame on its video plane (the host stopped
    /// offering planes for this title): the player converts frames again.
    pub fn video_planes_refused(&mut self, why: String) {
        log::warn!(
            "video: the display refused the video plane: {why}; frames converted by the CPU"
        );
        self.player.plane_refused = why;
        self.send_output();
    }

    /// The player connection is lazy; treat "never tried" as available.
    pub(super) fn try_player(&self) -> bool {
        tvos_ipc::socket_path("player").exists()
    }

    pub(super) fn stop_playback(&mut self) {
        // The app that asked hears where it stopped (before what is known
        // of the title is dropped).
        let finished = self.player.state == Some(PlaybackState::Ended);
        let error = self.player.error.take();
        self.playback_ended(finished, error);
        self.services.player(PlayerCommand::Stop);
        self.host.video(None);
        self.player.video = false;
        self.player.seeking.reset();
        self.player.state = None;
        self.player.info = None;
        self.player.timeshift = None;
        self.live_stopped();
        self.nav.leave_player();
        if self.hdr_on {
            // Menus are SDR: the TV goes back at once.
            if let Err(e) = self.host.set_hdr(None) {
                log::warn!("display: can't go back to SDR: {e}");
            }
            self.hdr_on = false;
        }
        if self.vrr_on {
            // No blackout to avoid: back to the fixed refresh rate at once.
            if let Err(e) = self.set_vrr(false) {
                log::warn!("display: can't turn VRR off: {e}");
            }
            self.vrr_on = false;
        }
        if self.mode_switched {
            // Stay in the playback mode for a moment: the next episode may start.
            let linger = self.player.linger_secs.unwrap_or(8);
            self.revert_mode_at = Some(Instant::now() + Duration::from_secs(linger as u64));
        }
    }

    pub(super) fn player_event(&mut self, ev: PlayerEvent) {
        if self.preview_event(&ev) {
            return;
        }
        if self.audio_player_event(&ev) {
            return;
        }
        match ev {
            PlayerEvent::Video { path, .. } => {
                if self.nav.screen == Screen::Player {
                    self.host.video(Some(&path));
                    self.player.video = true;
                }
            }
            PlayerEvent::Notice { message } => self.toast(message, 1),
            // The subtitle tracks on offer changed while it plays.
            PlayerEvent::Subtitles { tracks } => {
                if let Some(info) = self.player.info.as_mut() {
                    info.subtitle_tracks = tracks;
                }
            }
            PlayerEvent::Stats { stats } => self.player.stats = Some(stats),
            PlayerEvent::Opened { info, title } => {
                // Only for the title being opened: one the user already
                // left (Back or Home while it opened, or another title
                // since) must not switch the TV's refresh rate or HDR under
                // the menus, nor play.
                if title != self.player.title
                    || self.player.info.is_some()
                    || self.nav.screen != Screen::Player
                {
                    log::info!("player: {} opened after it was left; ignored", info.uri);
                    return;
                }
                self.player.info = Some(info);
                // Live: the banner again as the picture comes (tuning took
                // the time it shows for).
                if self.live.session.is_some() {
                    self.show_controls();
                }
            }
            // What the display should do for it, decided by the playback:
            // done here, which owns the display.
            PlayerEvent::DisplayPlan { plan, title } => {
                if title != self.player.title
                    || self.player.info.is_none()
                    || self.nav.screen != Screen::Player
                {
                    return;
                }
                self.apply_display_plan(plan);
                // Start only after the mode switch: TVs blank while they resync.
                self.services.player(PlayerCommand::Play);
            }
            // The app that asked hears where it is (of its title only: one
            // left a moment ago may still be telling).
            PlayerEvent::Progress {
                position_ms,
                duration_ms,
                paused,
                title,
            } => {
                if title == self.player.title {
                    self.playback_progress(position_ms, duration_ms, paused);
                }
            }
            PlayerEvent::State { state } => {
                if state == PlaybackState::Ended
                    && self.live_player_failed("The channel stopped broadcasting".into())
                {
                    return;
                }
                self.player.state = Some(state);
                if state == PlaybackState::Ended && self.nav.screen == Screen::Player {
                    self.stop_playback();
                }
            }
            PlayerEvent::Position { position_ms } => self.player.position_ms = position_ms,
            PlayerEvent::Frame => {}
            PlayerEvent::Tracks { audio, subtitle } => self.player.tracks = (audio, subtitle),
            PlayerEvent::Timeshift {
                behind_ms,
                window_ms,
            } => {
                if self.live.session.is_some() && self.player.info.is_some() {
                    self.player.timeshift = Some(Timeshift {
                        behind_ms,
                        window_ms,
                    });
                    self.live_programmes_at_playhead();
                }
            }
            // Live TV: the channel says it can't play, the viewer zaps on.
            PlayerEvent::Error { message } if self.live.session.is_some() => {
                self.live_player_failed(message);
            }
            PlayerEvent::Error { message } => {
                self.toast(message.clone(), 2);
                if self.nav.screen == Screen::Player {
                    self.player.error = Some(message);
                    self.stop_playback();
                }
            }
        }
    }

    /// Do what the playback decided the display should do for this video
    /// (decision 0004 for the rate, 0013 for HDR; the decision itself is
    /// `tvos-playback`'s): the notes say what happened. The rate and the
    /// signal change together, so the TV resyncs once; frames are made for
    /// the signal it gets.
    fn apply_display_plan(&mut self, plan: DisplayPlan) {
        use tvos_display::hdr::{Eotf, Mastering};
        self.player.linger_secs = Some(plan.linger_secs);
        let Some(info) = self.player.info.clone() else {
            return;
        };
        self.player.display_note = plan.rate_note;
        self.player.signal_note = plan.signal_note;
        if info.width > 0 {
            if let Some(v) = plan.vrr {
                self.start_vrr(&info, v);
            }
            let hdr = plan.hdr.map(|h| {
                let eotf = if h.signal == DynamicRange::Hlg {
                    Eotf::Hlg
                } else {
                    Eotf::Pq
                };
                let m = h.mastering;
                let mastering = Mastering {
                    primaries: m.primaries,
                    white: m.white,
                    max_nits: m.max_nits,
                    min_nits: m.min_nits,
                    max_cll: m.max_cll,
                    max_fall: m.max_fall,
                };
                (eotf, mastering, h.name)
            });
            let mode = plan
                .mode
                .map(|m| tvos_display::Mode::new(m.width, m.height, m.refresh));
            self.display_changed();
            let (m, h) = self
                .host
                .switch_output(mode, hdr.as_ref().map(|(e, m, _)| (*e, *m)));
            if let Some(mode) = mode {
                self.mode_switched(&info, mode, m);
            }
            self.player.signal =
                self.hdr_switched(&info, hdr.as_ref().map(|(_, _, name)| name.as_str()), h);
            self.send_output();
        }
    }

    /// Seamless matching: VRR on, the mode stays.
    fn start_vrr(&mut self, info: &MediaInfo, v: VrrPlan) {
        let mode = self.display().map(|d| d.mode.label()).unwrap_or_default();
        match self.set_vrr(true) {
            Ok(()) => {
                log::info!(
                    "display: seamless: {:.3} fps content at {:.3} Hz with VRR (each frame x{}), mode stays {mode}",
                    info.frame_rate(),
                    v.refresh,
                    v.repeat
                );
                self.vrr_on = true;
                self.player.display_note =
                    format!("VRR · {:.3} Hz · each frame ×{}", v.refresh, v.repeat);
            }
            Err(e) => {
                log::warn!("display: VRR failed, staying at {mode}: {e}");
                self.player.display_note = format!("VRR failed: {e}");
            }
        }
    }

    /// How switching to the HDR signal `name` went (None: none was asked
    /// for): the signal frames are made for.
    fn hdr_switched(
        &mut self,
        info: &MediaInfo,
        name: Option<&str>,
        r: Result<(), String>,
    ) -> DynamicRange {
        let Some(name) = name else {
            return DynamicRange::Sdr;
        };
        match r {
            Ok(()) => {
                self.hdr_on = true;
                self.player.signal_note = format!("{name} · 10-bit BT.2020 RGB, as the video is");
                info.dynamic_range
            }
            Err(e) => {
                log::warn!("display: can't switch the TV to {name}: {e}");
                let tone = self.store.get().tone_mapping.label();
                log::info!("display: HDR video shown in SDR (switching to {name} failed), tone-mapped: {tone}");
                self.player.signal_note = format!(
                    "SDR · 8-bit RGB · HDR video tone-mapped: switching to {name} failed: {e}"
                );
                DynamicRange::Sdr
            }
        }
    }

    /// How switching to `mode` for this video went.
    fn mode_switched(&mut self, info: &MediaInfo, mode: tvos_display::Mode, r: Result<(), String>) {
        let fps = info.frame_rate();
        match r {
            Ok(()) => {
                log::info!("display: {fps:.3} fps content -> {}", mode.label());
                self.mode_switched = true;
                self.player.display_note = format!("Switched to {}", mode.rate_label());
            }
            Err(e) => {
                log::warn!("display: mode switch failed: {e}");
                self.player.display_note = format!("Switch to {} failed: {e}", mode.rate_label());
            }
        }
    }

    /// Show the player screen for a title that isn't playing (headless
    /// renders): paused, its controls up.
    #[allow(clippy::too_many_arguments)]
    pub fn show_player_demo(
        &mut self,
        title: &str,
        subtitle: &str,
        about: Option<tvos_ipc::app::PlayAbout>,
        chapters: Vec<tvos_ipc::app::Chapter>,
        trickplay: Vec<tvos_ipc::app::TrickplayImage>,
        info: MediaInfo,
        stats: PlaybackStats,
        display_note: &str,
    ) {
        self.load_poster(about.as_ref().and_then(|a| a.poster.clone()));
        self.player.now = Some(NowPlaying {
            title: title.into(),
            subtitle: subtitle.into(),
            about,
            chapters,
            trickplay: super::trickplay::sorted(trickplay),
        });
        self.player.seeking.reset();
        self.player.state = Some(PlaybackState::Paused);
        self.player.position_ms = stats.position_ms;
        self.player.info = Some(info);
        self.player.display_note = display_note.into();
        self.player.stats = Some(stats);
        self.nav.open_player();
        self.sync();
    }

    /// The information panel's lines: values only.
    pub(super) fn player_info_lines(&self) -> Vec<InfoLine> {
        let mut out = Vec::new();
        let mut line = |header: &'static str, label: &'static str, value: String, warn: bool| {
            out.push(InfoLine {
                header,
                label,
                value,
                warn,
            });
        };
        let p = &self.player;
        let Some(st) = &p.stats else {
            line("PLAYBACK", "Status", "Waiting for the player".into(), false);
            return out;
        };
        let disp = self.display();

        match &st.video {
            Some(v) => {
                let codec = if v.profile.is_empty() {
                    codec_name(&v.codec)
                } else {
                    format!("{} · {}", codec_name(&v.codec), v.profile)
                };
                line("VIDEO", "Codec", codec, false);
                line(
                    "VIDEO",
                    "Picture",
                    format!("{} × {} · {:.3} fps", v.width, v.height, v.frame_rate)
                        .replace(".000 fps", " fps"),
                    false,
                );
                let transfer = match v.transfer.as_str() {
                    "smpte2084" => "PQ",
                    "arib-std-b67" => "HLG",
                    "" => "",
                    t => t,
                };
                let mut fmt = vec![format!("{}-bit", v.bit_depth), v.pixel_format.clone()];
                if !v.primaries.is_empty() {
                    fmt.push(v.primaries.to_uppercase().replace("BT", "BT."));
                }
                if !transfer.is_empty() {
                    fmt.push(transfer.into());
                }
                if !v.range.is_empty() {
                    fmt.push(v.range.clone());
                }
                line("VIDEO", "Format", fmt.join(" · "), false);
                if let Some(k) = v.bitrate_kbps.or(st.bitrate_kbps) {
                    line("VIDEO", "Bitrate", kbps_text(k), false);
                }
                let decoder = if v.gpu {
                    let mut d = vec!["VA-API".to_string()];
                    if !v.gpu_driver.is_empty() {
                        d.push(v.gpu_driver.trim_end_matches(" ()").to_string());
                    }
                    if !v.kernel_driver.is_empty() {
                        d.push(v.kernel_driver.clone());
                    }
                    d.join(" · ")
                } else {
                    match v.threads.max(1) {
                        1 => "Software · 1 thread".to_string(),
                        n => format!("Software · {n} threads"),
                    }
                };
                line("VIDEO", "Decoder", decoder, false);
                if v.plane {
                    line(
                        "VIDEO",
                        "Conversion",
                        format!(
                            "{} on a display plane, to {} × {} by the display (no copy)",
                            v.frame_format, v.output_width, v.output_height
                        ),
                        false,
                    );
                } else {
                    let to = if self.hdr_on { "XRGB2101010" } else { "BGRX" };
                    let why = if !self.player.plane_refused.is_empty() {
                        format!(
                            " · the display refused its plane: {}",
                            self.player.plane_refused
                        )
                    } else if !v.plane_note.is_empty() {
                        format!(" · {}", v.plane_note)
                    } else {
                        String::new()
                    };
                    line(
                        "VIDEO",
                        "Conversion",
                        format!(
                            "{} → {to} {} × {} (CPU{why})",
                            v.frame_format, v.output_width, v.output_height
                        ),
                        false,
                    );
                }
                if !v.tone_mapping.is_empty() {
                    line(
                        "VIDEO",
                        "HDR",
                        format!("Tone-mapped to SDR · {}", v.tone_mapping),
                        false,
                    );
                }
                match self.host.video_totals() {
                    Some(t) => {
                        line(
                            "VIDEO",
                            "Frames",
                            match v.frames_skipped {
                                0 => format!(
                                    "{} shown · {} dropped · {} queued",
                                    t.shown, t.dropped, v.frames_queued
                                ),
                                s => format!(
                                    "{} shown · {} dropped · {s} skipped (late) · {} queued",
                                    t.shown, t.dropped, v.frames_queued
                                ),
                            },
                            t.dropped + v.frames_skipped > t.shown / 100,
                        );
                        let avg = t.late_us_sum.checked_div(t.shown).unwrap_or(0) / 1000;
                        line("VIDEO", "Lateness", format!("{avg} ms average"), avg > 20);
                    }
                    None => line(
                        "VIDEO",
                        "Frames",
                        format!("{} decoded", v.frames_decoded),
                        false,
                    ),
                }
            }
            None => line("VIDEO", "Video", "None".into(), false),
        }

        if let Some(d) = &disp {
            let tv = d.tv_name.clone().unwrap_or_else(|| "Unknown".into());
            line(
                "DISPLAY",
                "Output",
                format!("{} · {tv}", d.connector),
                false,
            );
            line("DISPLAY", "Mode", d.mode.label(), false);
            if !p.display_note.is_empty() {
                line("DISPLAY", "Rate match", p.display_note.clone(), false);
            }
            let vrr = match (self.vrr_on, d.tv_vrr, d.vrr_capable) {
                (true, Some((lo, hi)), _) => format!("On · {lo:.0}–{hi:.0} Hz"),
                (true, None, _) => "On".into(),
                (false, Some((lo, hi)), true) => format!("Off · {lo:.0}–{hi:.0} Hz available"),
                (false, Some(_), false) => "Off · not supported by the GPU driver".into(),
                (false, None, _) => "Off · not supported by the TV".into(),
            };
            line("DISPLAY", "VRR", vrr, false);
            let signal = if p.signal_note.is_empty() {
                "SDR · 8-bit RGB".to_string()
            } else {
                p.signal_note.clone()
            };
            line("DISPLAY", "Signal", signal, false);
            let tv_hdr = match (d.hdr_pq, d.hdr_hlg) {
                (true, true) => "HDR10 · HLG",
                (true, false) => "HDR10",
                (false, true) => "HLG",
                _ => "None",
            };
            line("DISPLAY", "TV HDR", tv_hdr.into(), false);
        } else {
            line("DISPLAY", "Output", "None".into(), false);
        }

        match &st.audio {
            Some(a) => {
                let mut t = vec![codec_name(&a.codec)];
                if !a.profile.is_empty() && !codec_name(&a.codec).contains(&a.profile) {
                    t.push(a.profile.clone());
                }
                t.push(if a.layout.is_empty() {
                    format!("{} ch", a.channels)
                } else {
                    a.layout.clone()
                });
                t.push(tvos_settings::labels::rate(a.sample_rate));
                if let Some(k) = a.bitrate_kbps {
                    t.push(kbps_text(k));
                }
                if let Some(which) = self.audio_track_summary() {
                    line("AUDIO", "Language", which, false);
                }
                line("AUDIO", "Track", t.join(" · "), false);
                let out = self.audio.as_ref().and_then(|s| {
                    s.outputs
                        .iter()
                        .find(|o| o.pcm.is_some() && o.pcm == a.device)
                });
                match (&a.device, out) {
                    (Some(dev), Some(o)) => {
                        let name = self.store.get().audio_name(&o.id, &o.name);
                        line(
                            "AUDIO",
                            "Device",
                            format!(
                                "{name} · {} · {dev}",
                                tvos_settings::labels::output_kind(o.kind)
                            ),
                            false,
                        )
                    }
                    (Some(dev), None) => line("AUDIO", "Device", dev.clone(), false),
                    (None, _) => line("AUDIO", "Device", "None".into(), true),
                }
                let passing = a.output_format.starts_with("IEC 61937");
                if passing {
                    line(
                        "AUDIO",
                        "Decoding",
                        format!(
                            "None: sent as is, {} · {} ch · {}",
                            a.output_format,
                            a.output_channels,
                            tvos_settings::labels::rate(a.output_rate)
                        ),
                        false,
                    );
                } else {
                    let mut dec = format!(
                        "Software → PCM {} · {} ch · {}",
                        a.output_format,
                        a.output_channels,
                        tvos_settings::labels::rate(a.output_rate)
                    );
                    if a.output_channels < a.channels {
                        dec.push_str(&format!(" · downmix from {} ch", a.channels));
                    }
                    line("AUDIO", "Decoding", dec, false);
                }
                let pass = match (passthrough_format(&a.codec, &a.profile), out) {
                    (None, _) => "n/a",
                    _ if passing => "Yes: the device decodes it",
                    (Some(_), None) => "No",
                    (Some(f), Some(o)) if o.passthrough.iter().any(|x| x == f) => "Starting",
                    (Some(f), Some(o)) if o.supported_passthrough.iter().any(|x| x == f) => {
                        "Off in device settings"
                    }
                    (Some(_), Some(_)) => "Not supported by the device",
                };
                line("AUDIO", "Passthrough", pass.into(), false);
                if a.device.is_some() {
                    line(
                        "AUDIO",
                        "Buffer",
                        format!("{} ms", a.device_delay_ms),
                        false,
                    );
                    line("AUDIO", "Lip-sync", format!("{} ms", a.lipsync_ms), false);
                }
            }
            None => line("AUDIO", "Track", "None".into(), false),
        }

        line(
            "PLAYBACK",
            "Clock",
            if st.clock == "sound" {
                "Audio"
            } else {
                "System"
            }
            .into(),
            false,
        );
        let source = p
            .info
            .as_ref()
            .map(|i| i.uri.trim_start_matches("file://").to_string())
            .unwrap_or_default();
        if !source.is_empty() {
            line("PLAYBACK", "Source", source, false);
        }
        let mut c = st.container.clone();
        if let Some(k) = st.bitrate_kbps {
            c.push_str(&format!(" · {}", kbps_text(k)));
        }
        line("PLAYBACK", "Container", c, false);
        if let Some(subs) = self.subtitle_summary() {
            line("PLAYBACK", "Subtitles", subs, false);
        }
        out
    }
}
