use super::*;

/// What the player screen says about what plays.
#[derive(Debug, Clone)]
pub(super) struct NowPlaying {
    pub(super) title: String,
    pub(super) subtitle: String,
}

#[derive(Debug, Default)]
pub(super) struct PlayerView {
    pub(super) now: Option<NowPlaying>,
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
    pub(super) connected: bool,
    /// Tracks in use (`Track::index`): audio, subtitles.
    pub(super) tracks: (Option<usize>, Option<usize>),
    /// The signal frames are made for (sent to the player with the size).
    pub(super) signal: DynamicRange,
    /// The display refused this title's frames on a plane: why.
    pub(super) plane_refused: String,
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
    if k >= 1000 { format!("{:.1} Mb/s", k as f64 / 1000.0) } else { format!("{k} kb/s") }
}

impl Shell {
    pub(super) fn show_controls(&mut self) {
        self.player.controls_until = Some(Instant::now() + Duration::from_secs(4));
    }

    /// Everything that plays goes through here: one player, one screen.
    pub(super) fn start_playback(&mut self, uri: String, now: NowPlaying) {
        if !self.player.connected && !self.try_player() {
            self.toast("The player service isn't running", 2);
            return;
        }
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
        // Frames are made at the screen's size, SDR until an HDR video opens.
        self.send_output();
        self.services.player(PlayerCommand::Open { uri });
        self.revert_mode_at = None;
        self.nav.open_player();
        self.show_controls();
    }

    /// Tell the player the screen its frames are for: size, signal, and
    /// whether GPU frames can go on a display plane as they are.
    fn send_output(&self) {
        if let Some(d) = self.display() {
            self.services.player(PlayerCommand::Output {
                width: d.mode.width,
                height: d.mode.height,
                signal: self.player.signal,
                planes: d.video_planes,
            });
        }
    }

    /// The display refused a frame on its video plane (the host stopped
    /// offering planes for this title): the player converts frames again.
    pub fn video_planes_refused(&mut self, why: String) {
        log::warn!("video: the display refused the video plane: {why}; frames converted by the CPU");
        self.player.plane_refused = why;
        self.send_output();
    }

    /// The player connection is lazy; treat "never tried" as available.
    pub(super) fn try_player(&self) -> bool {
        tvos_ipc::socket_path("player").exists()
    }

    pub(super) fn stop_playback(&mut self) {
        self.services.player(PlayerCommand::Stop);
        self.host.video(None);
        self.player.video = false;
        self.player.state = None;
        self.player.info = None;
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
            let linger = self.display_policy.as_ref().map(|p| p.refresh_matching.linger_secs).unwrap_or(8);
            self.revert_mode_at = Some(Instant::now() + Duration::from_secs(linger as u64));
        }
    }

    pub(super) fn player_event(&mut self, ev: PlayerEvent) {
        match ev {
            PlayerEvent::HdmiStatus { request_id, status } => self.hdmi_status(request_id, status),
            PlayerEvent::HdmiVideo { request_id, path } => self.hdmi_video(request_id, &path),
            PlayerEvent::Video { path, .. } => {
                if self.nav.screen == Screen::Player {
                    self.host.video(Some(&path));
                    self.player.video = true;
                }
            }
            PlayerEvent::Notice { message } => self.toast(message, 1),
            PlayerEvent::Stats { stats } => self.player.stats = Some(stats),
            PlayerEvent::Opened { info } => {
                // Only for the title being opened: one the user already
                // left (Back or Home while it opened) must not switch the
                // TV's refresh rate or HDR under the menus, nor play.
                if self.player.state != Some(PlaybackState::Opening) || self.nav.screen != Screen::Player {
                    log::info!("player: {} opened after it was left; ignored", info.uri);
                    return;
                }
                if info.width > 0 {
                    // The content's frame rate and HDR decide the output;
                    // both change together, so the TV resyncs once. Frames
                    // are made for the signal it gets.
                    let mode = self.choose_playback_mode(&info);
                    let hdr = self.choose_hdr(&info);
                    self.display_changed();
                    let (m, h) = self.host.switch_output(mode, hdr.map(|(e, m, _)| (e, m)));
                    if let Some(mode) = mode {
                        self.mode_switched(&info, mode, m);
                    }
                    self.player.signal = self.hdr_switched(&info, hdr.map(|(_, _, name)| name), h);
                    self.send_output();
                }
                self.player.info = Some(info);
                // Start only after the mode switch: TVs blank while they resync.
                self.services.player(PlayerCommand::Play);
            }
            PlayerEvent::State { state } => {
                self.player.state = Some(state);
                if state == PlaybackState::Ended && self.nav.screen == Screen::Player {
                    self.stop_playback();
                }
            }
            PlayerEvent::Position { position_ms } => self.player.position_ms = position_ms,
            PlayerEvent::Frame => {}
            PlayerEvent::Tracks { audio, subtitle } => self.player.tracks = (audio, subtitle),
            PlayerEvent::Error { message } => {
                self.toast(message, 2);
                if self.nav.screen == Screen::Player {
                    self.stop_playback();
                }
            }
        }
    }

    /// The HDR signal for this video (and its name): HDR10 or HLG as the
    /// video is, if HDR is Auto and the TV and the GPU can take it. None:
    /// SDR, and the player tone-maps HDR video.
    pub(super) fn choose_hdr(
        &mut self,
        info: &MediaInfo,
    ) -> Option<(tvos_display::hdr::Eotf, tvos_display::hdr::Mastering, &'static str)> {
        use tvos_display::hdr::{Eotf, Mastering};
        let eotf = match info.dynamic_range {
            DynamicRange::Sdr => return None,
            DynamicRange::Hdr10 => Eotf::Pq,
            DynamicRange::Hlg => Eotf::Hlg,
        };
        let tone = self.store.get().tone_mapping.label();
        let sdr = |why: String, note: &mut String| {
            log::info!("display: HDR video shown in SDR ({why}), tone-mapped: {tone}");
            *note = format!("SDR · 8-bit RGB · HDR video tone-mapped: {why}");
            None
        };
        if self.store.get().hdr == HdrMode::Off {
            return sdr("HDR is Off".into(), &mut self.player.signal_note);
        }
        if let Some(why) = self.hdr_unavailable() {
            return sdr(why, &mut self.player.signal_note);
        }
        let d = self.display()?;
        let (takes, name) = match eotf {
            Eotf::Pq => (d.hdr_pq, "HDR10"),
            Eotf::Hlg => (d.hdr_hlg, "HLG"),
        };
        if !takes {
            return sdr(format!("the TV doesn't accept {name}"), &mut self.player.signal_note);
        }
        let m = info.mastering.unwrap_or_default();
        let mastering = Mastering {
            primaries: m.primaries,
            white: m.white,
            max_nits: m.max_nits,
            min_nits: m.min_nits,
            max_cll: m.max_cll,
            max_fall: m.max_fall,
        };
        Some((eotf, mastering, name))
    }

    /// How switching to the HDR signal `name` went (None: none was asked
    /// for): the signal frames are made for.
    fn hdr_switched(&mut self, info: &MediaInfo, name: Option<&str>, r: Result<(), String>) -> DynamicRange {
        let Some(name) = name else { return DynamicRange::Sdr };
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
                self.player.signal_note = format!("SDR · 8-bit RGB · HDR video tone-mapped: switching to {name} failed: {e}");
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

    /// The mode for this video's frame rate, if the output should switch to
    /// one (VRR and staying put are done here; notes say what happened).
    pub(super) fn choose_playback_mode(&mut self, info: &MediaInfo) -> Option<tvos_display::Mode> {
        let (Some(policy), Some(disp)) = (&self.display_policy, self.display()) else {
            log::info!("player: {:.3} fps content; no display owned, no mode switch", info.frame_rate());
            self.player.display_note = "None".into();
            return None;
        };
        let setting = self.store.get().match_frame_rate;
        let fps = info.frame_rate();
        use tvos_display::modes::PlaybackOutput;
        match tvos_display::modes::choose_playback_output(policy, setting, &disp.offered, disp.mode, disp.vrr(), fps) {
            PlaybackOutput::Mode(mode) => return Some(mode),
            PlaybackOutput::Vrr { refresh, repeat } => match self.set_vrr(true) {
                Ok(()) => {
                    log::info!(
                        "display: seamless: {fps:.3} fps content at {refresh:.3} Hz with VRR (each frame x{repeat}), mode stays {}",
                        disp.mode.label()
                    );
                    self.vrr_on = true;
                    self.player.display_note = format!("VRR · {refresh:.3} Hz · each frame ×{repeat}");
                }
                Err(e) => {
                    log::warn!("display: VRR failed, staying at {}: {e}", disp.mode.label());
                    self.player.display_note = format!("VRR failed: {e}");
                }
            },
            PlaybackOutput::Stay => {
                let why = match (setting, disp.tv_vrr, disp.vrr_capable) {
                    (tvos_settings::FrameRateMatching::SeamlessOnly, None, _) => " (seamless: the TV declares no VRR range)",
                    (tvos_settings::FrameRateMatching::SeamlessOnly, Some(_), false) => {
                        " (seamless: the GPU driver can't do VRR on this output)"
                    }
                    _ => "",
                };
                self.player.display_note = match setting {
                    tvos_settings::FrameRateMatching::Off => "None (setting Off)".into(),
                    _ => "None".into(),
                };
                log::info!(
                    "display: staying at {} for {fps:.3} fps content (setting: {}){why}",
                    disp.mode.label(),
                    setting.label()
                );
            }
        }
        None
    }

    /// Show the player screen with its information panel for a title
    /// that isn't playing (headless renders).
    pub fn show_player_panel(&mut self, title: &str, subtitle: &str, info: MediaInfo, stats: PlaybackStats, display_note: &str) {
        self.player.now = Some(NowPlaying { title: title.into(), subtitle: subtitle.into() });
        self.player.state = Some(PlaybackState::Playing);
        self.player.position_ms = stats.position_ms;
        self.player.info = Some(info);
        self.player.display_note = display_note.into();
        self.player.stats = Some(stats);
        self.nav.open_player();
        self.nav.player_info = true;
        self.sync();
    }

    /// The information panel's lines: values only.
    pub(super) fn player_info_lines(&self) -> Vec<InfoLine> {
        let mut out = Vec::new();
        let mut line = |header: &'static str, label: &'static str, value: String, warn: bool| {
            out.push(InfoLine { header, label, value, warn });
        };
        let p = &self.player;
        let Some(st) = &p.stats else {
            line("PLAYBACK", "Status", "Waiting for the player".into(), false);
            return out;
        };
        let disp = self.display();

        match &st.video {
            Some(v) => {
                let codec = if v.profile.is_empty() { codec_name(&v.codec) } else { format!("{} · {}", codec_name(&v.codec), v.profile) };
                line("VIDEO", "Codec", codec, false);
                line("VIDEO", "Picture", format!("{} × {} · {:.3} fps", v.width, v.height, v.frame_rate).replace(".000 fps", " fps"), false);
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
                        format!("{} on a display plane, to {} × {} by the display (no copy)", v.frame_format, v.output_width, v.output_height),
                        false,
                    );
                } else {
                    let to = if self.hdr_on { "XRGB2101010" } else { "BGRX" };
                    let why = if !self.player.plane_refused.is_empty() {
                        format!(" · the display refused its plane: {}", self.player.plane_refused)
                    } else if !v.plane_note.is_empty() {
                        format!(" · {}", v.plane_note)
                    } else {
                        String::new()
                    };
                    line("VIDEO", "Conversion", format!("{} → {to} {} × {} (CPU{why})", v.frame_format, v.output_width, v.output_height), false);
                }
                if !v.tone_mapping.is_empty() {
                    line("VIDEO", "HDR", format!("Tone-mapped to SDR · {}", v.tone_mapping), false);
                }
                match self.host.video_totals() {
                    Some(t) => {
                        line(
                            "VIDEO",
                            "Frames",
                            match v.frames_skipped {
                                0 => format!("{} shown · {} dropped · {} queued", t.shown, t.dropped, v.frames_queued),
                                s => format!("{} shown · {} dropped · {s} skipped (late) · {} queued", t.shown, t.dropped, v.frames_queued),
                            },
                            t.dropped + v.frames_skipped > t.shown / 100,
                        );
                        let avg = t.late_us_sum.checked_div(t.shown).unwrap_or(0) / 1000;
                        line("VIDEO", "Lateness", format!("{avg} ms average"), avg > 20);
                    }
                    None => line("VIDEO", "Frames", format!("{} decoded", v.frames_decoded), false),
                }
            }
            None => line("VIDEO", "Video", "None".into(), false),
        }

        if let Some(d) = &disp {
            let tv = d.tv_name.clone().unwrap_or_else(|| "Unknown".into());
            line("DISPLAY", "Output", format!("{} · {tv}", d.connector), false);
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
            let signal = if p.signal_note.is_empty() { "SDR · 8-bit RGB".to_string() } else { p.signal_note.clone() };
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
                t.push(if a.layout.is_empty() { format!("{} ch", a.channels) } else { a.layout.clone() });
                t.push(crate::labels::rate(a.sample_rate));
                if let Some(k) = a.bitrate_kbps {
                    t.push(kbps_text(k));
                }
                if let Some(which) = self.audio_track_summary() {
                    line("AUDIO", "Language", which, false);
                }
                line("AUDIO", "Track", t.join(" · "), false);
                let out = self.audio.as_ref().and_then(|s| s.outputs.iter().find(|o| o.pcm.is_some() && o.pcm == a.device));
                match (&a.device, out) {
                    (Some(dev), Some(o)) => {
                        let name = self.store.get().audio_name(&o.id, &o.name);
                        line("AUDIO", "Device", format!("{name} · {} · {dev}", crate::labels::output_kind(o.kind)), false)
                    }
                    (Some(dev), None) => line("AUDIO", "Device", dev.clone(), false),
                    (None, _) => line("AUDIO", "Device", "None".into(), true),
                }
                let passing = a.output_format.starts_with("IEC 61937");
                if passing {
                    line(
                        "AUDIO",
                        "Decoding",
                        format!("None: sent as is, {} · {} ch · {}", a.output_format, a.output_channels, crate::labels::rate(a.output_rate)),
                        false,
                    );
                } else {
                    let mut dec = format!("Software → PCM {} · {} ch · {}", a.output_format, a.output_channels, crate::labels::rate(a.output_rate));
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
                    (Some(f), Some(o)) if o.supported_passthrough.iter().any(|x| x == f) => "Off in device settings",
                    (Some(_), Some(_)) => "Not supported by the device",
                };
                line("AUDIO", "Passthrough", pass.into(), false);
                if a.device.is_some() {
                    line("AUDIO", "Buffer", format!("{} ms", a.device_delay_ms), false);
                    line("AUDIO", "Lip-sync", format!("{} ms", a.lipsync_ms), false);
                }
            }
            None => line("AUDIO", "Track", "None".into(), false),
        }

        line("PLAYBACK", "Clock", if st.clock == "sound" { "Audio" } else { "System" }.into(), false);
        let source = p.info.as_ref().map(|i| i.uri.trim_start_matches("file://").to_string()).unwrap_or_default();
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
