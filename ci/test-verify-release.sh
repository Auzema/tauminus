#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export DOWNLOAD_HOST=example.invalid TAG=v1.0.0 TMPDIR="$work/tmp" UPDATES="$work/updates"
mkdir "$UPDATES" "$TMPDIR"
printf 'signed\0bytes' > "$UPDATES/bundle"
printf 'signature' > "$UPDATES/bundle.sig"

# Fail only on the second file. A check that stops at the first would pass.
cat > "$work/curl" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ " $* " == *" --location "* && " $* " == *" --proto-redir =https "* ]]
[[ " $* " != *" --head "* && " $* " == *" --write-out %{http_code} "* ]]
while [[ $1 != --output ]]; do shift; done
dest=$2
url=${!#}
name=${url##*/}
[[ $url == "https://$DOWNLOAD_HOST/tauminus/$TAG/$name" ]]
echo "$name" >> "$UPDATES/../checked"
cp "$UPDATES/$name" "$dest"
if [[ $name == bundle.sig ]]; then
  case $CASE in
    broken) exit 22 ;;
    stale) printf 'SIGNATURE' > "$dest" ;;
    redirect) echo 302; exit ;;
    partial) echo 206; exit ;;
  esac
fi
echo 200
STUB
chmod +x "$work/curl"
export PATH="$work:$PATH"
for CASE in broken stale redirect partial match; do
  export CASE
  : > "$work/checked"
  result=failed
  if bash "$(dirname "$0")/verify-release.sh" "$UPDATES"; then result=passed; fi
  [[ $(cat "$work/checked") == $'bundle\nbundle.sig' ]]
  [[ -z $(ls -A "$TMPDIR") ]]
  if [[ $CASE == match ]]; then
    [[ $result == passed ]]
  else
    [[ $result == failed ]]
  fi
  echo "$CASE OK"
done
