#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# The four guard helpers a bundle job downloaded into <dir>, each the bytes
# the guard-helper job hashed, and no other: every bundle of a release
# carries the same helpers. Reads the checksums from
# $RUNNER_TEMP/guard-sums and writes them all to
# $RUNNER_TEMP/guard-helper.sha256 for later checks of the bundles.
#
# usage: check-guard-helpers.sh <dir>

set -euo pipefail

hash_of() {
  if command -v sha256sum > /dev/null; then
    sha256sum "$1" | cut -d ' ' -f 1
  else
    shasum -a 256 "$1" | cut -d ' ' -f 1
  fi
}
sums="$RUNNER_TEMP/guard-helper.sha256"
cat "$RUNNER_TEMP/guard-sums/linux.sha256" "$RUNNER_TEMP/guard-sums/macos.sha256" \
  > "$sums"
cd "$1"
# No `find` or `sort`: Windows has its own of both, which its bash
# may run instead.
listed=$(wc -l < "$sums" | tr -d ' ')
present=0
for helper in tauminus-guard-*; do
  [ -f "$helper" ] || continue
  present=$((present + 1))
  if ! grep -q "  $helper\$" "$sums"; then
    echo "$helper has no checksum from the guard-helper job" >&2
    exit 1
  fi
done
if [ "$listed" != 4 ] || [ "$present" != 4 ]; then
  echo "expected 4 guard helpers: $listed listed, $present downloaded" >&2
  exit 1
fi
while read -r want helper; do
  got=$(hash_of "$helper")
  if [ "$got" != "$want" ]; then
    echo "$helper is $got, the guard-helper job hashed $want" >&2
    exit 1
  fi
  # GitHub's artifact download resets file modes. Tauri copies resource
  # permissions into Unix bundles. Only the native helpers run in place.
  case "$RUNNER_OS:$helper" in
    Linux:*-unknown-linux-musl|macOS:*-apple-darwin) chmod 755 "$helper" ;;
  esac
  echo "$helper $got"
done < "$sums"
