//! Mode policy: which display mode to use, decided from the policy file, the
//! user's settings and what the TV offers. Pure functions, no KMS here.

use matte_policy::DisplayPolicy;
use matte_settings::FrameRateMatching;

/// A display mode as the policy sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    /// Exact refresh in Hz, computed from the pixel clock (59.94, not 60).
    pub refresh: f64,
}

impl Mode {
    pub fn new(width: u32, height: u32, refresh: f64) -> Self {
        Self {
            width,
            height,
            refresh,
        }
    }

    /// Human label, e.g. "2160p 59.94 Hz".
    pub fn label(&self) -> String {
        format!("{} {}", self.size_label(), self.rate_label())
    }

    /// Refresh rate alone, exact: "59.94 Hz", "60 Hz".
    pub fn rate_label(&self) -> String {
        let r = if (self.refresh - self.refresh.round()).abs() < 0.005 {
            format!("{}", self.refresh.round() as u32)
        } else {
            format!("{:.3}", self.refresh)
                .trim_end_matches('0')
                .to_string()
        };
        format!("{r} Hz")
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Resolution alone: "1080p" for 16:9 modes, "1920 × 1200" otherwise.
    pub fn size_label(&self) -> String {
        if self.width * 9 == self.height * 16 {
            format!("{}p", self.height)
        } else {
            format!("{} × {}", self.width, self.height)
        }
    }

    fn same_rate(&self, hz: f64) -> bool {
        (self.refresh - hz).abs() < 0.005
    }
}

/// Mode for the UI at boot, as the policy decides it on its own ("Auto").
///
/// A matching `native_ui` entry wins first. Otherwise keep an accepted
/// firmware mode if requested, then try the UI list in order.
pub fn choose_auto_ui_mode(
    policy: &DisplayPolicy,
    offered: &[Mode],
    current: Option<Mode>,
    native: Option<(u32, u32)>,
) -> Option<Mode> {
    if let Some(panel) = native_ui_mode(policy, offered, native) {
        return Some(panel);
    }
    if policy.keep_firmware_mode {
        if let Some(cur) = current {
            if policy.accepts_ui(cur.width, cur.height, cur.refresh) {
                return Some(cur);
            }
        }
    }
    first_offered(&policy.ui, offered)
}

/// A monitor may accept input larger than its panel. Only trust the
/// preferred size when it also offers a rate listed for native use.
pub fn native_ui_mode(
    policy: &DisplayPolicy,
    offered: &[Mode],
    native: Option<(u32, u32)>,
) -> Option<Mode> {
    let size = native?;
    first_offered(
        policy
            .native_ui
            .iter()
            .filter(|m| (m.width, m.height) == size),
        offered,
    )
}

fn first_offered<'a>(
    modes: impl IntoIterator<Item = &'a matte_policy::ModeSpec>,
    offered: &[Mode],
) -> Option<Mode> {
    let tol = matte_policy::UI_REFRESH_TOLERANCE_HZ;
    modes.into_iter().find_map(|want| {
        let candidates = offered
            .iter()
            .filter(|m| m.width == want.width && m.height == want.height);
        // Closest refresh within tolerance.
        candidates
            .filter(|m| (m.refresh - want.refresh).abs() < tol)
            .min_by(|a, b| {
                (a.refresh - want.refresh)
                    .abs()
                    .total_cmp(&(b.refresh - want.refresh).abs())
            })
            .copied()
    })
}

/// The output's own mode, for an output the policy accepts none of the
/// modes of (a laptop's 1366x768 or 1920x1200 panel, with no TV plugged
/// in): its largest resolution, which a panel's native one is, at the
/// rate closest to 60 Hz. The UI is scaled to fit it.
pub fn native_mode(offered: &[Mode]) -> Option<Mode> {
    let size = *resolutions(offered).first()?;
    closest_rate(offered, size, 60.0)
}

/// Auto: the policy's choice ([`choose_auto_ui_mode`]), or the output's
/// own mode ([`native_mode`]) when the policy accepts none of its modes.
pub fn auto_or_native(
    policy: &DisplayPolicy,
    offered: &[Mode],
    current: Option<Mode>,
) -> Option<Mode> {
    choose_auto_ui_mode(policy, offered, current, None).or_else(|| native_mode(offered))
}

/// Mode for the UI: the automatic choice, or the user's resolution and
/// refresh rate if the TV still offers them. Any mode the TV offers may be
/// picked (the policy only decides Auto). A saved resolution the TV doesn't
/// offer (another TV was plugged in) falls back to Auto's; a saved rate the
/// TV doesn't offer at the resolution falls back to the rate closest to
/// Auto's.
pub fn choose_ui_mode(
    policy: &DisplayPolicy,
    offered: &[Mode],
    current: Option<Mode>,
    preferred_size: Option<(u32, u32)>,
    preferred_hz: Option<f64>,
) -> Option<Mode> {
    let auto = auto_or_native(policy, offered, current)?;
    apply_preferences(offered, auto, preferred_size, preferred_hz)
}

pub(crate) fn apply_preferences(
    offered: &[Mode],
    auto: Mode,
    preferred_size: Option<(u32, u32)>,
    preferred_hz: Option<f64>,
) -> Option<Mode> {
    let size = preferred_size
        .filter(|&s| offered.iter().any(|m| m.size() == s))
        .unwrap_or(auto.size());
    let base = if size == auto.size() {
        auto
    } else {
        closest_rate(offered, size, auto.refresh)?
    };
    Some(
        preferred_hz
            .and_then(|hz| find_refresh(&rates_at(offered, size), hz))
            .unwrap_or(base),
    )
}

/// Resolutions the TV offers, largest first.
pub fn resolutions(offered: &[Mode]) -> Vec<(u32, u32)> {
    let mut v: Vec<(u32, u32)> = offered.iter().map(|m| m.size()).collect();
    v.sort_by_key(|&(w, h)| std::cmp::Reverse((w as u64 * h as u64, w)));
    v.dedup();
    v
}

/// Every refresh rate the TV offers at `size`, one mode per rate, slowest
/// first. Nothing is filtered by the policy: these are the user's choices.
pub fn rates_at(offered: &[Mode], size: (u32, u32)) -> Vec<Mode> {
    let mut out: Vec<Mode> = Vec::new();
    for m in offered.iter().filter(|m| m.size() == size) {
        if !out.iter().any(|o| o.same_rate(m.refresh)) {
            out.push(*m);
        }
    }
    out.sort_by(|a, b| a.refresh.total_cmp(&b.refresh));
    out
}

/// The TV's mode at `size` whose rate is closest to `hz` (the faster one
/// on a tie).
pub fn closest_rate(offered: &[Mode], size: (u32, u32), hz: f64) -> Option<Mode> {
    rates_at(offered, size)
        .into_iter()
        .rev()
        .min_by(|a, b| (a.refresh - hz).abs().total_cmp(&(b.refresh - hz).abs()))
}

/// The choice matching a stored refresh rate.
pub fn find_refresh(choices: &[Mode], hz: f64) -> Option<Mode> {
    choices
        .iter()
        .filter(|m| (m.refresh - hz).abs() < 0.005)
        .copied()
        .next()
        .or_else(|| {
            // Generated timings (59.963 for "60") match within the UI tolerance.
            choices
                .iter()
                .filter(|m| (m.refresh - hz).abs() < matte_policy::UI_REFRESH_TOLERANCE_HZ)
                .min_by(|a, b| (a.refresh - hz).abs().total_cmp(&(b.refresh - hz).abs()))
                .copied()
        })
}

/// What the output does for a video.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlaybackOutput {
    /// Keep the current mode and refresh rate.
    Stay,
    /// Mode switch to this refresh rate (the TV blanks for a moment).
    Mode(Mode),
    /// Variable refresh rate: keep the mode, present each frame `repeat`
    /// times, so the TV runs at `refresh` = content rate × `repeat`.
    Vrr { refresh: f64, repeat: u32 },
}

/// The resolution to play a `content` (width, height) video at: the
/// current one, or (resolution matching, issue #95) the smallest
/// `[[playback]]` resolution larger than it that holds the video and that
/// the TV offers, else the largest of them it offers.
pub fn playback_size(
    policy: &DisplayPolicy,
    offered: &[Mode],
    current: Mode,
    content: (u32, u32),
) -> (u32, u32) {
    let here = (current.width, current.height);
    if !policy.resolution_matching.enabled
        || (content.0 <= current.width && content.1 <= current.height)
    {
        return here;
    }
    let mut larger: Vec<(u32, u32)> = policy
        .playback
        .iter()
        .map(|p| (p.width, p.height))
        .filter(|&(w, h)| w >= current.width && h >= current.height && (w, h) != here)
        .filter(|&(w, h)| offered.iter().any(|m| m.width == w && m.height == h))
        .collect();
    larger.sort_by_key(|&(w, h)| w as u64 * h as u64);
    larger.dedup();
    larger
        .iter()
        .copied()
        .find(|&(w, h)| w >= content.0 && h >= content.1)
        .or_else(|| larger.last().copied())
        .unwrap_or(here)
}

/// Decide the output for a video from the setting, the policy, what the TV
/// offers and its usable VRR range (TV declares one AND the driver reports
/// vrr_capable), given as (min, max) Hz. A video larger than the current
/// mode may also change the resolution ([`playback_size`]).
pub fn choose_playback_output(
    policy: &DisplayPolicy,
    setting: FrameRateMatching,
    offered: &[Mode],
    current: Mode,
    vrr: Option<(f64, f64)>,
    content_rate: f64,
    content_size: (u32, u32),
) -> PlaybackOutput {
    // Off and Seamless only never blank the TV: no other resolution either.
    let switches = !matches!(
        setting,
        FrameRateMatching::Off | FrameRateMatching::SeamlessOnly
    );
    let size = playback_size(policy, offered, current, content_size);
    if switches && size != (current.width, current.height) {
        // A larger resolution: at the rate refresh matching picks there,
        // else at the current rate, else its highest up to the current.
        let at = Mode::new(size.0, size.1, current.refresh);
        let matched = choose_playback_mode(policy, setting, offered, at, content_rate);
        let same_rate = || {
            offered
                .iter()
                .find(|m| m.width == size.0 && m.height == size.1 && m.same_rate(current.refresh))
                .copied()
        };
        let below = || {
            offered
                .iter()
                .filter(|m| {
                    m.width == size.0 && m.height == size.1 && m.refresh <= current.refresh + 0.01
                })
                .max_by(|a, b| a.refresh.total_cmp(&b.refresh))
                .copied()
        };
        if let Some(m) = matched.or_else(same_rate).or_else(below) {
            return PlaybackOutput::Mode(m);
        }
    }
    if setting != FrameRateMatching::SeamlessOnly {
        return choose_playback_mode(policy, setting, offered, current, content_rate)
            .map_or(PlaybackOutput::Stay, PlaybackOutput::Mode);
    }
    let Some((min, max)) = vrr.filter(|_| policy.refresh_matching.vrr) else {
        return PlaybackOutput::Stay;
    };
    if content_rate <= 0.0 {
        return PlaybackOutput::Stay;
    }
    // Already an even cadence (60 Hz for 30 fps, 50 for 25): nothing to do.
    let tol = policy.refresh_matching.tolerance_hz;
    let k = (current.refresh / content_rate).round();
    if k >= 1.0 && (current.refresh - k * content_rate).abs() <= tol * k {
        return PlaybackOutput::Stay;
    }
    // Lowest multiple inside the VRR range: 24 fps on a 48-120 Hz TV is
    // shown at 48 Hz, each frame twice (low framerate compensation).
    (1..=6)
        .map(|k| (k, content_rate * k as f64))
        .find(|&(_, hz)| hz >= min - tol && hz <= max + tol)
        .map_or(PlaybackOutput::Stay, |(k, hz)| PlaybackOutput::Vrr {
            refresh: hz,
            repeat: k,
        })
}

/// Mode to play content at, or `None` to stay in the current mode.
///
/// Keeps the current resolution and looks for a refresh that equals the
/// content rate (exact match first, then integer multiples if allowed).
pub fn choose_playback_mode(
    policy: &DisplayPolicy,
    setting: FrameRateMatching,
    offered: &[Mode],
    current: Mode,
    content_rate: f64,
) -> Option<Mode> {
    match setting {
        // Seamless matching never switches modes (see choose_playback_output).
        FrameRateMatching::Off | FrameRateMatching::SeamlessOnly => return None,
        _ => {}
    }
    let allowed = |m: &Mode| {
        policy.playback.iter().any(|p| {
            p.width == m.width && p.height == m.height && p.refresh.iter().any(|&r| m.same_rate(r))
        })
    };
    let tol = policy.refresh_matching.tolerance_hz;
    let candidates: Vec<&Mode> = offered
        .iter()
        .filter(|m| m.width == current.width && m.height == current.height && allowed(m))
        .collect();

    let exact = candidates
        .iter()
        .find(|m| (m.refresh - content_rate).abs() <= tol);
    let best = exact.or_else(|| {
        if !policy.refresh_matching.allow_multiples {
            return None;
        }
        // Lowest multiple first: 50 Hz for 25 fps beats 100 Hz.
        (2..=4).find_map(|k| {
            let target = content_rate * k as f64;
            candidates
                .iter()
                .find(|m| (m.refresh - target).abs() <= tol * k as f64)
        })
    })?;
    let best = **best;
    // Already there: don't touch the display.
    if best.same_rate(current.refresh) {
        return None;
    }
    Some(best)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn policy() -> DisplayPolicy {
        DisplayPolicy::load_from(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../policy/display-modes.toml"),
        )
        .unwrap()
    }

    fn tv() -> Vec<Mode> {
        let mut v = vec![];
        for (w, h) in [(3840, 2160), (1920, 1080)] {
            for r in [23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0] {
                v.push(Mode::new(w, h, r));
            }
        }
        v.push(Mode::new(1024, 768, 60.0));
        v
    }

    #[test]
    fn native_panel_and_manual_override() {
        let p = policy();
        let panel = Mode::new(2560, 1440, 59.9986);
        let uhd = Mode::new(3840, 2160, 60.0);
        let fast = Mode::new(2560, 1440, 120.0);
        let offered = [uhd, panel, fast];
        let auto = choose_auto_ui_mode(&p, &offered, Some(uhd), Some(panel.size())).unwrap();
        assert_eq!(auto, panel);
        assert_eq!(
            apply_preferences(&offered, auto, None, Some(120.0)),
            Some(fast)
        );
        assert_eq!(
            apply_preferences(&offered, auto, Some(uhd.size()), None),
            Some(uhd)
        );
        assert_eq!(choose_auto_ui_mode(&p, &offered, None, None), Some(uhd));
        assert_eq!(native_ui_mode(&p, &offered, Some(uhd.size())), None);
        assert_eq!(native_ui_mode(&p, &[uhd, fast], Some(panel.size())), None);
    }

    #[test]
    fn keeps_acceptable_firmware_mode() {
        let cur = Mode::new(1920, 1080, 60.0);
        assert_eq!(
            choose_ui_mode(&policy(), &tv(), Some(cur), None, None),
            Some(cur)
        );
    }

    #[test]
    fn replaces_unacceptable_firmware_mode() {
        let cur = Mode::new(1024, 768, 60.0);
        assert_eq!(
            choose_ui_mode(&policy(), &tv(), Some(cur), None, None),
            Some(Mode::new(3840, 2160, 60.0))
        );
    }

    #[test]
    fn every_rate_the_tv_offers_is_a_choice() {
        // 75 and 120 Hz aren't in the policy; they're still the TV's.
        let offered = vec![
            Mode::new(1920, 1080, 60.0),
            Mode::new(1920, 1080, 50.0),
            Mode::new(1920, 1080, 120.0),
            Mode::new(1920, 1080, 24.0),
            Mode::new(1920, 1080, 75.0),
            Mode::new(1920, 1080, 60.0),
            Mode::new(3840, 2160, 30.0),
        ];
        let rates: Vec<f64> = rates_at(&offered, (1920, 1080))
            .iter()
            .map(|m| m.refresh)
            .collect();
        assert_eq!(rates, vec![24.0, 50.0, 60.0, 75.0, 120.0]);
        assert_eq!(resolutions(&offered), vec![(3840, 2160), (1920, 1080)]);
    }

    #[test]
    fn preferred_resolution_and_rate() {
        let mut offered = tv();
        offered.push(Mode::new(1920, 1080, 120.0));
        // Any offered mode, even one the policy doesn't list.
        assert_eq!(
            choose_ui_mode(&policy(), &offered, None, Some((1024, 768)), None),
            Some(Mode::new(1024, 768, 60.0))
        );
        assert_eq!(
            choose_ui_mode(&policy(), &offered, None, Some((1920, 1080)), Some(120.0)),
            Some(Mode::new(1920, 1080, 120.0))
        );
        // A resolution the TV lacks falls back to Auto's, keeping the rate if offered.
        assert_eq!(
            choose_ui_mode(&policy(), &offered, None, Some((2560, 1440)), Some(50.0)),
            Some(Mode::new(3840, 2160, 50.0))
        );
    }

    #[test]
    fn preferred_refresh_wins_over_auto_and_firmware() {
        let cur = Mode::new(1920, 1080, 60.0);
        assert_eq!(
            choose_ui_mode(&policy(), &tv(), Some(cur), None, Some(50.0)),
            Some(Mode::new(1920, 1080, 50.0))
        );
        // 59.94 is not 60.
        assert_eq!(
            choose_ui_mode(&policy(), &tv(), Some(cur), None, Some(59.94)),
            Some(Mode::new(1920, 1080, 59.94))
        );
    }

    #[test]
    fn preferred_refresh_the_tv_lacks_falls_back_to_auto() {
        let offered = vec![Mode::new(1920, 1080, 60.0)];
        assert_eq!(
            choose_ui_mode(&policy(), &offered, None, None, Some(50.0)),
            Some(Mode::new(1920, 1080, 60.0))
        );
    }

    #[test]
    fn generated_timings_match_stored_rate() {
        let offered = vec![Mode::new(1920, 1080, 59.963), Mode::new(1920, 1080, 50.0)];
        assert_eq!(
            choose_ui_mode(&policy(), &offered, None, None, Some(60.0)),
            Some(Mode::new(1920, 1080, 59.963))
        );
    }

    #[test]
    fn a_film_larger_than_the_ui_plays_at_its_resolution() {
        let p = policy();
        let ui = Mode::new(1920, 1080, 60.0);
        // 2160p (scope too) at 23.976: the TV's 2160p at the film's rate.
        for size in [(3840, 2160), (3840, 1600)] {
            assert_eq!(
                choose_playback_output(
                    &p,
                    FrameRateMatching::Always,
                    &tv(),
                    ui,
                    None,
                    24000.0 / 1001.0,
                    size
                ),
                PlaybackOutput::Mode(Mode::new(3840, 2160, 23.976))
            );
        }
        // Matching Off or Seamless only: the TV never blanks, no switch.
        for setting in [FrameRateMatching::Off, FrameRateMatching::SeamlessOnly] {
            assert_eq!(
                choose_playback_output(&p, setting, &tv(), ui, None, 24.0, (3840, 2160)),
                PlaybackOutput::Stay
            );
        }
        // A TV with 2160p at 24 and 30 Hz only, 50 fps content: no rate
        // match there, so the highest up to the UI's (30 Hz).
        let old = vec![ui, Mode::new(3840, 2160, 30.0), Mode::new(3840, 2160, 24.0)];
        assert_eq!(
            choose_playback_output(
                &p,
                FrameRateMatching::Always,
                &old,
                ui,
                None,
                50.0,
                (3840, 2160)
            ),
            PlaybackOutput::Mode(Mode::new(3840, 2160, 30.0))
        );
        // Smaller than the UI, or the TV has nothing larger: the UI's size.
        assert_eq!(playback_size(&p, &tv(), ui, (1280, 720)), (1920, 1080));
        assert_eq!(playback_size(&p, &[ui], ui, (3840, 2160)), (1920, 1080));
        let mut off = p.clone();
        off.resolution_matching.enabled = false;
        assert_eq!(playback_size(&off, &tv(), ui, (3840, 2160)), (1920, 1080));
    }

    #[test]
    fn film_matches_exactly_not_24() {
        let cur = Mode::new(3840, 2160, 60.0);
        let m = choose_playback_mode(
            &policy(),
            FrameRateMatching::Always,
            &tv(),
            cur,
            24000.0 / 1001.0,
        );
        assert_eq!(m, Some(Mode::new(3840, 2160, 23.976)));
    }

    #[test]
    fn every_content_rate_is_matched() {
        let cur = Mode::new(1920, 1080, 60.0);
        for (fps, hz) in [
            (25.0, 25.0),
            (30000.0 / 1001.0, 29.97),
            (50.0, 50.0),
            (24.0, 24.0),
        ] {
            assert_eq!(
                choose_playback_mode(&policy(), FrameRateMatching::Always, &tv(), cur, fps),
                Some(Mode::new(1920, 1080, hz)),
                "{fps} fps"
            );
        }
    }

    #[test]
    fn multiples_when_exact_missing() {
        let offered = vec![Mode::new(1920, 1080, 50.0), Mode::new(1920, 1080, 60.0)];
        let cur = Mode::new(1920, 1080, 60.0);
        assert_eq!(
            choose_playback_mode(&policy(), FrameRateMatching::Always, &offered, cur, 25.0),
            Some(Mode::new(1920, 1080, 50.0))
        );
    }

    #[test]
    fn no_switch_when_already_matching_or_off() {
        let cur = Mode::new(1920, 1080, 59.94);
        assert_eq!(
            choose_playback_mode(
                &policy(),
                FrameRateMatching::Always,
                &tv(),
                cur,
                60000.0 / 1001.0
            ),
            None
        );
        assert_eq!(
            choose_playback_mode(&policy(), FrameRateMatching::Off, &tv(), cur, 24.0),
            None
        );
    }

    #[test]
    fn a_panel_no_ui_mode_fits_runs_at_its_own_mode() {
        // A 1366x768 laptop panel: nothing in the policy's `ui` list.
        let panel = vec![
            Mode::new(1366, 768, 60.02),
            Mode::new(1366, 768, 40.0),
            Mode::new(1024, 768, 60.0),
        ];
        assert_eq!(choose_auto_ui_mode(&policy(), &panel, None, None), None);
        assert_eq!(
            choose_ui_mode(&policy(), &panel, None, None, None),
            Some(Mode::new(1366, 768, 60.02))
        );
        // The user's choice still applies there.
        assert_eq!(
            choose_ui_mode(&policy(), &panel, None, Some((1024, 768)), None),
            Some(Mode::new(1024, 768, 60.0))
        );
        // A TV the policy accepts doesn't fall back.
        assert_eq!(
            auto_or_native(&policy(), &tv(), None),
            Some(Mode::new(3840, 2160, 60.0))
        );
        assert_eq!(native_mode(&[]), None);
    }

    #[test]
    fn generated_timings_count_as_60() {
        let offered = vec![Mode::new(1920, 1080, 59.963), Mode::new(1280, 720, 59.855)];
        assert_eq!(
            choose_ui_mode(&policy(), &offered, None, None, None),
            Some(Mode::new(1920, 1080, 59.963))
        );
    }

    #[test]
    fn seamless_uses_vrr_and_never_switches_modes() {
        let cur = Mode::new(1920, 1080, 60.0);
        let film = 24000.0 / 1001.0;
        // 48-120 Hz TV: 24 fps shown at 48 Hz, each frame twice...
        assert_eq!(
            choose_playback_output(
                &policy(),
                FrameRateMatching::SeamlessOnly,
                &tv(),
                cur,
                Some((48.0, 120.0)),
                24.0,
                (1920, 1080)
            ),
            PlaybackOutput::Vrr {
                refresh: 48.0,
                repeat: 2
            }
        );
        // ...but 23.976 x 2 = 47.952 Hz is below the TV's minimum: x3.
        match choose_playback_output(
            &policy(),
            FrameRateMatching::SeamlessOnly,
            &tv(),
            cur,
            Some((48.0, 120.0)),
            film,
            (1920, 1080),
        ) {
            PlaybackOutput::Vrr { refresh, repeat } => {
                assert_eq!(repeat, 3);
                assert!((refresh - 71.928).abs() < 0.001, "{refresh}");
            }
            other => panic!("{other:?}"),
        }
        // A 24-60 Hz range takes it as is.
        assert!(matches!(
            choose_playback_output(
                &policy(),
                FrameRateMatching::SeamlessOnly,
                &tv(),
                cur,
                Some((24.0, 60.0)),
                25.0,
                (1920, 1080)
            ),
            PlaybackOutput::Vrr { repeat: 1, .. }
        ));
        // No VRR: stays, even though the TV offers a 23.976 Hz mode.
        assert_eq!(
            choose_playback_output(
                &policy(),
                FrameRateMatching::SeamlessOnly,
                &tv(),
                cur,
                None,
                film,
                (1920, 1080)
            ),
            PlaybackOutput::Stay
        );
        // Even cadence already (30 fps at 60 Hz): nothing to change.
        assert_eq!(
            choose_playback_output(
                &policy(),
                FrameRateMatching::SeamlessOnly,
                &tv(),
                cur,
                Some((48.0, 120.0)),
                30.0,
                (1920, 1080)
            ),
            PlaybackOutput::Stay
        );
    }

    #[test]
    fn mode_switch_settings_never_use_vrr() {
        let cur = Mode::new(1920, 1080, 60.0);
        let vrr = Some((48.0, 120.0));
        assert_eq!(
            choose_playback_output(
                &policy(),
                FrameRateMatching::Always,
                &tv(),
                cur,
                vrr,
                24.0,
                (1920, 1080)
            ),
            PlaybackOutput::Mode(Mode::new(1920, 1080, 24.0))
        );
        assert_eq!(
            choose_playback_output(
                &policy(),
                FrameRateMatching::Off,
                &tv(),
                cur,
                vrr,
                24.0,
                (1920, 1080)
            ),
            PlaybackOutput::Stay
        );
    }

    #[test]
    fn labels() {
        assert_eq!(Mode::new(3840, 2160, 23.976).label(), "2160p 23.976 Hz");
        assert_eq!(Mode::new(1920, 1080, 60.0).label(), "1080p 60 Hz");
    }
}
