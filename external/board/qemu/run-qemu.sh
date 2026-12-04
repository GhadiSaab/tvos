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
set -eu
DIR="$(cd "$(dirname "$0")" && pwd)"
MODE="${1:-window}"
QMP="${QMP_SOCKET:-$DIR/qmp.sock}"

case "$MODE" in
    headless) DISPLAY_OPTS="-display none" ;;
    *)        DISPLAY_OPTS="-display gtk,zoom-to-fit=on" ;;
esac

BT_OPTS=""
if [ -n "${BT_HOST:-}" ]; then
    BT_OPTS="-device usb-host,vendorid=0x${BT_HOST%:*},productid=0x${BT_HOST#*:}"
fi

ACCEL="-accel tcg"
[ -w /dev/kvm ] && ACCEL="-accel kvm -cpu host"

exec qemu-system-x86_64 \
    -machine q35 $ACCEL -smp 2 -m 1024 \
    -kernel "$DIR/bzImage" \
    -append "root=/dev/vda ro rootfstype=squashfs console=ttyS0 quiet loglevel=3 init=/sbin/init tvos.console=all drm.edid_firmware=Virtual-1:edid/tvos-tv.bin vivid.n_devs=1 vivid.node_types=1 vivid.num_inputs=1 vivid.input_types=3" \
    -drive file="$DIR/rootfs.squashfs",if=virtio,format=raw,readonly=on \
    -drive file="${DATA_DISK:-$DIR/data.ext4}",if=virtio,format=raw \
    -vga none -device virtio-gpu-pci,xres=1920,yres=1080,edid=on \
    -netdev user,id=net0 -device virtio-net-pci,netdev=net0 \
    -device qemu-xhci \
    -audiodev none,id=snd0 \
    -device ich9-intel-hda -device hda-output,audiodev=snd0 \
    $BT_OPTS \
    $DISPLAY_OPTS \
    -qmp unix:"$QMP",server=on,wait=off \
    -serial stdio -monitor none -no-reboot
