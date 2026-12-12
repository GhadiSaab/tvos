# Writing apps for Matte

An app is a program of its own, with a manifest, that the shell starts
when the viewer opens it. It draws its own UI with [Slint](https://slint.dev)
and the system's design system; the shell shows it full screen, gives it
the remote's actions and keeps the volume, Quick settings and the toasts
over it. Files, Settings, Live TV and the App Store are apps like any other, in
`src/apps/` ([decision 0022](../decisions/0022-apps.md)); the App Store
installs the others from repositories ([decisions 0028](../decisions/0028-app-store-repositories.md)
and [0029](../decisions/0029-app-packages.md)), such as
[Jellyfin](https://github.com/DimMarr/matte-jellyfin).

The API is the `matte-app` crate (`src/lib/app`) and the build helper
`matte-app-build` (`src/lib/app-build`). An app can live in its own
repository: [examples/hello](../../examples/hello) is one, built outside
this workspace.

| Page | What it covers |
|---|---|
| [Building an app](building.md) | The crate, `build.rs`, installing it, a first app |
| [The manifest](manifest.md) | `app.toml`: id, name, program, tile, URIs |
| [The repository](repository.md) | `matte-repo.toml`: the catalog the App Store installs from |
| [Releasing an app](package.md) | The old package and `matte-package.toml`, no longer installed |
| [UI and input](ui-and-input.md) | `start`, `run`, events, actions, focus, the design system, text entry |
| [Video player](player.md) | `play`, `PlaybackProgress`, `PlaybackEnded`, resuming, servers |
| [Music player](music.md) | `play_music`, its queue, `MusicEvent` |
| [Sound](audio.md) | `audio_start`: sound the app makes itself, played while it stays on screen |
| [Content for Home](content.md) | `publish`: featured titles, Continue watching, rows |
| [Live TV](live-tv.md) | Channel providers: `publish_lineup`, `publish_guide`, resolving a channel when it is tuned to |
| [URIs](uri.md) | Opening links, and the links an app opens |
| [Storing data](storage.md) | `local_storage`, `cache_storage`: what the app keeps, what the system may empty |
| [Notifications](notifications.md) | `flash`, `notify` |
| [System API](system.md) | What only system apps may ask |
| [Testing](testing.md) | Headless runs and screenshots |
| [Protocol](protocol.md) | The messages under the API, for the curious |

### Sandboxed apps (OCI, decisions 0035 to 0039)

Apps installed from an OCI registry run in a container, reach the system
only through Varlink APIs, and are signed with cosign. Being rolled out:
the system's own apps stay as above for now.

| Page | What it covers |
|---|---|
| [Quickstart](sdk-quickstart.md) | `matte-sdk`: a surface, frames, events |
| [System APIs](api.md) | `org.matte.lifecycle.v1`, `ui.v1`, `storage.v1`, `player.v1`, `content.v1`, `notify.v1`, `audio.v1` |
| [Publishing](oci-publishing.md) | The manifest, the payload, `oras push`, `cosign sign`, the repository's keys |
| [Manifest schema](oci-manifest.schema.json) | JSON Schema of the app manifest |

## The life of an app

1. The viewer opens it: its tile on Home or All apps, or a link it opens
   (a card on Home, another app).
2. The shell starts its program with a socket (fd 3) and a surface
   (fd 4). `matte_app::start()` connects to them.
3. The app gets `Event::Open(None)` (its start screen) or
   `Event::Open(Some(uri))`, and draws. Its tile shows until its first
   frame.
4. It gets actions while it is on screen; `Visible(false)` while the
   player or the system keyboard covers it.
5. Back on its first screen: it calls `app.close()`. Or the viewer presses
   Home. Either way it gets `Event::Stop`, `run()` returns, and it has a
   second (`stop_timeout_ms` in `policy/apps.toml`) to exit before it is
   killed.

Nothing runs in the background. What the app wants Home to show while it
isn't running, it publishes ([content](content.md)); the shell keeps it.

## Rules

- Draw everything at 1920x1080 in Slint's logical pixels; the shell sets
  the scale for 4K. Use the design system's tokens (`Theme`) and
  components, so the app looks and moves like the system.
- Never block the UI thread: work goes on threads, results come back with
  `slint::invoke_from_event_loop`.
- Back always goes back, and on the first screen it closes the app.
- Keep what must survive in `app.local_storage()`, and what can be
  fetched again in `app.cache_storage()`, which the system empties when it
  needs the room ([storing data](storage.md)). Both are the app's alone.
