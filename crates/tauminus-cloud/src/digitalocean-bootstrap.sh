#!/bin/sh
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
set -eu
umask 077
cat >/etc/systemd/system/tauminus-expiry.timer <<'TIMER'
[Unit]
Description=Stop the worktree Droplet at its approved deadline
[Timer]
OnCalendar=@@EXPIRY@
AccuracySec=1s
Persistent=true
Unit=poweroff.target
[Install]
WantedBy=timers.target
TIMER
systemctl daemon-reload
systemctl enable --now tauminus-expiry.timer
if [ "$(date +%s)" -ge @EXPIRY@ ]; then exec systemctl --no-block poweroff; fi
id=$(curl --fail --silent --show-error --max-time 10 --noproxy '*' http://169.254.169.254/metadata/v1/id)
case "$id" in ''|*[!0-9]*) exit 1;; esac
install -d -m 700 /var/lib/tauminus-worktree
key=$(cut -d ' ' -f1,2 /etc/ssh/ssh_host_ed25519_key.pub)
printf 'TAUMINUS_DO_HOST_KEY_V1 @TEAM@ %s @LAUNCH@ %s\n' "$id" "$key" > /var/lib/tauminus-worktree/console-host-key
cat /var/lib/tauminus-worktree/console-host-key > /dev/console
