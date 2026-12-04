# Architecture

TV OS is a normal Linux base, configured deliberately, with a small core of
our own code where display, video timing, input and audio decisions happen.
Rule: use software that does work when told and exposes its decisions as
settings we control; own the code wherever policy lives.

## Layers

| Layer | What | Who decides |
|---|---|---|
| Firmware / boot | UEFI boots the kernel's EFI stub directly (no menu); QEMU boots `-kernel` | board config |
| Kernel | tinyconfig + shared and per-board fragments, no modules; firmware built in | `external/board/{common,*}/linux.fragment`, `firmware.list` |
| PID 1 | `tvos-init`: mounts, ordered start, supervision, shutdown | `/etc/tvos/services.toml` |
| Policy | display modes, audio formats, storage, HDMI capture, keymaps | `policy/*.toml` |
| Services | `shell`, `player`, `netd`, `btd`, `devd`, `audiod`, `cecd` | our code |
| Third-party daemons | `dbus-daemon`, `iwd` (Wi-Fi), `bluetoothd` (BlueZ), `bluealsa` (A2DP) | started and supervised by init; driven by netd, btd and audiod |
| UI | Slint, used only as a renderer; we own KMS and evdev | `src/ui/*.slint` |

## Processes

```
                          tvos-init (PID 1)
   ┌─────────┬─────────┬─────────┼─────────┬─────────┬─────────┐
 shell     player    netd      btd       devd     audiod     cecd
 KMS+evdev FFmpeg,   DHCPv4,   pairing,  netlink, outputs,  /dev/cec*
 Slint UI  clock,    Wi-Fi     agent     USB,     ELD,      remote
 present   ALSA      (iwd)     (BlueZ)   drives   bluealsa  keys
   ▲  ▲       │         │         │         │        │         │
   │  └───────┴─────────┴─────────┴─────────┴────────┴─────────┘
   │        JSON lines over Unix sockets in /run/tvos
   ├── evdev (/dev/input) for remotes, keyboards and controllers
   └── video frames from the player (memory-mapped frame ring)

 netd, btd and audiod talk D-Bus to iwd, bluetoothd and bluealsa.
```

* Every process owns one socket, `/run/tvos/<name>.sock`. Messages are the
  enums in `src/lib/ipc/src/proto.rs`, one JSON document per line.
* The shell owns the display (decision 0002). The player decodes into a
  shared frame ring and sends position and stream info; the shell shows
  each frame when it is due and decides display mode changes (decisions
  0003, 0004, 0007).
* devd discovers HDMI capture devices and paired ALSA capture inputs from
  kernel uevents and publishes each complete inventory change. The
  player's live session sends the newest V4L2 frame through the shared
  video ring and forwards short PCM chunks to audiod's active output
  (decision 0021). Device, settings and service updates wake their
  consumers rather than being polled (decision 0020).
* A service that exits is restarted by init with backoff (100 ms doubling
  to 10 s). The shell is started first so the splash is on screen within a
  second of the kernel handing over.

## Boot, as the user sees it

1. Firmware logo (UEFI, or nothing in QEMU).
2. Kernel draws nothing: no VT, no fbcon, no logo; console on serial.
3. `tvos-init` starts the shell before anything else.
4. The shell keeps the firmware's display mode if `display-modes.toml`
   accepts it (no blanking), draws the splash as its first frame, then fades
   into Home after 1.2 s.
5. Panics are drawn by the kernel's DRM panic handler instead of a frozen
   frame.

## The UI

`src/ui/` holds the design system as Slint: `theme.slint` (tokens from the
"TV OS — Launcher & Design System" canvas), `components.slint` (buttons,
tiles, rows, switches, nav items, quick tiles, hints, toasts, dialog
buttons) and one file per screen. Everything is drawn at 1920x1080 and
scaled by the window scale factor for 2160p.

All focus and navigation logic is a pure state machine in
`src/bin/shell/src/nav.rs`; the `.slint` files only render it. That keeps
D-pad behaviour unit-tested and the views dumb.

Backends (`src/bin/shell/src/platform/`):

* `kms`: the device. Opens `/dev/dri/card*`, picks the mode, presents dumb
  buffers (page flips on real GPUs, damage copies on virtual ones; decision
  0007), reads `/dev/input/event*` directly with key repeat at the design
  system's 8 steps/s. `video.rs` puts the player's frames under the UI,
  on a display plane when it can (decision 0017).
* desktop (in `main.rs`): a Slint window on a development PC; keyboard =
  remote.
* `headless`: renders PNGs from a scripted key sequence with simulated
  time; used for screenshots and UI regression checks.

## Input

The shell watches `/dev/input` for devtmpfs nodes and reads their evdev
capabilities. `tvos-input` identifies keyboards by their letter keys,
gamepads by their buttons or hat axes, and remotes by their navigation,
selection and media keys. The type is per node, so a separate media-key
node works even when it has no arrows or Enter. BlueZ and uhid supply
Bluetooth HID nodes. USB devices use the same path.

`policy/keymaps/evdev.toml` maps dedicated navigation and media keys
by name or kernel key code. `gamepad.toml` maps gamepad buttons, including D-pad presses synthesized
from hats and sticks. Only a keyboard supplies physical keys and its own
modifier state for text entry. The shell uses the saved layout's table
when it handles a key, so changes apply immediately. `keyboard.toml`
maps letter shortcuts in both the device and desktop backends. Missing
or invalid shortcut and gamepad maps are treated as empty. After dropped
events, the shell reads the keyboard's held modifiers and lock state
again. Repeat
belongs to the device and control that started it and stops when the
device goes away or drops events.

HDMI-CEC stays in cecd. It brings up Pulse-Eight serial adapters, reads
`/dev/cec*` and maps received operands through `cec.toml` to the same
shell actions. It sets the Pulse-Eight physical address from the
display's EDID whenever a display is plugged or changes (DRM uevents) and answers Request Active Source while the
box is selected. See [decision 0018](decisions/0018-input-devices.md).

## What this build does not do yet

Stated plainly so nothing pretends otherwise:

* **Tone mapping on the GPU** beyond HDR10 with the Natural curve: other
  curves, HLG, drivers without the VA-API filter (AMD) and frames that
  can't go on a display plane use the CPU (decisions 0012, 0017).
* **A media library, search, profiles, a photo viewer.** The only apps
  are Files, Settings and HDMI.
* **UI sounds.**
* **Updates** (A/B with RAUC or SWUpdate).
* **Raspberry Pi 5 target.** Only the board notes exist.
