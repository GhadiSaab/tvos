#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"
umask 077
package="${ENCORE_PACKAGE:-}"
data_disk="${DATA_DISK:-$PWD/output/qemu/encore-data.ext4}"
launcher="$PWD/output/qemu/images/run-qemu.sh"

if [[ ! -x "$launcher" ]]; then
    echo "TV OS QEMU image is missing. Build it with: just image qemu" >&2
    exit 1
fi

if ! command -v qemu-system-x86_64 >/dev/null || ! python3 -c 'import zeroconf' 2>/dev/null; then
    if [[ -e /etc/NIXOS && -z "${ENCORE_NIX_SHELL:-}" ]] && command -v nix-shell >/dev/null; then
        export ENCORE_NIX_SHELL=1
        exec nix-shell -p qemu_kvm 'python3.withPackages (p: [p.zeroconf])' --run 'exec bash ./test-spotify.sh'
    fi
    echo "Install qemu-system-x86_64 with GTK and Python 3 with zeroconf, then run bash test-spotify.sh." >&2
    exit 1
fi

if [[ ! -f "$data_disk" ]]; then
    if [[ -n "$package" && ! -f "$package" ]]; then
        echo "Encore package is missing: $package" >&2
        exit 1
    fi
    stage="$(mktemp -d)"
    trap 'rm -rf "$stage"' EXIT
    if [[ -n "$package" ]]; then
        mkdir -p "$stage/apps/dev.ghadisaab.encore"
        tar -xzf "$package" -C "$stage/apps/dev.ghadisaab.encore"
    fi
    new_disk="$(mktemp "$data_disk.XXXXXX")"
    trap 'rm -rf "$stage"; rm -f "$new_disk"' EXIT
    truncate -s 512M "$new_disk"
    output/qemu/host/sbin/mkfs.ext4 -q -F -L data -E root_owner=0:0 -d "$stage" "$new_disk"
    mv "$new_disk" "$data_disk"
    rm -rf "$stage"
    trap - EXIT
fi

export DATA_DISK="$data_disk"
echo "On a fresh disk, open App Store and install Encore."
exec python3 tools/qemu_spotify.py "$launcher"
