#!/bin/sh
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

set -eu
trap 'touch exited' EXIT
# Only the verdict is written; the agent's environment never leaves the fixture.
if [ -n "${SSH_AUTH_SOCK:-}" ] || env | grep -Fq 'm5-vault-fixture-42'; then
    echo unexpected > environment
else
    echo clean > environment
fi
helper=$1
emit() {
    printf '{"hook_event_name":"%s"}\n' "$1" | "$helper" status
}
emit UserPromptSubmit
printf '\033]7501;state=working:app=codex\033\\* Working (esc to interrupt)\n'
touch working
for tick in $(seq 1 180); do
    [ ! -f advance ] || break
    sleep 1
done
[ -f advance ] || exit 1
emit PermissionRequest
printf '\033]7501;state=blocked:kind=permission:app=codex\033\\'
emit Stop
printf '\033]7501;state=done:app=codex\033\\? for shortcuts\n'
touch completed
# Bound the fixture's own lifetime if its test aborts before cleanup.
for tick in $(seq 1 120); do
    [ ! -f finish ] || exit 0
    sleep 1
done
