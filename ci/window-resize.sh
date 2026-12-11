#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Pass a Linux desktop binary built with embedded frontend assets.
# Requires Xvfb, Openbox, dbus-run-session, wmctrl, xwininfo, xdotool and python3-pyatspi.
set -euo pipefail

if [[ ${1:-} != --private-display ]]; then
  app=$(realpath "${1:?usage: window-resize.sh path/to/tauminus-desktop}")
  profile=$(mktemp -d)
  trap 'rm -rf -- "$profile"' EXIT
  touch "$profile/Xauthority"
  xvfb-run -a -f "$profile/Xauthority" -s '-screen 0 1600x1000x24' dbus-run-session -- bash "$0" --private-display "$app" "$profile"
  exit
fi

app=$2
profile=$3
trap 'jobs -p | xargs -r kill 2>/dev/null || true; wait || true' EXIT
export HOME="$profile" XDG_CONFIG_HOME="$profile/config" XDG_DATA_HOME="$profile/data"
export XDG_CACHE_HOME="$profile/cache" XDG_STATE_HOME="$profile/state" XDG_RUNTIME_DIR="$profile/runtime"
export GDK_BACKEND=x11 GDK_SCALE=1 LC_ALL=C NO_AT_BRIDGE=0
mkdir -m 700 "$XDG_RUNTIME_DIR"
openbox --sm-disable >"$profile/openbox.log" 2>&1 &
for ((i=0; i<100; ++i)); do
  if wmctrl -m >/dev/null 2>&1; then break; fi
  sleep 0.1
done
wmctrl -m >/dev/null
"$app" >"$profile/app.log" 2>&1 &
pid=$!
window=$(timeout 45s xdotool search --sync --all --onlyvisible --pid "$pid" --name '^Tauminus$' | head -n1)

geometry() {
  xwininfo -id "$window" | awk '
    /Absolute upper-left X:/ { x=$NF } /Absolute upper-left Y:/ { y=$NF }
    /^  Width:/ { w=$NF } /^  Height:/ { h=$NF } END { print x,y,w,h }'
}

# Go through the narrow layout as well. A drag at the bottom-right client
# pixel exercises both axes and never touches a window-manager decoration.
for width in 1100 600; do
  wmctrl -ia "$window"
  wmctrl -ir "$window" -e "0,72,50,$width,600"
  for ((i=0; i<100; ++i)); do
    read -r x y w h < <(geometry)
    if (( x == 72 && y == 50 && w == width && h == 600 )); then break; fi
    sleep 0.05
  done
  (( x == 72 && y == 50 && w == width && h == 600 ))
  # The native window maps before WebKit draws the workbench. An early drag
  # would test the empty GTK window and could pass on the broken build.
  timeout 45s python3 -c '
import sys, time, pyatspi as at
phone = int(sys.argv[1]) < 760
desktop = at.Registry.getDesktop(0)
while True:
    maximize = at.findDescendant(desktop, lambda n: n.name == "Maximize" and n.getRole() == at.ROLE_PUSH_BUTTON)
    views = at.findDescendant(desktop, lambda n: n.name == "Workspace views")
    if maximize and bool(views) == phone:
        break
    time.sleep(0.1)
' "$width"
  xdotool mousemove "$((x+w-1))" "$((y+h-1))" sleep 0.15 mousedown 1 sleep 0.1
  for step in 8 16 24 32 40 48 56 64; do
    xdotool mousemove "$((x+w-1+step))" "$((y+h-1+step))" sleep 0.04
  done
  xdotool mouseup 1
  for ((i=0; i<40; ++i)); do
    read -r _ _ resized_w resized_h < <(geometry)
    if (( resized_w > w+30 && resized_h > h+30 )); then break; fi
    sleep 0.05
  done
  printf 'Drag at %sx%s -> %sx%s\n' "$w" "$h" "$resized_w" "$resized_h"
  (( resized_w > w+30 && resized_h > h+30 ))
done
