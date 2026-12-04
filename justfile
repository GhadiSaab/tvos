# TV OS tasks. `just --list` shows them all.

export BR2_DL_DIR := justfile_directory() / "dl"
br := "make -C buildroot BR2_EXTERNAL=" + justfile_directory() / "external"
run_dir := env_var_or_default("XDG_RUNTIME_DIR", "/tmp") / "tvos"

default:
    @just --list

# Unit tests for the whole Rust workspace, and the committed EDID of the
# QEMU board's simulated TV still matches tools/make-edid.py.
test:
    cd src && cargo test --workspace
    mkdir -p {{run_dir}}
    tools/make-edid.py {{run_dir}}/tvos-tv.bin && cmp {{run_dir}}/tvos-tv.bin external/board/qemu/firmware/edid/tvos-tv.bin

# Build the userspace for this PC (desktop backend included).
build:
    cd src && cargo build --workspace

# Run every service on this PC: shell in a window, daemons observe-only.
run-desktop: build
    mkdir -p {{run_dir}} target-data
    TVOS_RUN_DIR={{run_dir}} TVOS_DATA_DIR={{justfile_directory()}}/target-data \
    TVOS_POLICY_DIR={{justfile_directory()}}/policy \
    TVOS_FEATURED_DIR={{justfile_directory()}}/assets/featured \
        src/target/debug/tvos-init --config tools/dev-services.toml

# Render UI screenshots headlessly (no services) into shots/.
screenshots: build
    mkdir -p shots
    TVOS_POLICY_DIR=policy TVOS_DATA_DIR=target-data TVOS_RUN_DIR={{run_dir}} \
    TVOS_FEATURED_DIR=assets/featured \
    src/target/debug/tvos-shell --backend headless --script \
      "shot:shots/splash.png boot shot:shots/home.png menu shot:shots/quick.png back \
       up right ok shot:shots/settings.png home right right ok shot:shots/hdmi.png \
       hdmi-inputs:1 hdmi-signal info shot:shots/hdmi-info.png"

# Configure a board's Buildroot output directory: qemu, amd, intel, or a
# development variant (amd-dev, intel-dev).
configure board="qemu":
    tools/configure.sh {{board}}

# Build a board image (configures it first if needed).
image board="qemu":
    test -f output/{{board}}/.config || just configure {{board}}
    make -C output/{{board}}

# Rebuild only the TV OS userspace into an existing image.
image-userspace board="qemu":
    make -C output/{{board}} tvos-rebuild all

# Regenerate a board's full kernel config from its fragments, with a clean
# copy of the kernel Buildroot downloaded (its build trees aren't clean).
kernel-config board="qemu":
    #!/bin/sh
    set -eu
    tarball=$(ls dl/linux/linux-[0-9]*.tar.xz buildroot/dl/linux/linux-[0-9]*.tar.xz 2>/dev/null | sort -V | tail -1)
    [ -n "$tarball" ] || { echo "no kernel tarball: build an image first"; exit 1; }
    src="output/kernel-src/$(basename "$tarball" .tar.xz)"
    [ -d "$src" ] || { mkdir -p output/kernel-src; tar -xf "$tarball" -C output/kernel-src; }
    tools/kernel-config.sh {{board}} "$src"

# Boot the QEMU image in a window.
run-qemu:
    output/qemu/images/run-qemu.sh

# Copy the QEMU image to libvirt and define the 'tvos' VM for virt-manager.
libvirt:
    tools/libvirt-install.sh

# Copy a development stick's logs (plugged into this PC) into shots/hw-logs/.
hw-logs:
    #!/bin/sh
    set -eu
    dev=/dev/disk/by-label/data
    [ -e "$dev" ] || { echo "no partition labelled 'data': plug the TV OS stick in"; exit 1; }
    mnt=$(findmnt -n -o TARGET --source "$dev" | head -n1 || true)
    mounted_here=no
    if [ -z "$mnt" ]; then
        udisksctl mount -b "$dev" -o ro >/dev/null
        mounted_here=yes
        mnt=$(findmnt -n -o TARGET --source "$dev" | head -n1)
    fi
    [ -d "$mnt/log" ] || { echo "$mnt has no log/: not a development stick (tvos.dev)?"; [ $mounted_here = no ] || udisksctl unmount -b "$dev" >/dev/null; exit 1; }
    out=shots/hw-logs/$(date +%Y%m%d-%H%M%S)
    mkdir -p "$out"
    cp -r "$mnt/log/." "$out/"
    [ $mounted_here = no ] || udisksctl unmount -b "$dev" >/dev/null
    echo "logs in $out, latest boot: $(cat "$out/latest" 2>/dev/null || echo '?')"

# Boot headless, drive it with remote keys, check it, keep screenshots.
smoke:
    tools/qemu-smoke.py output/qemu/images shots/qemu

# Boot a UEFI board image (amd, intel, intel-dev, ...) from an emulated USB
# stick under OVMF and check it.
efi-test board="intel":
    tools/efi-boot-test.py {{board}} shots/{{board}}

# Development images (logs on screen and saved on the data partition):
# `just image intel-dev`, `just flash intel-dev /dev/sdX`.

# Write a board image to a disk, e.g. `just flash amd /dev/sdX`.
flash board device:
    tools/flash.sh output/{{board}}/images/disk.img {{device}}
