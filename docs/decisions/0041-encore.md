# 0041: Encore, and sound an app makes itself

**Decision.** Encore (`dev.ghadisaab.encore`,
[GhadiSaab/tvos-encore](https://github.com/GhadiSaab/tvos-encore)) is an
App Store app that makes the TV a Spotify Connect speaker. It runs
Spotify's own headless Connect player, **Soloist**, and is its screen. For
it, TV OS gets an **audio stream**: an app on screen hands sound it makes
to the system player, without the player screen
([Sound](../apps/audio.md)).

## Why Soloist

- It is Spotify's official Connect receiver for devices without a
  screen of their own: no reverse-engineered client, and playing needs
  no Web API quota or OAuth client. The viewer picks the TV in the
  Spotify app on their phone, as with any speaker; Free and Premium
  accounts can listen once it is set up. (Encore's own browsing, search
  and library use the Web API through a free app each household makes on
  the same site, signed in from the phone with PKCE: no secret.)
- Setting up takes a key, made once by a Premium account on Spotify's
  developer site. The viewer pastes it on their phone, on any network:
  the TV's QR code opens Encore's page on GitHub Pages, and the key comes
  back through a public relay (ntfy.sh) sealed with AES-GCM under a key
  that only the QR code holds. The TV serves nothing. The key is a
  secret: kept in the app's data, 0600, never logged.
- Soloist may not be redistributed. Neither TV OS nor Encore's package
  carries it: Encore downloads it from Spotify's CDN into its own data,
  keeps the last build that worked, looks for a new one every few days
  (ETag) and swaps it in at once. A build stops working 90 days after it
  was made; Encore warns before then if updates keep failing.
- Encore starts it as a child process with its control WebSocket on
  `127.0.0.1` (a free port, read back from its data folder), its data and
  cache inside Encore's, and stops it when Encore stops.

## The audio bridge

Soloist plays through PulseAudio or PipeWire, loaded at run time; TV OS
has neither (decision 0001) and doesn't get them. Encore's package
carries its own `lib/libpulse.so.0`: a small library that implements
exactly the part of PulseAudio's asynchronous API Soloist uses, found
through `LD_LIBRARY_PATH` for the Soloist process only. It passes the
sound on to Encore, which writes it into its audio stream. Nothing is
installed on the system, and no other program sees it.

Soloist also needs `libatomic.so.1`, which the image already has (the
external toolchain's runtime, copied by Buildroot), and the system
certificates (`SSL_CERT_FILE`).

## The audio stream

- `AppRequest::Audio(AudioRequest::{Start { rate, channels }, Pause,
  Resume, Stop})` and `AppEvent::Audio(AudioEvent::{Started { path },
  Ended { error }})`; `Welcome::features` lists `"audio-stream"`, so an
  app tells a shell that has it from an older one.
- The shell makes a small pipe in its run folder and opens the player on
  it as a live, sound-only custom input: a WAV header, then S16LE samples.
  Live inputs keep 250 ms decoded ahead rather than the video player's 2 s.
  The player reads it like any other input and plays it
  through the same output stage (the viewer's device, resampling, volume,
  delay, Bluetooth). It plays at once, without a display plan.
- One player: the stream is the app on top's only. It ends when the
  app stops it or closes the pipe, leaves the top (Back, Home, another
  app), or anything else plays.
- Pause is immediate (the player holds its device). Dropping what is
  queued (a skip, a seek) is a new stream: what was queued, 250 ms at
  most, is dropped with the old one.

## Not now

- **Music after leaving the app.** Apps run only while on screen
  (decision 0022), so the music stops when Encore closes. A background
  audio app is a later decision.
- **Sandboxed apps** (decision 0037) see only their own `/run`, not the
  shell's run folder where the stream's pipe is made. Encore installs from
  GitHub releases and isn't sandboxed; handing the pipe to a sandboxed app
  (appd binding it, or passing its descriptor) is a later change.
- Volume from the phone is Soloist's own (it scales the samples); the
  TV's volume stays the viewer's.
