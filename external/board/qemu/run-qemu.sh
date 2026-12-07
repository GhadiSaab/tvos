#!/bin/sh
# Boot the TV OS image in QEMU.
#   run-qemu.sh            GTK window with host PulseAudio output
#   run-qemu.sh headless   no window or host audio
#
# BT_HOST=vvvv:pppp passes the host's USB Bluetooth adapter (lsusb shows its
# id, e.g. 8087:0033 for Intel AX211) to the VM, to pair real controllers
# and headphones. The host loses Bluetooth while the VM runs, and needs
# write access to the device (/dev/bus/usb/BBB/DDD).
#
# DATA_DISK=path boots with another data partition image (the smoke test
# uses its own, so it never wipes this one).
#
# DISC=path.iso boots with a USB DVD/Blu-ray drive holding that disc
# (tools/make-test-disc.py makes a Blu-ray).
#
# ENCORE_LAN=host-ipv4 forwards Encore's setup page from the host LAN.
# ENCORE_SETUP_PORT selects the port on both sides (default 8765).
set -eu
DIR="$(cd "$(dirname "$0")" && pwd)"
MODE="${1:-window}"
case "$MODE" in
    -h|--help)
        cat <<'HELP'
Usage: run-qemu.sh [window|headless]

Windowed mode plays sound through the host's PulseAudio server, including
PipeWire's PulseAudio compatibility server. QEMU must support the pa driver.
Use TVOS_QEMU_AUDIO=none to run a silent window. Headless mode is always silent.
Leave PULSE_SERVER unset to use your current desktop session's audio server.
HELP
        exit 0 ;;
    window) DISPLAY_OPTS="-display gtk,zoom-to-fit=on"; AUDIO="${TVOS_QEMU_AUDIO:-pa}" ;;
    headless) DISPLAY_OPTS="-display none"; AUDIO=none ;;
    *) echo "Unknown QEMU mode '$MODE'. See run-qemu.sh --help." >&2; exit 2 ;;
esac
case "$AUDIO" in
    pa|none) ;;
    *) echo "TVOS_QEMU_AUDIO must be pa or none." >&2; exit 2 ;;
esac

QMP="${QMP_SOCKET:-$DIR/qmp.sock}"
ENCORE_SETUP=off
NET="user,id=net0"
if [ -n "${ENCORE_LAN:-}" ]; then
    port="${ENCORE_SETUP_PORT:-8765}"
    case "$ENCORE_LAN" in
        *[!0-9.]*|0.0.0.0|127.*) echo "ENCORE_LAN must be the host's LAN IPv4 address" >&2; exit 1 ;;
    esac
    if ! { [ "$port" -ge 1 ] && [ "$port" -le 65535 ]; } 2>/dev/null; then
        echo "ENCORE_SETUP_PORT must be between 1 and 65535" >&2
        exit 1
    fi
    ENCORE_SETUP="$ENCORE_LAN:$port"
    NET="$NET,hostfwd=tcp:$ENCORE_SETUP-:$port"
fi

BT_OPTS=""
if [ -n "${BT_HOST:-}" ]; then
    BT_OPTS="-device usb-host,vendorid=0x${BT_HOST%:*},productid=0x${BT_HOST#*:}"
fi

DISC_OPTS=""
if [ -n "${DISC:-}" ]; then
    # A legacy -drive with media=cdrom: usb-storage makes it a SCSI CD-ROM.
    DISC_OPTS="-drive if=none,id=disc0,media=cdrom,readonly=on,format=raw,file=$DISC -device usb-storage,drive=disc0,removable=on"
fi

ACCEL="-accel tcg"
[ -w /dev/kvm ] && ACCEL="-accel kvm -cpu host"

set --
if [ -n "${ENCORE_MDNS_SOCKET:-}" ]; then
    # RX is traffic entering the user network backend from the guest.
    set -- -chardev "socket,id=encore_mirror,path=$ENCORE_MDNS_SOCKET" \
        -object "filter-mirror,id=encore_mirror,netdev=net0,queue=rx,outdev=encore_mirror"
fi

exec qemu-system-x86_64 \
    -machine q35 $ACCEL -smp 2 -m 1024 \
    -kernel "$DIR/bzImage" \
    -append "root=/dev/vda ro rootfstype=squashfs console=ttyS0 quiet loglevel=3 init=/sbin/init tvos.console=all drm.edid_firmware=Virtual-1:edid/tvos-tv.bin tvos.encore-setup=$ENCORE_SETUP" \
    -drive file="$DIR/rootfs.squashfs",if=virtio,format=raw,readonly=on \
    -drive file="${DATA_DISK:-$DIR/data.ext4}",if=virtio,format=raw \
    -vga none -device virtio-gpu-pci,xres=1920,yres=1080,edid=on \
    -netdev "$NET" -device virtio-net-pci,netdev=net0 \
    "$@" \
    -device qemu-xhci \
    -audiodev "$AUDIO,id=snd0" \
    -device ich9-intel-hda -device hda-output,audiodev=snd0 \
    $BT_OPTS \
    $DISC_OPTS \
    $DISPLAY_OPTS \
    -qmp unix:"$QMP",server=on,wait=off \
    -serial stdio -monitor none -no-reboot
