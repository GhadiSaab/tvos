# 0018: Input by device type

**Decision.** The shell still reads evdev from devtmpfs and watches for
hotplug. It classifies each event node from the capabilities the kernel
reports: a set of letter keys identifies a keyboard, controller buttons
or a hat identify a gamepad, and navigation, selection and media keys
identify a remote. The type belongs to the event node: a keyboard's
separate media-key node can act as a remote. USB, Bluetooth HID and
built-in devices use the same rules. Mice, touchpads and standalone
system power buttons are ignored. No device-name list, udev or libinput
(decisions 0005 and 0006).

**Why.** The old filter wanted Up and Enter on the same node. That
worked for QEMU's full keyboard, but discarded remotes with KEY_OK or
KEY_SELECT, devices with buttons split across HID collections, and
media-only nodes. HID commonly exposes these buttons on a separate
Consumer Control node. This also applies after BlueZ has paired a Bluetooth
HID remote and made its input nodes through uhid (decision 0011). A
paired remote that never produces an evdev node still needs a working
Bluetooth profile and kernel driver. The AMD image, for example, has
the Bluetooth USB driver but lacks the firmware some radios need.

A TV's infrared remote usually reaches the box through HDMI-CEC. PC
HDMI ports usually have no CEC adapter, and the TV must have CEC enabled
and forward the keys. On a Pulse-Eight USB adapter, setting the serio
line discipline and type is only setup: the kernel registers the port
during a blocking read. cecd now keeps that read running for the life
of the adapter. The kernel leaves the USB adapter's physical address
unset by default. When exactly one connected display supplies a CEC
address in its EDID, cecd gives it to the kernel so it can claim a
playback address on the bus. cecd reads the EDID again whenever a display
is plugged, unplugged or changes (DRM uevents) and changes the address when the box moves to another HDMI input. It keeps the last
address while no single connected display supplies one. cecd owns CEC, maps its wire operands, and
sends the same actions to the shell. Many TVs forward keys to their
active source. cecd announces Active Source when the TV selects our
physical address with Set Stream Path, or when the shell requests One
Touch Play. It answers Request Active Source while that address is
active. A different source or route, standby, or a change of address
clears that state. The TV can keep keys such as volume for itself. See the [Linux HDMI-CEC guide](https://docs.kernel.org/admin-guide/media/cec.html#usb-cec-dongles).

**What the keys do.** The evdev policy maps navigation and media
buttons. An action map can use a Linux key name or a quoted decimal
evdev code, which works even if the name is missing from the built-in
table. Gamepads have their own button map, with the D-pad, hat and
left stick all moving focus. Only a keyboard types. Settings >
Remotes & devices gives each keyboard its own layout (issue #93): OK
on a keyboard in the device list picks US QWERTY, French AZERTY or
German QWERTZ for it. A keyboard is known by its key,
`<bus>:<vendor>:<product>:<name>` from EVIOCGID and its name, so it
keeps its layout across ports, reconnections and reboots
(`keyboard_layouts` in settings.toml). Keyboards without one of their
own, a keyboard seen for the first time among them, use Keyboard layout
(US QWERTY by default), which first setup asks for. Each key is
translated with the layout of the keyboard it was typed on. Evdev codes describe positions, so text and letter
shortcuts use the selected layout. Layout tables describe characters
for plain, Shift and, where provided, AltGr and Shift+AltGr. Each
keyboard keeps its own modifiers. Right Alt or Ctrl+Alt acts as AltGr.
Ctrl alone suppresses text and letter shortcuts. Caps Lock uppercases
the accented letters on the French number row; Shift still types
digits. A missing or invalid keyboard shortcut or gamepad map is
logged and treated as empty. The desktop window gets characters
from the host layout. The on-screen keyboard stays as it is.

**What the user sees.** Settings > Remotes & devices lists, after
Bluetooth, every event node in use: its name, type, whether it is USB,
Bluetooth or built in (EVIOCGID), and the profile it uses. A TV remote
over HDMI-CEC is listed when cecd has an adapter. The remote and
controller maps follow, then the keyboard layout, always last. The input thread sends the
list to the shell whenever a device comes or goes.

**Repeat and recovery.** The shell keeps the existing repeat delay
and rate for evdev. The held key belongs to a device and physical
control, so a release from another device, or from the hat while
the stick is held, cannot stop it. A device going away or dropping
events stops its repeat. After a dropped packet, the shell reads the
keyboard's held keys and Caps Lock LED again. It updates that LED when
the device supports writing it and keeps Caps Lock in software otherwise.
An event node whose capability query failed is skipped until it is replaced.

The tables cover direct character entry. Dead keys, Compose and input
methods can be added if a screen needs them.
