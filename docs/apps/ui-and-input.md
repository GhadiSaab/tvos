# UI and input

## Starting

```rust
let app = matte_app::start()?;     // first thing in main
let ui = MyWindow::new()?;         // then the Slint components
app.on_event(move |e| { ... });
ui.show()?;
app.run()?;                        // until Stop
```

`start()` connects to the shell and installs the Slint platform that
draws into the app's surface. It returns `Error::NotStarted` when the
program wasn't started by the shell (run it with `--headless`, see
[testing](testing.md)). `App` is cheap to clone and lives on the UI
thread.

`app.id()`, `app.data_dir()` and `app.preferences()` say who it is,
where to keep its files and what the viewer prefers.

## Events

`on_event` gets every `matte_app::Event`, on the UI thread:

| Event | When |
|---|---|
| `Open(None)` | Started from its tile: show the start screen. |
| `Open(Some(uri))` | Started, or brought back, for a [URI](uri.md) it handles. |
| `Action { action, repeat }` | A key for the app (below). |
| `Visible(bool)` | `false` while the player or the system keyboard covers it: stop what moves. |
| `Preferences(p)` | Reduce motion changed: set `Theme.reduce-motion`. |
| `PlaybackProgress(p)` | Where what `play` started is, while it plays ([player](player.md)). |
| `PlaybackEnded(r)` | What `play` started has stopped ([player](player.md)). |
| `TextEntered { id, text }` | The system keyboard closed. |
| `System(e)` | [System API](system.md) news. |
| `Stop` | The app is being stopped: save now. `run()` returns after it. |
| `ResolveChannel { id, channel }`, `RefreshLineup { id }` | Channel providers only ([Live TV](live-tv.md)). |

## Actions

The shell reads remotes, keyboards, controllers and HDMI-CEC and turns
keys into `Action`s with the keymaps in `policy/keymaps/`, so an app never
cares which device it was. Held keys repeat (`repeat: true`) at the design
system's 8 steps a second.

The app gets `Up`, `Down`, `Left`, `Right`, `Ok`, `Back`, `PlayPause`,
`Play`, `Pause`, `Stop`, `FastForward`, `Rewind`, `Info`, `Tracks`,
`ChannelUp`, `ChannelDown` and `Guide` (the last three don't repeat; the SDK
of an app built before them skips them).
The system keeps `Home` (pressed: back to Home, every app stopped; held:
Quick settings over the app), `Menu` (Quick settings), `VolumeUp`,
`VolumeDown`, `Mute` and `Power`.

Back is the app's: it goes back one screen, and on the first one the app
calls `app.close()`.

## Focus

The app keeps its own focus: which row, which tile. Keep it in Rust and
pass it to the UI as properties (`focused: root.focus == i`); the design
system's components draw focus as the rest of the system does (a white
fill for rows, a ring for tiles, animated with `Theme.focus-move`).
`matte_app::step(index, len, delta)` moves within a list without
wrapping, as everywhere on Matte.
`matte_app::update_model(&model, rows)` refreshes a `VecModel` with new
rows, touching only those that changed, so a list keeps its focus and
scroll when it is refreshed.

## The design system

`@matte/theme.slint`: `Theme` (colours, type, spacing, radii, motion) and
`Icons` (SVG path data for `Icon`). `@matte/components.slint`: `ListRow`,
`OptionRow`, `NavItem`, `AppTile`, `QuickTile`, `Switch`, `Icon`,
`IconButton`, `FocusRing`, `SectionHeader`, `Hint`, `DialogButton`,
`VolumeBar`. `@matte/types.slint`: the rows they show (`SettingRow`,
`ChoiceRow`, `NavEntry`, `DialogOption`). `@matte/choice.slint`:
`ChoiceScreen`, a setting's options with what each does.

`Entrance { key: <page title>; … }` (in `@matte/components.slint`) makes
a page's content arrive when it changes: from 24px to the right, fading
in, over `Theme.screen-in`; it only fades with Reduce motion.

Draw at 1920x1080 with `Theme.margin-x` and `Theme.margin-y` around the
edges (the TV's safe area). On a 4K screen the app draws at twice the
pixels: Slint does it, nothing to change.

## Text

The system keyboard asks the viewer for text, whatever they type it with
(the on-screen keys, a keyboard):

```rust
let id = app.text_input(TextRequest {
    title: "Wi-Fi password".into(),
    subtitle: "for Living Room".into(),
    secret: true,          // hidden, never logged
    min_len: 8,
    max_len: 63,
    done_label: "Join".into(),
    ..Default::default()
});
// later: Event::TextEntered { id, text: Some(password) }, or None if the viewer left
```

`initial` fills the field; `empty_hint` is shown under it while empty.
`layout: TextLayout::Address` gives the on-screen keys for a server's
address: `.`, `:`, `/` and `_` next to the letters, in place of the space
bar (`TextLayout::Text`, the default, has the space bar).
