#!/bin/sh
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
set -eu

# Run as root by cloud-init, on a systemd image with GNU date.
# Install the shutdown independently of host-key availability.
cat > /etc/systemd/system/tauminus-expiry.service <<'SERVICE'
[Unit]
Description=Power off the expiring Tauminus EC2 instance

[Service]
Type=oneshot
ExecStart=/usr/bin/systemctl --no-block poweroff
SERVICE

cat > /etc/systemd/system/tauminus-expiry.timer <<'TIMER'
[Unit]
Description=Expire the Tauminus EC2 instance at the approved deadline

[Timer]
OnCalendar=@@EXPIRY@
AccuracySec=1s
Persistent=true

[Install]
WantedBy=timers.target
TIMER

systemctl daemon-reload
systemctl enable --now tauminus-expiry.timer
# A timer installed for the first time after its deadline has no prior stamp.
if [ "$(date +%s)" -ge @EXPIRY@ ]; then
    exec systemctl --no-block poweroff
fi
key=$(cat /etc/ssh/ssh_host_ed25519_key.pub)
printf 'TAUMINUS_EC2_HOST_KEY_V1 %s\n' "$key" > /dev/console
