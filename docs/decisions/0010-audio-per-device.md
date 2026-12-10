# 0010: Audio settings belong to the output device

**Decision.** Settings has separate Display and Sound categories, and every
audio setting is per output device: a TV or AV receiver on HDMI, a USB
headset, DAC or speaker. Each device keeps its own

- **name**: the one it gives itself (from its ELD, USB descriptors or
  Bluetooth), or one the user types on its page (`display_name`), shown
  wherever the device is named (lists, Audio output, "Sound on", the
  volume, the player's information panel); clearing it brings its own
  back. Diagnostics shows the device's own;
- **Surround sound**: Auto (pass through the formats it decodes, decode
  the rest), Decode to PCM (multichannel PCM, never a bitstream), Stereo;
- **passthrough formats**: each format the device advertises (and
  `policy/audio-formats.toml` allows) can be turned off for that device;
- **audio delay** (lip sync), -100 to +300 ms;
- **volume**, while it gets PCM only (decision 0015);
- **PCM** (shown while no format passes through to it: Surround sound is
  Decode to PCM or Stereo, every format is off, or it decodes none):
  - *Sample rate*: Auto (the content's rate where the device takes it and
    `pcm_rates` allows it, else 48 kHz) or one fixed rate, everything
    resampled to it;
  - *Bit depth*: Auto (24 bits for content finer than 16: high-resolution
    lossless, and the float that lossy decoders give; 16 bits for 16-bit
    content) or 16, 24 or 32 bits. Down to 16 bits is dithered. 24 and 32
    travel as S32_LE; `plughw` converts for a device that wants S24_3LE;
  - *Channels*: Auto (the content's, up to what the device takes), or at
    most Stereo, 5.1 or 7.1, mixing down content with more. Surround sound
    Stereo still means two.

  Only values the device lists (its ELD, USB descriptors, codec, or the
  Bluetooth stream) and `audio-formats.toml` allows are offered; a saved
  value the device doesn't take counts as Auto and stays saved. The
  player follows the device and its settings while a video plays (it
subscribes to audiod, which says when they change) and picks the format again from where it is.

Plug the headset in and its settings apply; unplug it and the TV's are
back. Devices are remembered while unplugged (listed as "Not connected",
still editable) until "Forget this device".

**Disabled devices.** A device the user doesn't want (a laptop's own
jack) can be disabled on its page ("Disable this device", above Forget;
`disabled`): audiod never makes it the active output, Auto or chosen (with
only disabled ones connected, sound goes nowhere), and it is left out of
Quick settings and of Settings > Sound's list and Audio output. Sound >
Disabled devices, last on Sound, lists them; "Use this device again" on a
device's page brings it back. Disabling the chosen output sets Audio
output back to Auto.

**Identity.** A device is keyed by who it is, not where it is plugged:
`hdmi:<EDID manufacturer+product>:<name>` from the ELD, and
`usb:<vendor:product>:<name>` for USB audio. Moving the receiver to
another HDMI port keeps its settings. Two identical devices plugged in at
once get `#2`; two identical headsets used one at a time share settings.

**Which device plays.** Settings > Sound > Audio output: Auto (the device
plugged in last; at boot a USB device counts as plugged in after HDMI) or a
specific device, used whenever it is connected. The shell says "Sound on
<device>" when it changes.

A TV's ELD goes away for a moment while the display changes mode (refresh
rate matched to a film, a resolution chosen in Settings). An HDMI output
whose ELD went away is still taken as connected for 4 seconds, in its place
in Auto's order, so sound doesn't move to another device and the TV isn't
taken for one plugged in again. The player tries again to open an output it
couldn't open (every 500 ms) or that failed while playing (issue #96).

**Who applies it.** audiod reads the settings file whenever the shell
writes it (and looks at its outputs again when a card, jack, ELD or
Bluetooth device changes; decision 0020), and reports per output what will actually happen: `passthrough` (formats
sent as bitstreams with this device's settings), `max_pcm_channels`,
`pcm_rate` and `pcm_sample_bits` (None: Auto), `delay_ms`, next to what
the device supports (`pcm_rates`, `pcm_bits`, `pcm_channels`: what
Settings offers). The player asks audiod and
follows it; `matte_alsa::decide` makes the per-stream choice from the same
settings (tested). The shell only edits settings and remembers devices.

**Migration.** Files with the former global `surround` and
`audio_delay_ms` still load; the old surround mode becomes the default for
devices seen from then on, and neither key is written again.

Formats on for a device are passed through to it untouched (decision
0014). Bluetooth headphones and speakers are outputs like the others
(decision 0011).
