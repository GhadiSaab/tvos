use crate::{Bus, DeviceKind, InputDevice, InputEvent, KeyboardKey, Repeater};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use matte_ipc::Action;
use matte_policy::Keymap;

const EV_SYN: u16 = 0x00;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_LED: u16 = 0x11;
const LED_CAPSL: u16 = 1;
const KEY_Q: u16 = 16;
const KEY_A: u16 = 30;
const KEY_Z: u16 = 44;
const KEY_SPACE: u16 = 57;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_CAPSLOCK: u16 = 58;
const KEY_LEFTCTRL: u16 = 29;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_LEFTALT: u16 = 56;
const KEY_RIGHTALT: u16 = 100;
const MODIFIER_KEYS: [u16; 6] = [
    KEY_LEFTSHIFT,
    KEY_RIGHTSHIFT,
    KEY_LEFTCTRL,
    KEY_RIGHTCTRL,
    KEY_LEFTALT,
    KEY_RIGHTALT,
];
const KEY_POWER: u16 = 116;
const BTN_TRIGGER: u16 = 0x120;
const BTN_SOUTH: u16 = 0x130;
const BTN_DPAD_UP: u16 = 0x220;
const BTN_DPAD_DOWN: u16 = 0x221;
const BTN_DPAD_LEFT: u16 = 0x222;
const BTN_DPAD_RIGHT: u16 = 0x223;
const KEY_MAX: usize = 0x2ff;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

/// Names of the key codes our keymaps may refer to (linux/input-event-codes.h).
const KEY_NAMES: &[(u16, &str)] = &[
    (1, "KEY_ESC"),
    (2, "KEY_1"),
    (3, "KEY_2"),
    (4, "KEY_3"),
    (5, "KEY_4"),
    (6, "KEY_5"),
    (7, "KEY_6"),
    (8, "KEY_7"),
    (9, "KEY_8"),
    (10, "KEY_9"),
    (11, "KEY_0"),
    (12, "KEY_MINUS"),
    (13, "KEY_EQUAL"),
    (16, "KEY_Q"),
    (17, "KEY_W"),
    (18, "KEY_E"),
    (19, "KEY_R"),
    (20, "KEY_T"),
    (21, "KEY_Y"),
    (22, "KEY_U"),
    (23, "KEY_I"),
    (24, "KEY_O"),
    (25, "KEY_P"),
    (26, "KEY_LEFTBRACE"),
    (27, "KEY_RIGHTBRACE"),
    (30, "KEY_A"),
    (31, "KEY_S"),
    (32, "KEY_D"),
    (33, "KEY_F"),
    (34, "KEY_G"),
    (35, "KEY_H"),
    (36, "KEY_J"),
    (37, "KEY_K"),
    (38, "KEY_L"),
    (39, "KEY_SEMICOLON"),
    (40, "KEY_APOSTROPHE"),
    (41, "KEY_GRAVE"),
    (42, "KEY_LEFTSHIFT"),
    (43, "KEY_BACKSLASH"),
    (44, "KEY_Z"),
    (45, "KEY_X"),
    (46, "KEY_C"),
    (47, "KEY_V"),
    (48, "KEY_B"),
    (49, "KEY_N"),
    (50, "KEY_M"),
    (51, "KEY_COMMA"),
    (52, "KEY_DOT"),
    (53, "KEY_SLASH"),
    (54, "KEY_RIGHTSHIFT"),
    (14, "KEY_BACKSPACE"),
    (28, "KEY_ENTER"),
    (57, "KEY_SPACE"),
    (86, "KEY_102ND"),
    (96, "KEY_KPENTER"),
    (102, "KEY_HOME"),
    (103, "KEY_UP"),
    (105, "KEY_LEFT"),
    (106, "KEY_RIGHT"),
    (108, "KEY_DOWN"),
    (113, "KEY_MUTE"),
    (114, "KEY_VOLUMEDOWN"),
    (115, "KEY_VOLUMEUP"),
    (116, "KEY_POWER"),
    (119, "KEY_PAUSE"),
    (127, "KEY_COMPOSE"),
    (128, "KEY_STOP"),
    (139, "KEY_MENU"),
    (158, "KEY_BACK"),
    (164, "KEY_PLAYPAUSE"),
    (168, "KEY_REWIND"),
    (172, "KEY_HOMEPAGE"),
    (207, "KEY_PLAY"),
    (208, "KEY_FASTFORWARD"),
    (0x160, "KEY_OK"),
    (0x166, "KEY_INFO"),
    (0x170, "KEY_LANGUAGE"),
    (0x172, "KEY_SUBTITLE"),
    (0x188, "KEY_AUDIO"),
    (0x161, "KEY_SELECT"),
    (104, "KEY_PAGEUP"),
    (109, "KEY_PAGEDOWN"),
    (0x16a, "KEY_PROGRAM"),
    (0x16d, "KEY_EPG"),
    (0x192, "KEY_CHANNELUP"),
    (0x193, "KEY_CHANNELDOWN"),
    // Game controllers. Positional names: SOUTH is the bottom face button
    // (A on Xbox, Cross on PlayStation). Generic HID joysticks number
    // their buttons from TRIGGER instead.
    (0x120, "BTN_TRIGGER"),
    (0x121, "BTN_THUMB"),
    (0x130, "BTN_SOUTH"),
    (0x131, "BTN_EAST"),
    (0x133, "BTN_NORTH"),
    (0x134, "BTN_WEST"),
    (0x136, "BTN_TL"),
    (0x137, "BTN_TR"),
    (0x13a, "BTN_SELECT"),
    (0x13b, "BTN_START"),
    (0x13c, "BTN_MODE"),
    (0x220, "BTN_DPAD_UP"),
    (0x221, "BTN_DPAD_DOWN"),
    (0x222, "BTN_DPAD_LEFT"),
    (0x223, "BTN_DPAD_RIGHT"),
];

pub fn key_name(code: u16) -> Option<&'static str> {
    KEY_NAMES.iter().find(|(c, _)| *c == code).map(|(_, n)| *n)
}

/// Resolve policy once at startup. Numeric entries can add any kernel
/// code and take precedence over a name for the same key.
fn evdev_actions(map: &Keymap) -> HashMap<u16, Action> {
    let mut actions: HashMap<_, _> = KEY_NAMES
        .iter()
        .filter_map(|&(code, name)| map.lookup(name).map(|action| (code, action)))
        .collect();
    actions.extend(map.keys.iter().filter_map(|(key, &action)| {
        let code: u16 = key.parse().ok()?;
        (usize::from(code) <= KEY_MAX).then_some((code, action))
    }));
    actions
}

/// `struct input_event` on 64-bit Linux.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawEvent {
    tv_sec: libc::c_long,
    tv_usec: libc::c_long,
    kind: u16,
    code: u16,
    value: i32,
}

const fn ioc_read(nr: u8, size: usize) -> libc::c_ulong {
    ((2 as libc::c_ulong) << 30)
        | ((size as libc::c_ulong) << 16)
        | ((b'E' as libc::c_ulong) << 8)
        | nr as libc::c_ulong
}

fn device_name(f: &File) -> String {
    let mut buf = [0u8; 256];
    // EVIOCGNAME(len)
    let r = unsafe { libc::ioctl(f.as_raw_fd(), ioc_read(0x06, buf.len()), buf.as_mut_ptr()) };
    if r <= 0 {
        return "unknown".into();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(r as usize);
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// EVIOCGID: how the device is attached and who made it (`struct
/// input_id`: bustype, vendor, product, version).
fn device_id(f: &File) -> Option<[u16; 4]> {
    let mut id = [0u16; 4];
    let r = unsafe {
        libc::ioctl(
            f.as_raw_fd(),
            ioc_read(0x02, std::mem::size_of_val(&id)),
            id.as_mut_ptr(),
        )
    };
    (r >= 0).then_some(id)
}

/// A device's stable key (`InputDevice::key`).
pub fn device_key(bus: Bus, vendor: u16, product: u16, name: &str) -> String {
    let bus = match bus {
        Bus::Usb => "usb",
        Bus::Bluetooth => "bluetooth",
        Bus::BuiltIn => "built-in",
        Bus::Virtual => "virtual",
        Bus::Other => "other",
    };
    format!("{bus}:{vendor:04x}:{product:04x}:{name}")
}

fn classify(
    has: impl Fn(u16) -> bool,
    has_hat: bool,
    remote: &HashMap<u16, Action>,
) -> Option<DeviceKind> {
    if [KEY_Q, KEY_A, KEY_Z, KEY_SPACE].into_iter().all(&has) {
        Some(DeviceKind::Keyboard)
    } else if has_hat
        || [
            BTN_SOUTH,
            BTN_TRIGGER,
            BTN_DPAD_UP,
            BTN_DPAD_DOWN,
            BTN_DPAD_LEFT,
            BTN_DPAD_RIGHT,
        ]
        .into_iter()
        .any(&has)
    {
        Some(DeviceKind::Gamepad)
    } else if remote.keys().any(|&code| code != KEY_POWER && has(code)) {
        Some(DeviceKind::Remote)
    } else {
        None
    }
}

fn bits<const N: usize>(file: &File, nr: u8) -> std::io::Result<[u8; N]> {
    let mut bits = [0; N];
    let r = unsafe { libc::ioctl(file.as_raw_fd(), ioc_read(nr, N), bits.as_mut_ptr()) };
    if r < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(bits)
    }
}

fn has_bit(bits: &[u8], code: u16) -> bool {
    bits[usize::from(code) / 8] & (1 << (code % 8)) != 0
}

fn kind(f: &File, remote: &HashMap<u16, Action>) -> std::io::Result<Option<DeviceKind>> {
    // EVIOCGBIT(EV_KEY, len)
    let keys = bits::<{ KEY_MAX / 8 + 1 }>(f, 0x20 + EV_KEY as u8)?;
    let has_hat = abs_range(f, ABS_HAT0X).is_some() || abs_range(f, ABS_HAT0Y).is_some();
    Ok(classify(|code| has_bit(&keys, code), has_hat, remote))
}

#[derive(Default)]
struct Modifiers {
    held: [bool; MODIFIER_KEYS.len()],
    caps_lock: bool,
}

impl Modifiers {
    fn key(&mut self, code: u16, pressed: bool) -> bool {
        if code == KEY_CAPSLOCK {
            self.caps_lock ^= pressed;
        } else if let Some(i) = MODIFIER_KEYS.iter().position(|&key| key == code) {
            self.held[i] = pressed;
        } else {
            return false;
        }
        true
    }

    fn resync(&mut self, keys: Option<&[u8]>, caps_led: Option<bool>) {
        self.held = MODIFIER_KEYS.map(|code| keys.is_some_and(|bits| has_bit(bits, code)));
        self.caps_lock = caps_led.unwrap_or(self.caps_lock);
    }

    fn stroke(&self, name: &'static str) -> KeyboardKey {
        let [left_shift, right_shift, left_ctrl, right_ctrl, left_alt, right_alt] = self.held;
        let ctrl = left_ctrl || right_ctrl;
        KeyboardKey {
            device: 0,
            name,
            shift: left_shift || right_shift,
            alt_gr: right_alt || ctrl && left_alt,
            ctrl,
            caps_lock: self.caps_lock,
        }
    }
}

fn resync_keyboard(file: &File, keys: &mut Modifiers, caps_led: bool) {
    // EVIOCGKEY and EVIOCGLED. The lock state is ours on devices without
    // a writable Caps Lock LED.
    let held = bits::<{ KEY_MAX / 8 + 1 }>(file, 0x18).ok();
    let caps = caps_led
        .then(|| bits::<1>(file, 0x19).ok())
        .flatten()
        .map(|leds| has_bit(&leds, LED_CAPSL));
    keys.resync(held.as_ref().map(|bits| bits.as_slice()), caps);
}

fn set_caps_led(mut file: &File, enabled: bool) -> std::io::Result<()> {
    let events = [
        RawEvent {
            kind: EV_LED,
            code: LED_CAPSL,
            value: i32::from(enabled),
            ..Default::default()
        },
        RawEvent {
            kind: EV_SYN,
            code: SYN_REPORT,
            ..Default::default()
        },
    ];
    let bytes = unsafe {
        std::slice::from_raw_parts(events.as_ptr().cast::<u8>(), std::mem::size_of_val(&events))
    };
    file.write_all(bytes)
}

/// An axis' range (EVIOCGABS), or None if the device has no such axis.
fn abs_range(f: &File, axis: u16) -> Option<(i32, i32)> {
    // struct input_absinfo: value, minimum, maximum, fuzz, flat, resolution.
    let mut info = [0i32; 6];
    let r = unsafe {
        libc::ioctl(
            f.as_raw_fd(),
            ioc_read(0x40 + axis as u8, std::mem::size_of_val(&info)),
            info.as_mut_ptr(),
        )
    };
    (r >= 0 && info[2] > info[1]).then_some((info[1], info[2]))
}

/// A controller's analog stick and hat, turned into D-pad presses: one
/// direction per axis at a time, like the buttons.
#[derive(Debug, Default)]
struct Pad {
    /// Left stick ranges (X, Y).
    stick: [Option<(i32, i32)>; 2],
    /// Current direction per axis (-1, 0, 1): stick X, stick Y, hat X, hat Y.
    dir: [i8; 4],
}

impl Pad {
    /// The D-pad key events (code, pressed) for one absolute-axis event.
    fn axis(&mut self, code: u16, value: i32) -> Vec<(u16, i32)> {
        let (slot, new) = match code {
            ABS_X | ABS_Y => {
                let i = (code - ABS_X) as usize;
                let Some((min, max)) = self.stick[i] else {
                    return vec![];
                };
                // -1..1 from the centre. Pressed past 60%, released under
                // 30%: a stick resting near the threshold doesn't chatter.
                let v = (2.0 * (i64::from(value) - i64::from(min)) as f32
                    / (i64::from(max) - i64::from(min)) as f32)
                    - 1.0;
                let old = self.dir[i];
                let new = if v > 0.6 {
                    1
                } else if v < -0.6 {
                    -1
                } else if v.abs() < 0.3 {
                    0
                } else {
                    old
                };
                (i, new)
            }
            ABS_HAT0X | ABS_HAT0Y => (2 + (code - ABS_HAT0X) as usize, value.signum() as i8),
            _ => return vec![],
        };
        let old = std::mem::replace(&mut self.dir[slot], new);
        if old == new {
            return vec![];
        }
        let key = |d: i8| match (slot % 2, d) {
            (0, -1) => BTN_DPAD_LEFT,
            (0, _) => BTN_DPAD_RIGHT,
            (_, -1) => BTN_DPAD_UP,
            _ => BTN_DPAD_DOWN,
        };
        let mut out = Vec::new();
        if old != 0 {
            out.push((key(old), 0));
        }
        if new != 0 {
            out.push((key(new), 1));
        }
        out
    }
}

struct Device {
    id: u64,
    path: PathBuf,
    info: InputDevice,
    file: File,
    pad: Option<Pad>,
    keyboard: Option<Modifiers>,
    caps_led: bool,
    /// The kernel dropped events (SYN_DROPPED): ignore the rest of that
    /// packet, up to the next SYN_REPORT.
    dropping: bool,
}

/// Without inotify (an odd development kernel), how often /dev/input is
/// read again for new devices. With it, it is read only when it changes
/// (a node made, removed, or its permissions set, which also covers a node
/// that couldn't be opened when it appeared).
const RESCAN_POLLING: Duration = Duration::from_secs(2);

/// inotify on the input directory: a new device is seen at once.
/// ATTRIB: devtmpfs creates the node, then its mode may change.
fn dir_watch(dir: &Path) -> Option<matte_watch::DirWatch> {
    let mask = matte_watch::IN_CREATE
        | matte_watch::IN_ATTRIB
        | matte_watch::IN_DELETE
        | matte_watch::IN_MOVED_TO;
    match matte_watch::DirWatch::new(dir, mask) {
        Ok(w) => Some(w),
        Err(e) => {
            log::warn!(
                "input: no inotify on {} ({e}); looking for devices every {RESCAN_POLLING:?}",
                dir.display()
            );
            None
        }
    }
}

/// Reads every remote, keyboard and game controller under a directory.
pub struct EvdevReader {
    dir: PathBuf,
    keymap: HashMap<u16, Action>,
    gamepad: HashMap<u16, Action>,
    devices: Vec<Device>,
    /// Nodes that aren't remotes, keyboards or controllers, with their
    /// inode: a node recreated for another device has a new one.
    ignored: Vec<(PathBuf, u64)>,
    repeater: Repeater,
    /// A release must match the control that started the repeat.
    repeat_from: Option<(u64, u16, u16)>, // device, event type, physical code
    next_id: u64,
    last_scan: Option<Instant>,
    watch: Option<matte_watch::DirWatch>,
    /// A device came or went since `take_devices_changed`.
    devices_changed: bool,
}

impl EvdevReader {
    pub fn new(dir: impl AsRef<Path>, keymap: Keymap, gamepad: Keymap) -> Self {
        let (delay, rate) = keymap
            .repeat
            .as_ref()
            .map(|r| (r.delay_ms, r.rate_hz))
            .unwrap_or((400, 8));
        Self {
            dir: dir.as_ref().into(),
            keymap: evdev_actions(&keymap),
            gamepad: evdev_actions(&gamepad),
            devices: Vec::new(),
            ignored: Vec::new(),
            repeater: Repeater::new(delay, rate),
            repeat_from: None,
            next_id: 0,
            last_scan: None,
            watch: dir_watch(dir.as_ref()),
            devices_changed: true,
        }
    }

    /// The devices in use, in the order they were found.
    pub fn devices(&self) -> Vec<InputDevice> {
        self.devices.iter().map(|d| d.info.clone()).collect()
    }

    /// The devices in use, if they changed since the last call.
    pub fn take_devices_changed(&mut self) -> Option<Vec<InputDevice>> {
        std::mem::take(&mut self.devices_changed).then(|| self.devices())
    }

    /// Pick up devices plugged in since the last scan. Cheap; called when
    /// inotify says the directory changed, and every so often anyway.
    fn rescan(&mut self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        use std::os::unix::fs::MetadataExt;
        let ino = |p: &Path| std::fs::metadata(p).map(|m| m.ino()).ok();
        // A node that went away (a mouse unplugged) frees its name: the
        // next device given it must be looked at, not skipped.
        self.ignored.retain(|(p, i)| ino(p) == Some(*i));
        for e in entries.flatten() {
            let path = e.path();
            let is_event = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("event"));
            if !is_event
                || self.devices.iter().any(|d| d.path == path)
                || self.ignored.iter().any(|(p, _)| *p == path)
            {
                continue;
            }
            let mut options = std::fs::OpenOptions::new();
            options.read(true).custom_flags_nonblock();
            let opened = options
                .write(true)
                .open(&path)
                .map(|file| (file, true))
                .or_else(|_| options.write(false).open(&path).map(|file| (file, false)));
            let (file, writable) = match opened {
                Ok(opened) => opened,
                Err(e) => {
                    log::debug!("input: cannot open {}: {e}", path.display());
                    continue;
                }
            };
            let name = device_name(&file);
            let kind = match kind(&file, &self.keymap) {
                Ok(kind) => kind,
                Err(e) => {
                    log::debug!("input: cannot read capabilities of {}: {e}", path.display());
                    None
                }
            };
            if let Some(kind) = kind {
                log::info!("input: using {} ({name}, {kind:?})", path.display());
                let pad = (kind == DeviceKind::Gamepad).then(|| Pad {
                    stick: [abs_range(&file, ABS_X), abs_range(&file, ABS_Y)],
                    ..Default::default()
                });
                let caps_led = kind == DeviceKind::Keyboard
                    && writable
                    && bits::<1>(&file, 0x20 + EV_LED as u8)
                        .is_ok_and(|leds| has_bit(&leds, LED_CAPSL));
                let keyboard = (kind == DeviceKind::Keyboard).then(|| {
                    let mut keys = Modifiers::default();
                    resync_keyboard(&file, &mut keys, caps_led);
                    keys
                });
                self.next_id += 1;
                let id = device_id(&file);
                let bus = id.map_or(Bus::Other, |i| Bus::from_bustype(i[0]));
                let (vendor, product) = id.map_or((0, 0), |i| (i[1], i[2]));
                let info = InputDevice {
                    key: device_key(bus, vendor, product, &name),
                    id: self.next_id,
                    name,
                    kind,
                    bus,
                };
                self.devices.push(Device {
                    id: self.next_id,
                    path,
                    info,
                    file,
                    pad,
                    keyboard,
                    caps_led,
                    dropping: false,
                });
                self.devices_changed = true;
            } else {
                log::debug!("input: ignoring {} ({name})", path.display());
                if let Ok(metadata) = file.metadata() {
                    self.ignored.push((path, metadata.ino()));
                }
            }
        }
    }

    /// Block until at least one event is available, then return the batch.
    pub fn next_events(&mut self) -> Vec<InputEvent> {
        loop {
            let now = Instant::now();
            // Watched: at start, then only on the watch's events.
            let every = if self.watch.is_some() {
                None
            } else {
                Some(RESCAN_POLLING)
            };
            let due = match (self.last_scan, every) {
                (None, _) => true,
                (Some(t), Some(every)) => now.duration_since(t) > every,
                (Some(_), None) => false,
            };
            if due {
                self.rescan();
                self.last_scan = Some(now);
            }
            let timeout = match (self.repeater.timeout(now), every) {
                (Some(r), Some(e)) => Some(r.min(e)),
                (r, e) => r.or(e),
            };
            let timeout_ms = timeout.map_or(-1, |t| t.as_millis().min(i32::MAX as u128) as i32);
            let mut fds: Vec<libc::pollfd> = self
                .devices
                .iter()
                .map(|d| libc::pollfd {
                    fd: d.file.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            // The directory watch goes last.
            if let Some(w) = &self.watch {
                fds.push(libc::pollfd {
                    fd: w.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };

            let mut out = Vec::new();
            let mut dead = Vec::new();
            for (i, pfd) in fds.iter().take(self.devices.len()).enumerate() {
                if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    dead.push(i);
                    continue;
                }
                if pfd.revents & libc::POLLIN == 0 {
                    continue;
                }
                let mut buf = [RawEvent::default(); 32];
                let bytes = unsafe {
                    std::slice::from_raw_parts_mut(
                        buf.as_mut_ptr() as *mut u8,
                        std::mem::size_of_val(&buf),
                    )
                };
                match (&self.devices[i].file).read(bytes) {
                    Ok(0) => dead.push(i),
                    Ok(n) => self.feed(
                        i,
                        &buf[..n / std::mem::size_of::<RawEvent>()],
                        Instant::now(),
                        &mut out,
                    ),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => dead.push(i),
                }
            }
            for i in dead.into_iter().rev() {
                self.remove(i);
            }
            if self.watch.as_ref().is_some_and(|w| !w.drain().is_empty()) {
                self.rescan();
                self.last_scan = Some(Instant::now());
            }
            if let Some(action) = self.repeater.poll(Instant::now()) {
                out.push(InputEvent {
                    action: Some(action),
                    repeat: true,
                    ..Default::default()
                });
            }
            // An empty batch when only the devices changed: the caller
            // picks them up with `take_devices_changed`.
            if !out.is_empty() || self.devices_changed {
                return out;
            }
        }
    }

    /// Events read from device `i`.
    fn feed(&mut self, i: usize, events: &[RawEvent], now: Instant, out: &mut Vec<InputEvent>) {
        let id = self.devices[i].id;
        for ev in events {
            let dev = &mut self.devices[i];
            if ev.kind == EV_SYN && ev.code == SYN_DROPPED {
                // The kernel's buffer overflowed: releases may be lost.
                // Forget what this device holds; keys pressed from now on
                // count again after the next SYN_REPORT.
                log::debug!("input: {} dropped events", dev.path.display());
                dev.dropping = true;
                if let Some(pad) = &mut dev.pad {
                    pad.dir = [0; 4];
                }
                self.let_go(id);
                continue;
            }
            if dev.dropping {
                if ev.kind == EV_SYN && ev.code == SYN_REPORT {
                    dev.dropping = false;
                    if let Some(keys) = &mut dev.keyboard {
                        resync_keyboard(&dev.file, keys, dev.caps_led);
                    }
                }
                continue;
            }
            let source = (id, ev.kind, ev.code);
            let keys = match ev.kind {
                EV_ABS => dev
                    .pad
                    .as_mut()
                    .map_or_else(Vec::new, |pad| pad.axis(ev.code, ev.value)),
                EV_KEY if matches!(ev.value, 0 | 1) => vec![(ev.code, ev.value)],
                _ => continue, // kernel autorepeat is ignored
            };
            for (code, value) in keys {
                if value == 0 && self.repeat_from == Some(source) {
                    self.repeater.release_all();
                    self.repeat_from = None;
                }
                let keyboard = if let Some(modifiers) = &mut dev.keyboard {
                    if modifiers.key(code, value == 1) {
                        if code == KEY_CAPSLOCK && value == 1 && dev.caps_led {
                            if let Err(e) = set_caps_led(&dev.file, modifiers.caps_lock) {
                                log::debug!(
                                    "input: cannot set Caps Lock LED on {}: {e}",
                                    dev.path.display()
                                );
                                dev.caps_led = false;
                            }
                        }
                        continue;
                    }
                    key_name(code).map(|name| KeyboardKey {
                        device: id,
                        ..modifiers.stroke(name)
                    })
                } else {
                    None
                };
                let action = dev
                    .pad
                    .as_ref()
                    .and_then(|_| self.gamepad.get(&code))
                    .or_else(|| self.keymap.get(&code))
                    .copied();
                if value != 1 {
                    if value == 0 && matches!(action, Some(Action::Ok | Action::Home)) {
                        out.push(InputEvent {
                            action,
                            release: true,
                            ..Default::default()
                        });
                    }
                    continue;
                }
                if let Some(action) = action {
                    self.repeater.press(action, now);
                    self.repeat_from = action.repeats().then_some(source);
                }
                if action.is_some() || keyboard.is_some() {
                    out.push(InputEvent {
                        action,
                        keyboard,
                        erase: keyboard.is_some_and(|key| key.name == "KEY_BACKSPACE"),
                        submit: keyboard
                            .is_some_and(|key| matches!(key.name, "KEY_ENTER" | "KEY_KPENTER")),
                        ..Default::default()
                    });
                }
            }
        }
    }

    /// Device `i` went away (unplugged, or an error reading it).
    fn remove(&mut self, i: usize) {
        let d = self.devices.remove(i);
        log::info!("input: {} went away", d.path.display());
        self.devices_changed = true;
        self.let_go(d.id);
    }

    fn let_go(&mut self, id: u64) {
        if self.repeat_from.is_some_and(|(device, _, _)| device == id) {
            self.repeater.release_all();
            self.repeat_from = None;
        }
    }
}

trait NonBlock {
    fn custom_flags_nonblock(&mut self) -> &mut Self;
}

impl NonBlock for std::fs::OpenOptions {
    fn custom_flags_nonblock(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stick_and_hat_become_dpad_presses() {
        let mut pad = Pad {
            stick: [Some((-32768, 32767)), Some((-32768, 32767))],
            ..Default::default()
        };
        // Stick pushed right past 60%, wobbling, then back to the centre.
        assert_eq!(pad.axis(ABS_X, 25000), vec![(BTN_DPAD_RIGHT, 1)]);
        assert_eq!(pad.axis(ABS_X, 15000), vec![]); // between 30% and 60%: held
        assert_eq!(pad.axis(ABS_X, 2000), vec![(BTN_DPAD_RIGHT, 0)]);
        // Straight from right to left releases right first.
        pad.axis(ABS_X, 30000);
        assert_eq!(
            pad.axis(ABS_X, -30000),
            vec![(BTN_DPAD_RIGHT, 0), (BTN_DPAD_LEFT, 1)]
        );
        // Hat: -1 is up.
        assert_eq!(pad.axis(ABS_HAT0Y, -1), vec![(BTN_DPAD_UP, 1)]);
        assert_eq!(pad.axis(ABS_HAT0Y, 0), vec![(BTN_DPAD_UP, 0)]);
        // A controller without a stick ignores stick axes.
        assert_eq!(Pad::default().axis(ABS_Y, 30000), vec![]);
    }

    fn reader_with_two_keyboards() -> EvdevReader {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../policy/keymaps/evdev.toml");
        let mut r = EvdevReader::new(
            "/nonexistent",
            Keymap::load_from(&path).unwrap(),
            Keymap::load_from(&path.with_file_name("gamepad.toml")).unwrap(),
        );
        for id in [1, 2] {
            let file = File::open("/dev/null").unwrap();
            r.devices.push(Device {
                id,
                path: format!("/dev/input/event{id}").into(),
                info: InputDevice {
                    key: format!("usb:0000:000{id}:Keyboard {id}"),
                    id,
                    name: format!("Keyboard {id}"),
                    kind: DeviceKind::Keyboard,
                    bus: Bus::Usb,
                },
                file,
                pad: None,
                keyboard: Some(Modifiers::default()),
                caps_led: false,
                dropping: false,
            });
        }
        r
    }

    fn key(code: u16, value: i32) -> RawEvent {
        RawEvent {
            kind: EV_KEY,
            code,
            value,
            ..Default::default()
        }
    }

    fn syn(code: u16) -> RawEvent {
        RawEvent {
            kind: EV_SYN,
            code,
            ..Default::default()
        }
    }

    #[test]
    fn unplugging_a_held_key_stops_its_repeat() {
        let mut r = reader_with_two_keyboards();
        let mut out = vec![];
        r.feed(0, &[key(103, 1), syn(SYN_REPORT)], Instant::now(), &mut out);
        assert_eq!(out[0].action, Some(matte_ipc::Action::Up));
        assert!(
            r.repeater.timeout(Instant::now()).is_some(),
            "Up repeats while held"
        );
        // Another device going away changes nothing.
        r.remove(1);
        assert!(r.repeater.timeout(Instant::now()).is_some());
        // The keyboard holding Up is unplugged: no release will ever come.
        r.remove(0);
        assert_eq!(r.repeater.timeout(Instant::now()), None);
        assert_eq!(
            r.repeater.poll(Instant::now() + Duration::from_secs(5)),
            None
        );
    }

    #[test]
    fn dropped_events_release_held_keys() {
        let mut r = reader_with_two_keyboards();
        let mut out = vec![];
        r.feed(0, &[key(103, 1), syn(SYN_REPORT)], Instant::now(), &mut out);
        // The release was among the events the kernel dropped.
        r.feed(
            0,
            &[syn(SYN_DROPPED), key(103, 1), syn(SYN_REPORT)],
            Instant::now(),
            &mut out,
        );
        assert_eq!(
            r.repeater.timeout(Instant::now()),
            None,
            "nothing repeats after SYN_DROPPED"
        );
        assert_eq!(out.len(), 1, "the rest of the dropped packet is ignored");
        // Keys count again after the SYN_REPORT.
        r.feed(
            0,
            &[key(103, 0), key(103, 1), syn(SYN_REPORT)],
            Instant::now(),
            &mut out,
        );
        assert_eq!(out.len(), 2);
        assert!(r.repeater.timeout(Instant::now()).is_some());
    }

    #[test]
    fn ok_reports_its_release_other_keys_dont() {
        let mut r = reader_with_two_keyboards();
        let ok = *r
            .keymap
            .iter()
            .find(|(_, a)| **a == matte_ipc::Action::Ok)
            .expect("OK mapped")
            .0;
        let mut out = vec![];
        r.feed(
            0,
            &[key(ok, 1), syn(SYN_REPORT), key(ok, 0), syn(SYN_REPORT)],
            Instant::now(),
            &mut out,
        );
        let events: Vec<_> = out.iter().map(|e| (e.action, e.release)).collect();
        assert_eq!(
            events,
            [
                (Some(matte_ipc::Action::Ok), false),
                (Some(matte_ipc::Action::Ok), true)
            ]
        );
        out.clear();
        r.feed(
            0,
            &[key(103, 1), syn(SYN_REPORT), key(103, 0), syn(SYN_REPORT)],
            Instant::now(),
            &mut out,
        );
        assert_eq!(out.len(), 1, "Up: its press only");
    }

    #[test]
    fn home_reports_its_release() {
        let mut r = reader_with_two_keyboards();
        let mut out = vec![];
        r.feed(
            0,
            &[key(102, 1), syn(SYN_REPORT), key(102, 0), syn(SYN_REPORT)],
            Instant::now(),
            &mut out,
        ); // KEY_HOME
        let events: Vec<_> = out.iter().map(|e| (e.action, e.release)).collect();
        assert_eq!(
            events,
            [
                (Some(matte_ipc::Action::Home), false),
                (Some(matte_ipc::Action::Home), true)
            ]
        );
    }

    #[test]
    fn classifies_event_nodes_by_their_controls() {
        let r = reader_with_two_keyboards();
        let kind = |keys: &[u16], hat| classify(|code| keys.contains(&code), hat, &r.keymap);
        assert_eq!(
            kind(&[KEY_Q, KEY_A, KEY_Z, KEY_SPACE, 103, 28], false),
            Some(DeviceKind::Keyboard)
        );
        assert_eq!(kind(&[103, 0x160], false), Some(DeviceKind::Remote)); // KEY_OK, no Enter
        assert_eq!(kind(&[0x161], false), Some(DeviceKind::Remote)); // KEY_SELECT
        assert_eq!(kind(&[115], false), Some(DeviceKind::Remote)); // separate volume node
        assert_eq!(
            kind(&[BTN_SOUTH, 103, 28], false),
            Some(DeviceKind::Gamepad)
        );
        assert_eq!(kind(&[BTN_DPAD_RIGHT], false), Some(DeviceKind::Gamepad));
        assert_eq!(kind(&[], true), Some(DeviceKind::Gamepad));
        assert_eq!(kind(&[KEY_POWER], false), None);
        assert_eq!(kind(&[0x110, 0x145], false), None); // mouse and touchpad
    }

    #[test]
    fn numeric_policy_codes_work_without_a_built_in_key_name() {
        let map = Keymap::parse(
            Path::new("remote.toml"),
            r#"
[keys]
"398" = "menu"
"#,
        )
        .unwrap();
        let mut reader = EvdevReader::new("/nonexistent", map.clone(), map);
        let mut devices = reader_with_two_keyboards().devices;
        devices[0].keyboard = None;
        reader.devices = devices;
        assert_eq!(key_name(398), None); // KEY_RED is outside our name table
        assert_eq!(
            classify(|code| code == 398, false, &reader.keymap),
            Some(DeviceKind::Remote)
        );
        let mut out = vec![];
        reader.feed(0, &[key(398, 1)], Instant::now(), &mut out);
        assert_eq!(
            out.first().and_then(|event| event.action),
            Some(matte_ipc::Action::Menu)
        );
    }

    #[test]
    fn releasing_another_control_mapped_to_the_same_action_keeps_repeat() {
        let mut r = reader_with_two_keyboards();
        let mut out = vec![];
        let now = Instant::now();
        r.feed(0, &[key(103, 1)], now, &mut out);
        r.feed(1, &[key(103, 0)], now, &mut out);
        assert_eq!(
            r.repeater.poll(now + Duration::from_secs(1)),
            Some(matte_ipc::Action::Up)
        );

        r.devices[1].pad = Some(Pad {
            stick: [None, Some((-100, 100))],
            ..Default::default()
        });
        r.devices[1].keyboard = None;
        let axis = |code, value| RawEvent {
            kind: EV_ABS,
            code,
            value,
            ..Default::default()
        };
        r.feed(
            1,
            &[axis(ABS_HAT0Y, -1), axis(ABS_Y, -100), axis(ABS_HAT0Y, 0)],
            now,
            &mut out,
        );
        assert_eq!(
            r.repeater.poll(now + Duration::from_secs(1)),
            Some(matte_ipc::Action::Up)
        );
        r.feed(1, &[axis(ABS_Y, 0)], now, &mut out);
        assert_eq!(r.repeater.timeout(now), None);
    }

    #[test]
    fn keyboard_modifiers_are_local_to_each_node() {
        let mut r = reader_with_two_keyboards();
        let now = Instant::now();
        let mut out = vec![];
        r.feed(
            0,
            &[
                key(KEY_LEFTSHIFT, 1),
                key(KEY_RIGHTSHIFT, 1),
                key(KEY_LEFTSHIFT, 0),
            ],
            now,
            &mut out,
        );
        r.feed(
            1,
            &[key(KEY_A, 1), syn(SYN_DROPPED), syn(SYN_REPORT)],
            now,
            &mut out,
        );
        r.feed(
            0,
            &[
                key(KEY_A, 1),
                syn(SYN_DROPPED),
                syn(SYN_REPORT),
                key(KEY_A, 1),
            ],
            now,
            &mut out,
        );
        assert_eq!(
            out.iter()
                .map(|ev| ev.keyboard.unwrap().shift)
                .collect::<Vec<_>>(),
            [false, true, false],
        );
    }

    #[test]
    fn dropped_events_keep_caps_lock_when_the_keyboard_has_no_led_state() {
        let mut r = reader_with_two_keyboards();
        let now = Instant::now();
        let mut out = vec![];
        r.feed(
            0,
            &[
                key(KEY_CAPSLOCK, 1),
                syn(SYN_DROPPED),
                syn(SYN_REPORT),
                key(KEY_A, 1),
            ],
            now,
            &mut out,
        );
        assert!(out[0].keyboard.unwrap().caps_lock);
    }

    #[test]
    fn recovers_held_shift_and_lock_state_from_evdev_bits() {
        let mut mods = Modifiers::default();
        mods.key(KEY_LEFTCTRL, true);
        let mut held = [0; KEY_MAX / 8 + 1];
        held[usize::from(KEY_RIGHTSHIFT) / 8] |= 1 << (KEY_RIGHTSHIFT % 8);
        mods.resync(Some(&held), Some(true));
        let key = mods.stroke("KEY_A");
        assert!(key.shift && key.caps_lock && !key.ctrl);
    }

    #[test]
    fn ctrl_and_alt_gr_are_tracked_across_both_ctrl_keys() {
        let mut mods = Modifiers::default();
        mods.key(KEY_LEFTCTRL, true);
        mods.key(KEY_RIGHTCTRL, true);
        mods.key(KEY_LEFTCTRL, false);
        assert!(mods.stroke("KEY_A").ctrl && !mods.stroke("KEY_A").alt_gr);
        mods.key(KEY_LEFTALT, true);
        assert!(mods.stroke("KEY_A").alt_gr);
        mods.key(KEY_RIGHTCTRL, false);
        assert!(!mods.stroke("KEY_A").alt_gr);
        mods.key(KEY_RIGHTALT, true);
        assert!(mods.stroke("KEY_A").alt_gr);
    }

    #[test]
    fn remote_and_gamepad_ok_navigate_even_when_a_keyboard_can_submit() {
        let mut r = reader_with_two_keyboards();
        r.devices[1].keyboard = None;
        let now = Instant::now();
        let mut out = vec![];
        r.feed(0, &[key(28, 1)], now, &mut out);
        r.feed(1, &[key(0x160, 1), key(28, 1)], now, &mut out);
        r.devices[1].pad = Some(Pad::default());
        r.feed(1, &[key(BTN_SOUTH, 1)], now, &mut out);
        assert_eq!(out.len(), 4);
        assert!(out.iter().all(|ev| ev.action == Some(matte_ipc::Action::Ok)));
        assert!(out[0].submit);
        assert!(out[1..]
            .iter()
            .all(|ev| ev.keyboard.is_none() && !ev.submit));
    }

    #[test]
    fn the_device_list_is_reported_when_it_changes() {
        let mut r = reader_with_two_keyboards();
        let names = |list: Vec<InputDevice>| list.into_iter().map(|d| d.name).collect::<Vec<_>>();
        assert_eq!(
            r.take_devices_changed().map(names),
            Some(vec!["Keyboard 1".to_string(), "Keyboard 2".to_string()])
        );
        assert_eq!(r.take_devices_changed(), None, "reported once");
        r.remove(0);
        assert_eq!(
            r.take_devices_changed().map(names),
            Some(vec!["Keyboard 2".to_string()])
        );
    }

    #[test]
    fn raw_event_layout_matches_kernel() {
        assert_eq!(std::mem::size_of::<RawEvent>(), 24);
    }

    #[test]
    fn every_name_in_shipped_keymap_is_known() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../policy/keymaps");
        for file in ["evdev.toml", "gamepad.toml"] {
            let map = Keymap::load_from(&dir.join(file)).unwrap();
            assert_known_keys(map.keys.keys().filter(|key| key.parse::<usize>().is_err()));
        }
        for file in ["text.toml", "text-fr.toml", "text-de.toml"] {
            let map = matte_policy::TextMap::load_from(&dir.join(file)).unwrap();
            assert_known_keys(map.keys.keys());
        }
    }

    fn assert_known_keys<'a>(keys: impl Iterator<Item = &'a String>) {
        for key in keys {
            assert!(
                KEY_NAMES
                    .iter()
                    .any(|(_, name)| name.eq_ignore_ascii_case(key)),
                "unknown key {key}"
            );
        }
    }
}
