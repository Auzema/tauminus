#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Linux alternative to the Windows CI build. Use the repository toolchain,
# MinGW x86_64 GCC and binutils, Perl, Make, pnpm, and the three rustup
# targets below. Run pnpm --dir apps/desktop build first.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export CARGO_PROFILE_RELEASE_OPT_LEVEL=2 CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_OPT_LEVEL=0
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=12
export CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_INCREMENTAL=0
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++ AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar
export RC=x86_64-w64-mingw32-windres
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-C target-feature=+crt-static"
# Let set -e stop the build if the Studio identity cannot be read.
TAURI_CONFIG="$(cat apps/desktop/src-tauri/studio.conf.json)"
export TAURI_CONFIG
t=x86_64-pc-windows-gnu
guard=apps/desktop/src-tauri/guard-helper
target_dir=${CARGO_TARGET_DIR:-target}
local_bin=$target_dir/$t
mkdir -p "$guard"
cargo build --locked --target "$t" --profile guard-helper -p tauminus-guard
cp "$local_bin/guard-helper/tauminus-guard.exe" "$guard/tauminus-guard-x86_64-pc-windows.exe"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/rust-lld"
for linux in x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do
  cargo build --locked --target "$linux" --profile guard-helper -p tauminus-guard
  cp "$target_dir/$linux/guard-helper/tauminus-guard" "$guard/tauminus-guard-$linux"
done
cargo build --target "$t" --locked --release -p tauminus-desktop --features tauri/custom-protocol --bin tauminus-desktop --bin tauminus-worker
x86_64-w64-mingw32-objdump -p "$local_bin/release/tauminus-desktop.exe"|grep 'DLL Name'

out="$target_dir/tauminus-studio-windows"
mkdir -p "$out/guard-helper"
cp "$local_bin/release/tauminus-desktop.exe" "$out/Tauminus-Studio.exe"
cp "$local_bin/release/tauminus-worker.exe" "$out/"
cp "$local_bin/release/WebView2Loader.dll" "$out/"
cp "$guard"/tauminus-guard-{x86_64-pc-windows.exe,x86_64-unknown-linux-musl,aarch64-unknown-linux-musl} "$out/guard-helper/"
cp LICENSE docs/studio-workers.md docs/studio-preview.md apps/desktop/public/THIRD-PARTY-NOTICES.txt "$out/"
if [[ -n "${STUDIO_REVISION:-}" ]]; then
  printf '%s\n' "$STUDIO_REVISION" > "$out/REVISION.txt"
else
  git rev-parse HEAD > "$out/REVISION.txt"
fi
if command -v makensis >/dev/null; then
  makensis -DSTAGE="$(realpath "$out")" -DOUTPUT="$(realpath "$target_dir")/Tauminus-Studio-x64-setup.exe" ci/studio-setup.nsi
fi
(cd "$out" && sha256sum Tauminus-Studio.exe tauminus-worker.exe WebView2Loader.dll guard-helper/tauminus-guard-* > SHA256SUMS)
