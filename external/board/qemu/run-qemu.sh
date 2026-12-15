#!/bin/sh
# Boot the Matte image in QEMU.
#   run-qemu.sh [headless] [options]
#
#   (no mode)              a window (GTK), serial console on stdio
#   headless               no window; the QMP socket for screenshots and keys
#
#   -c, --cpus N           processors: 2 by default, at most 8 (the kernel's
#                          CONFIG_NR_CPUS)
#   -m, --mem SIZE         memory: 1G by default; QEMU's sizes (2G, 4096M; a
#                          bare number is MiB)
#   --net user|bridge|host the VM's network (below): user by default
#   --audio DRIVER         the host audio backend (qemu-system-x86_64
#                          -audiodev help lists them): pipewire in a window,
#                          none when headless. pa on a PulseAudio host, none
#                          to keep the window silent.
#   --bt-host VVVV:PPPP    passes the host's USB Bluetooth adapter (lsusb
#                          shows its id, e.g. 8087:0033 for Intel AX211) to
#                          the VM, to pair real controllers and headphones.
#                          The host loses Bluetooth while the VM runs, and
#                          needs write access to /dev/bus/usb/BBB/DDD.
#   --data PATH            another data partition image (the smoke test uses
#                          its own, so it never wipes this one)
#   --rtc TIME             starts with TIME (UTC, 2001-01-01T00:00:00) in
#                          the hardware clock, as a box whose battery is
#                          dead: the network sets it (decision 0035)
#   --disc PATH.iso        a USB DVD/Blu-ray drive holding that disc
#                          (tools/make-test-disc.py makes a Blu-ray)
#   --qmp PATH             the QMP socket: qmp.sock next to this script by
#                          default
#   Every option also takes --option=value.
#
# The networks:
#   user    QEMU's private NAT (the guest at 10.0.2.15, nothing reaches
#           it). The default, so a run never takes the host's ports or
#           its bridge.
#   bridge  libvirt's virbr0 (192.168.122.0/24, NAT out): the host and the
#           VM share a segment, so mDNS works between them (Spotify on the
#           host finds the TV's Connect speaker). The LAN doesn't reach it.
#           Needs libvirt's "default" network started and virbr0 allowed in
#           /etc/qemu/bridge.conf.
#   host    the host's network (passt): the host's address, routes and DNS,
#           and every TCP and UDP port the host isn't using forwarded to
#           it, so the LAN reaches the box at the host's address. No
#           multicast, so no mDNS.
#
# tools/vm-top.py, in another terminal, shows the VM's CPU, memory and
# disks live; the virtio-balloon (balloon0) only reports the guest's own
# memory figures to it, it never takes memory back.
#
# --gpu picks the VM's graphics card (decision 0044):
#   none    virtio-gpu without 3D: the shell draws the UI with the CPU. The
#           default, so that the fallback every box has stays tested.
#   virgl   virtio-gpu with 3D (virgl, drawn by the host's OpenGL): the
#           shell draws the UI with the GPU, as on a box. The display must
#           have OpenGL: a window gets it (GTK, gl=on); headless runs use
#           egl-headless, and their screen is read over VNC on 127.0.0.1,
#           display --vnc-display (default 47), as QMP screendump can't.
set -eu
# -h, --help: print the header above and exit.
help() { sed -n '2,/^[^#]/s/^# \{0,1\}//p' "$0"; exit 0; }
case "${1:-}" in -h|--help) help ;; esac
DIR="$(cd "$(dirname "$0")" && pwd)"
MODE=window
CPUS=2
MEM=1G
NET=user
AUDIO_DRV=""
BT_HOST=""
DATA_DISK="$DIR/data.ext4"
RTC=utc
DISC=""
QMP="$DIR/qmp.sock"
GPU=none
VNC_DISPLAY=47
usage() {
    echo "usage: run-qemu.sh [headless] [-c|--cpus N] [-m|--mem SIZE] [--net user|bridge|host]" >&2
    echo "       [--audio DRIVER] [--bt-host VVVV:PPPP] [--data PATH] [--rtc TIME] [--disc PATH]" >&2
    echo "       [--qmp PATH] [--gpu none|virgl] [--vnc-display N]" >&2
    echo "       (the header of this script says what each does)" >&2
    exit 2
}
while [ $# -gt 0 ]; do
    opt="$1"
    case "$opt" in
        headless|window) MODE="$opt"; shift; continue ;;
        -h|--help) help ;;
        --*=*) val="${opt#*=}"; opt="${opt%%=*}"; n=1 ;;
        -*) [ $# -ge 2 ] || { echo "run-qemu.sh: $opt needs a value" >&2; usage; }
            val="$2"; n=2 ;;
        *) echo "run-qemu.sh: unknown argument: $opt" >&2; usage ;;
    esac
    case "$opt" in
        -c|--cpus) CPUS="$val" ;;
        -m|--mem)  MEM="$val" ;;
        --net)     NET="$val" ;;
        --audio)   AUDIO_DRV="$val" ;;
        --bt-host) BT_HOST="$val" ;;
        --data)    DATA_DISK="$val" ;;
        --rtc)     RTC="$val" ;;
        --disc)    DISC="$val" ;;
        --qmp)     QMP="$val" ;;
        --gpu)     GPU="$val" ;;
        --vnc-display) VNC_DISPLAY="$val" ;;
        *) echo "run-qemu.sh: unknown option: $opt" >&2; usage ;;
    esac
    shift "$n"
done
case "$CPUS" in
    ''|*[!0-9]*) echo "run-qemu.sh: --cpus takes a number, not $CPUS" >&2; exit 2 ;;
esac

case "$MODE" in
    headless) DISPLAY_OPTS="-display none"; AUDIO_DRV="${AUDIO_DRV:-none}" ;;
    *)        DISPLAY_OPTS="-display gtk,zoom-to-fit=on"; AUDIO_DRV="${AUDIO_DRV:-pipewire}" ;;
esac

case "$GPU/$MODE" in
    none/*)          GPU_DEV="virtio-gpu-pci" ;;
    virgl/headless)  GPU_DEV="virtio-gpu-gl-pci"; DISPLAY_OPTS="-display egl-headless -vnc 127.0.0.1:$VNC_DISPLAY" ;;
    virgl/*)         GPU_DEV="virtio-gpu-gl-pci"; DISPLAY_OPTS="-display gtk,gl=on,zoom-to-fit=on" ;;
    *)               echo "run-qemu.sh: --gpu is none or virgl, not $GPU" >&2; exit 2 ;;
esac

case "$NET" in
    bridge)
        if ! ip link show virbr0 >/dev/null 2>&1; then
            echo "run-qemu.sh: no virbr0: virsh -c qemu:///system net-start default" >&2
            exit 1
        fi
        # NixOS keeps setuid programs out of packages: QEMU's own default
        # helper can't make the tap device there, this wrapper can.
        HELPER=/run/wrappers/bin/qemu-bridge-helper
        NET_OPTS="-netdev bridge,id=net0,br=virbr0"
        [ ! -x "$HELPER" ] || NET_OPTS="$NET_OPTS,helper=$HELPER" ;;
    host)   NET_OPTS="-netdev passt,id=net0,tcp-ports=all,udp-ports=all" ;;
    user)   NET_OPTS="-netdev user,id=net0" ;;
    *)      echo "run-qemu.sh: --net is user, bridge or host, not $NET" >&2; exit 2 ;;
esac

BT_OPTS=""
if [ -n "$BT_HOST" ]; then
    BT_OPTS="-device usb-host,vendorid=0x${BT_HOST%:*},productid=0x${BT_HOST#*:}"
fi

DISC_OPTS=""
if [ -n "$DISC" ]; then
    # A legacy -drive with media=cdrom: usb-storage makes it a SCSI CD-ROM.
    DISC_OPTS="-drive if=none,id=disc0,media=cdrom,readonly=on,format=raw,file=$DISC -device usb-storage,drive=disc0,removable=on"
fi

ACCEL="-accel tcg"
[ -w /dev/kvm ] && ACCEL="-accel kvm -cpu host"

exec qemu-system-x86_64 \
    -machine q35 $ACCEL -smp "$CPUS" -m "$MEM" \
    -rtc base="$RTC" \
    -kernel "$DIR/bzImage" \
    -append "root=/dev/vda ro rootfstype=squashfs console=ttyS0 quiet loglevel=3 init=/sbin/init matte.console=all drm.edid_firmware=Virtual-1:edid/matte-tv.bin" \
    -drive file="$DIR/rootfs.squashfs",if=virtio,format=raw,readonly=on \
    -drive file="$DATA_DISK",if=virtio,format=raw \
    -vga none -device $GPU_DEV,xres=1920,yres=1080,edid=on \
    $NET_OPTS -device virtio-net-pci,netdev=net0 \
    -device qemu-xhci \
    -device virtio-balloon-pci,id=balloon0 \
    -audiodev "$AUDIO_DRV",id=snd0 \
    -device ich9-intel-hda -device hda-output,audiodev=snd0 \
    $BT_OPTS \
    $DISC_OPTS \
    $DISPLAY_OPTS \
    -qmp unix:"$QMP",server=on,wait=off \
    -serial stdio -monitor none -no-reboot
