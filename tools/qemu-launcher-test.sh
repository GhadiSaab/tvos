#!/bin/sh
# Check the host-side launcher choices without starting a virtual machine.
set -eu

launcher="$(cd "$(dirname "$0")/.." && pwd)/external/board/qemu/run-qemu.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cat > "$tmp/qemu-system-x86_64" <<'STUB'
#!/bin/sh
printf '%s\n' "$@"
STUB
chmod +x "$tmp/qemu-system-x86_64"
export PATH="$tmp:$PATH"
unset TVOS_QEMU_AUDIO BT_HOST DISC ENCORE_LAN ENCORE_MDNS_SOCKET

check_audio() {
    expected=$1
    shift
    "$@" > "$tmp/args"
    grep -Fxq "$expected,id=snd0" "$tmp/args"
    grep -Fxq 'ich9-intel-hda' "$tmp/args"
    grep -Fxq 'hda-output,audiodev=snd0' "$tmp/args"
}

check_audio pa sh "$launcher"
check_audio none env TVOS_QEMU_AUDIO=none sh "$launcher" window
check_audio none env TVOS_QEMU_AUDIO=pa sh "$launcher" headless
sh "$launcher" --help | grep -Fq 'TVOS_QEMU_AUDIO=none'
if TVOS_QEMU_AUDIO=invalid sh "$launcher" >"$tmp/out" 2>"$tmp/error"; then
    echo "Expected the launcher to reject an invalid audio driver" >&2
    exit 1
fi
grep -Fq 'TVOS_QEMU_AUDIO must be pa or none' "$tmp/error"

echo "QEMU audio launcher checks passed"
