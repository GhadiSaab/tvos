#!/bin/sh
# Boot the TV OS image in QEMU.
#   run-qemu.sh            window (GTK/SDL), serial console on stdio
#   run-qemu.sh headless   no window; QMP socket for screenshots and keys
#
# BT_HOST=vvvv:pppp passes the host's USB Bluetooth adapter (lsusb shows its
# id, e.g. 8087:0033 for Intel AX211) to the VM, to pair real controllers
# and headphones. The host loses Bluetooth while the VM runs, and needs
# write access to the device (/dev/bus/usb/BBB/DDD).
#
# DATA_DISK=path boots with another data partition image (the smoke test
# uses its own, so it never wipes this one).
#
# RTC=2001-01-01T00:00:00 starts with that (UTC) in the hardware clock, as
# a box whose battery is dead: the network sets it (decision 0035).
#
# DISC=path.iso boots with a USB DVD/Blu-ray drive holding that disc
# (tools/make-test-disc.py makes a Blu-ray).
#
# QEMU_AUDIO=driver picks the host audio backend (qemu-system-x86_64
# -audiodev help lists them): pipewire in a window, none when headless.
# Use pa on a PulseAudio host, or none to keep the window silent.
#
# LAN=auto shows the VM's Spotify Connect speaker to phones on the host's
# LAN, as a real box's is (qemu-lan.py; needs Python's zeroconf). It is on
# in a window when zeroconf is there; LAN=on asks for it headless too, and
# LAN=off turns it off. LAN_ADDRESS picks the host's address (default: the
# one its default route uses), LAN_SERVICES the mDNS types relayed (default
# _spotify-connect._tcp, comma-separated).
set -eu
DIR="$(cd "$(dirname "$0")" && pwd)"
MODE="${1:-window}"
QMP="${QMP_SOCKET:-$DIR/qmp.sock}"

case "$MODE" in
    headless) DISPLAY_OPTS="-display none"; AUDIO_DRV="${QEMU_AUDIO:-none}" ;;
    *)        DISPLAY_OPTS="-display gtk,zoom-to-fit=on"; AUDIO_DRV="${QEMU_AUDIO:-pipewire}" ;;
esac

BT_OPTS=""
if [ -n "${BT_HOST:-}" ]; then
    BT_OPTS="-device usb-host,vendorid=0x${BT_HOST%:*},productid=0x${BT_HOST#*:}"
fi

DISC_OPTS=""
if [ -n "${DISC:-}" ]; then
    # A legacy -drive with media=cdrom: usb-storage makes it a SCSI CD-ROM.
    DISC_OPTS="-drive if=none,id=disc0,media=cdrom,readonly=on,format=raw,file=$DISC -device usb-storage,drive=disc0,removable=on"
fi

LAN_OPTS=""
LAN_WANTED="${LAN:-auto}"
[ "$LAN_WANTED" = auto ] && { [ "$MODE" = headless ] && LAN_WANTED=off || LAN_WANTED=on; }
if [ "$LAN_WANTED" = on ]; then
    if command -v python3 >/dev/null && python3 -c 'import zeroconf' 2>/dev/null; then
        LAN_DIR="$(mktemp -d "${TMPDIR:-/tmp}/tvos-lan.XXXXXX")"
        MIRROR="$LAN_DIR/mirror.sock"
        python3 "$DIR/qemu-lan.py" --mirror "$MIRROR" --qmp "$QMP" </dev/null &
        # QEMU connects to the mirror: it must be listening first.
        i=0
        while [ ! -S "$MIRROR" ] && [ $i -lt 30 ] && kill -0 $! 2>/dev/null; do
            sleep 0.1
            i=$((i + 1))
        done
        if [ -S "$MIRROR" ]; then
            # rx: the frames entering the user network from the guest.
            LAN_OPTS="-chardev socket,id=lan,path=$MIRROR -object filter-mirror,id=lan,netdev=net0,queue=rx,outdev=lan"
        fi
    else
        echo "run-qemu.sh: phones on the LAN won't see the VM's Spotify Connect speaker without Python's zeroconf (LAN=off hides this)" >&2
    fi
fi

ACCEL="-accel tcg"
[ -w /dev/kvm ] && ACCEL="-accel kvm -cpu host"

exec qemu-system-x86_64 \
    -machine q35 $ACCEL -smp 2 -m 1024 \
    -rtc base="${RTC:-utc}" \
    -kernel "$DIR/bzImage" \
    -append "root=/dev/vda ro rootfstype=squashfs console=ttyS0 quiet loglevel=3 init=/sbin/init tvos.console=all drm.edid_firmware=Virtual-1:edid/tvos-tv.bin" \
    -drive file="$DIR/rootfs.squashfs",if=virtio,format=raw,readonly=on \
    -drive file="${DATA_DISK:-$DIR/data.ext4}",if=virtio,format=raw \
    -vga none -device virtio-gpu-pci,xres=1920,yres=1080,edid=on \
    -netdev user,id=net0 -device virtio-net-pci,netdev=net0 \
    $LAN_OPTS \
    -device qemu-xhci \
    -audiodev "$AUDIO_DRV",id=snd0 \
    -device ich9-intel-hda -device hda-output,audiodev=snd0 \
    $BT_OPTS \
    $DISC_OPTS \
    $DISPLAY_OPTS \
    -qmp unix:"$QMP",server=on,wait=off \
    -serial stdio -monitor none -no-reboot
