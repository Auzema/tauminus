#!/bin/sh
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Rebuild the checked-in static host readers with the official Zig 0.14.1 toolchain.
set -eu
cd "$(dirname "$0")"
[ "$(zig version)" = 0.14.1 ] || { echo 'Expected Zig 0.14.1' >&2; exit 1; }
export SOURCE_DATE_EPOCH=0
for arch in x86_64 x86 aarch64 armv7 armhf riscv64 ppc64le s390x loongarch64; do
    target="$arch-linux-musl"
    set --
    case "$arch" in
        armv7) target=arm-linux-musleabihf ;;
        armhf) target=arm-linux-musleabihf; set -- -mcpu=arm1176jzf_s ;;
        ppc64le) target=powerpc64le-linux-musl ;;
    esac
    zig cc -target "$target" "$@" -static -Os -s -std=c11 -Wall -Wextra -Werror \
        -Wl,--build-id=none reader.c -o "linux-$arch.bin"
done
