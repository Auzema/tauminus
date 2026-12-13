# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Marks a Windows app binary with the installer it ships in.

`tauri bundle` writes the bundle type into the app binary as it packs each
installer, so the updater asks for the same kind of installer it was
installed from (`windows-x86_64-msi` or `-nsis` in latest.json). That rewrite
would break an Authenticode signature, so the release marks one copy per
installer here, signs both, and bundles each with `--no-binary-patching`.
The marker is the static string tauri-utils' `bundle_type()` matches; the
release checks the MSI copy against the one tauri itself writes.

usage: bundle_type.py <app.exe> <msi|nsis> <out.exe>
"""

import sys
from pathlib import Path

PREFIX = b"__TAURI_BUNDLE_TYPE_VAR_"
UNKNOWN = PREFIX + b"UNK"
KINDS = {"msi": PREFIX + b"MSI", "nsis": PREFIX + b"NSS"}


def mark(binary: bytes, kind: str) -> bytes:
    """The binary with its bundle type set to `kind`; exactly one marker."""
    if kind not in KINDS:
        raise ValueError(f"unknown installer kind {kind!r}")
    found = binary.count(UNKNOWN)
    if found != 1:
        raise ValueError(f"expected one unmarked bundle type, found {found}")
    marked = binary.replace(UNKNOWN, KINDS[kind])
    assert len(marked) == len(binary)
    return marked


def main(argv: list[str]) -> int:
    if len(argv) != 4:
        print(__doc__.strip().splitlines()[-1], file=sys.stderr)
        return 2
    source, kind, out = Path(argv[1]), argv[2], Path(argv[3])
    try:
        marked = mark(source.read_bytes(), kind)
    except ValueError as error:
        print(f"{source}: {error}", file=sys.stderr)
        return 1
    out.write_bytes(marked)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
