#!/bin/sh
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
set -eu
id=$(curl -fsS -H 'Metadata-Flavor: Google' http://metadata.google.internal/computeMetadata/v1/instance/id)
key=$(cat /etc/ssh/ssh_host_ed25519_key.pub)
printf 'TAUMINUS_GCE_HOST_KEY_V1 %s @TOKEN@ %s\n' "$id" "$key" > /dev/ttyS0
