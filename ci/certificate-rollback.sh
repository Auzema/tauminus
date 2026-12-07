#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir "$work/previous"
git archive ee785c7bd0acb5570a4310a1db225e0d0f4dac7f | tar -x -C "$work/previous"
tests="$work/previous/crates/tauminus-sync/src/engine"
cp crates/tauminus-sync/tests/fixtures/previous_certificate_client.rs "$tests/"
cp crates/tauminus-sync/tests/fixtures/previous_snippet_client.rs "$tests/"
printf '\ninclude!("previous_snippet_client.rs");\n' >> "$tests/tests.rs"
printf '\ninclude!("previous_certificate_client.rs");\n' >> "$tests/identity_tests.rs"

# Archives preserve old mtimes. Reusing a build directory across revisions can
# link an old reader against the current app's types.
CARGO_TARGET_DIR="$work/previous-target" cargo test --manifest-path "$work/previous/Cargo.toml" -p tauminus-sync --lib \
    --no-run --message-format=json-render-diagnostics > "$work/build.jsonl"
python3 - "$work" <<'PY'
import json
import pathlib
import shutil
import sys

root = pathlib.Path(sys.argv[1])
with (root / "build.jsonl").open() as messages:
    executable, = (m["executable"] for line in messages if
                   (m := json.loads(line)).get("executable") and m["target"]["name"] == "tauminus_sync")
shutil.copy2(executable, root / "previous-sync-test")
PY
TAUMINUS_PREVIOUS_SYNC_TEST="$work/previous-sync-test" cargo test -p tauminus-sync --lib \
    a_restored_profile_recovers_an_unreplicated_certificate_after_rollback -- --nocapture
TAUMINUS_PREVIOUS_SYNC_TEST="$work/previous-sync-test" cargo test -p tauminus-sync --lib \
    both_clients_keep_the_upgraded_library -- --ignored --nocapture
