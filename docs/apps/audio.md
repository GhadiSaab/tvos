# Sound

Only the system player makes sound on TV OS ([decision 0001](../decisions/0001-no-pipewire.md)):
it follows the output the viewer chose, Bluetooth, the volume of each
device and its delay. An app that makes its own sound (a music service's
player, a synthesiser) hands it to the player through an **audio stream**
([decision 0041](../decisions/0041-encore.md)). Unlike `play`, the stream
doesn't take the screen: the app stays on it and keeps drawing.

```rust
use tvos_app::{audio, AudioEvent, Event};

if app.has_feature(audio::FEATURE) {
    app.audio_start(44_100, 2);
}

app.run(move |event| match event {
    Event::Audio(AudioEvent::Started { path }) => {
        // On a thread of the app's: writing waits while the player is full.
        std::thread::spawn(move || {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let mut w = audio::Writer::open(&path, 44_100, 2, std::time::Duration::from_secs(5), &cancel)?;
            loop {
                let samples: Vec<i16> = make_some_sound();
                w.write(&samples)?; // an error: the stream is over
            }
        });
    }
    Event::Audio(AudioEvent::Ended { error }) => { /* say `error` if any */ }
    _ => {}
});
```

- `audio_start(rate, channels)` opens a stream: interleaved signed 16-bit
  little-endian samples at `rate` (8 to 192 kHz) and `channels` (1 to 8).
  The shell answers `AudioEvent::Started { path }`, a pipe the app writes
  into: `audio::Writer` writes the WAV header, then the samples. A stream
  already open ends first.
- A live stream keeps at most 250 ms decoded ahead, and its pipe is kept
  small. The producer still has its own buffering, but the TV OS player
  adds no 2 s video-playback queue. Writes block once the pipe is full,
  which paces the app.
- `audio_pause()` holds the sound at once, `audio_resume()` goes on.
  To drop what is queued (a new track, a seek), stop the stream and start
  another.
- `audio_stop()`, or closing the pipe, ends it: `AudioEvent::Ended { error: None }`.
- Only for the app on screen. The stream ends, with `Ended`, when the app
  leaves the top (Back, Home, another app opens over it), when anything
  else plays (`play`, a file), or when the player can't read it
  (`error` says why, in words for the viewer).
- An older shell doesn't have it: check `app.has_feature(audio::FEATURE)`.
  A headless run (docs/apps/testing.md) logs the requests.

Nothing plays once the app is closed: apps run only while on screen
([decision 0022](../decisions/0022-apps.md)).
