# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The tmux inventory scan (ADR 0044). Fixed text: nothing from the host is put in it.
unset TMUX TMUX_PANE HC_SESSION HC_SOCKET HC_TERMINAL_ID
if ! command -v tmux >/dev/null 2>&1; then
  printf '#end\t0\tabsent\n'
  exit 0
fi
printf '#version\t'
tmux -V 2>/dev/null | head -c 64 | tr -d '\000-\037\177'
printf '\n'
uid=$(id -u) || { printf '#end\t125\terror\n'; exit 125; }
sock="${TMUX_TMPDIR:-/tmp}/tmux-$uid/default"
nl=$(printf '\n_'); nl=${nl%_}
exec 3>&1
out=$( { tmux -u -S "$sock" \
  list-sessions -F 'S #{pid} #{start_time} #{session_id} #{session_created} #{session_windows} #{session_attached} #{session_name}' ';' \
  list-sessions -F 'D #{session_id} #{session_path}' ';' \
  display-message -p '=W=' ';' \
  list-windows -a -F 'W #{session_id} #{window_id} #{window_index} #{window_panes} #{window_name}' ';' \
  display-message -p '=P=' ';' \
  list-panes -a -F 'P #{session_id} #{window_id} #{window_index} #{pane_index} #{pane_id} #{pane_pid} #{pane_dead} #{pane_current_path}' ';' \
  list-panes -a -F 'Q #{pane_id} #{pane_start_path}' >&3 2>&4
  printf '\nrc=%s\n' "$?"; } 4>&1 | head -c 600 )
exec 3>&-
rc=${out##*rc=}
case $rc in ''|*[!0-9]*) rc=255;; esac
err=$(printf '%s' "${out%rc=*}")
kind=error
if [ "$rc" -eq 0 ]; then
  kind=ok
else
  case $err in
    *"$nl"*) ;;
    "no server running on /"*/default|"error connecting to /"*"/default (No such file or directory)") kind=noserver;;
  esac
fi
printf '#end\t%s\t%s\n' "$rc" "$kind"
exit "$rc"
