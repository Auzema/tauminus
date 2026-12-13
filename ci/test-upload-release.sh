#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

set -euo pipefail
upload="$(dirname "$0")/upload-release.sh"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
export work DOWNLOAD_BUCKET=test-bucket TAG=v1 LC_ALL=C
updates="$work/update files"
mkdir "$updates"
printf 'new\0bundle' > "$updates/a bundle"
echo '{}' > "$updates/latest.json"
printf 'original\0bytes' > "$work/original"

aws() {
  echo "$2" >> "$work/calls"
  [[ $1 == s3api && $3 == --bucket && $4 == test-bucket ]] || return 2
  local operation=$2
  shift 4
  case $operation in
    list-objects-v2)
      [[ $1 == --prefix && $2 == tauminus/v1/ && $3 == --max-keys && $4 == 1 &&
         $5 == --no-paginate && $6 == --query && $7 == 'KeyCount == `0` && IsTruncated == `false`' &&
         $8 == --output && $9 == json ]] || return 2
      case $scenario in
        failed) echo true; return 1 ;;
        incomplete) echo null ;;
        populated) echo false ;;
        *) echo true ;;
      esac
      ;;
    put-object)
      [[ $1 == --key && $2 == "tauminus/v1/${4##*/}" && $3 == --body &&
         $5 == --if-none-match && $6 == '*' && $7 == --cache-control &&
         $8 == 'public, max-age=31536000, immutable' ]] || return 2
      local object="$work/$scenario/${2##*/}"
      if [[ $scenario == race ]]; then
        cp "$work/original" "$object"
      fi
      [[ ! -e $object ]] || return 1
      cp "$4" "$object"
      ;;
    head-object)
      [[ $1 == --key && $3 == --query && $4 == ContentLength && $5 == --output && $6 == text ]] || return 2
      if [[ $scenario == truncated ]]; then echo 1; else stat -c %s "$work/$scenario/${2##*/}"; fi
      ;;
    *) return 2 ;;
  esac
}
export -f aws
bash -c '[[ $(type -t aws) == function ]]'

for scenario in empty populated failed incomplete race truncated; do
  export scenario
  mkdir "$work/$scenario"
  : > "$work/calls"
  bundle="$work/$scenario/a bundle"
  if [[ $scenario == populated || $scenario == failed || $scenario == incomplete ]]; then
    cp "$work/original" "$bundle"
  fi

  if [[ $scenario == empty ]]; then
    bash "$upload" "$updates"
    [[ $(<"$work/calls") == $'list-objects-v2\nput-object\nhead-object\nput-object\nhead-object' ]]
    cmp "$updates/a bundle" "$bundle"
    cmp "$updates/latest.json" "$work/$scenario/latest.json"
  else
    if bash "$upload" "$updates"; then
      echo "Unexpected upload success for $scenario" >&2
      exit 1
    fi
    expected=list-objects-v2
    if [[ $scenario == race ]]; then
      expected+=$'\nput-object'
    fi
    if [[ $scenario == truncated ]]; then
      expected+=$'\nput-object\nhead-object'
    else
      cmp "$work/original" "$bundle"
    fi
    [[ $(<"$work/calls") == "$expected" ]]
  fi
  echo "PASS $scenario"
done
