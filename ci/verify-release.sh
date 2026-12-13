#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

set -euo pipefail
: "${DOWNLOAD_HOST:?}" "${TAG:?}"
[[ $# == 1 && -d $1 ]] || { echo "Usage: $0 UPDATES_DIR" >&2; exit 1; }

download=$(mktemp)
trap 'rm -f "$download"' EXIT
shopt -s failglob dotglob
for file in "$1"/*; do
  url="https://$DOWNLOAD_HOST/tauminus/$TAG/${file##*/}"
  echo "Checking $url"
  status=$(curl --fail --silent --show-error --location --proto '=https' \
    --proto-redir '=https' --retry 5 --retry-all-errors --max-time 300 \
    --output "$download" --write-out '%{http_code}' "$url")
  if [[ $status != 200 ]] || ! cmp -s "$file" "$download"; then
    echo "$url did not serve the signed release bytes (HTTP $status)" >&2
    exit 1
  fi
done
