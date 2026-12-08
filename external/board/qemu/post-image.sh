#!/bin/sh
# Builds the data partition and a launcher script for QEMU.
set -eu
BINARIES_DIR="${BINARIES_DIR:?}"

# 64 MiB ext4 data partition (settings). Only created if missing, so
# settings survive rebuilds; delete it to reset the box.
if [ ! -f "$BINARIES_DIR/data.ext4" ]; then
    dd if=/dev/zero of="$BINARIES_DIR/data.ext4" bs=1M count=64 status=none
    "$HOST_DIR/sbin/mkfs.ext4" -q -L data -b 4096 -O verity,quota,project "$BINARIES_DIR/data.ext4"
fi

install -m 0755 "$BR2_EXTERNAL_TVOS_PATH/board/qemu/run-qemu.sh" "$BINARIES_DIR/run-qemu.sh"
install -m 0755 "$BR2_EXTERNAL_TVOS_PATH/board/qemu/qemu-lan.py" "$BINARIES_DIR/qemu-lan.py"
