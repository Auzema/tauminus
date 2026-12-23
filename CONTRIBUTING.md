# Contributing to Tauminus

Thanks for helping. This file covers the setup, the checks a pull request must
pass, and the rules that keep the codebase easy to change. Everyone taking part
follows the [code of conduct](CODE_OF_CONDUCT.md).

## Prerequisites

On every platform:

- **Rust.** Install [rustup](https://rustup.rs/). It reads
  `rust-toolchain.toml` and installs the pinned toolchain (currently 1.99.1)
  on the first `cargo` run.
- **Node.js 24 or later.**
- **pnpm 12.** Run `corepack enable`, which uses the version in
  `package.json` (`pnpm@12.14.0`), or install pnpm 12.14.0 yourself.

The desktop app also needs the platform libraries for Tauri; the
[Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) explain
each one. The other crates build without them.

### Linux

On Debian and Ubuntu, the libraries CI installs:

```sh
sudo apt-get install build-essential curl wget file pkg-config \
  libwebkit2gtk-4.1-dev libxdo-dev libssl-dev libudev-dev \
  libayatana-appindicator3-dev librsvg2-dev
pkg-config --atleast-version=2.40 webkit2gtk-4.1
```

`libudev-dev` is for the FIDO2 support in `tauminus-fido`. The last line checks
that WebKitGTK is 2.40 or newer. Building the AppImage also needs `libfuse2`
(`libfuse2t64` on Ubuntu 24.04).

Some integration tests use OpenSSH's server, BusyBox, socat, Mosh, zsh
and fish. The "Install Linux system libraries" step of
[ci.yml](.github/workflows/ci.yml) lists them.

### macOS

- Xcode Command Line Tools: `xcode-select --install`.
- For a universal build like the release's, both Rust targets:
  `rustup target add aarch64-apple-darwin x86_64-apple-darwin`.

### Windows

- Microsoft C++ Build Tools with the "Desktop development with C++" workload.
- The Microsoft Edge WebView2 runtime. Windows 11 includes it.
- [Strawberry Perl](https://strawberryperl.com/). SQLCipher builds OpenSSL
  from source, and its `Configure` needs Perl modules that the Perl in Git for
  Windows lacks. If another Perl comes first on your `PATH`, set
  `OPENSSL_SRC_PERL` to Strawberry's `perl.exe`, as CI does.

## Build and run

```sh
pnpm install
pnpm --filter @tauminus/desktop exec playwright install chromium   # once, for the browser tests
pnpm dev                                # run the app with hot reload
pnpm build                              # build the installers for this platform
```

`pnpm build` runs `tauri build` and writes the bundles under
`target/release/bundle/`. A local build bundles no `tauminus-guard` host
helper unless you build it first with `cargo xtask guard-helper` (Linux or
macOS) and copy the files from `target/guard-helper-dist/` into
`apps/desktop/src-tauri/guard-helper/`.

Optional git hooks run format and lint checks before each commit:
`pnpm hooks:install`. The hooks set `core.hooksPath`, so skip them if you
already manage hooks another way.

## Checks

`cargo xtask ci` runs the same checks as CI on your platform. Each part also
runs on its own:

| Command | What it runs |
|---|---|
| `cargo xtask deps` | The dependency rules between layers (`LAYER_RULES` in `xtask/src/main.rs`) |
| `cargo xtask rust` | `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` |
| `cargo xtask bindings` | Regenerates `apps/desktop/src/ipc/bindings.ts`, `apps/desktop/src/ipc/observed-agent-fixtures.ts`, `apps/desktop/src/ipc/agent-products-fixture.ts` and `docs/agent-results.md` (from the agent evidence slots); commit all four |
| `cargo xtask web` | `pnpm format:check`, `pnpm lint`, `pnpm typecheck`, `pnpm test` |

CI also runs `cargo deny`, `reuse lint`, `typos`, and `zizmor`. Run
`cargo xtask ci` yourself before asking for review.

Single tests:

```sh
cargo test -p tauminus-domain some_test_name
pnpm --filter @tauminus/desktop exec vitest run src/features/terminal/foo.test.ts -t "name"
pnpm --filter @tauminus/desktop e2e e2e/broadcast.spec.ts
```

The end-to-end tests are described in
[apps/desktop/e2e/README.md](apps/desktop/e2e/README.md).

## Rules

For desktop changes, start with the [design standard](docs/design.md) and
[control ownership map](docs/design-controls.md).

- **Tests ship with the change.** A behavior change without a test is not
  ready for review. Fakes of our own ports are fine; mocks of third-party
  types are not.
- **Layers point inward.** See [docs/architecture.md](docs/architecture.md).
  `tauminus-domain` depends on no runtime or driver. Adapters implement ports
  from `tauminus-app`. Only `apps/desktop/src-tauri` knows about Tauri.
  `cargo xtask deps` and `deny.toml` enforce part of this.
- **Terminal bytes never enter React state.** A `TerminalController` outside
  React owns each xterm.js terminal and its session. Output reaches xterm.js
  through the controller and the `OutputScheduler`, which shares the main
  thread between panes. Views only attach and detach.
- **The frontend reaches the backend only through `src/ipc`.** Lint blocks
  `@tauri-apps/*` imports anywhere else. A new command changes
  `command_names.rs`, `capabilities/main.json` and the generated
  `bindings.ts` together.
- **New dependencies need a reason.** Say in the pull request what it replaces,
  its license, and its maintenance status. The license must pass `deny.toml`.
- **Every source file starts with an SPDX header:**

  ```rust
  // SPDX-FileCopyrightText: 2026 Tauminus contributors
  // SPDX-License-Identifier: GPL-3.0-or-later
  ```

  Markdown files are covered by `REUSE.toml`.

## Issues and the board

Work is tracked in issues on the
[project board](https://github.com/orgs/KKloudTarus/projects/1). Assign an
issue to yourself before you start it, and move it to In progress. Move it to
In review when the pull request opens.

## Commits and pull requests

Commit messages and pull request titles follow
[Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/):
`feat(pty): resize on window change`. One logical change per commit. Each
commit builds and passes tests.

Open pull requests against `main`. Fill in the template, including how you
verified the change, and write "Closes #N" for the issue it closes.

## License

Tauminus is GPL-3.0-or-later. By contributing you agree that your contribution
is licensed under the same terms.
