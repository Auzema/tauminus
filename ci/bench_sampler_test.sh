#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Exercise the real two-iteration sampler with OS queries confined to this fixture.
set -euo pipefail
harness=${1:-"$(dirname "$0")/bench.sh"}
harness=$(cd "$(dirname "$harness")" && pwd)/$(basename "$harness")
base=$(cd "${TMPDIR:-/tmp}" && pwd -P)
work=$(mktemp -d "$base/bench-sampler.XXXXXX")
trap '[[ "$work" == "$base"/bench-sampler.* ]] && rm -rf -- "$work"' EXIT

# The harness owns app_pid. Fixture PIDs are offsets from that real child.
fixture_app() { exec /bin/sleep 30; }
uname() { echo uname >> "$calls"; echo "$platform"; }
pgrep() {
  local second=0 node
  if [[ -f "$calls.second" ]]; then second=1; fi
  if [[ "$1" == -P ]]; then
    node=$(( $2 - app_pid ))
    echo "tree $node" >> "$calls"
    case "$node" in
      0) printf '%s\n' "$((app_pid + 1))" "$((app_pid + 2))" ;;
      1) echo "$((app_pid + 3 + second))" ;;
      *) return 1 ;;
    esac
  elif [[ "$*" == '-f com.apple.WebKit' ]]; then
    echo xpc >> "$calls"
    printf '%s\n' "$((app_pid + 5))" "$((app_pid + 6 + second))"
  else
    echo "unexpected pgrep: $*" >> "$calls"
    return 1
  fi
}
ps() {
  local node=$(( $4 - app_pid ))
  case "$1 $2 $3" in
    '-o comm= -p')
      case "$node" in
        2|3|4) echo WebKitWebProcess ;;
        *) echo shell ;;
      esac ;;
    '-o rss= -p') echo "rss $node" >> "$calls"; echo "$((100 + node))" ;;
    *) echo "unexpected ps: $*" >> "$calls"; return 1 ;;
  esac
}
sleep() {
  if [[ "$1" == 8 ]]; then return; fi  # Focus helper.
  [[ "$1" == 1 ]]
  if [[ -f "$calls.second" ]]; then echo '{}' > "$TAUMINUS_BENCH_OUT"; else : > "$calls.second"; fi
}
python3() {
  if [[ "$1" == -c ]]; then
    if [[ -f "$calls.second" ]]; then echo 2000; else echo 1000; fi
  else
    [[ "$1" == */bench_summary.py && "$2/report.json" == "$TAUMINUS_BENCH_OUT" && "$3" == --require-animated-spinner ]]
    echo summary >> "$calls"
  fi
}
# Never touch desktop settings, windows or screenshots in the fixture.
defaults() { :; }
system_profiler() { :; }
pmset() { :; }
osascript() { :; }
xdotool() { :; }
screencapture() { :; }
import() { :; }
export -f fixture_app uname pgrep ps sleep python3 defaults system_profiler pmset osascript xdotool screencapture import
export platform calls

# Record both paths before making assertions so a regression in one still exercises the other.
for platform in Darwin Linux; do
  calls="$work/$platform.calls"
  (cd "$work" && "$BASH" "$harness" fixture_app . "$platform") > "$work/$platform.log"
  printf '%s: uname=%s, descendant queries=%s, XPC queries=%s\n' "$platform" \
    "$(grep -c '^uname$' "$calls")" "$(grep -c '^tree ' "$calls")" "$(grep -c '^xpc$' "$calls")"
  cat "$work/$platform/samples.csv"
done

for platform in Darwin Linux; do
  calls="$work/$platform.calls"
  if [[ "$platform" == Darwin ]]; then
    totals=(211 212)
    queries=(xpc xpc)
    reads=(0 5 6 0 5 7)
  else
    totals=(205 206)
    queries=('tree 0' 'tree 1' 'tree 3' 'tree 2' 'tree 0' 'tree 1' 'tree 4' 'tree 2')
    reads=(0 3 2 0 4 2)
  fi
  diff -u <(printf '1000,100,%s\n2000,100,%s\n' "${totals[@]}") "$work/$platform/samples.csv"
  diff -u <(printf 'rss %s\n' "${reads[@]}") <(grep '^rss ' "$calls")
  diff -u <(printf '%s\n' "${queries[@]}") <(grep -E '^(xpc|tree |unexpected)' "$calls")
  [[ "$(grep -cx uname "$calls")" == 1 && "$(grep -cx summary "$calls")" == 1 ]]
done
