#!/usr/bin/env bash
# Boot TV OS with a brand-new data disk, as on a TV that never had Encore.
#
#   ./test-encore-fresh.sh            empty disk: install Encore from App Store
#   ./test-encore-fresh.sh --release  Encore's latest GitHub release preinstalled
#   ./test-encore-fresh.sh --release v0.3.6   that release preinstalled
#   ./test-encore-fresh.sh --package FILE     a local package preinstalled
#
# The disk is thrown away and rebuilt on every run, so nothing (the old app,
# a saved key, a Spotify sign-in) carries over. test-spotify.sh's own disk
# is left alone.
set -euo pipefail

cd "$(dirname "$0")"
disk="$PWD/output/qemu/encore-fresh.ext4"
rm -f "$disk"

if [[ "${1:-}" == "--package" ]]; then
    export ENCORE_PACKAGE="$(realpath "${2:?--package needs a tvos-encore-*.tar.gz}")"
    echo "$(basename "$ENCORE_PACKAGE") is preinstalled."
elif [[ "${1:-}" == "--release" ]]; then
    tag="${2:-latest}"
    repo="https://github.com/GhadiSaab/tvos-encore/releases"
    if [[ "$tag" == "latest" ]]; then
        tag="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$repo/latest")"
        tag="${tag##*/}"
    fi
    dir="$PWD/output/qemu/encore-releases"
    file="tvos-encore-${tag#v}-x86_64-linux-gnu.tar.gz"
    mkdir -p "$dir"
    if [[ ! -f "$dir/$file" ]]; then
        echo "Downloading Encore $tag…"
        curl -fsSL -o "$dir/$file.part" "$repo/download/$tag/$file"
        curl -fsSL -o "$dir/$file.sha256" "$repo/download/$tag/$file.sha256"
        (cd "$dir" && sha256sum -c <(sed "s|  .*|  $file.part|" "$file.sha256")) >/dev/null
        mv "$dir/$file.part" "$dir/$file"
    fi
    echo "Encore $tag is preinstalled."
    export ENCORE_PACKAGE="$dir/$file"
else
    unset ENCORE_PACKAGE
fi

export DATA_DISK="$disk"
exec ./test-spotify.sh
