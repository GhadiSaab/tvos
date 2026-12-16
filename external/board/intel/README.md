# Intel board

For PCs with Intel integrated graphics: mini PCs, desktops and laptops,
Skylake (2015) through Meteor Lake / Arrow Lake. Booted straight from UEFI;
no bootloader.

```sh
just image intel                 # output/intel/images/disk.img
just efi-test intel              # boot it in QEMU under OVMF (no GPU there)
just flash intel /dev/sdX        # write it to a USB stick (asks to confirm)
```

Development variant, for when something doesn't work:

```sh
just image intel-dev             # output/intel-dev/images/disk.img
just flash intel-dev /dev/sdX
```

It has a root shell on the first serial port (`ttyS0`, 115200 8N1, no
password; the kernel log goes there too), and shows the kernel and every
service's log on screen from the first moment (the firmware's framebuffer until the Intel driver takes over), and
keeps each boot's logs on the stick's data partition. To read them on
another Linux machine, plug the stick in and look at its third partition
(ext4, label `data`):

```sh
sudo mount -o ro /dev/disk/by-label/data /mnt
ls /mnt/log/              # boot-1, boot-2, ... (last 5) and `latest`
less /mnt/log/$(cat /mnt/log/latest)/kernel.log
sudo umount /mnt
```

`kernel.log` is the whole kernel log from the first line, `init.log` and
`<service>.log` the rest, every line with the time since boot so they line
up. A kernel panic stays on screen. Or, from the repository, `just hw-logs`
copies them all into `shots/hw-logs/` (no root needed).

On these builds the logs also follow a session: every remote key and the
screen it was pressed on (not on the on-screen keyboard: those keys would
spell what was typed), screen changes, and, while something plays, what
the information panel shows every 10 s (how frames reach the screen, the
sound's path, late frames).

Boot the PC from the USB stick (firmware boot menu, often F12, F10 or Esc).
Secure Boot must be off: the kernel isn't signed. The stick holds an EFI
system partition with the kernel, the read-only root and the settings
partition. Nothing is written to the PC's internal disk.

## Display

The output is chosen by `outputs` in `policy/display-modes.toml`: HDMI,
then DisplayPort, then DVI, then a laptop's own panel (eDP). The first
connected one that offers a mode from the `ui` list (2160p, 1080p, 720p)
wins; a panel without one of those (2560x1600, 1920x1200, ...) is skipped
and logged. A 1080p monitor or TV runs the UI at 1080p.

Variable refresh rate: i915 drives VRR on DisplayPort and on capable laptop
panels, not on HDMI. On an HDMI TV, "Seamless only" is listed as
unavailable with that reason.

## Firmware

Built into the kernel, listed in `firmware.list`: DMC (display power
states) for every generation, GuC for Alder Lake and newer, every Intel
Wi-Fi card from the Wireless 7260 (2013) to Wi-Fi 7 (BE200/BE201/BE202),
Realtek Ethernet (RTL8111/8168, RTL8125/8126/8127, the RTL8153/8156 USB
adapters) and the Bluetooth half of the Wi-Fi 6/6E cards. HuC/GSC are left out: VA-API decoding works without them.
Lunar Lake and newer need the `xe` driver, which this board doesn't
include. The image carries no `/lib/firmware`: what isn't built in can't
load.

### Laptop speakers

The HP EliteBook 840 G10 uses an ALC245 codec and two CS35L41 amplifiers
on Intel LPSS SPI. The kernel includes the speaker protection firmware
and tuning for codec subsystem 103c:8b45. Other subsystem IDs may need
their own tuning. The Tiger Lake pin controller provides the GPIO interrupt
for the amplifiers on this Raptor Lake machine.

To check on hardware, boot the development image, look for both CS35L41
channels bound with firmware enabled in the kernel log, then play stereo
audio at low volume and check both speakers and the headphone jack.

## Not covered

- Wi-Fi cards from other makers (Realtek, MediaTek, Qualcomm), Intel cards
  older than the Wireless 7260 (iwldvm) and Panther Lake's (xe platforms).
  Enterprise (802.1X) networks.
- Laptop lid, battery and screen brightness controls.
- HDMI-CEC through the GPU: Intel GPUs have none. A Pulse-Eight USB adapter
  works: its driver is built in and `cecd` attaches it.
- Bluetooth radios other than the Bluetooth half of those Intel cards
  (their firmware isn't built in).
- Audio on recent laptops that need Intel's SOF DSP firmware: only the
  classic HD-Audio path is built in (HDMI audio on most desktops and mini
  PCs).

## Tested

`just efi-test intel` (and `intel-dev`) boots the image from an emulated
USB stick under OVMF, on an emulated Intel chipset with an Intel e1000e
NIC: firmware boot, root by PARTLABEL on the stick, data partition, DHCP,
the system-disk rule; for -dev, the logs on screen and on the data
partition. The i915 display path has not been run on real hardware by
this build's tests.

The first image didn't boot from USB: the kernel tried to mount root
before the stick had shown up and panicked, with nothing on screen.
`rootwait` fixes it; the USB boot test reproduces the failure without it.
