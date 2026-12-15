#!/bin/sh
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Exercise a system-owned /tmp symlink without changing the runner's /tmp.
set -eu
cd "$(dirname "$0")/.."
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
chmod 755 "$root"
mkdir -p "$root/bin" "$root/var/tmp" "$root/ci" "$root/apps/desktop/src/app/pager-native" "$root/apps/desktop/src-tauri/src/inspector" "$root/dev"
chmod 1777 "$root/var/tmp"
ln -s var/tmp "$root/tmp"
mknod -m 666 "$root/dev/null" c 1 3
mknod -m 666 "$root/dev/zero" c 1 5
cp "${TAUMINUS_BUSYBOX:-/bin/busybox}" "$root/bin/busybox"
for applet in sh mkdir dirname mktemp rm ln uname sha256sum cat wc cmp chmod dd od awk gzip; do
    ln -s busybox "$root/bin/$applet"
done
cp ci/busybox-pager.sh "$root/ci/"
cp apps/desktop/src/app/pager-location.sh apps/desktop/src/app/file-pager.sh "$root/apps/desktop/src/app/"
cp apps/desktop/src/app/pager-native/linux-*.bin "$root/apps/desktop/src/app/pager-native/"
cp apps/desktop/src-tauri/src/inspector/pager-install.sh "$root/apps/desktop/src-tauri/src/inspector/"
chroot --userspec=65534:65534 "$root" /bin/sh -c 'TAUMINUS_BUSYBOX=/bin/busybox exec /bin/sh /ci/busybox-pager.sh' ||
    { echo 'busybox-pager-symlink: the pager run with /tmp as a link failed' >&2; exit 1; }
