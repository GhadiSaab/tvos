//! The player and live TV.

use super::*;

impl Nav {
    /// Live TV in the player (decision 0034): the channel keys zap, OK and
    /// Guide open the channel list, Left, Right and Info bring the banner
    /// (the controls: what is on, what is next). A channel that can be
    /// paused (`shift`: Some, true while paused or behind live) takes the
    /// play and pause keys, and Left and Right move in what is kept, as for
    /// a file; OK plays or pauses while it isn't live, and seeks while
    /// moving. Up and Down are the player's (Up to its buttons: subtitles,
    /// audio, info), Back still stops. `None`: the player's own keys decide.
    pub(super) fn handle_live(
        &mut self,
        action: Action,
        (channels, on): (usize, usize),
        shift: Option<bool>,
        scrubbing: bool,
    ) -> Option<Vec<Effect>> {
        if let Some(i) = self.live_guide {
            return Some(match action {
                Action::Up | Action::Down | Action::ChannelUp | Action::ChannelDown => {
                    let d = if matches!(action, Action::Up | Action::ChannelUp) {
                        -1
                    } else {
                        1
                    };
                    match step(i, channels, d) {
                        Some(n) => {
                            self.live_guide = Some(n);
                            vec![Effect::Moved]
                        }
                        None => vec![],
                    }
                }
                Action::Ok => {
                    self.live_guide = None;
                    vec![Effect::Tune(i)]
                }
                Action::Back | Action::Guide | Action::Menu => {
                    self.live_guide = None;
                    vec![Effect::HideControls]
                }
                Action::Stop => vec![Effect::StopPlayback],
                _ => vec![],
            });
        }
        let open_guide = |nav: &mut Nav| {
            nav.player_button = None;
            nav.close_player_panel();
            nav.live_guide = Some(on.min(channels.saturating_sub(1)));
            vec![Effect::Moved]
        };
        match action {
            Action::ChannelUp => return Some(vec![Effect::Zap(1)]),
            Action::ChannelDown => return Some(vec![Effect::Zap(-1)]),
            Action::Guide if channels > 0 => return Some(open_guide(self)),
            _ => {}
        }
        if self.player_button.is_some() {
            return None;
        }
        Some(match action {
            Action::Ok | Action::Back if scrubbing => return None,
            Action::Ok if channels > 0 && shift != Some(true) => open_guide(self),
            Action::Ok
            | Action::Left
            | Action::Right
            | Action::PlayPause
            | Action::Play
            | Action::Pause
            | Action::Rewind
            | Action::FastForward
                if shift.is_some() =>
            {
                return None
            }
            Action::Left
            | Action::Right
            | Action::Info
            | Action::PlayPause
            | Action::Play
            | Action::Pause
            | Action::Rewind
            | Action::FastForward => vec![Effect::PlayerControls],
            _ => return None,
        })
    }

    /// The player (decision 0026). Three places: the progress bar (Left
    /// and Right move the playhead, which seeks once they stop, decision
    /// 0030; OK plays or pauses, or seeks now while moving), the buttons (Up from the bar;
    /// Left and Right move, OK opens a panel), and a button's panel (Up and
    /// Down choose or scroll, Left and Right go to the next button's panel,
    /// Back closes it). Play and pause keys work everywhere.
    pub(super) fn handle_player(&mut self, action: Action, c: &Counts) -> Vec<Effect> {
        if let Some(live) = c.live {
            if let Some(effects) = self.handle_live(action, live, c.live_shift, c.scrubbing) {
                return effects;
            }
        }
        match action {
            Action::PlayPause => return vec![Effect::PlayPause],
            Action::Play => return vec![Effect::Play],
            Action::Pause => return vec![Effect::Pause],
            _ => {}
        }
        let neighbour = |b: PlayerButton, d: i32| {
            let i = c.player_buttons.iter().position(|x| *x == b)?;
            step(i, c.player_buttons.len(), d).map(|n| c.player_buttons[n])
        };
        let Some(b) = self.player_button else {
            return match action {
                Action::Up | Action::Menu => {
                    self.player_button = c.player_buttons.first().copied();
                    vec![Effect::PlayerControls]
                }
                Action::Down => vec![Effect::PlayerControls],
                Action::Info if c.player_buttons.contains(&PlayerButton::Info) => {
                    vec![Effect::PlayerPanel(PlayerButton::Info)]
                }
                Action::Tracks if c.player_buttons.contains(&PlayerButton::Subtitles) => {
                    vec![Effect::PlayerPanel(PlayerButton::Subtitles)]
                }
                Action::Ok if c.scrubbing => vec![Effect::ScrubCommit],
                Action::Back if c.scrubbing => vec![Effect::ScrubCancel],
                Action::Back if c.player_controls => vec![Effect::HideControls],
                Action::Back | Action::Stop => vec![Effect::StopPlayback],
                Action::Ok => vec![Effect::PlayPause],
                Action::Left | Action::Rewind => vec![Effect::Seek(-10_000)],
                Action::Right | Action::FastForward => vec![Effect::Seek(30_000)],
                _ => vec![],
            };
        };
        if !self.player_panel {
            return match action {
                Action::Left | Action::Right => {
                    match neighbour(b, if action == Action::Left { -1 } else { 1 }) {
                        Some(n) => {
                            self.player_button = Some(n);
                            vec![Effect::Moved]
                        }
                        None => vec![],
                    }
                }
                Action::Ok => vec![Effect::PlayerPanel(b)],
                Action::Info if c.player_buttons.contains(&PlayerButton::Info) => {
                    vec![Effect::PlayerPanel(PlayerButton::Info)]
                }
                Action::Tracks if c.player_buttons.contains(&PlayerButton::Subtitles) => {
                    vec![Effect::PlayerPanel(PlayerButton::Subtitles)]
                }
                Action::Back if c.player_controls => {
                    self.player_button = None;
                    vec![Effect::HideControls]
                }
                Action::Down | Action::Back | Action::Menu => {
                    self.player_button = None;
                    vec![Effect::Moved]
                }
                Action::Stop => vec![Effect::StopPlayback],
                _ => vec![],
            };
        }
        let rows = if b.is_list() {
            c.player_rows
        } else {
            PLAYER_INFO_MAX_SCROLL + 1
        };
        match action {
            Action::Up | Action::Down => match step(
                self.player_row,
                rows,
                if action == Action::Up { -1 } else { 1 },
            ) {
                Some(i) => {
                    self.player_row = i;
                    vec![Effect::Moved]
                }
                None => vec![],
            },
            Action::Ok if b.is_list() && self.player_row < c.player_rows => {
                vec![Effect::PlayerPick(b, self.player_row)]
            }
            Action::Left | Action::Right => {
                match neighbour(b, if action == Action::Left { -1 } else { 1 }) {
                    // Go to live has no panel: its button, panels closed.
                    Some(PlayerButton::Live) => {
                        self.close_player_panel();
                        self.player_button = Some(PlayerButton::Live);
                        vec![Effect::Moved]
                    }
                    Some(n) => vec![Effect::PlayerPanel(n)],
                    None => vec![],
                }
            }
            // The key that opened it closes it too.
            Action::Back | Action::Menu => {
                self.close_player_panel();
                vec![Effect::Moved]
            }
            Action::Info if b == PlayerButton::Info => {
                self.close_player_panel();
                vec![Effect::Moved]
            }
            Action::Tracks if b == PlayerButton::Subtitles => {
                self.close_player_panel();
                vec![Effect::Moved]
            }
            Action::Info if c.player_buttons.contains(&PlayerButton::Info) => {
                vec![Effect::PlayerPanel(PlayerButton::Info)]
            }
            Action::Tracks if c.player_buttons.contains(&PlayerButton::Subtitles) => {
                vec![Effect::PlayerPanel(PlayerButton::Subtitles)]
            }
            Action::Stop => vec![Effect::StopPlayback],
            _ => vec![],
        }
    }
}
