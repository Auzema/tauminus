# ADR 0003: Workspace layout and project tooling

- Status: accepted, amended 2026-11-30, 2026-12-03, 2026-12-04, 2026-12-11 (the guard rules and the helper's broker and check modes are deferred to #814), 2026-12-12 and 2026-12-13
- Date: 2026-10-21

## Context

The skeleton fixes choices that are expensive to change later: crate
boundaries, how ports are expressed in Rust, how IPC types reach TypeScript,
and which tools gate a pull request. Generic clean-architecture advice and
current Rust and TypeScript practice disagree in a few places. Each choice
below was checked against the official docs of its tools as they stood on
2026-10-21, and states its reason.

## Decisions

### Crates by subsystem, not one crate per layer

`tauminus-domain` and `tauminus-app` are separate crates. Adapters split by
subsystem (`tauminus-pty`, later `tauminus-ssh` and `tauminus-store`), not
into a single `adapters` crate. A crate per subsystem keeps each driver in
the one crate that uses it, so `deny.toml` can ban it everywhere else; one
`adapters` crate would let every adapter reach every driver. Each extra crate costs link time and
manifest upkeep, so a crate exists only where a boundary needs enforcing.

### Ports as bounded channels

A transport is a pair of bounded `tokio::sync::mpsc` channels
(`TransportHandle`), not an async trait object. `async fn` in traits is not
object safe, and boxing every call to get `dyn` dispatch adds allocation on the
hottest path. Channels also carry backpressure for free. The launcher port is a
plain synchronous trait.

### Wire types live in the desktop shell

Domain types carry no serde or specta derives. `apps/desktop/src-tauri/src/ipc.rs`
defines DTOs and converts at the boundary. Derives on the domain types would
save that copy, but would make the domain depend on serde and specta; we
accept a little duplication to keep the domain free of framework types.

### Typed IPC with tauri-specta

`tauri-specta` 2.0.0-rc.25, pinned with `=`, generates `bindings.ts` from the
command signatures. It types commands and channels, where `ts-rs` covers types
only. The release candidate breaks between versions, so Dependabot ignores it
and it is upgraded by hand.

Terminal output uses a `Channel<OutputChunk>`. `OutputChunk` implements
`IpcResponse` as `InvokeResponseBody::Raw`, so JavaScript receives an
`ArrayBuffer`. A `Channel<Vec<u8>>` would serialize to a JSON number array.

### Edges between adapters

Amended 2026-11-30, when ADR 0036 started adding adapters for agents, forges
and the remote daemon.

An adapter depends on `tauminus-app` and `tauminus-domain`, plus only these
other crates:

- Leaf crates with no port of their own, which any adapter may use:
  `tauminus-charset` (character encodings), `tauminus-cli` (running the user's
  own CLIs with a fixed argv, a deadline and capped output), `tauminus-fido`
  (FIDO2 signing), `tauminus-team` (the team protocol, pure).
- Composition edges where one transport is built on another:
  `tauminus-ssh` on `tauminus-pty` and `tauminus-mosh` (Mosh starts after an
  SSH bootstrap and runs `mosh-client` in a local PTY), `tauminus-mosh` on
  `tauminus-pty`, and `tauminus-sync` on `tauminus-store` (sync reads and
  writes the records the store owns).

Any other edge between adapters needs this list changed first.
`cargo xtask deps` checks the domain and app crates against their allowlists
and every adapter manifest against this list. A `tauminus-*` crate that is not
in its adapter table (`ADAPTERS` in `xtask/src/main.rs`) fails the check, as
does a table entry with no crate, so a new adapter starts with a change to this
ADR. Dev-dependencies are not checked.

The app crate uses the workspace `vte` parser to recognize terminal queries across
PTY output chunks. The session matches their replies before deciding whether it
can hand user input over to Chat. For Raw edits, `icu_properties` classifies
characters without retaining prompt text, and `unicode-segmentation` locates
grapheme boundaries in the bounded draft. All three operate in memory without
access to the PTY or filesystem.

Amended 2026-12-03: `tauminus-forge` is the forge adapter ADR 0036 names.
It fetches GitHub owner avatars over HTTPS and caches them on disk (issue
#121). It depends on the app and domain crates only, so it adds no edge
between adapters. `deny.toml` lists it as the second crate that may use
`reqwest`.

Amended 2026-12-04: `tauminus-runtime` is the adapter of the session
runtimes ([ADR 0044](0044-runtimes-and-herdr.md)). Its tmux scan and parser
run through `HostExec` and depend on the app and domain crates and on
`tauminus-cli`, a leaf crate that any adapter may use. It uses `shown` from
that crate to keep control, bidi and zero-width characters out of session
names. `cargo xtask deps` checks the edge `tauminus-runtime` to
`tauminus-cli` with the other listed edges.

`tauri-plugin-picked-document` is the adapter for Android document
providers. It stages the selected URI into an open file for the upload
service. The plugin has no dependencies on other workspace crates. No shell
registers it yet: the Android entry point (#990) will own its registration
and pass the upload size limit.

### The guard helper is a host binary, outside the adapters

Amended 2026-12-03, when issue #165 added `tauminus-guard`
([ADR 0045](0045-guard-helper.md)).

`tauminus-guard` builds the helper that runs on a guarded host. It is a
binary of its own, copied to hosts, and is neither an adapter nor a part of
the desktop. It depends on `tauminus-domain` for the guard rules and on no
other workspace crate: no `tauminus-app`, no adapter and no async runtime.
Its normal dependencies are allowlisted in `LAYER_RULES` like those of the
domain and app crates: `nix`, `serde`, `serde_json`, `sha2` and
`tauminus-domain`. No crate depends on it; the desktop installs its built
binary and talks to it over the wire format of ADR 0045.

Amended 2026-12-11 for issue #815: the guard rules and the helper's broker and
check modes are deferred to
[#814](https://github.com/KKloudTarus/tauminus/issues/814). The helper stays a
host binary outside the adapters, for the status hook, the journal and
supervised Codex.

Amended 2026-12-12 for PR #820, which supervises Codex on local Windows:
on Windows only, the helper also depends on `windows-sys` (the job object,
the socket folder's access list and the pinned Codex image), `uds_windows`
(the AF_UNIX socket supervised Codex talks over) and `getrandom` (that
socket's unguessable name). They are allowlisted in `LAYER_RULES` with the
others.

Amended 2026-12-13 for Windows code signing (ADR 0033): on a Windows host
the helper also has `embed-resource` as a build dependency, which compiles
the version information SignPath requires of every file it signs. It is
allowlisted in `LAYER_RULES` with the others.

### Managed worktree VM service and client

The `tauminus-managed` operator service composes its SQLite lease ledger and
HTTP receiver with the `tauminus-cloud` EC2 provider. Its only adapter edge
is to `tauminus-cloud`. The cloud adapter also owns the typed managed VM wire
protocol. Its optional `managed-http` feature sends that protocol to the
selected operator using the platform certificate verifier. The desktop owns
native consent, the endpoint-specific OS keychain entry and the Specta IPC
types used by the renderer. Cloud providers and the operator service depend
only on the serialization contract at this boundary.

### Frontend tooling

- pnpm 12 workspace, versions pinned exactly.
- TypeScript 7.0 for type checking. TS 7 ships no compiler API, so
  `typescript-eslint` cannot run; oxlint with type-aware rules (via
  `oxlint-tsgolint`) and oxfmt replace ESLint and Prettier.
- The React Compiler rules load from `eslint-plugin-react-hooks` as an oxlint
  JS plugin.
- Vitest 5 with two projects: Node for pure logic, Chromium through Playwright
  for components, because xterm.js needs real layout and canvas.

### Security defaults

- App commands get generated `allow-*` permissions from `build.rs`, and the
  main window's capability grants only the commands it calls.
- A strict CSP. `style-src` allows inline styles because xterm.js injects them.
- `freezePrototype` is off. `@xterm/addon-webgl` 0.19.0 bundles VS Code's
  `KeyCodeUtils`, which runs `e.toString = t` at module load. With
  `Object.prototype` frozen, that assignment hits JavaScript's "override
  mistake" (the inherited `toString` is non-writable), so WebKitGTK throws
  `TypeError: Attempted to assign to readonly property` and the bundle stops
  before React starts. Reproduced on 2026-10-21 by capturing the error in the
  running app. Re-enable once the addon stops assigning `toString`; the CSP
  already blocks the script injection that freezing would defend against.

### Terminal renderer

xterm.js renders with WebGL on WKWebView and hardware-accelerated WebView2.
Automatic rendering uses DOM on WebKitGTK and on WebView2 when its adapter
identifies itself as Microsoft Basic Render Driver. On that Windows software
driver, WebGL read pixels back during every matched glyph commit and often
submitted the glyph a refresh later. Explicit renderer preferences take
precedence. [Windows benchmark](../benchmarks.md#native-xterm-redraws-for-224)

On WebKitGTK the WebGL renderer left the screen blank
after `vim` switched to the alternate buffer until something forced a redraw;
the DOM renderer drew the same bytes correctly, which also rules out the IPC
path. The DOM renderer was about 15% slower and used less memory in the 100 MB
benchmark ([benchmarks](../benchmarks.md)). Loading a second WebGL addon into
a terminal also rendered nothing there, so a terminal that loses its context
or its slot in the WebGL budget stays on the DOM renderer.

### Repository checks

`cargo clippy` with `pedantic`, `cargo deny` (GPL-compatible license allowlist,
crate bans per layer), REUSE, typos, and zizmor for workflow security. Actions
are pinned by commit SHA. Git hooks (lefthook) are opt-in, because installing
them rewrites `core.hooksPath`.

## Rejected

- **One crate per layer** (`domain`, `application`, `adapters`): no surveyed
  project does it, and it puts unrelated drivers in one compilation unit.
- **`async-trait` ports:** boxed futures on every write and read.
- **ESLint with typescript-eslint:** blocked by TypeScript 7.
- **Mandatory pre-commit hooks:** conflict with contributors who already set
  `core.hooksPath`.
