use super::*;

fn counts() -> Counts {
    Counts {
        home_apps: 8,
        all_apps: 14,
        home_rows: vec![3, 1],
        featured: 0,
        quick_audio: vec![true, true, false, true],
        quick_timer: 8,
        notifications: 3,
        player_buttons: vec![
            PlayerButton::About,
            PlayerButton::Subtitles,
            PlayerButton::Audio,
            PlayerButton::Chapters,
            PlayerButton::Info,
        ],
        player_rows: 4,
        scrubbing: false,
        player_controls: false,
        keyboard: keyboard::rows(keyboard::Page::Letters, false),
        keyboard_symbols: false,
        live: None,
        live_shift: None,
    }
}

fn booted() -> Nav {
    let mut n = Nav::new();
    n.splash_done();
    n
}

#[test]
fn input_is_ignored_during_splash() {
    let mut n = Nav::new();
    assert!(n.handle(Action::Down, &counts()).is_empty());
    assert_eq!(n.screen, Screen::Splash);
}

#[test]
fn watch_sits_between_the_top_and_the_apps_and_cycles_the_titles() {
    let c = Counts {
        featured: 3,
        ..counts()
    };
    let mut n = booted();
    n.handle(Action::Up, &c);
    assert_eq!(n.home_zone, HomeZone::Featured);
    assert_eq!(n.handle(Action::Right, &c), vec![Effect::FeaturedStep(1)]);
    assert_eq!(n.handle(Action::Left, &c), vec![Effect::FeaturedStep(-1)]);
    assert_eq!(
        n.home_zone,
        HomeZone::Featured,
        "Left and Right stay on Watch"
    );
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::Watch]);
    n.handle(Action::Up, &c);
    assert_eq!(n.home_zone, HomeZone::Top);
    n.handle(Action::Down, &c);
    assert_eq!(n.home_zone, HomeZone::Featured);
    n.handle(Action::Down, &c);
    assert_eq!(n.home_zone, HomeZone::Apps);
    // One title: nothing to cycle.
    n.handle(Action::Up, &c);
    let one = Counts {
        featured: 1,
        ..counts()
    };
    assert!(n.handle(Action::Right, &one).is_empty());
    // The titles went: back to the apps.
    n.clamp(&counts());
    assert_eq!(n.home_zone, HomeZone::Apps);
}

#[test]
fn home_moves_between_zones() {
    let c = counts();
    let mut n = booted();
    assert_eq!(n.home_zone, HomeZone::Apps);
    n.handle(Action::Up, &c);
    assert_eq!(n.home_zone, HomeZone::Top);
    n.handle(Action::Right, &c);
    assert_eq!(n.home_top, TOP_SETTINGS);
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::OpenUri("settings:")]);
    n.handle(Action::Down, &c);
    assert_eq!(n.home_zone, HomeZone::Apps);
}

#[test]
fn edges_do_not_wrap() {
    let c = counts();
    let mut n = booted();
    assert!(n.handle(Action::Left, &c).is_empty());
    for _ in 0..20 {
        n.handle(Action::Right, &c);
    }
    assert_eq!(n.home_app, 7);
}

#[test]
fn last_home_tile_opens_all_apps_and_back_returns() {
    let c = counts();
    let mut n = booted();
    n.home_app = 7;
    n.handle(Action::Ok, &c);
    assert_eq!(n.screen, Screen::AllApps);
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::LaunchApp(0)]);
    n.handle(Action::Back, &c);
    assert_eq!(n.screen, Screen::Home);
}

#[test]
fn all_apps_grid() {
    let c = counts(); // 14 apps: rows of 6, 6, 2
    let mut n = booted();
    n.open_all_apps();
    n.handle(Action::Down, &c);
    n.handle(Action::Right, &c);
    assert_eq!(n.all_apps, 7);
    n.handle(Action::Down, &c);
    assert_eq!(n.all_apps, 13);
    n.handle(Action::Up, &c);
    n.handle(Action::Up, &c);
    assert_eq!(n.all_apps, 1);
    assert!(
        n.handle(Action::Up, &c).is_empty(),
        "nothing above the top row"
    );
}

#[test]
fn quick_settings_layout() {
    let c = Counts {
        notifications: 0,
        ..counts()
    };
    let mut n = booted();
    n.handle(Action::Menu, &c);
    assert!(n.quick_open);
    n.handle(Action::Right, &c);
    assert_eq!(n.quick, QS_AUDIO);
    n.handle(Action::Down, &c);
    assert_eq!(
        n.quick, QS_SETTINGS,
        "Settings sits under Audio output, on the right"
    );
    assert!(n.handle(Action::Right, &c).is_empty());
    n.handle(Action::Left, &c);
    assert_eq!(n.quick, QS_SLEEP);
    n.handle(Action::Left, &c);
    n.handle(Action::Left, &c);
    assert_eq!(n.quick, QS_POWER_OFF);
    n.handle(Action::Up, &c);
    assert_eq!(n.quick, QS_TIMER, "the sleep timer sits under Network");
    n.handle(Action::Up, &c);
    assert_eq!(n.quick, QS_NETWORK);
    n.handle(Action::Down, &c);
    assert_eq!(n.quick, QS_TIMER);
    n.handle(Action::Right, &c);
    assert_eq!(n.quick, QS_AUDIO, "nothing beside it: Audio output");
    n.quick = QS_TIMER;
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::QuickTimerOpen]);
    n.handle(Action::Down, &c);
    n.handle(Action::Right, &c);
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::Restart]);
    n.quick = QS_SLEEP;
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::Sleep]);
    assert!(!n.quick_open);
}

#[test]
fn quick_notifications_sit_between_tiles_and_buttons() {
    let c = counts(); // 3 notifications
    let mut n = booted();
    n.handle(Action::Menu, &c);
    n.handle(Action::Down, &c);
    assert_eq!(n.quick, QS_TIMER, "the tiles first");
    n.handle(Action::Down, &c);
    assert_eq!(n.quick_notif, Some(0), "Clear all first");
    n.handle(Action::Up, &c);
    assert_eq!((n.quick_notif, n.quick), (None, QS_TIMER));
    n.handle(Action::Down, &c);
    n.handle(Action::Down, &c);
    n.handle(Action::Down, &c);
    n.handle(Action::Down, &c);
    assert_eq!(n.quick_notif, Some(3));
    n.handle(Action::Down, &c);
    assert_eq!((n.quick_notif, n.quick), (None, QS_POWER_OFF));
    n.handle(Action::Up, &c);
    assert_eq!(n.quick_notif, Some(3), "back up into the last one");
    n.quick_notif = Some(0);
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::ClearNotifications]);
    assert_eq!((n.quick_notif, n.quick), (None, QS_NETWORK));
    // Without notifications, Down goes straight to the buttons.
    let empty = Counts {
        notifications: 0,
        ..counts()
    };
    n.handle(Action::Down, &empty);
    n.handle(Action::Down, &empty);
    assert_eq!((n.quick_notif, n.quick), (None, QS_POWER_OFF));
}

#[test]
fn quick_timer_list_chooses_and_closes() {
    let c = counts(); // 8 choices
    let mut n = booted();
    n.handle(Action::Menu, &c);
    n.quick = QS_TIMER;
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::QuickTimerOpen]);
    n.open_quick_timer(0);
    assert!(n.handle(Action::Up, &c).is_empty(), "Off is the first");
    n.handle(Action::Down, &c);
    n.handle(Action::Down, &c);
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::QuickTimerChoose(2)]);
    assert_eq!((n.quick_timer, n.quick), (None, QS_TIMER));
    assert!(n.quick_open, "back on the tile");
    // Back leaves the list without a choice; Menu closes quick settings.
    n.open_quick_timer(7);
    assert!(n.handle(Action::Down, &c).is_empty(), "the last");
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::Moved]);
    assert_eq!(n.quick_timer, None);
    n.open_quick_timer(3);
    n.handle(Action::Menu, &c);
    assert!(!n.quick_open && n.quick_timer.is_none());
}

#[test]
fn sleep_soon_keeps_watching_by_default() {
    let c = counts();
    let mut n = booted();
    n.open_quick();
    n.open_sleep_soon();
    assert!(!n.quick_open, "over everything");
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::SleepSoon(false)]);
    assert!(n.dialog.is_none());
    n.open_sleep_soon();
    n.handle(Action::Down, &c);
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::SleepSoon(true)]);
    n.open_sleep_soon();
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::SleepSoon(false)]);
}

#[test]
fn quick_audio_list_skips_unavailable_and_closes_on_choice() {
    let c = counts(); // options: ok, ok, unavailable, ok
    let mut n = booted();
    n.handle(Action::Menu, &c);
    n.handle(Action::Right, &c);
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::QuickAudioOpen]);
    n.open_quick_audio(1);
    n.handle(Action::Down, &c);
    assert_eq!(n.quick_audio, Some(3));
    assert!(n.handle(Action::Down, &c).is_empty());
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::QuickAudioChoose(3)]);
    assert_eq!(n.quick_audio, None);
    assert!(n.quick_open, "back to the tiles");
    n.open_quick_audio(0);
    n.handle(Action::Back, &c);
    assert!(n.quick_audio.is_none() && n.quick_open);
}

#[test]
fn player_keys() {
    let c = counts();
    let mut n = booted();
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::LaunchHome(0)]);
    n.open_player();
    assert_eq!(n.handle(Action::Right, &c), vec![Effect::Seek(30_000)]);
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::StopPlayback]);
    n.leave_player();
    assert_eq!(n.screen, Screen::Home);
    // Play plays and Pause pauses; only Play/Pause (and OK) toggle.
    n.open_player();
    assert_eq!(n.handle(Action::Play, &c), vec![Effect::Play]);
    assert_eq!(n.handle(Action::Pause, &c), vec![Effect::Pause]);
    assert_eq!(n.handle(Action::PlayPause, &c), vec![Effect::PlayPause]);
    n.open_player_panel(PlayerButton::Audio, 0);
    assert_eq!(n.handle(Action::Pause, &c), vec![Effect::Pause]);
    assert_eq!(n.handle(Action::Play, &c), vec![Effect::Play]);
}

#[test]
fn seeking_moves_the_playhead_then_ok_seeks_and_back_stays() {
    let mut n = booted();
    n.open_player();
    let mut c = counts();
    assert_eq!(n.handle(Action::Left, &c), vec![Effect::Seek(-10_000)]);
    assert_eq!(n.handle(Action::Rewind, &c), vec![Effect::Seek(-10_000)]);
    c.scrubbing = true;
    assert_eq!(
        n.handle(Action::FastForward, &c),
        vec![Effect::Seek(30_000)]
    );
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::ScrubCommit]);
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::ScrubCancel]);
    assert_eq!(n.screen, Screen::Player, "Back while seeking doesn't stop");
    // Stop still stops; play and pause still work.
    assert_eq!(n.handle(Action::PlayPause, &c), vec![Effect::PlayPause]);
    assert_eq!(n.handle(Action::Stop, &c), vec![Effect::StopPlayback]);
}

#[test]
fn live_tv_zaps_and_lists_its_channels() {
    let mut n = Nav::new();
    let c = Counts {
        live: Some((5, 2)),
        ..counts()
    };
    n.splash_done();
    n.open_player();
    assert_eq!(n.handle(Action::ChannelUp, &c), vec![Effect::Zap(1)]);
    assert_eq!(n.handle(Action::ChannelDown, &c), vec![Effect::Zap(-1)]);
    assert_eq!(
        n.handle(Action::Down, &c),
        vec![Effect::PlayerControls],
        "Down doesn't zap"
    );
    assert_eq!(n.handle(Action::Right, &c), vec![Effect::PlayerControls]);
    assert_eq!(
        n.handle(Action::PlayPause, &c),
        vec![Effect::PlayerControls],
        "a channel that can't be paused"
    );
    // OK: the list, on the channel that is on.
    n.handle(Action::Ok, &c);
    assert_eq!(n.live_guide, Some(2));
    n.handle(Action::Down, &c);
    n.handle(Action::Down, &c);
    assert_eq!(n.handle(Action::Down, &c), vec![], "the last one");
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::Tune(4)]);
    assert_eq!(n.live_guide, None);
    n.handle(Action::Guide, &c);
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::HideControls]);
    assert_eq!(n.live_guide, None);
    assert_eq!(
        n.screen,
        Screen::Player,
        "Back closes the list and hides the banner, leaving the next Back to stop"
    );
    // Up: the buttons, where the channel keys still zap.
    assert_eq!(
        n.handle(Action::Up, &c),
        vec![Effect::PlayerControls],
        "Up doesn't zap"
    );
    assert!(n.player_button.is_some());
    assert_eq!(n.handle(Action::ChannelUp, &c), vec![Effect::Zap(1)]);
    assert_eq!(n.handle(Action::Down, &c), vec![Effect::Moved]);
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::StopPlayback]);
}

#[test]
fn live_tv_that_can_be_paused_pauses_and_moves_in_what_is_kept() {
    let mut n = booted();
    n.open_player();
    // At live: the play keys and Left and Right are the player's, OK
    // still lists the channels.
    let mut c = Counts {
        live: Some((5, 2)),
        live_shift: Some(false),
        ..counts()
    };
    assert_eq!(n.handle(Action::PlayPause, &c), vec![Effect::PlayPause]);
    assert_eq!(n.handle(Action::Pause, &c), vec![Effect::Pause]);
    assert_eq!(n.handle(Action::Left, &c), vec![Effect::Seek(-10_000)]);
    assert_eq!(n.handle(Action::Right, &c), vec![Effect::Seek(30_000)]);
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::Moved]);
    assert_eq!(n.live_guide, Some(2));
    n.handle(Action::Back, &c);
    // Moving: OK seeks there, Back leaves it.
    c.scrubbing = true;
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::ScrubCommit]);
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::ScrubCancel]);
    // Paused or behind live: OK plays or pauses.
    c.scrubbing = false;
    c.live_shift = Some(true);
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::PlayPause]);
    assert_eq!(n.live_guide, None);
    assert_eq!(n.handle(Action::ChannelUp, &c), vec![Effect::Zap(1)]);
    // Go to live, first of the buttons: OK on it.
    c.player_buttons.insert(0, PlayerButton::Live);
    n.handle(Action::Up, &c);
    assert_eq!(n.player_button, Some(PlayerButton::Live));
    assert_eq!(
        n.handle(Action::Ok, &c),
        vec![Effect::PlayerPanel(PlayerButton::Live)]
    );
    // From a panel, Left onto it: no panel opens.
    n.player_button = Some(PlayerButton::About);
    n.open_player_panel(PlayerButton::About, 0);
    assert_eq!(n.handle(Action::Left, &c), vec![Effect::Moved]);
    assert_eq!(n.player_button, Some(PlayerButton::Live));
    assert!(!n.player_panel);
}

#[test]
fn player_buttons_and_panels() {
    let c = counts();
    let mut n = booted();
    n.open_player();
    // Up from the progress bar: the first button.
    assert_eq!(n.handle(Action::Up, &c), vec![Effect::PlayerControls]);
    assert_eq!(n.player_button, Some(PlayerButton::About));
    assert!(n.handle(Action::Left, &c).is_empty(), "first button");
    n.handle(Action::Right, &c);
    n.handle(Action::Right, &c);
    assert_eq!(n.player_button, Some(PlayerButton::Audio));
    // OK opens its panel (the shell focuses the track in use).
    assert_eq!(
        n.handle(Action::Ok, &c),
        vec![Effect::PlayerPanel(PlayerButton::Audio)]
    );
    n.open_player_panel(PlayerButton::Audio, 1);
    n.handle(Action::Down, &c);
    n.handle(Action::Down, &c);
    assert!(n.handle(Action::Down, &c).is_empty(), "last row");
    assert_eq!(
        n.handle(Action::Ok, &c),
        vec![Effect::PlayerPick(PlayerButton::Audio, 3)]
    );
    assert!(n.player_panel, "stays open on a pick");
    // Left and Right: the next button's panel.
    assert_eq!(
        n.handle(Action::Right, &c),
        vec![Effect::PlayerPanel(PlayerButton::Chapters)]
    );
    // Back closes the panel, then hides the controls; then stops.
    n.handle(Action::Back, &c);
    assert!(!n.player_panel);
    assert_eq!(n.player_button, Some(PlayerButton::Audio));
    let mut c = c;
    c.player_controls = true;
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::HideControls]);
    assert_eq!(n.player_button, None);
    c.player_controls = false;
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::StopPlayback]);
}

#[test]
fn back_hides_the_player_controls_before_it_stops() {
    let mut c = counts();
    c.player_controls = true;
    let mut n = booted();
    n.open_player();
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::HideControls]);
    assert_eq!(n.screen, Screen::Player);
    // Moving the playhead: Back leaves that first.
    c.scrubbing = true;
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::ScrubCancel]);
    c.scrubbing = false;
    // Stop stops, controls or not.
    assert_eq!(n.handle(Action::Stop, &c), vec![Effect::StopPlayback]);
    // From the buttons, Down only goes to the progress bar.
    n.handle(Action::Up, &c);
    assert_eq!(n.handle(Action::Down, &c), vec![Effect::Moved]);
    assert_eq!(n.player_button, None);
}

#[test]
fn player_remote_keys_open_their_panels() {
    let c = counts();
    let mut n = booted();
    n.open_player();
    assert_eq!(
        n.handle(Action::Info, &c),
        vec![Effect::PlayerPanel(PlayerButton::Info)]
    );
    n.open_player_panel(PlayerButton::Info, 0);
    // Info scrolls, never picks; the Info key closes it.
    n.handle(Action::Down, &c);
    assert_eq!(n.player_row, 1);
    assert!(n.handle(Action::Ok, &c).is_empty());
    n.handle(Action::Info, &c);
    assert!(!n.player_panel);
    assert_eq!(
        n.handle(Action::Tracks, &c),
        vec![Effect::PlayerPanel(PlayerButton::Subtitles)]
    );
}

#[test]
fn player_buttons_the_title_lacks_are_skipped_and_dropped() {
    let mut c = counts();
    c.player_buttons = vec![
        PlayerButton::Subtitles,
        PlayerButton::Audio,
        PlayerButton::Info,
    ];
    let mut n = booted();
    n.open_player();
    n.handle(Action::Up, &c);
    assert_eq!(n.player_button, Some(PlayerButton::Subtitles), "no About");
    n.handle(Action::Right, &c);
    n.handle(Action::Right, &c);
    assert_eq!(
        n.player_button,
        Some(PlayerButton::Info),
        "no Chapters between"
    );
    // Focus on a button that goes: back to the progress bar.
    n.open_player_panel(PlayerButton::Chapters, 2);
    n.clamp(&c);
    assert_eq!((n.player_button, n.player_panel), (None, false));
}

#[test]
fn home_from_the_player_stops_playback() {
    let c = counts();
    let mut n = booted();
    n.open_player();
    assert_eq!(
        n.handle(Action::Home, &c),
        vec![Effect::StopPlayback, Effect::WentHome]
    );
    assert_eq!(n.screen, Screen::Home);
    // Elsewhere, Home only goes home.
    n.open_app();
    assert_eq!(n.handle(Action::Home, &c), vec![Effect::WentHome]);
}

#[test]
fn power_key_leaves_the_choice_to_the_setting() {
    let c = counts();
    let mut n = booted();
    n.open_app();
    assert_eq!(n.handle(Action::Power, &c), vec![Effect::PowerButton]);
    assert!(
        n.dialog.is_none(),
        "the shell opens the menu only if set to"
    );
}

#[test]
fn holding_home_opens_quick_settings_over_anything() {
    let mut n = booted();
    n.open_player();
    assert_eq!(n.home_held(), vec![Effect::Moved]);
    assert!(n.quick_open);
    assert_eq!(n.screen, Screen::Player, "the player stays under the panel");
    let mut n = booted();
    n.open_app();
    n.open_power_dialog();
    n.home_held();
    assert!(n.quick_open && n.dialog.is_none());
    let mut n = booted();
    n.home_moving = true;
    assert_eq!(n.home_held(), vec![Effect::MoveDone(false)]);
    assert!(!n.home_moving);
    let mut n = Nav::default();
    assert_eq!(n.screen, Screen::Splash);
    assert_eq!(n.home_held(), vec![]);
    assert!(!n.quick_open);
}

#[test]
fn home_key_resets_everything() {
    let c = counts();
    let mut n = booted();
    n.open_app();
    n.open_power_dialog();
    n.handle(Action::Home, &c);
    assert_eq!(n.screen, Screen::Home);
    assert!(n.dialog.is_none() && !n.quick_open);
}

#[test]
fn menu_opens_quick_settings_everywhere_but_player() {
    let c = counts();
    let mut n = booted();
    n.open_app();
    n.handle(Action::Menu, &c);
    assert!(n.quick_open, "the app never gets Menu");
    n.handle(Action::Back, &c);
    n.open_player();
    // In the player, Menu goes to its buttons.
    assert_eq!(n.handle(Action::Menu, &c), vec![Effect::PlayerControls]);
    assert!(!n.quick_open);
    assert_eq!(n.player_button, Some(PlayerButton::About));
}

#[test]
fn home_key_lands_on_apps_row() {
    let c = counts();
    let mut n = booted();
    n.handle(Action::Up, &c);
    assert_eq!(n.home_zone, HomeZone::Top);
    n.handle(Action::Home, &c);
    assert_eq!(n.home_zone, HomeZone::Apps);
}

#[test]
fn confirm_refresh_rate_dialog() {
    let c = counts();
    let mut n = booted();
    n.dialog = Some(Dialog {
        kind: DialogKind::ConfirmMode,
        focus: CONFIRM_REVERT,
    });
    assert_eq!(
        n.handle(Action::Ok, &c),
        vec![Effect::ConfirmMode(false)],
        "OK on the default goes back"
    );
    n.dialog = Some(Dialog {
        kind: DialogKind::ConfirmMode,
        focus: CONFIRM_REVERT,
    });
    n.handle(Action::Up, &c);
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::ConfirmMode(true)]);
    n.dialog = Some(Dialog {
        kind: DialogKind::ConfirmMode,
        focus: CONFIRM_KEEP,
    });
    assert_eq!(
        n.handle(Action::Back, &c),
        vec![Effect::ConfirmMode(false)],
        "Back never keeps"
    );
}

#[test]
fn keyboard_screen() {
    let c = counts();
    let mut n = booted();
    n.open_app();
    n.open_keyboard();
    assert_eq!(n.screen, Screen::Keyboard);
    assert_eq!(
        n.handle(Action::Ok, &c),
        vec![Effect::KeyPress(1, 0)],
        "starts on 'q'"
    );
    n.handle(Action::Right, &c);
    n.handle(Action::Down, &c);
    assert_eq!(n.keyboard_focus, (2, 1), "'w' down is 's'");
    // Back: from the symbols to the letters, then out.
    let mut c = c;
    c.keyboard_symbols = true;
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::KeyboardLetters]);
    assert_eq!(n.screen, Screen::Keyboard);
    c.keyboard_symbols = false;
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::KeyboardCancel]);
    assert_eq!(n.screen, Screen::App, "back to the app that asked");
}

#[test]
fn apps_get_their_actions_and_stack() {
    let c = counts();
    let mut n = booted();
    n.open_app();
    assert_eq!(
        n.handle(Action::Back, &c),
        vec![Effect::AppAction(Action::Back)],
        "Back is the app's to decide"
    );
    assert_eq!(
        n.handle(Action::Info, &c),
        vec![Effect::AppAction(Action::Info)]
    );
    assert_eq!(
        n.handle(Action::VolumeUp, &c),
        vec![Effect::Volume(1)],
        "volume stays the system's"
    );
    // An app opens another (a link); the player plays over the second.
    n.open_app();
    n.open_player();
    assert_eq!(n.apps_open(), 2);
    n.leave_player();
    assert_eq!(n.screen, Screen::App);
    n.close_app();
    assert_eq!((n.screen, n.apps_open()), (Screen::App, 1));
    n.close_app();
    assert_eq!((n.screen, n.apps_open()), (Screen::Home, 0));
    // Back to the first of three apps: those over it are dropped.
    n.open_app();
    n.open_app();
    n.open_keyboard();
    n.back_to_app(0);
    assert_eq!((n.screen, n.apps_open()), (Screen::App, 1));
    n.close_app();
    assert_eq!(n.screen, Screen::Home);
}

#[test]
fn home_rows_under_the_apps() {
    let c = counts(); // rows of 3 and 1 cards
    let mut n = booted();
    n.handle(Action::Down, &c);
    assert_eq!((n.home_zone, n.home_card), (HomeZone::Rows, (0, 0)));
    n.handle(Action::Right, &c);
    n.handle(Action::Right, &c);
    assert!(n.handle(Action::Right, &c).is_empty(), "end of the row");
    n.handle(Action::Down, &c);
    assert_eq!(n.home_card, (1, 0), "the next row holds one card");
    assert!(n.handle(Action::Down, &c).is_empty());
    assert_eq!(
        n.handle(Action::Ok, &c),
        vec![Effect::OpenCard { row: 1, card: 0 }]
    );
    n.handle(Action::Up, &c);
    n.handle(Action::Up, &c);
    assert_eq!(n.home_zone, HomeZone::Apps);
    // The rows go away (their app unpublished them): focus to the apps.
    n.home_zone = HomeZone::Rows;
    n.clamp(&Counts {
        home_rows: vec![],
        featured: 0,
        ..counts()
    });
    assert_eq!(n.home_zone, HomeZone::Apps);
    let none = Counts {
        home_rows: vec![],
        featured: 0,
        ..counts()
    };
    n.handle(Action::Down, &none);
    assert_eq!(
        n.home_zone,
        HomeZone::Apps,
        "no rows: nothing below the apps"
    );
}

#[test]
fn app_options_and_moving_on_home() {
    let c = counts(); // 7 apps and All apps on Home
    let mut n = booted();
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::LaunchHome(0)]);
    // OK held on the first tile (the shell opens the options).
    n.dialog = Some(Dialog {
        kind: DialogKind::AppOptions {
            from_home: true,
            on_home: true,
        },
        focus: 0,
    });
    n.handle(Action::Down, &c);
    n.handle(Action::Down, &c);
    assert!(n.handle(Action::Down, &c).is_empty(), "three options");
    n.dialog = Some(Dialog {
        kind: DialogKind::AppOptions {
            from_home: true,
            on_home: true,
        },
        focus: 0,
    });
    assert_eq!(
        n.handle(Action::Ok, &c),
        vec![Effect::AppOption(AppChoice::Move)]
    );
    assert!(n.home_moving);
    assert!(n.handle(Action::Left, &c).is_empty(), "already first");
    assert_eq!(n.handle(Action::Right, &c), vec![Effect::MoveApp(1)]);
    assert_eq!(n.home_app, 1, "focus moves with it");
    assert!(
        n.handle(Action::Up, &c).is_empty(),
        "nothing else while moving"
    );
    assert!(
        !n.quick_open && n.handle(Action::Menu, &c).is_empty(),
        "not even Quick settings"
    );
    n.home_app = 6;
    assert!(
        n.handle(Action::Right, &c).is_empty(),
        "never past All apps"
    );
    assert_eq!(n.handle(Action::Back, &c), vec![Effect::MoveDone(false)]);
    assert!(!n.home_moving);
    // Down while moving takes the tile off Home (issue #86).
    n.home_moving = true;
    assert_eq!(n.handle(Action::Down, &c), vec![Effect::MoveRemove]);
    assert!(!n.home_moving);
    // Remove from Home, from the options.
    n.dialog = Some(Dialog {
        kind: DialogKind::AppOptions {
            from_home: true,
            on_home: true,
        },
        focus: 1,
    });
    assert_eq!(
        n.handle(Action::Ok, &c),
        vec![Effect::AppOption(AppChoice::ToggleHome)]
    );
    // In All apps: Add or Remove, then Cancel.
    n.open_all_apps();
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::LaunchApp(0)]);
    n.dialog = Some(Dialog {
        kind: DialogKind::AppOptions {
            from_home: false,
            on_home: false,
        },
        focus: 1,
    });
    assert_eq!(n.handle(Action::Ok, &c), vec![Effect::Moved], "Cancel");
    // Home while moving: moving ends.
    n.go_home();
    n.home_moving = true;
    n.handle(Action::Home, &c);
    assert!(!n.home_moving);
}

#[test]
fn setup_keeps_home_and_quick_settings_away() {
    let c = counts();
    let mut n = booted();
    n.setup = true;
    n.open_app();
    assert!(n.handle(Action::Home, &c).is_empty());
    assert!(n.handle(Action::Menu, &c).is_empty());
    assert!(n.home_held().is_empty());
    assert!(!n.quick_open);
    assert_eq!(n.screen, Screen::App);
    // The rest goes to setup, volume and power stay the system's.
    assert_eq!(
        n.handle(Action::Back, &c),
        vec![Effect::AppAction(Action::Back)]
    );
    assert_eq!(n.handle(Action::VolumeUp, &c), vec![Effect::Volume(1)]);
    assert_eq!(n.handle(Action::Power, &c), vec![Effect::PowerButton]);
    // Done: Home again.
    n.setup = false;
    assert_eq!(n.handle(Action::Home, &c), vec![Effect::WentHome]);
}
