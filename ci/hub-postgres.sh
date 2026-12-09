#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

set -euo pipefail
umask 077
bin=${TAUMINUS_POSTGRES_BIN:-$(pg_config --bindir)}
fixture=$(mktemp -d /tmp/tauminus-hub-test.XXXXXXXX)
export TAUMINUS_HUB_PGHOST="$fixture/socket"
export TAUMINUS_HUB_PGUSER
TAUMINUS_HUB_PGUSER=$(id -un)
export TAUMINUS_HUB_PGPORT=5432 TAUMINUS_HUB_PGDATABASE=tauminus_hub_test

cleanup() {
    if "$bin/pg_ctl" -D "$fixture/data" status >/dev/null 2>&1; then
        "$bin/pg_ctl" -D "$fixture/data" -m fast -w stop
    fi
    rm -rf -- "$fixture"
}
trap cleanup EXIT
mkdir "$TAUMINUS_HUB_PGHOST"
"$bin/initdb" -D "$fixture/data" --auth-local=trust --auth-host=reject --no-locale --encoding=UTF8 >/dev/null
"$bin/pg_ctl" -D "$fixture/data" -l "$fixture/server.log" \
    -o "-k $TAUMINUS_HUB_PGHOST -p $TAUMINUS_HUB_PGPORT -c listen_addresses=''" -w start
"$bin/createdb" -h "$TAUMINUS_HUB_PGHOST" -p "$TAUMINUS_HUB_PGPORT" -U "$TAUMINUS_HUB_PGUSER" "$TAUMINUS_HUB_PGDATABASE"
cargo test --locked -p tauminus-hub --test postgres_receiver -- --ignored --exact grant_then_revoke_changes_the_receivers_actual_write_authority
