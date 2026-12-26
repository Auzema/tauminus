# Architecture

How the code is split, how a terminal session flows through it, where state
lives, and where new code goes. Decisions behind this layout are in
[ADR 0003](adr/0003-workspace-layout.md). The target architecture of the
workspace rebuild is in [plan/epic.md section 3](plan/epic.md#3-architecture-plan).
Where this file describes the code, it describes the code on `main`. Planned
parts are marked as planned and name the issue that builds them.

## Layout

The Cargo workspace includes the crates under `crates/`, the desktop
shell `apps/desktop/src-tauri` (package `tauminus-desktop`) and `xtask`.

```
Cargo.toml                 virtual workspace manifest
crates/
  tauminus-domain/         rules and types, no I/O, no runtime
  tauminus-app/            use cases and ports
  tauminus-agents/         adapter: a screen model per agent pane (vte, no scrollback), the screen rule sets, launch plans, the capability matrix and the hook journal reader
  tauminus-charset/        adapter: host character sets to and from UTF-8, and other tools' file encodings
  tauminus-cli/            leaf: runs the user's own CLIs with a fixed argv, a deadline and capped output
  tauminus-cloud/          adapter: hosts from cloud accounts through the providers' CLIs
  tauminus-fido/           leaf: FIDO2 assertions from USB security keys (ctap-hid-fido2)
  tauminus-forge/          adapter: GitHub project avatars and their local cache, npm release versions
  tauminus-guard/          executable: the host helper for agent status hooks, the journal and supervised Codex
  tauminus-import/         adapter: hosts from CSV, PuTTY, MobaXterm and SecureCRT files
  tauminus-managed/        executable: manages EC2 worktree machines through tauminus-cloud
  tauminus-mosh/           adapter: the upstream mosh-client on a PTY
  tauminus-presence/       adapter: Touch ID, Windows Hello, polkit before the keychain unlocks
  tauminus-pty/            adapter: local shells over portable-pty
  tauminus-runtime/        adapter: the read-only session watch over TLS for a host with provisioned peer certificates
  tauminus-secrets/        adapter: secrets from 1Password, Bitwarden and HashiCorp Vault CLIs
  tauminus-serial/         adapter: serial ports over serialport
  tauminus-ssh/            adapter: SSH over russh, known_hosts, auth, proxies, SFTP, forwards, ssh_config import
  tauminus-store/          adapter: hosts, snippets, triggers, vault, history and recordings on disk
  tauminus-sync/           adapter: encrypted sync through a folder, a git remote or S3-compatible storage
  tauminus-team/           leaf: the team vault protocol (ADR 0034), pure
  tauminus-telnet/         adapter: Telnet over TCP
apps/desktop/
  src-tauri/               Tauri shell: composition root, IPC commands, wire types
  src/
    app/                   Workbench, Root, ResponsiveFrame, Palette, theme and global styles
    design/                shared controls, tokens, component styles and design rules tests
    features/              one folder per feature, listed in "The view side"
    ipc/                   the only code that imports @tauri-apps; bindings.ts is generated; fake-*.ts for tests
  e2e/                     Playwright specs against the fakes
xtask/                     `cargo xtask ci | rust | web | deps | bindings | guard-helper | flood | updater-sign`
docs/                      spec, ADRs, plan, roadmap, benchmarks
```

`tauminus-team` is used by no other crate yet. The Hub that serves it is in
the teams epic of [roadmap.md](roadmap.md).

## Dependency direction

Layers point inward:

```
tauminus-desktop (composition root)
        │
        ▼
 adapters (tauminus-pty, -ssh, -store, ...)
        │
        ▼
tauminus-app ──► tauminus-domain
```

The compiler enforces the direction, because a crate can only use what its
manifest lists. Three checks keep the manifests honest:

- `cargo xtask deps` allowlists the normal dependencies of the two inner crates
  (`LAYER_RULES` in `xtask/src/main.rs`) and checks every adapter manifest
  against the edge list of [ADR 0003](adr/0003-workspace-layout.md#edges-between-adapters)
  (`ADAPTERS`, `LEAVES` and `COMPOSITION_EDGES`). A crate that is not in the
  adapter table fails the check, and so does a table entry with no crate.
- `deny.toml` bans each driver outside its adapter: `portable-pty` outside
  `tauminus-pty`, `russh` outside `tauminus-ssh`, `encoding_rs` outside
  `tauminus-charset`, `serialport` outside `tauminus-serial`, `keyring-core`
  outside `tauminus-store`, `reqwest` outside the sync, forge and managed-cloud
  clients and the Tauri updater,
  `arboard` outside the desktop shell, and `tauri` and `specta` outside the
  desktop shell and their plugins.
- `cargo xtask ci` runs both, plus format, clippy, tests and the frontend
  checks.

### The domain

The domain uses these crates for operations on in-memory data.

| Crate | Used for |
|---|---|
| `thiserror` | error types |
| `regex`, `regex-syntax` | highlight rules, matched and checked with one engine ([ADR 0020](adr/0020-highlight-sets.md)) |
| `zmodem2` | the Zmodem protocol as a state machine the caller drives ([ADR 0025](adr/0025-zmodem-receive.md)) |
| `memchr` | the substring search for a Zmodem offer in each output chunk |
| `data-encoding`, `flate2`, `md5` | base64, zlib and the MD5 check of trzsz lines ([ADR 0031](adr/0031-trzsz.md)) |
| `sha2` | SHA-256 hashes for snippets |
| `png`, `zune-jpeg`, `image-webp` | decode host avatars before storing them |

No tokio, no serde, no driver. Wire types live in the desktop shell, and
`tauminus-store` maps hosts to its file format.

### The app crate

`tauminus-app` uses `tauminus-domain`, `thiserror`, `tracing`, `zeroize`,
`sha2` (a fingerprint another device cannot match with a different host,
[ADR 0030](adr/0030-sync.md)) and `tokio` for channels, timers and task
spawning. It also uses `base64`, `serde`, `serde_json` and `toml` to process host
data, `sha1` for Git object ids and `url` to parse Git remote addresses.
Use cases such as `SessionManager`, `LocalShells`, `SshSessions`,
`HostBook` and the vault live here, with the ports adapters implement
(`ports.rs`).

### Adapters

The table lists the normal dependencies of each adapter on other workspace
crates.

| Adapter | Other `tauminus` crates it uses |
|---|---|
| `tauminus-agents` | app, domain |
| `tauminus-charset` | domain |
| `tauminus-cli` | none (leaf) |
| `tauminus-cloud` | app, cli, domain |
| `tauminus-fido` | none (leaf) |
| `tauminus-forge` | app, domain |
| `tauminus-import` | app, charset, domain |
| `tauminus-managed` | cloud |
| `tauminus-mosh` | app, domain, pty |
| `tauminus-presence` | app |
| `tauminus-pty` | app, domain |
| `tauminus-runtime` | app, cli, domain |
| `tauminus-secrets` | app, cli, domain |
| `tauminus-serial` | app, charset, domain |
| `tauminus-ssh` | app, charset, domain, fido, pty |
| `tauminus-store` | app, domain |
| `tauminus-sync` | app, domain, store |
| `tauminus-team` | none (leaf) |
| `tauminus-telnet` | app, charset, domain |

Leaves any adapter may use: `tauminus-charset`, `tauminus-cli`,
`tauminus-fido`, `tauminus-team`. Composition edges, each allowed in one
direction only: `managed` to `cloud`, `ssh` to `pty`, `ssh` to `mosh`,
`mosh` to `pty`, `sync` to `store` (`COMPOSITION_EDGES`). The managed VM
service builds on the cloud adapter's machine and wire types. SSH downloads use the PTY adapter for native local publication. The
`ssh` to `mosh` edge is allowed and unused today. Any other edge between adapters needs the ADR 0003 list changed first.

`tauminus-desktop` composes the adapters and registers the Tauri commands. It is the only workspace crate that depends on
Tauri or Specta.
The host runs `tauminus-guard` as a separate executable. It serves the agent
status hook, the journal stream and supervised Codex. It is not an adapter:
`cargo xtask deps` lists it in `NOT_ADAPTERS`, and its `LAYER_RULES` entry
allows `tauminus-domain` as its only workspace dependency. Its broker and check
modes are deferred to [#814](https://github.com/KKloudTarus/tauminus/issues/814). [ADR 0045](adr/0045-guard-helper.md)

### Removed in the rebuild

- The AI assistant (issue #95, [ADR 0022](adr/0022-ai-assistant.md)): the
  `tauminus-ai` crate, the `ai` modules of the domain, app, store and desktop
  crates, the `ai_*` commands and the assistant dialog.
- The external editor flow for remote files (issue #96): the `sftp_edit`,
  `edit_done` and `edits_status` commands and `src-tauri/src/edit.rs`. The
  workspace now edits files in CodeMirror 6. [ADR 0041](adr/0041-editor.md)

The [deletion map](plan/epic.md#311-deletion-map) also covers the old shell,
dialog bridge and standalone dialogs. CI runs `ci/check_retired_test.py`
and `ci/check_retired.py` to catch retired paths and identifiers.

### Rebuild dependency inventory

The comparison starts at `0ac58f03`, the parent of the commit introducing the rebuild plan. The tables cover the packages still present from every new external name/version pair in the Cargo and pnpm locks, including replacements of an older version, build tools and target-specific packages. The Rust table also includes existing transitive crates taken as new direct dependencies. The JavaScript table includes the existing headless terminal parser used for recording playback. A source import scan of the desktop's TypeScript, JavaScript and CSS found uses for all 35 direct production dependencies, including `pdfjs-dist` for PDF preview. The old `cmdk` palette and the Inter font have left the manifest and lock. The cloud and secrets adapters dropped unused direct `tracing` declarations. The cloud adapter uses `serde` directly to deserialize GCE operation errors.

The tray uses Tauri's `tray-icon` feature. The `tray-icon` driver remains behind `tauri`, the `rfd` dialog driver behind `tauri-plugin-dialog`, and agent screen parsing through `vte` behind `tauminus-agents`. The direct callers of banned drivers are checked by `cargo deny check bans`. Hugeicons supplies control and folder glyphs through the desktop icon registry. CodeMirror and Lezer supply editor state, views, language services, highlighting and merge views. The headless xterm parser replays saved terminal frames.

Sizes measure the compressed Cargo archive or the unpacked npm release, including documentation and platform binaries. Maintenance was checked on 2026-12-08, with the GCE YAML, ECDSA, elliptic-curve, Serde and managed HTTP entries checked on 2026-12-10. The X11 entries were checked on 2026-12-15. Lefthook, its 11 platform binaries, react-resizable-panels, the Geist and JetBrains Mono fonts, oxfmt, oxlint and their platform binaries, Rolldown and its platform binaries, the Oxc AST types and Vite were checked on 2026-12-16. For upstream GitHub repositories, **Active** means a push within the preceding year, **Quiet** means an older last push, and **Archived** uses the repository flag. The **Last activity** date is the last upstream push, including monorepo activity. For other or unavailable repositories, **Listed** means an unyanked crate or undeprecated npm release; the date is the latest stable crate release or the pinned npm release. Existing advisory exceptions are documented in `deny.toml`.

Cargo licences follow the allowlist and scoped exceptions in `deny.toml`. The pnpm production graph uses MIT, the MIT option of Apache-2.0 OR MIT, and OFL-1.1 for bundled fonts. New tooling packages also use Apache-2.0. Run `cargo deny --locked check advisories bans licenses sources`, `pnpm audit --prod --audit-level high` and `reuse lint` to repeat the policy checks. Refresh the affected rows when a lockfile changes a package or version, or a manifest changes a direct dependency or feature. Use the same baseline, registry size units and maintenance sources, then rerun the policy checks.

The managed HTTP inventory check on 2026-12-10 passed Cargo's bans, licences and sources checks, the pnpm production audit and REUSE lint. The Cargo advisory check reported RUSTSEC-2026-0662 for `p521@0.14.0`, also present in the base branch's lockfile. The X11 inventory check on 2026-12-15 passed all four Cargo checks, the pnpm production audit and REUSE lint. Cargo reported the second `x11rb` and `x11rb-protocol` versions as duplicate-version warnings, which `deny.toml` allows.

The agent's text-only screen uses the desktop terminal's xterm Unicode 11 cell widths for wrapping and editing. It still drops combining marks from the stored text. With the locked Cargo and desktop dependencies installed, run `node ci/agent-widths.mjs` to compare every Unicode scalar. After updating either width provider, regenerate the differing ranges with `node ci/agent-widths.mjs --write` and run the comparison again.

<details>
<summary>Rust packages (134)</summary>

| Package and resolved version | Purpose | Declared SPDX licence | Maintenance | Last activity | Bytes |
| --- | --- | --- | --- | --- | ---: |
| `anyhow@1.0.105` | Flexible concrete Error type built on std::error::Error | MIT OR Apache-2.0 | Active | 2026-12-06 | 49,005 |
| `apple-native-keyring-store@1.0.3` | Apple-native credential store for keyring | MIT OR Apache-2.0 | Active | 2026-12-02 | 29,317 |
| `arrayvec@0.7.9` | A vector with fixed capacity, backed by an array (it can be stored on the stack too). Implements fixed capacity ArrayVec and ArrayString | MIT OR Apache-2.0 | Active | 2026-11-28 | 35,336 |
| `atk@0.19.0` | Rust bindings for the ATK library | MIT | Active | 2026-12-01 | 34,729 |
| `atk-sys@0.19.0` | FFI bindings to libatk-1 | MIT | Active | 2026-12-01 | 26,099 |
| `base64@0.21.7` | encodes and decodes base64 as bytes or utf8 | MIT OR Apache-2.0 | Active | 2026-11-19 | 82,576 |
| `base64@0.23.1` | encodes and decodes base64 as bytes or utf8 | MIT OR Apache-2.0 | Active | 2026-11-19 | 93,605 |
| `bit-set@0.11.1` | A set of bits | Apache-2.0 OR MIT | Active | 2026-11-10 | 19,997 |
| `bit-vec@0.10.2` | A vector of bits | Apache-2.0 OR MIT | Active | 2026-11-10 | 30,676 |
| `byteorder-lite@0.1.0` | Library for reading/writing numbers in big-endian and little-endian | Unlicense OR MIT | Quiet | 2024-04-07 | 15,909 |
| `bytes@1.12.2` | Types and traits for working with bytes | MIT | Active | 2026-11-17 | 79,024 |
| `cairo-rs@0.22.11` | Rust bindings for the Cairo library | MIT | Active | 2026-12-07 | 57,318 |
| `cairo-sys-rs@0.22.9` | FFI bindings to libcairo | MIT | Active | 2026-12-07 | 14,533 |
| `cargo-platform@0.3.3` | Cargo's representation of a target platform | MIT OR Apache-2.0 | Active | 2026-12-07 | 13,489 |
| `cargo_metadata@0.23.1` | structured access to the output of `cargo metadata` | MIT | Active | 2026-04-10 | 30,497 |
| `cfg-expr@0.20.11` | A parser and evaluator for Rust `cfg()` expressions | MIT OR Apache-2.0 | Active | 2026-11-13 | 45,860 |
| `cssparser@0.38.0` | Rust implementation of CSS Syntax Level 3 | MPL-2.0 | Active | 2026-11-23 | 57,272 |
| `ctap-hid-fido2@3.6.1` | Rust FIDO2 CTAP library | MIT | Active | 2026-11-02 | 97,932 |
| `dom_query@0.30.0` | HTML querying and manipulation with CSS selectors | MIT | Active | 2026-11-26 | 189,197 |
| `ecdsa@0.17.1` | Signs and verifies ECDSA keys in the SSH stack | Apache-2.0 OR MIT | Active | 2026-12-09 | 38,555 |
| `elliptic-curve@0.14.3` | Provides elliptic-curve traits and key types used by the SSH stack | Apache-2.0 OR MIT | Active | 2026-12-07 | 51,761 |
| `encoding_rs@0.8.44` | A Gecko-oriented implementation of the Encoding Standard | (Apache-2.0 OR MIT) AND BSD-3-Clause | Active | 2026-11-18 | 554,960 |
| `filedescriptor@0.8.3` | More ergonomic wrappers around RawFd and RawHandle | MIT | Active | 2026-12-07 | 12,635 |
| `flate2@1.1.11` | DEFLATE compression and decompression exposed as Read/BufRead/Write streams. Supports miniz_oxide and multiple zlib implementations. Supports zlib, gzip, and raw deflate streams | MIT OR Apache-2.0 | Active | 2026-11-21 | 89,270 |
| `gdk@0.19.0` | Rust bindings for the GDK 3 library | MIT | Active | 2026-12-01 | 87,587 |
| `gdk-pixbuf@0.22.11` | Rust bindings for the GdkPixbuf library | MIT | Active | 2026-12-07 | 21,537 |
| `gdk-pixbuf-sys@0.22.9` | FFI bindings to libgdk_pixbuf-2.0 | MIT | Active | 2026-12-07 | 13,298 |
| `gdk-sys@0.19.0` | FFI bindings to libgdk-3 | MIT | Active | 2026-12-01 | 76,667 |
| `gdkwayland-sys@0.19.0` | FFI bindings to libgdk-3-wayland | MIT | Active | 2026-12-01 | 5,153 |
| `gdkx11@0.19.0` | Rust bindings for the GDK X11 library | MIT | Active | 2026-12-01 | 12,835 |
| `gdkx11-sys@0.19.0` | FFI binding for libgdkx11 | MIT | Active | 2026-12-01 | 7,833 |
| `gio@0.22.11` | Rust bindings for the Gio library | MIT | Active | 2026-12-07 | 252,299 |
| `gio-sys@0.22.11` | FFI bindings to libgio-2.0 | MIT | Active | 2026-12-07 | 83,117 |
| `glib@0.22.11` | Rust bindings for the GLib library | MIT | Active | 2026-12-07 | 306,640 |
| `glib-macros@0.22.11` | Rust bindings for the GLib library, proc macros crate | MIT | Active | 2026-12-07 | 71,788 |
| `glib-sys@0.22.11` | FFI bindings to libglib-2.0 | MIT | Active | 2026-12-07 | 67,054 |
| `glob@0.3.4` | Support for matching file paths against Unix shell style patterns | MIT OR Apache-2.0 | Active | 2026-10-08 | 23,511 |
| `gobject-sys@0.22.9` | FFI bindings to libgobject-2.0 | MIT | Active | 2026-12-07 | 22,055 |
| `gtk@0.19.0` | GTK 3 bindings, used directly for the Linux window resize border | MIT | Active | 2026-12-01 | 415,169 |
| `gtk-sys@0.19.0` | FFI bindings to libgtk-3 | MIT | Active | 2026-12-01 | 141,077 |
| `gtk3-macros@0.19.0` | proc-macro crate for the GTK 3 library Rust bindings | MIT | Active | 2026-12-01 | 6,829 |
| `html5ever@0.40.1` | High-performance browser-grade HTML5 parser | MIT OR Apache-2.0 | Active | 2026-11-17 | 86,221 |
| `http-body-util@0.1.5` | Bounds and collects request bodies and constructs responses for the managed VM service | MIT | Active | 2026-11-13 | 18,574 |
| `httpdate@1.0.3` | Formats HTTP response dates for Hyper's HTTP/1 server | MIT OR Apache-2.0 | Quiet | 2024-12-22 | 10,639 |
| `hyper@1.12.0` | Serves HTTP/1 requests on the managed operator's loopback listener | MIT | Active | 2026-12-09 | 172,269 |
| `hyper-util@0.1.21` | Adapts Tokio TCP streams to Hyper's connection interface | MIT | Active | 2026-12-09 | 126,820 |
| `image-webp@0.2.5` | WebP encoding and decoding in pure Rust | MIT OR Apache-2.0 | Active | 2026-12-02 | 82,670 |
| `javascriptcore-rs@2.0.0` | Rust bindings for the JavaScriptCore library | MIT | Active | 2026-12-02 | 18,948 |
| `javascriptcore-rs-sys@2.0.0` | Sys functions for the Rust bindings of the JavaScriptCore library | MIT | Active | 2026-12-02 | 12,620 |
| `json-patch@5.0.0` | RFC 6902, JavaScript Object Notation (JSON) Patch | MIT OR Apache-2.0 | Active | 2026-12-07 | 18,210 |
| `jsonptr@0.8.2` | Data structures and logic for resolving, assigning, and deleting by JSON Pointers (RFC 6901) | MIT OR Apache-2.0 | Active | 2026-08-20 | 62,981 |
| `keyring-core@1.1.0` | Cross-platform library for managing passwords/secrets | MIT OR Apache-2.0 | Active | 2026-11-20 | 37,026 |
| `libappindicator@0.10.0` | Rust safe bindings for libappindicator | Apache-2.0 OR MIT | Listed | 2026-11-19 | 51,736 |
| `libappindicator-sys@0.10.0` | Rust sys bindings for libappindicator | Apache-2.0 OR MIT | Listed | 2026-11-19 | 10,040 |
| `libloading@0.9.1` | Bindings around the platform's dynamic library loading primitives with greatly improved memory safety | ISC | Active | 2026-11-13 | 31,795 |
| `libyaml-rs@0.3.0` | Parses YAML into the events `yaml_serde` uses to decode GCE operation errors | MIT | Active | 2026-03-11 | 64,160 |
| `markup5ever@0.40.0` | Common code for xml5ever and html5ever | MIT OR Apache-2.0 | Active | 2026-11-17 | 19,195 |
| `muda@0.22.0` | Menu Utilities for Desktop Applications | Apache-2.0 OR MIT | Active | 2026-12-05 | 142,713 |
| `objc2-uniform-type-identifiers@0.3.2` | Bindings to the UniformTypeIdentifiers framework | Zlib OR Apache-2.0 OR MIT | Active | 2026-11-21 | 16,935 |
| `open@5.4.5` | Open a path or URL using the program configured on the system | MIT | Active | 2026-10-30 | 43,425 |
| `pango@0.22.9` | Rust bindings for the Pango library | MIT | Active | 2026-12-07 | 50,989 |
| `pango-sys@0.22.11` | FFI bindings to libpango-1.0 | MIT | Active | 2026-12-07 | 28,889 |
| `phf@0.14.0` | Runtime support for perfect hash function data structures | MIT | Active | 2026-12-07 | 27,393 |
| `phf_codegen@0.14.0` | Codegen library for PHF types | MIT | Active | 2026-12-07 | 17,417 |
| `phf_generator@0.14.0` | PHF generation logic | MIT | Active | 2026-12-07 | 20,446 |
| `phf_macros@0.14.0` | Macros to generate types in the phf crate | MIT | Active | 2026-12-07 | 23,963 |
| `phf_shared@0.14.0` | Support code shared by PHF libraries | MIT | Active | 2026-12-07 | 20,291 |
| `pin-project-lite@0.2.19` | A lightweight version of pin-project written with declarative macros | Apache-2.0 OR MIT | Active | 2026-12-02 | 33,860 |
| `png@0.18.1` | PNG decoding and encoding library in pure Rust | MIT OR Apache-2.0 | Active | 2026-09-23 | 125,800 |
| `quick-error@2.0.1` | A macro which makes error types pleasant to write | MIT OR Apache-2.0 | Quiet | 2024-04-21 | 14,265 |
| `rand@0.10.4` | Random number generators and other randomness functionality | MIT OR Apache-2.0 | Active | 2026-12-06 | 107,579 |
| `regex@1.13.2` | Matches terminal highlight rules and GCE capacity messages for the requested VM type and zone | MIT OR Apache-2.0 | Active | 2026-11-18 | 162,594 |
| `regex-automata@0.4.19` | Automata construction and matching using regular expressions | MIT OR Apache-2.0 | Active | 2026-11-18 | 630,798 |
| `regex-syntax@0.8.12` | A regular expression parser | MIT OR Apache-2.0 | Active | 2026-11-18 | 359,630 |
| `rfd@0.18.0` | Rusty File Dialog | MIT | Active | 2026-11-28 | 64,282 |
| `ryu@1.0.23` | Formats floating-point values for `yaml_serde`, the cloud adapter's YAML decoder | Apache-2.0 OR BSL-1.0 | Active | 2026-08-06 | 52,823 |
| `selectors@0.41.0` | CSS Selectors matching for Rust | MPL-2.0 | Active | 2026-12-06 | 69,626 |
| `semver@1.0.28` | Parser and evaluator for Cargo's flavor of Semantic Versioning | MIT OR Apache-2.0 | Active | 2026-06-24 | 33,064 |
| `serde@1.0.230` | Serializes and deserializes settings, stored data and IPC payloads | MIT OR Apache-2.0 | Active | 2026-12-08 | 83,171 |
| `serde_core@1.0.230` | Provides Serde's serialization and deserialization traits | MIT OR Apache-2.0 | Active | 2026-12-08 | 62,430 |
| `serde_derive@1.0.230` | Generates Rust implementations of Serialize and Deserialize at build time | MIT OR Apache-2.0 | Active | 2026-12-08 | 59,724 |
| `serde_json@1.0.157` | A JSON serialization file format | MIT OR Apache-2.0 | Active | 2026-12-07 | 160,492 |
| `servo_arc@0.5.0` | A fork of std::sync::Arc with some extra functionality and without weak references | MIT OR Apache-2.0 | Active | 2026-12-06 | 18,687 |
| `soup3@0.9.0` | Soup crate for Rust | MIT | Listed | 2026-03-08 | 3,597,080 |
| `soup3-sys@0.9.0` | FFI bindings of Soup 3 | MIT | Listed | 2026-03-08 | 25,122 |
| `string_cache@0.11.0` | A string interning library for Rust, developed as part of the Servo project | MIT OR Apache-2.0 | Active | 2026-11-03 | 18,195 |
| `string_cache_codegen@0.11.2` | A codegen library for string-cache, developed as part of the Servo project | MIT OR Apache-2.0 | Active | 2026-11-03 | 10,124 |
| `system-deps@7.0.8` | Discover and configure system dependencies from declarative dependencies in Cargo.toml | MIT OR Apache-2.0 | Active | 2026-12-04 | 30,092 |
| `system-deps@9.0.1` | Discover and configure system dependencies from declarative dependencies in Cargo.toml | MIT OR Apache-2.0 | Active | 2026-12-04 | 67,081 |
| `tao@0.38.0` | Cross-platform window manager library | Apache-2.0 | Active | 2026-12-05 | 315,842 |
| `target-lexicon@0.13.5` | LLVM target triple types | Apache-2.0 WITH LLVM-exception | Active | 2026-11-13 | 26,928 |
| `tauri@2.13.0` | Make tiny, secure apps for all desktop platforms with Tauri | Apache-2.0 OR MIT | Active | 2026-12-07 | 351,377 |
| `tauri-build@2.8.0` | build time code to pair with https://crates.io/crates/tauri | Apache-2.0 OR MIT | Active | 2026-12-07 | 45,713 |
| `tauri-codegen@2.8.0` | code generation meant to be consumed inside of `tauri` through `tauri-build` or `tauri-macros` | Apache-2.0 OR MIT | Active | 2026-12-07 | 39,643 |
| `tauri-macros@2.8.0` | Macros for the tauri crate | Apache-2.0 OR MIT | Active | 2026-12-07 | 37,828 |
| `tauri-plugin@2.8.0` | Build script and runtime Tauri plugin definitions | Apache-2.0 OR MIT | Active | 2026-12-07 | 22,875 |
| `tauri-plugin-dialog@2.9.0` | Native system dialogs for opening and saving files along with message dialogs on your Tauri application | Apache-2.0 OR MIT | Active | 2026-12-08 | 66,993 |
| `tauri-plugin-fs@2.8.0` | Access the file system | Apache-2.0 OR MIT | Active | 2026-12-08 | 96,517 |
| `tauri-plugin-notification@2.8.1` | Send desktop and mobile notifications on your Tauri application | Apache-2.0 OR MIT | Active | 2026-12-08 | 91,594 |
| `tauri-plugin-updater@2.14.1` | In-app updates for Tauri applications | Apache-2.0 OR MIT | Active | 2026-12-08 | 85,603 |
| `tauri-runtime@2.13.0` | Runtime for Tauri applications | Apache-2.0 OR MIT | Active | 2026-12-07 | 48,185 |
| `tauri-runtime-wry@2.13.0` | Wry bindings to the Tauri runtime | Apache-2.0 OR MIT | Active | 2026-12-07 | 79,954 |
| `tauri-utils@2.11.0` | Utilities for Tauri | Apache-2.0 OR MIT | Active | 2026-12-07 | 171,970 |
| `tempfile@3.27.0` | A library for managing temporary files and directories | MIT OR Apache-2.0 | Active | 2026-12-04 | 44,780 |
| `time@0.3.55` | Format the Google Cloud VM termination time as an RFC 3339 UTC timestamp | MIT OR Apache-2.0 | Active | 2026-10-16 | 279,955 |
| `toml@1.1.8+spec-1.1.0` | A native Rust encoder and decoder of TOML-formatted files and streams. Provides implementations of the standard Serialize/Deserialize traits for TOML data to facilitate deserializing and serializing Rust structures | MIT OR Apache-2.0 | Active | 2026-12-01 | 56,518 |
| `tray-icon@0.27.0` | Create tray icons for desktop applications | MIT OR Apache-2.0 | Active | 2026-12-03 | 68,911 |
| `unicode-width@0.1.14` | Determine displayed width of `char` and `str` types according to Unicode Standard Annex #11 rules | MIT OR Apache-2.0 | Active | 2026-10-28 | 271,615 |
| `unicode-width@0.2.3` | Agent screen cell widths, adjusted to match the desktop's xterm Unicode 11 provider | MIT OR Apache-2.0 | Active | 2026-10-28 | 209,503 |
| `vte@0.15.0` | Parser for implementing terminal emulators | Apache-2.0 OR MIT | Active | 2026-12-02 | 57,487 |
| `web_atoms@0.3.0` | Atoms for xml5ever and html5ever | MIT OR Apache-2.0 | Active | 2026-11-17 | 27,901 |
| `webkit2gtk@3.0.0` | Rust bindings for webkit-gtk library | MIT | Active | 2026-12-02 | 79,584 |
| `webkit2gtk-sys@3.0.0` | Rust binding for webkit-gtk library | MIT | Active | 2026-12-02 | 29,167 |
| `windows@0.101.0` | Rust for Windows | MIT OR Apache-2.0 | Active | 2026-12-08 | 9,484,221 |
| `windows-collections@0.101.0` | Windows collection types | MIT OR Apache-2.0 | Active | 2026-12-08 | 27,536 |
| `windows-core@0.101.0` | Core type support for COM and Windows | MIT OR Apache-2.0 | Active | 2026-12-08 | 51,610 |
| `windows-future@0.101.0` | Windows async types | MIT OR Apache-2.0 | Active | 2026-12-08 | 18,983 |
| `windows-implement@0.101.0` | The implement macro for the Windows crates | MIT OR Apache-2.0 | Active | 2026-12-08 | 15,420 |
| `windows-interface@0.101.0` | The interface macro for the Windows crates | MIT OR Apache-2.0 | Active | 2026-12-08 | 14,488 |
| `windows-link@0.101.0` | Linking for Windows | MIT OR Apache-2.0 | Active | 2026-12-08 | 7,084 |
| `windows-numerics@0.101.0` | Windows numeric types | MIT OR Apache-2.0 | Active | 2026-12-08 | 10,978 |
| `windows-reference@0.101.0` | Windows reference type | MIT OR Apache-2.0 | Active | 2026-12-08 | 12,088 |
| `windows-result@0.101.0` | Windows error handling | MIT OR Apache-2.0 | Active | 2026-12-08 | 14,276 |
| `windows-strings@0.101.0` | Windows string types | MIT OR Apache-2.0 | Active | 2026-12-08 | 15,157 |
| `windows-threading@0.101.0` | Windows threading | MIT OR Apache-2.0 | Active | 2026-12-08 | 11,284 |
| `windows-time@0.101.0` | Windows time types | MIT OR Apache-2.0 | Active | 2026-12-08 | 12,681 |
| `wry@0.58.2` | Cross-platform WebView rendering library | Apache-2.0 OR MIT | Active | 2026-12-06 | 235,667 |
| `x11rb@0.14.0` | Rust bindings to X11 | MIT OR Apache-2.0 | Active | 2026-12-14 | 219,227 |
| `x11rb-protocol@0.14.0` | Rust bindings to X11 | MIT OR Apache-2.0 | Active | 2026-12-14 | 513,842 |
| `xattr@1.6.1` | unix extended filesystem attributes | MIT OR Apache-2.0 | Active | 2026-12-01 | 15,952 |
| `yaml_serde@0.10.7` | Decodes YAML errors from `gcloud` so the cloud adapter can recognize a refused VM launch | MIT OR Apache-2.0 | Active | 2026-08-18 | 72,752 |
| `zeroize@1.9.2` | Securely clear secrets from memory with a simple trait built on stable Rust primitives which guarantee memory is zeroed using an operation will not be 'optimized away' by the compiler. Uses a portable pure Rust implementation that works everywhere, even WASM, with `asm!` optimizations on select platforms | Apache-2.0 OR MIT | Active | 2026-12-07 | 30,529 |
| `zune-core@0.5.4` | Core utilities for image processing in the zune family of crates | MIT OR Apache-2.0 OR Zlib | Active | 2026-12-07 | 30,963 |
| `zune-jpeg@0.5.15` | A fast, correct and safe jpeg decoder | MIT OR Apache-2.0 OR Zlib | Active | 2026-12-07 | 88,879 |

</details>

<details>
<summary>JavaScript packages (174)</summary>

| Package and resolved version | Purpose | Declared SPDX licence | Maintenance | Last activity | Bytes |
| --- | --- | --- | --- | --- | ---: |
| `@codemirror/autocomplete@6.20.4` | Autocompletion for the CodeMirror code editor | MIT | Listed | 2026-10-19 | 256,194 |
| `@codemirror/commands@6.11.2` | Collection of editing commands for the CodeMirror code editor | MIT | Listed | 2026-11-25 | 246,833 |
| `@codemirror/lang-css@6.3.1` | Editor language support for css | MIT | Archived | 2026-04-15 | 41,188 |
| `@codemirror/lang-go@6.0.1` | Editor language support for go | MIT | Archived | 2026-04-15 | 22,934 |
| `@codemirror/lang-html@6.4.12` | Editor language support for html | MIT | Listed | 2026-08-04 | 78,820 |
| `@codemirror/lang-javascript@6.2.5` | Editor language support for javascript | MIT | Archived | 2026-04-15 | 64,094 |
| `@codemirror/lang-json@6.0.2` | Editor language support for json | MIT | Archived | 2026-04-15 | 10,751 |
| `@codemirror/lang-markdown@6.5.3` | Editor language support for markdown | MIT | Listed | 2026-11-28 | 74,006 |
| `@codemirror/lang-python@6.2.1` | Editor language support for python | MIT | Archived | 2026-04-15 | 36,987 |
| `@codemirror/lang-rust@6.0.2` | Editor language support for rust | MIT | Archived | 2026-04-15 | 8,860 |
| `@codemirror/lang-sql@6.10.0` | Editor language support for sql | MIT | Archived | 2026-04-15 | 146,145 |
| `@codemirror/lang-yaml@6.1.3` | Editor language support for yaml | MIT | Archived | 2026-04-15 | 15,718 |
| `@codemirror/language@6.13.1` | Language support infrastructure for the CodeMirror code editor | MIT | Listed | 2026-10-07 | 291,304 |
| `@codemirror/legacy-modes@6.5.5` | Collection of ported legacy language modes for the CodeMirror code editor | MIT | Listed | 2026-10-07 | 1,959,189 |
| `@codemirror/lint@6.9.8` | Linting support for the CodeMirror code editor | MIT | Listed | 2026-11-13 | 97,579 |
| `@codemirror/merge@6.13.0` | A diff/merge view for CodeMirror | MIT | Listed | 2026-11-25 | 188,234 |
| `@codemirror/search@6.7.3` | Search functionality for the CodeMirror code editor | MIT | Listed | 2026-11-25 | 138,040 |
| `@codemirror/state@6.7.6` | Editor state data structures for the CodeMirror code editor | MIT | Listed | 2026-09-22 | 440,367 |
| `@codemirror/streamparser@6.0.0` | Types for CodeMirror-5-style stream parsers | MIT | Listed | 2026-10-07 | 23,256 |
| `@codemirror/view@6.44.2` | DOM view component for the CodeMirror code editor | MIT | Listed | 2026-11-26 | 1,280,040 |
| `@emnapi/core@2.0.0-beta.2` | emnapi core | MIT | Active | 2026-12-07 | 948,301 |
| `@emnapi/runtime@2.0.0-beta.2` | emnapi runtime | MIT | Active | 2026-12-07 | 312,178 |
| `@emnapi/wasi-threads@2.2.0` | WASI threads proposal implementation in JavaScript | MIT | Active | 2026-12-07 | 55,330 |
| `@fontsource-variable/geist@5.3.1` | Self-host the Geist font in a neatly bundled NPM package | OFL-1.1 | Active | 2026-12-16 | 180,891 |
| `@fontsource-variable/jetbrains-mono@5.3.1` | Self-host the JetBrains Mono font in a neatly bundled NPM package | OFL-1.1 | Active | 2026-12-16 | 203,914 |
| `@lezer/common@1.5.7` | Syntax tree data structure and parser interfaces for the lezer parser | MIT | Listed | 2026-11-25 | 251,974 |
| `@lezer/css@1.3.9` | Syntax tree parser for css | MIT | Listed | 2026-10-07 | 96,316 |
| `@lezer/go@1.0.1` | Syntax tree parser for go | MIT | Archived | 2026-04-15 | 100,572 |
| `@lezer/highlight@1.2.5` | Highlighting system for Lezer parse trees | MIT | Listed | 2026-09-28 | 99,935 |
| `@lezer/html@1.3.13` | Syntax tree parser for html | MIT | Archived | 2026-04-15 | 93,870 |
| `@lezer/javascript@1.5.7` | Syntax tree parser for javascript | MIT | Listed | 2026-11-25 | 327,259 |
| `@lezer/json@1.0.3` | Syntax tree parser for json | MIT | Archived | 2026-04-15 | 13,660 |
| `@lezer/lr@1.4.13` | Incremental parser | MIT | Listed | 2026-11-25 | 170,304 |
| `@lezer/markdown@1.8.3` | Syntax tree parser for markdown | MIT | Listed | 2026-11-30 | 467,685 |
| `@lezer/python@1.1.20` | Syntax tree parser for python | MIT | Listed | 2026-11-25 | 134,570 |
| `@lezer/rust@1.0.3` | Syntax tree parser for rust | MIT | Listed | 2026-09-20 | 381,319 |
| `@lezer/yaml@1.0.4` | Syntax tree parser for yaml | MIT | Archived | 2026-04-15 | 97,975 |
| `@marijn/find-cluster-break@1.0.4` | Find the position of grapheme cluster breaks in a string | MIT | Listed | 2026-08-21 | 15,261 |
| `@napi-rs/wasm-runtime@1.2.6` | Runtime and polyfill for wasm targets | MIT | Active | 2026-12-07 | 763,319 |
| `@oxc-project/types@0.161.0` | Types for Oxc AST nodes | MIT | Active | 2026-12-16 | 44,935 |
| `@oxfmt/binding-android-arm-eabi@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 5,659,634 |
| `@oxfmt/binding-android-arm64@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 8,660,586 |
| `@oxfmt/binding-darwin-arm64@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 7,576,620 |
| `@oxfmt/binding-darwin-x64@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 8,639,809 |
| `@oxfmt/binding-freebsd-x64@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 9,400,441 |
| `@oxfmt/binding-linux-arm-gnueabihf@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 8,030,686 |
| `@oxfmt/binding-linux-arm-musleabihf@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 8,010,287 |
| `@oxfmt/binding-linux-arm64-gnu@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 8,626,209 |
| `@oxfmt/binding-linux-arm64-musl@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 8,610,045 |
| `@oxfmt/binding-linux-ppc64-gnu@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 11,108,509 |
| `@oxfmt/binding-linux-riscv64-gnu@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 7,904,061 |
| `@oxfmt/binding-linux-riscv64-musl@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 7,917,793 |
| `@oxfmt/binding-linux-s390x-gnu@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 10,694,791 |
| `@oxfmt/binding-linux-x64-gnu@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 9,826,678 |
| `@oxfmt/binding-linux-x64-musl@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 9,807,394 |
| `@oxfmt/binding-openharmony-arm64@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 8,715,043 |
| `@oxfmt/binding-win32-arm64-msvc@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 7,439,198 |
| `@oxfmt/binding-win32-ia32-msvc@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 7,553,878 |
| `@oxfmt/binding-win32-x64-msvc@0.82.0` | Formatter binary | MIT | Active | 2026-12-16 | 8,510,291 |
| `@oxlint-tsgolint/darwin-arm64@7.0.2008` | Type-aware lint engine | MIT | Active | 2026-12-07 | 22,602,967 |
| `@oxlint-tsgolint/darwin-x64@7.0.2008` | Type-aware lint engine | MIT | Active | 2026-12-07 | 23,439,889 |
| `@oxlint-tsgolint/linux-arm64@7.0.2008` | Type-aware lint engine | MIT | Active | 2026-12-07 | 22,087,621 |
| `@oxlint-tsgolint/linux-x64@7.0.2008` | Type-aware lint engine | MIT | Active | 2026-12-07 | 23,037,889 |
| `@oxlint-tsgolint/win32-arm64@7.0.2008` | Type-aware lint engine | MIT | Active | 2026-12-07 | 22,367,019 |
| `@oxlint-tsgolint/win32-x64@7.0.2008` | Type-aware lint engine | MIT | Active | 2026-12-07 | 23,538,471 |
| `@oxlint/binding-android-arm-eabi@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 9,544,582 |
| `@oxlint/binding-android-arm64@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 15,056,494 |
| `@oxlint/binding-darwin-arm64@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 13,390,984 |
| `@oxlint/binding-darwin-x64@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 14,829,741 |
| `@oxlint/binding-freebsd-x64@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 16,141,965 |
| `@oxlint/binding-linux-arm-gnueabihf@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 13,695,602 |
| `@oxlint/binding-linux-arm-musleabihf@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 13,670,467 |
| `@oxlint/binding-linux-arm64-gnu@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 15,016,229 |
| `@oxlint/binding-linux-arm64-musl@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 14,988,161 |
| `@oxlint/binding-linux-ppc64-gnu@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 19,825,065 |
| `@oxlint/binding-linux-riscv64-gnu@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 14,355,521 |
| `@oxlint/binding-linux-riscv64-musl@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 14,370,917 |
| `@oxlint/binding-linux-s390x-gnu@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 18,432,403 |
| `@oxlint/binding-linux-x64-gnu@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 16,884,234 |
| `@oxlint/binding-linux-x64-musl@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 16,865,590 |
| `@oxlint/binding-openharmony-arm64@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 15,125,279 |
| `@oxlint/binding-win32-arm64-msvc@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 13,282,650 |
| `@oxlint/binding-win32-ia32-msvc@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 13,057,362 |
| `@oxlint/binding-win32-x64-msvc@1.97.0` | Linter binary | MIT | Active | 2026-12-16 | 14,815,567 |
| `@hugeicons/core-free-icons@4.5.0` | Control and folder glyphs | MIT | Active | 2026-12-10 | 80,773,133 |
| `@playwright/test@1.65.1` | A high-level API to automate web browsers | Apache-2.0 | Active | 2026-12-08 | 28,542 |
| `@rolldown/binding-android-arm-eabi@1.4.0` | Rolldown bundler binary for android-arm-eabi | MIT | Active | 2026-12-16 | 13,957,520 |
| `@rolldown/binding-android-arm64@1.4.0` | Rolldown bundler binary for android-arm64 | MIT | Active | 2026-12-16 | 21,116,188 |
| `@rolldown/binding-darwin-arm64@1.4.0` | Rolldown bundler binary for darwin-arm64 | MIT | Active | 2026-12-16 | 20,262,126 |
| `@rolldown/binding-darwin-x64@1.4.0` | Rolldown bundler binary for darwin-x64 | MIT | Active | 2026-12-16 | 21,414,355 |
| `@rolldown/binding-freebsd-x64@1.4.0` | Rolldown bundler binary for freebsd-x64 | MIT | Active | 2026-12-16 | 23,509,131 |
| `@rolldown/binding-linux-arm-gnueabihf@1.4.0` | Rolldown bundler binary for linux-arm-gnueabihf | MIT | Active | 2026-12-16 | 19,563,636 |
| `@rolldown/binding-linux-arm64-gnu@1.4.0` | Rolldown bundler binary for linux-arm64-gnu | MIT | Active | 2026-12-16 | 20,983,275 |
| `@rolldown/binding-linux-arm64-musl@1.4.0` | Rolldown bundler binary for linux-arm64-musl | MIT | Active | 2026-12-16 | 21,005,839 |
| `@rolldown/binding-linux-ppc64-gnu@1.4.0` | Rolldown bundler binary for linux-ppc64-gnu | MIT | Active | 2026-12-16 | 26,435,759 |
| `@rolldown/binding-linux-s390x-gnu@1.4.0` | Rolldown bundler binary for linux-s390x-gnu | MIT | Active | 2026-12-16 | 25,296,465 |
| `@rolldown/binding-linux-x64-gnu@1.4.0` | Rolldown bundler binary for linux-x64-gnu | MIT | Active | 2026-12-16 | 23,445,576 |
| `@rolldown/binding-linux-x64-musl@1.4.0` | Rolldown bundler binary for linux-x64-musl | MIT | Active | 2026-12-16 | 23,521,596 |
| `@rolldown/binding-openharmony-arm64@1.4.0` | Rolldown bundler binary for openharmony-arm64 | MIT | Active | 2026-12-16 | 20,994,965 |
| `@rolldown/binding-wasm32-wasi@1.4.0` | Rolldown bundler binary for wasm32-wasi | MIT | Active | 2026-12-16 | 16,984,318 |
| `@rolldown/binding-win32-arm64-msvc@1.4.0` | Rolldown bundler binary for win32-arm64-msvc | MIT | Active | 2026-12-16 | 21,963,728 |
| `@rolldown/binding-win32-x64-msvc@1.4.0` | Rolldown bundler binary for win32-x64-msvc | MIT | Active | 2026-12-16 | 25,584,581 |
| `@rolldown/plugin-babel@0.3.1` | Rolldown plugin for Babel | MIT | Active | 2026-12-07 | 37,590 |
| `@tailwindcss/node@4.3.5` | Tailwind CSS Node integration | MIT | Active | 2026-12-07 | 130,749 |
| `@tailwindcss/oxide-android-arm64@4.3.5` | Tailwind CSS scanner for android-arm64 | MIT | Active | 2026-12-07 | 2,705,547 |
| `@tailwindcss/oxide-darwin-arm64@4.3.5` | Tailwind CSS scanner for darwin-arm64 | MIT | Active | 2026-12-07 | 2,972,308 |
| `@tailwindcss/oxide-darwin-x64@4.3.5` | Tailwind CSS scanner for darwin-x64 | MIT | Active | 2026-12-07 | 2,709,631 |
| `@tailwindcss/oxide-freebsd-x64@4.3.5` | Tailwind CSS scanner for freebsd-x64 | MIT | Active | 2026-12-07 | 3,018,616 |
| `@tailwindcss/oxide-linux-arm-gnueabihf@4.3.5` | Tailwind CSS scanner for linux-arm-gnueabihf | MIT | Active | 2026-12-07 | 2,443,193 |
| `@tailwindcss/oxide-linux-arm64-gnu@4.3.5` | Tailwind CSS scanner for linux-arm64-gnu | MIT | Active | 2026-12-07 | 2,691,732 |
| `@tailwindcss/oxide-linux-arm64-musl@4.3.5` | Tailwind CSS scanner for linux-arm64-musl | MIT | Active | 2026-12-07 | 2,711,193 |
| `@tailwindcss/oxide-linux-x64-gnu@4.3.5` | Tailwind CSS scanner for linux-x64-gnu | MIT | Active | 2026-12-07 | 3,044,223 |
| `@tailwindcss/oxide-linux-x64-musl@4.3.5` | Tailwind CSS scanner for linux-x64-musl | MIT | Active | 2026-12-07 | 3,053,932 |
| `@tailwindcss/oxide-wasm32-wasi@4.3.5` | Tailwind CSS scanner for wasm32-wasi | MIT | Active | 2026-12-07 | 6,561,250 |
| `@tailwindcss/oxide-win32-arm64-msvc@4.3.5` | Tailwind CSS scanner for win32-arm64-msvc | MIT | Active | 2026-12-07 | 2,749,112 |
| `@tailwindcss/oxide-win32-x64-msvc@4.3.5` | Tailwind CSS scanner for win32-x64-msvc | MIT | Active | 2026-12-07 | 3,246,765 |
| `@tailwindcss/oxide@4.3.5` | Tailwind CSS scanner | MIT | Active | 2026-12-07 | 29,783 |
| `@tailwindcss/vite@4.3.5` | A utility-first CSS framework for rapidly building custom user interfaces | MIT | Active | 2026-12-07 | 12,016 |
| `@tauri-apps/api@2.12.5` | Tauri API definitions | Apache-2.0 OR MIT | Active | 2026-12-07 | 892,556 |
| `@tauri-apps/cli-darwin-arm64@2.12.6` | Tauri CLI binary for darwin-arm64 | Apache-2.0 OR MIT | Active | 2026-12-07 | 15,352,133 |
| `@tauri-apps/cli-darwin-x64@2.12.6` | Tauri CLI binary for darwin-x64 | Apache-2.0 OR MIT | Active | 2026-12-07 | 17,111,370 |
| `@tauri-apps/cli-linux-arm-gnueabihf@2.12.6` | Tauri CLI binary for linux-arm-gnueabihf | Apache-2.0 OR MIT | Active | 2026-12-07 | 18,179,403 |
| `@tauri-apps/cli-linux-arm64-gnu@2.12.6` | Tauri CLI binary for linux-arm64-gnu | Apache-2.0 OR MIT | Active | 2026-12-07 | 18,208,194 |
| `@tauri-apps/cli-linux-arm64-musl@2.12.6` | Tauri CLI binary for linux-arm64-musl | Apache-2.0 OR MIT | Active | 2026-12-07 | 18,198,230 |
| `@tauri-apps/cli-linux-riscv64-gnu@2.12.6` | Tauri CLI binary for linux-riscv64-gnu | Apache-2.0 OR MIT | Active | 2026-12-07 | 17,690,670 |
| `@tauri-apps/cli-linux-x64-gnu@2.12.6` | Tauri CLI binary for linux-x64-gnu | Apache-2.0 OR MIT | Active | 2026-12-07 | 20,178,159 |
| `@tauri-apps/cli-linux-x64-musl@2.12.6` | Tauri CLI binary for linux-x64-musl | Apache-2.0 OR MIT | Active | 2026-12-07 | 20,229,339 |
| `@tauri-apps/cli-win32-arm64-msvc@2.12.6` | Tauri CLI binary for win32-arm64-msvc | Apache-2.0 OR MIT | Active | 2026-12-07 | 14,853,943 |
| `@tauri-apps/cli-win32-ia32-msvc@2.12.6` | Tauri CLI binary for win32-ia32-msvc | Apache-2.0 OR MIT | Active | 2026-12-07 | 14,812,975 |
| `@tauri-apps/cli-win32-x64-msvc@2.12.6` | Tauri CLI binary for win32-x64-msvc | Apache-2.0 OR MIT | Active | 2026-12-07 | 16,441,132 |
| `@tauri-apps/cli@2.12.6` | Command line interface for building Tauri apps | Apache-2.0 OR MIT | Active | 2026-12-07 | 437,444 |
| `@tybys/wasm-util@0.10.5` | WASI polyfill for browser and some wasm util | MIT | Active | 2026-11-16 | 830,847 |
| `@types/node@24.19.3` | TypeScript definitions for node | MIT | Active | 2026-12-07 | 2,613,725 |
| `@types/react@19.3.2` | TypeScript definitions for react | MIT | Active | 2026-12-07 | 408,058 |
| `@vitejs/plugin-react@6.3.0` | The default Vite plugin for React projects | MIT | Active | 2026-12-07 | 47,551 |
| `@vitest/browser-playwright@5.1.1` | Browser running for Vitest using playwright | MIT | Active | 2026-12-08 | 61,201 |
| `@vitest/browser@5.1.1` | Browser running for Vitest | MIT | Active | 2026-12-08 | 717,063 |
| `@vitest/mocker@5.1.1` | Vitest module mocker implementation | MIT | Active | 2026-12-08 | 205,001 |
| `@vitest/pretty-format@5.1.1` | Fork of pretty-format with support for ESM | MIT | Active | 2026-12-08 | 53,064 |
| `@vitest/spy@5.1.1` | Lightweight Jest compatible spy implementation | MIT | Active | 2026-12-08 | 43,862 |
| `@vitest/ui@5.1.1` | UI for Vitest | MIT | Active | 2026-12-08 | 945,639 |
| `@vitest/utils@5.1.1` | Shared Vitest utility functions | MIT | Active | 2026-12-08 | 155,253 |
| `@xterm/headless@6.0.0` | A headless terminal component that runs in Node.js | MIT | Active | 2026-12-07 | 1,957,834 |
| `artichokie@0.4.5` | Mutual callable worker thread pool with fallback | MIT | Active | 2026-12-04 | 16,757 |
| `crelt@1.0.7` | Tiny DOM-element-creation utility | MIT | Listed | 2026-06-27 | 6,020 |
| `lefthook-android-arm64@2.3.2` | The Android ARM64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 14,230,725 |
| `lefthook-darwin-arm64@2.3.2` | The macOS ARM 64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 13,242,542 |
| `lefthook-darwin-x64@2.3.2` | The macOS 64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 14,266,692 |
| `lefthook-freebsd-arm64@2.3.2` | The FreeBSD ARM 64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 12,854,346 |
| `lefthook-freebsd-x64@2.3.2` | The FreeBSD 64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 13,939,778 |
| `lefthook-linux-arm64@2.3.2` | The Linux ARM 64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 12,919,866 |
| `lefthook-linux-x64@2.3.2` | The Linux 64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 14,001,202 |
| `lefthook-openbsd-arm64@2.3.2` | The OpenBSD ARM 64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 12,854,459 |
| `lefthook-openbsd-x64@2.3.2` | The OpenBSD 64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 13,952,179 |
| `lefthook-windows-arm64@2.3.2` | The Windows ARM 64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 13,162,398 |
| `lefthook-windows-x64@2.3.2` | The Windows 64-bit binary for lefthook, git hooks manager | MIT | Active | 2026-12-15 | 14,462,358 |
| `lefthook@2.3.2` | Simple git hooks manager | MIT | Active | 2026-12-15 | 28,637 |
| `magic-string@1.4.5` | Modify strings, generate sourcemaps | MIT | Active | 2026-10-27 | 104,305 |
| `marked@17.0.4` | A markdown parser built for speed | MIT | Active | 2026-12-07 | 444,469 |
| `oxfmt@0.82.0` | Formatter for the JavaScript Oxidation Compiler | MIT | Active | 2026-12-16 | 9,722,001 |
| `oxlint-tsgolint@7.0.2008` | High-performance type-aware TypeScript linter powered by typescript-go, for use with oxlint | MIT | Active | 2026-12-07 | 16,124 |
| `oxlint@1.97.0` | Linter for the JavaScript Oxidation Compiler | MIT | Active | 2026-12-16 | 2,474,494 |
| `playwright-core@1.65.1` | A high-level API to automate web browsers | Apache-2.0 | Active | 2026-12-08 | 13,971,424 |
| `playwright@1.65.1` | A high-level API to automate web browsers | Apache-2.0 | Active | 2026-12-08 | 5,064,151 |
| `postcss@8.5.33` | Tool for transforming styles with JS plugins | MIT | Active | 2026-12-06 | 221,284 |
| `react-resizable-panels@4.27.2` | React components for resizable panel groups and layouts | MIT | Active | 2026-12-15 | 2,948,085 |
| `rolldown@1.4.0` | Fast JavaScript/TypeScript bundler in Rust with Rollup-compatible API | MIT | Active | 2026-12-16 | 1,048,768 |
| `style-mod@4.1.5` | A minimal CSS module shim | MIT | Listed | 2026-11-17 | 23,260 |
| `tailwindcss@4.3.5` | A utility-first CSS framework for rapidly building custom user interfaces | MIT | Active | 2026-12-07 | 787,200 |
| `tinybench@6.2.5` | A simple, tiny and lightweight benchmarking library | MIT | Listed | 2026-11-23 | 94,597 |
| `vite@8.4.2` | Native-ESM powered web dev build tool | MIT | Active | 2026-12-16 | 2,579,201 |
| `vitest@5.1.1` | Next generation testing framework powered by Vite | MIT | Active | 2026-12-08 | 2,899,804 |
| `w3c-keyname@2.2.8` | Get a KeyboardEvent.key-style string from an event | MIT | Archived | 2026-03-18 | 8,381 |
| `ws@8.23.0` | Simple to use, blazing fast and thoroughly tested websocket client and server for Node.js | MIT | Active | 2026-12-03 | 153,954 |

</details>

### Shipped binaries

The Windows installers carry two prebuilt, signed files that no lockfile lists.
They come from the NuGet package `Microsoft.Windows.Console.ConPTY`, x64, file
version 1.25.2609.30003, and are kept with their licence under
`apps/desktop/src-tauri/console-host/`. `SHA256SUMS` there pins the version
folder, the names and the hashes for the build, the app, the tests and the
release check (#1181). The last activity date is the release of the pinned
package on nuget.org.

| Package and resolved version | Purpose | Declared SPDX licence | Maintenance | Last activity | Bytes |
| --- | --- | --- | --- | --- | ---: |
| `Microsoft.Windows.Console.ConPTY@1.25.260930003` | `conpty.dll` and `OpenConsole.exe`, the console host of local terminals on Windows | MIT | Listed | 2026-10-02 | 1,208,984 |

## IPC and generated bindings

The webview reaches the backend only through `apps/desktop/src/ipc`. The
lint rule `no-restricted-imports` in `apps/desktop/oxlint.config.ts` blocks
`@tauri-apps/**` everywhere else. `ipc/index.ts` is the typed entry point, and
each area has a client interface with a real and a fake implementation
(`fake-*.ts`). Vitest and Playwright run against the fakes.

Commands are Rust functions in `apps/desktop/src-tauri/src`, registered with
`tauri-specta`. The command modules define their payloads and `src-tauri/src/ipc.rs`
provides shared wire types.

| File | Role |
|---|---|
| `src-tauri/src/command_names.rs` | the command names used by `build.rs` to generate each `allow-*` permission |
| `src-tauri/capabilities/main.json` | the permissions the main window holds |
| `src/ipc/bindings.ts` | generated TypeScript for every command and channel |

After changing a command, run `cargo xtask bindings` and commit the regenerated
`bindings.ts`. The desktop test `command_lists_agree` compares the commands
exported by Specta with `command_names.rs` and checks that each main window
permission names a registered command. Grant a command in `capabilities/main.json`
only if the production webview needs it. CI checks the committed bindings
against the regenerated file.

Terminal output uses a `Channel<OutputChunk>` that delivers raw `ArrayBuffer`
bytes ([ADR 0003](adr/0003-workspace-layout.md#typed-ipc-with-tauri-specta)).
CI checks for retired commands from the AI assistant, external editor,
ad hoc SSH connection and host session flows
([ADR 0052](adr/0052-remove-tmux-and-herdr.md)).

## State storage

On disk today, in the app's config directory, all written by the backend:

| File | Holds |
|---|---|
| `hosts.json` | hosts, groups, forwards |
| `projects.json` | projects and their order, shared through sync |
| `settings.json` | shared app settings and per-host overrides |
| `state.db` | device-local workspaces, pane trees, layout, seen marks, cached inventory and recents; session records and mappings of earlier versions are kept and not read |
| `snippets-v2.json`, `triggers.json` | snippets, triggers |
| `vault.json` | identities, encrypted (see Vault) |
| `history.db`, `history.pending` | encrypted history and entries recorded while locked (see History) |
| `recordings/` | session recordings |
| `outputs/` | each command's full output, sealed, in the local data folder (see History) |
| `known_hosts` | host keys Tauminus recorded, hashed, mode 0600 |
| `sync-review.json` | sync review state |
| `transfers/` | what an upload needs to resume |

On upgrade, the app imports legacy settings and saved workspaces from webview
storage. It removes each key after the backend commits and reads the value back,
provided the stored text still matches. A failed import or a concurrent edit
leaves that value in place. The chained demo checks both local and session
storage for `tauminus.*` keys. [ADR 0042](adr/0042-device-state.md)

`state.db` is SQLite in WAL mode with one writer, the backend. A row update is
O(log n), where rewriting a JSON file per layout change would be O(file size).
It holds no secret and has no cipher. The schema version is in `user_version`.
A newer version is refused in place, and a corrupt file moves to
`state.db.broken-<time>` with a notice. `projects.json` and `settings.json` keep
the `hosts.json` pattern: versioned, atomic write, conflict check before each
write. Device layout, seen marks, agent modes and session records stay on the device.

## A terminal session, end to end

```
 xterm.js ─onData/onBinary─► InputQueue (one call in flight) ─► session_write ─► SessionManager.write
                                                                                   │ bounded mpsc (64)
                                                                                   ▼
                                                                            pty-writer thread ─► PTY ─► shell
 shell ─► PTY ─► pty-reader thread ─bounded mpsc (4 × 64 KiB)─► Pump task
                                                                   │ drains queued reads, then:
                                                                   │   quiet ≥ 8 ms → send now
                                                                   │   else → send at 8 ms or 64 KiB
                                                                   ▼
 xterm.js ◄─write─ OutputScheduler (one pane per turn) ◄─ TerminalController ◄─ Channel<OutputChunk> (raw ArrayBuffer) ◄─ ChannelSink
     │
     └─ write callback ─► AckBatcher (64 KiB) ─► session_acknowledge ─► FlowControl
```

`LocalShells::open` reserves a session slot, launches the shell, and attaches
the resulting `TerminalStream` to the `SessionManager`. The manager knows
nothing about how a stream started, so SSH reuses it unchanged.

### Flush policy

A send that comes at least 8 ms after the previous one goes out at once, so a
keystroke echo pays no batching delay. Otherwise output is held until 8 ms
after the previous send or until 64 KiB accumulate. For a session producing r
bytes per second, the IPC rate is therefore at most 125 + r / 64 KiB messages
per second, because a full batch goes out without waiting and restarts the
interval: about 125 for a busy prompt, about 600 at 30 MB/s. Without
batching it would be one message per PTY read, up to about 200,000 per second
for `yes`.

### Backpressure

The view acknowledges bytes after xterm.js has parsed them. `FlowControl`
tracks `f`, the bytes sent but not yet acknowledged, with watermarks
H = 256 KiB and L = 96 KiB:

1. When `f > H`, the pump stops reading its event channel.
2. The bounded channel fills, and the reader thread blocks on `blocking_send`.
3. The reader stops draining the PTY, the kernel buffer fills, and the shell
   blocks on its write.
4. When `f < L`, the pump resumes.

The view acknowledges in batches of k = 64 KiB, with at most one ack call in
flight; a failed call is retried, never dropped. Once the view has parsed
everything, at most k − 1 bytes remain unacknowledged, and k − 1 < L, so a
paused session always resumes. Tests pin H, L, and k on both sides.

Bounds, with F = 64 KiB the flush size and C = 64 KiB the largest PTY read:

- A batch is at most max(F, C) bytes, and the batcher holds at most F.
- Pausing is checked after each delivered batch, and one push can release two
  batches, so bytes in flight stay at most H + F + C = 384 KiB. A test drives
  this bound with small numbers.
- Memory per session, worst case: event queue 4 × C, the chunk a blocked
  reader holds (C), the reader's buffer (C), the batcher (F), and bytes in
  flight (H + F + C). That is 832 KiB, or 52 MiB for 64 sessions.

### Native session load

This benchmark was removed with the host session runtimes
([ADR 0052](adr/0052-remove-tmux-and-herdr.md)): its detached records stood for
sessions Tauminus no longer lists. The method and results stay as history.

The Linux Bench job opens 64 local PTY tabs in the release desktop. Each has
an agent screen tap and an xterm.js instance. A private loopback OpenSSH
server accepts 20 host links and an exec channel per link for the journal.
The fixture supplies hook lines and restores 500 additional detached
records, 25 per host. The normal Agents list renders all 564 records.

After terminal output stops, the sampler reads Linux process counters for
60 elapsed seconds. It reports peak resident memory for the backend and
the sum of its WebKit children separately. Idle CPU combines their user
and kernel ticks as a percentage of one core. The SSH server, shells and
sampler run outside those totals. The test times 40 distinct hook lines
through the journal reader, list subscription and React row. The clock
stops when the native webview reports the expected row label after layout,
so it includes the return trip to Rust. The 38th sorted value is p95.

The report is `bench-out/session-load.json`. The production PTY and
flow-control constants give 832 KiB per stream and 52 MiB across 64 streams.
The Linux release screen test at 200 columns by 50 rows measured 81,800 B
peak heap and 1,736 B inline per model, below its 200 KiB limit. It
exercised the alternate grid, 10,000 scrolling lines and a long OSC title.
The agent tap can queue another 256 KiB of output per attached screen.

On 2026-12-08, the release desktop ran on Ubuntu 24.04.5 under WSL2
(Linux 6.18.58.1, Intel i5-14600KF), with WebKitGTK 2.52.6 on Xvfb.
The one-tab and full-load samples came from the same process at
`0f4dc909`. Each idle window exceeded 60 seconds with zero PTY output.

| Measurement | One local tab | 64 tabs, 500 detached records | Full-load budget |
| --- | ---: | ---: | ---: |
| Backend peak RSS | 181.79 MiB | 202.09 MiB | <128 MiB, missed |
| WebKit peak RSS | 269.68 MiB | 459.06 MiB | Report only |
| Backend idle CPU | 0.47% | 0.60% | |
| WebKit idle CPU | 0.57% | 1.48% | |
| Combined idle CPU, one core | 1.03% | 2.08% | <1%, missed |
| Status event to Agents row, p95 | n/a | 19.86 ms | <100 ms, passed |

Backend RSS read 194.47 MiB after all 64 tabs opened and 198.55 MiB
after the 20 links and journal channels connected. File-backed pages alone
accounted for 147.34 MiB at the end of the one-tab sample. WebKit accounted
for 0.92 percentage points of the 1.05-point increase in combined idle CPU.
Two earlier full-load runs reproduced both misses at 202.16–204.30 MiB
backend RSS and 2.05–2.17% combined CPU. Both met the latency budget
(20.65 and 22.74 ms p95).

The sampler also groups WebKit CPU ticks by Linux process name in
`webview_cpu_pct_by_comm`. In a repeat on the same host with the release
from `00f6b7a2`, web content used 0.68% of one core with one tab and 2.03%
with the full fixture. The WebKit network process accumulated zero ticks in
both 60-second windows. The loaded backend used 0.72%, bringing the total
to 2.75%. Backend peak RSS was 200.95 MiB and status p95 was 24.28 ms.
Linux truncates process names, and entries with the same name are summed.

In two paired Linux release trials, the forwarding status watcher waited for
the first rule in an empty table. Full-load CPU was 2.33% and 1.98% with the
wait, against 2.42% and 2.25% with one-second polling. The second pair ran
in reverse order. All four retained 64 streams, rejected the 65th, and
delivered the status event in 12.91–22.63 ms p95. The two CPU comparisons
favored the wait, but all four runs exceeded both resource budgets.

On Ubuntu 22.04 under WSL2 (Ryzen 7 7800X3D, WebKitGTK 2.50.4), a production
release with the session fixture compared the 64 KiB heap buffer with a
64 KiB anonymous mapping for each Linux PTY reader. All six trials retained
the original 64 PTYs and used the Bench renderer on Xvfb.

| Linux reader buffer, in run order | Backend peak RSS, 1 / 64 PTYs | WebKit peak RSS, 64 PTYs | Full-load idle CPU | Status p95 |
| --- | ---: | ---: | ---: | ---: |
| Heap control | 172.86 / 194.36 MiB | 630.59 MiB | 2.150% | 29.13 ms |
| Anonymous mapping | 176.49 / 183.32 MiB | 624.01 MiB | 2.150% | 24.78 ms |
| Anonymous mapping, repeat | 175.18 / 190.12 MiB | 632.64 MiB | 2.166% | 38.09 ms |
| Heap control, repeat | 173.87 / 192.71 MiB | 629.79 MiB | 2.200% | 21.10 ms |
| Anonymous mapping, additional pair | 172.38 / 188.75 MiB | 631.32 MiB | 2.183% | 26.54 ms |
| Heap control, additional pair | 170.45 / 191.91 MiB | 631.78 MiB | 2.216% | 27.58 ms |

The mapped reader saved 11.04 and 2.59 MiB of full-load backend RSS against
the adjacent controls. One-tab backend RSS rose in both pairs. Separate
measurements found 3,840 KiB of resident pages wholly inside the 64 heap
buffers. The mapped buffers occupied 256 KiB in total, one 4 KiB page per
reader. The additional pair saved 3.16 MiB of full-load RSS. The first pair
had no observed compiler activity and had essentially identical idle CPU.
The repeated control had an eight-second gap in compiler observation, and
the additional mapped run overlapped compilation. All six samples exceeded
128 MiB backend RSS and 1% idle CPU. The cap stays at 64.

The Linux Bench release also ran the fixture before and after the xterm.js
scrollback changes in #747. The heap reader reached 188.22 and 193.82 MiB
of full-load backend RSS on the parent commit. Its adjacent runs on
`1c0af412` reached 194.05 and 192.92 MiB. The change in backend peak
went in opposite directions. On that same revision, the mapped PTY reader
reached 189.63 and 189.69 MiB.

All 64 PTYs measured 86 columns by 34 rows. Replaying a short primary
line and the fixture's alternate-screen output at that size used 24,566 B
of screen-model heap per pane. Allocating a row's character buffer on
first write reduced that to 1,862 B, a saving of 1.39 MiB across 64 panes.
Scrolling reuses the buffers of previously populated rows.

| Screen rows, in run order | Backend peak RSS, 1 / 64 PTYs | WebKit peak RSS, 64 PTYs | Full-load idle CPU | Status p95 |
| --- | ---: | ---: | ---: | ---: |
| Eager allocation | 172.74 / 190.45 MiB | 637.00 MiB | 2.116% | 21.87 ms |
| Allocation on first write | 172.27 / 188.07 MiB | 639.19 MiB | 2.050% | 18.19 ms |
| Allocation on first write, repeat | 172.18 / 189.14 MiB | 636.36 MiB | 2.066% | 21.79 ms |
| Eager allocation, repeat | 172.75 / 190.11 MiB | 639.85 MiB | 2.100% | 16.25 ms |

These four runs used the same #747 frontend and mapped PTY reader. Each
retained all 64 original terminals, 500 detached records, 20 SSH links and
20 journal readers. Both 65th-stream requests returned their cap reasons,
and all 40 status probes completed in each run. The compiler monitor
recorded zero compiler ticks in the four full-load windows. Allocating
rows on first write reduced peak backend RSS by 2.38 and 0.97 MiB against
the adjacent controls. Both new CPU readings stayed above 2% of one core.
The backend RSS and idle CPU limits remain open. The cap stays at 64.

Exposing the WSL graphics driver on the Ryzen runner gave the X11 display an
accelerated D3D12 AMD Radeon renderer. Tauminus and WebKit both opened the
GPU device. The original full fixture used 295.66 MiB of backend RSS and
4.183% CPU with shipping renderer settings. A standalone GTK3 window
displaying one paragraph through WebKit used 222.88 MiB on that hardware path.

A standalone GTK3 process on the earlier Intel Xvfb host used 124.43 MiB RSS with
one WebKitGTK webview displaying a single paragraph. The sample came from
`/proc/<pid>/status` three seconds after `WEBKIT_LOAD_FINISHED`, at a
1,100 × 720 window size with `WEBKIT_DISABLE_DMABUF_RENDERER=1`. The LLVM
mapping alone occupied 44.30 MiB. This measures the native host process,
before adding the desktop shell, PTYs or agent records.

A same-host comparison used two runs of each release. Before the runtime
pane lookup change (`f86727c0`), event-to-list p95 was 25.36 and 40.13 ms.
With the change (`90b4b11c`), it was 18.22 and 18.79 ms. Both versions
retained all 64 streams. The candidate used 202.73 and 202.94 MiB backend
RSS. Combined idle CPU was higher in the candidate samples (4.58% and
4.60%) than in the controls (2.27% and 2.97%). All four samples exceeded
both resource budgets.

A GitHub-hosted Ubuntu 22.04 run of the earlier PR code at `282cb792`
retained all 64 streams and met the latency limit at 41.09 ms p95. Full-load
backend RSS was 193.99 MiB, WebKit RSS was 633.01 MiB and combined idle
CPU was 1.87% of one core. The same job measured 174.62 MiB of backend
RSS with a single quiet PTY. [Linux report and raw artifact](https://github.com/hofang42/tauminus/actions/runs/48033323749)

A Debian 12 / WSL2 run with WebKitGTK 2.50.6 and Xvfb on a Ryzen 5 6600H
compared the release at `48e8b968` with a dispatcher that collects Specta
command metadata only for binding export. Both builds used the same frontend.
The first pair ran the baseline first. The repeat used the same binaries in
reverse order.

| Run | Backend peak RSS, 1 / 64 tabs | WebKit peak RSS, 1 / 64 tabs | Combined idle CPU, 1 / 64 tabs | Status p95 |
| --- | ---: | ---: | ---: | ---: |
| Baseline | 187.08 / 208.94 MiB | 289.86 / 652.79 MiB | 2.77% / 3.67% | 24.08 ms |
| Direct dispatcher | 184.30 / 205.41 MiB | 288.68 / 639.36 MiB | 2.88% / 4.52% | 55.06 ms |
| Direct dispatcher, repeat | 182.13 / 203.71 MiB | 290.73 / 668.96 MiB | 3.80% / 4.45% | 78.77 ms |
| Baseline, repeat | 186.62 / 208.11 MiB | 293.63 / 675.29 MiB | 2.58% / 4.86% | 121.38 ms |

Full-load backend RSS fell by 3.54 and 4.40 MiB. The executable mapping
accounted for 2,504 and 2,220 KiB of those differences. All four runs kept 64
streams, refused the 65th at both boundaries and delivered 40 status probes
each. The second baseline failed the 100 ms latency check. All four exceeded
the backend RSS and combined idle CPU budgets, and CPU and latency changed
direction between pairs. [Four raw reports and sampling details (GitHub API)](https://api.github.com/repos/KKloudTarus/tauminus/issues/comments/7525321419)

Two further Linux WebKitGTK runs used the same instrumented release based on
`a0a4ff0b`. The original full-load window ran before all 40 status probes.
Each run then sampled the same focused terminal for 60 seconds with the Agents
list expanded and for 60 seconds with it collapsed.

| Panel sampled first | Full-load backend peak RSS | Full-load combined idle CPU | Status p95 | Web-content CPU, expanded / collapsed |
| --- | ---: | ---: | ---: | ---: |
| Expanded | 196.87 MiB | 1.633% | 13.19 ms | 590 / 330 ms |
| Collapsed | 194.73 MiB | 1.550% | 12.57 ms | 650 / 370 ms |

All four panel windows recorded zero workbench notifications. In each order,
the two row selectors each ran 564 times while expanded and zero times while
collapsed. A control notification reached the workbench observer and triggered
564 reads per selector. Opening the list added 260 and 280 ms of web-content
CPU per minute. The counters leave the time spent in each selector and in
painting unmeasured. Both full-load runs exceeded the CPU and RSS budgets,
passed status latency and refused the 65th stream.
[Native measurements and controls](https://github.com/KKloudTarus/tauminus/issues/223#issuecomment-7533278209)

**Keep the cap at 64 attached streams.** Even one tab exceeded both
budgets on this runner. Lowering the cap would restrict sessions while
leaving the measured baseline over budget. On all three runs the 65th
agent attachment and PTY open returned their cap reasons, all original
stream IDs survived, and all 500 detached records stayed in the list.
Bench warns on these two known misses and records them under `expected_misses`
in `session-load.json`. If either budget passes, Bench fails so its #798
exemption can be removed. Fixture, sampling and latency failures remain fatal.

#### Results from the Linux PTY reader and screen changes

The two matched runs on `669bad46` used 188.07 and 189.14 MiB of backend
RSS, 60.07 and 61.14 MiB over the 128 MiB budget. Combined idle CPU was
2.050% and 2.066% of one core over 60 seconds, 1.050 and 1.066 percentage
points above the 1% budget. WebKit used 639.19 and 636.36 MiB separately.
All 64 original PTYs survived both cap refusals. The 40 status probes in
each run reached the rendered list at 18.19 and 21.79 ms p95.
[Full-load measurements](https://github.com/KKloudTarus/tauminus/issues/223#issuecomment-7561671077)

Seven designs had native Linux comparisons against controls. Each line below
describes a different change. CPU differences use percentage points of one
core. The hosts and release configurations differed across comparisons.

| Design | Measured result and decision |
| --- | --- |
| Fault in a 64 KiB Linux PTY read buffer on demand | Kept. Full-load backend RSS fell 11.04, 2.59 and 3.16 MiB against the adjacent heap controls. The reader still delivered all 8,196 final bytes under queue pressure. |
| Allocate native screen rows on first write | Kept. Backend RSS fell 2.38 and 0.97 MiB. At the fixture's 86×34 geometry the quiet screen's heap fell from 24,566 to 1,862 B per pane. |
| Subscribe only timestamp labels to the Agents clock | CPU rose from 0.633% to 0.833% and from 0.733% to 0.867%. [Paired runs](https://github.com/pho-veteran/tauminus/actions/runs/48269678346) |
| Drive the focused block cursor with a timer | CPU fell 0.383 and 0.183 points. Terminal output replaced the cursor cell, and the timer continued after detach and disposal. [Cursor comparison](https://github.com/pho-veteran/tauminus/actions/runs/48284161325) |
| Apply CSS containment to offscreen Agents rows | CPU rose 0.533 and 0.083 points. Backend RSS fell 788 and 152 KiB. [Row containment comparison](https://github.com/pho-veteran/tauminus/actions/runs/48325541988) |
| Compile the desktop crate with size optimization | The size-optimized build saved 21.11 and 1.98 MiB of backend RSS on adjacent runs. Their peaks were 176.61 and 189.42 MiB, and both still exceeded the idle CPU budget. [Release comparison](https://github.com/KKloudTarus/tauminus/issues/223#issuecomment-7554236897) |
| Limit glibc to two allocator arenas | Backend RSS fell 15.50 and 3.24 MiB. The setting applies to the entire process tree. [Allocator comparison](https://github.com/KKloudTarus/tauminus/issues/223#issuecomment-7557617799) |

The two budget misses need a follow-up after merge. On the measured Linux
release, file-backed pages in the backend already occupied 135.96–136.55 MiB
at one PTY. In a separate trace, 71% of the WebKit content process's
anonymous-memory growth occurred by the time all 64 tabs opened, before SSH
links and agent records were added. With the steady cursor selected, a
full-load window with zero observed outside CPU ticks still used 1.433% of
one core. These measurements give the follow-up separate starting points
for backend memory and web-content CPU. The functional gates and both budget
exemptions stay in Bench.
[Process, thread and window measurements](https://github.com/KKloudTarus/tauminus/issues/223#issuecomment-7561671077)

### Ending a session

`close` signals the pump, which calls the stream's `Terminator` directly
rather than queuing a message: a writer blocked on a full PTY input buffer
cannot delay it.

1. `terminate` sends SIGHUP to the terminal's foreground process group and to
   the shell's group, as closing a terminal window does.
2. The closing pump keeps draining its stream, so the reader can never block
   forever. Output that arrives while the view is behind is discarded rather
   than delivered.
3. After a 2 s grace period the pump calls `kill` (SIGKILL to the same groups)
   and releases the session slot.

A dedicated waiter thread reports the exit as soon as the shell is reaped,
without waiting for EOF, so a `nohup` job holding the PTY does not keep a
finished session open. Signals are sent only while a lock shows the shell has
not been reaped, and reaping happens only under that lock, so a pid that the
kernel has released and reused is never signalled. Dropping a terminator
terminates as well, so no shell outlives its session.

Closing a tab ends its session. Quitting ends those that are not kept (see
"Kept sessions"). Nothing the page does by accident ends one: see the next
section.

### Kept sessions

On macOS and Linux, and on saved hosts with the guard helper, a terminal belongs
to a holder: a process of the helper, one per session, that outlives the app
([ADR 0053](adr/0053-session-holders.md)). The parts are:

- `tauminus-domain`, `hold`: the frames, the launch and the proofs both sides
  share. No I/O.
- `tauminus-guard`, `hold`: the holder. One loop over `poll`, no async runtime.
- `tauminus-app`, `held`: the driver of one session in the app. It connects,
  resumes from the last offset, numbers the keys, and gives the session the
  same `TerminalStream` that a plain terminal has. `held_host` does it on saved
  hosts and keeps a record of each session there.
- `tauminus-pty`, `held`: starts holders on this computer and lists them. It
  gives the passive observer a probe root for a kept shell as for any other.

The driver connects again after any break and gives up only when the holder is
surely gone (its lock is free, or its host lists the same folder without it),
when ten answers in a row were refused, or after an hour on this computer and 30
days on a host. Until then the session is out of reach. The session never sees the connection: it gets output, a repaint,
or word that the holder is out of reach.

### Views and sessions

A session does not need a page. When the webview reloads, or its channel
refuses output, the session loses its view and goes on: the pump reads the
stream as before, the screen model and the taps get every byte, and nothing
throttles the program. An exit nobody saw is kept with the last screen until
a view asks. It keeps its session slot too, so sessions that wait and sessions
that run share one limit; of the sessions whose end was seen, the latest 64
are kept until their tabs close.

- **Ids.** A `SessionId` is 128 random bits, written as 32 hex digits. The
  saved workspace keeps the id beside each pane, so a page finds its session
  after a reload, and an id from an earlier run never names a new session.
- **Offsets.** Every output frame is 8 bytes, the offset of its first byte in
  the session's output (little-endian), then the bytes. A checkpoint carries
  the offset it stands for, and the next frame starts there.
- **Attaching.** `session_attach` gives a session to a new view: its size,
  state, title, folder and shell marks, then a checkpoint, then live output.
  The pump answers between two batches, so there is no gap and no repeat.
  The newest view wins. An older one gets nothing more, and its
  acknowledgements, which name their view, no longer count. An unknown id is
  `not_found`; attaching never starts a process.
- **Exits.** Tauri keeps the order within a channel only, and the page fetches
  a large message apart, so an exit can arrive before a checkpoint sent ahead
  of it. The exit says how many checkpoints and output bytes came first, and
  the page holds it until it has them.
- **Finding.** `session_list` names every session with its host, agent and
  end. The restored workspace gives each to the pane that was saved with it,
  and opens a tab for one no pane names.
- **Opens in flight.** A page that goes cancels its host opens. An open that
  finishes after that has no page to tell, so its session ends at once.

A checkpoint is a replay. It goes to xterm.js and nowhere else: triggers,
recordings, history, password fill, notifications and the clipboard see live
output only, and xterm.js answers terminal queries only for live output. A
checkpoint has the screen and the modes. For a session that goes on without the
app ([ADR 0053](adr/0053-session-holders.md)) it also has the scrollback, as far
as the holder keeps it. For any other session it has none.

### Agent screens

`tauminus-agents` reads an agent pane's output for screen rules and OSC
reports ([ADR 0037](adr/0037-agent-status-from-events.md)). It plugs into the
pump as a second tap next to the recording tap (`TapKind::Agent`; the third,
`TapKind::Outputs`, keeps commands' full output, see History), behind the
`ScreenModel` port. The desktop installs it when an agent stream is attached.

```
Pump ─tap─► PaneTap (never waits) ─bounded queue (256 KiB, 64 messages)─► worker task
                                                                            │ vte grid, OSC scanner
                                                                            │ rules at most every 100 ms
                                                                            ▼
                                                              mpsc<PaneSignal> to the consumer
```

- The grid is a `char` per cell with the main and alternate screens and no
  scrollback: about 80 KiB at 50 x 200 with both screens allocated.
- OSC 7501 reports go out at once. Of the reports in one chunk, the last
  turn end (`done` or `error`) and the last report after it go out, in
  output order, so a turn end followed by `idle` keeps both. OSC 9, OSC 777
  and BEL in one chunk go out as one weak report.
- A named root OSC 7501 `blocked` report with `kind=question` and display
  text may include the optional Tauminus extension `tauminuskeys`. Its
  comma-separated entries pair one ASCII letter or digit with a base64 UTF-8
  label, separated by a dot (for example, `y.WWVz,n.Tm8` for Yes and No).
  The phone sends the specified key once. It offers no keys for an omitted,
  malformed or duplicate choice, or for more than nine choices. These choices
  carry the same trust as the program writing OSC 7501 reports into the pane.
  A label containing a Unicode format character invalidates the choices.
- Rules read the title and the last 24 rows that hold text. A screen no rule
  matches, or two rules of the same priority with different reports, yields
  nothing. Evidence goes out only when the outcome changes.
- When the queue is full the tap drops output. The worker then sends a gap
  and starts a blank grid that knows nothing of the real cursor, modes or
  screen. The rules stay quiet until the stream has cleared the whole
  screen (ED 2, ED 0 from a known top left, or entering the alternate
  screen), set the cursor absolutely (CUP or HVP), and set origin mode,
  autowrap, insert mode and the scroll region, one by one or with DECSTR.
  RIS does all of it. ED 2 alone does not end the silence, since it leaves
  the real cursor where it was, and text written before the cursor is known
  needs a new clear. A move that depends on state still unknown makes the
  cursor unknown again: a line feed or vertical move before the scroll
  region is known, a tab before the tab stops are known (RIS or TBC 3), or
  printing into the last column before autowrap is known. Text that DEC
  line drawing maps needs a new clear while the active character set is
  unknown (until designated and selected with SI or SO, or reset by
  DECSTR or RIS).
- Both built-in agents clear their whole screen only when they start and
  exit, and neither sends DECSTR or sets every mode, so after a gap
  mid-session their screen rules stay quiet for the rest of the session.
  OSC 7501 reports still arrive. The consumer (issue #153) must ask the
  program to redraw after a gap, with a resize that changes the size and
  changes it back, or SIGWINCH. Whether that redraw brings the screen back
  in sync depends on the agent and is not tested here.
- Built-in rule sets live in `crates/tauminus-agents/rules/*.toml`, one per
  agent, versioned. A host override replaces one agent's set on that host. A
  set that fails to parse is refused with its line number and the previous
  set stays active.

### Agent products

`tauminus_domain::agent_product` is the catalog of the agent CLIs Tauminus
can recognize (epic #1042). Each product has a stable id, a display name,
candidate command names, the package entry points and install sources that
can confirm it, the platforms its vendor supports, the status sources
Tauminus reads from it and the release channel of each install source. A
fact not confirmed by the vendor's documentation or registry is `Unknown`.

- A command name is only a candidate. `agent`, `goose` and `amp` also name
  other programs, and `pi` named Oh My Pi in its early releases. Identity
  needs more evidence, such as a registered entry point.
- Recognition is kept apart from `AgentCli`, the launch adapters. A product
  reaches one only through its explicit `launch` mapping. Launch, install,
  update, hooks and supervised mode are separate permits, and every product
  records all five: a launchable product states each one, and a product
  with no launch adapter has all five off. Permits are declarations checked
  by tests, not a runtime gate: nothing reads them at runtime. Tests hold
  the capability matrix and the launch adapter inside them, so turning one
  off fails those tests but stops nothing by itself, and #1040 must enforce
  its gates where it acts rather than rely on flipping a permit. A permit
  never grants anything. Today Claude Code, Codex, OpenCode and Gemini CLI
  map to the four built-in adapters. Grants and launch eligibility stay
  with the launch policy.
- Saved data keeps its keys. `Key` maps each older key space to a product
  and back: preflight probe groups, which also key host inventory rows and
  the saved launch arguments `agents.{group}Args` (`claude`, `gemini`), the
  foreground badge (`claude-code`, `cursor`), screen rule sets and the
  `AgentCli` ids in workspace files, launch records and the launch policy
  (`claude-code`, `gemini-cli`). A custom command has no product. Tests in the domain, app,
  PTY, agents and desktop crates hold each key space to the catalog.
- Installations come from the host check, not from terminal input or
  foreground observation. After the explicit groups, a full check runs one
  more read-only script that lists every catalog command on the host's
  `PATH` and reads bounded metadata next to it: where a symbolic link or npm
  shim leads, that npm package's `package.json`, the first line of the
  target, and on Windows a native program's version resource. It starts
  none of them; `claude --version` and the other explicit groups stay as
  they were. `agent_inventory::resolve` in the domain groups the paths by
  installation (npm package, Homebrew keg or cask, `WinGet` package, else
  file, split by product where one launcher serves unrelated commands),
  keeps every path to one, and names a product only with evidence beyond
  the name: a catalog entry point (the native Claude Code installer's
  `versions/<version>` file among them), a catalog install path, a version
  resource, or this check's own explicit version banner for that path when
  the banner names the product. A Python console script matching a catalog
  entry point is not such evidence on its own: any script of that name in a
  virtual environment matches it. Two narrow exceptions: a vendor launcher
  in its product's own folder (Cursor CLI's `cursor-agent` and `agent`
  `.cmd` and `.ps1` in `AppData/Local/cursor-agent`), whose target the
  check does not follow, confirms that product with no version; and on
  Windows a uv console-script program (a trampoline) is followed by its
  last bytes, read and never run, to the interpreter of its tool
  environment, whose `uv/tools/<package>` folder names the PyPI package
  (Aider's `aider-chat`) and groups every path into that environment as one
  install. The rest stay inconclusive with their candidates. Each install records its source when the metadata proves a
  catalog one, and its version with where it came from. A copy in the Nix
  store, a Homebrew Cellar keg or a Caskroom (`store_managed`), at any
  prefix, is never an npm source, even with an npm package inside it; only
  Node's own keg (`node`, `node@22`) holds npm's global packages. The
  result is `HostInventory::agents`, stored with the host's facts and
  dropped when the host is repointed; a failed check keeps the last
  installs, stale, as the groups do.
- Update advice (`agent_release`) keeps the installed copy apart from the
  release read. An `Installation` names the product, the install source
  inventory found for that copy, the channel it follows (the catalog's for
  that source unless inventory knows another), and its version with where
  it was read. `release_lookup` gives a copy a registry read only when it comes
  from the product's release package on that package's npm `latest`
  channel, and `checked_packages` is the fixed set a dependency check asks
  for. Any other source, package or channel, or an unknown one, gets no
  comparison. Until the
  [follow-up on #1042](https://github.com/KKloudTarus/tauminus/issues/1042#issuecomment-7953123668)
  wires host inventory into it, the dependency check takes a copy's source
  from the facts read on POSIX hosts, and on Windows hosts it is unknown.

### Passive agent observation

Agent CLIs started by hand in an ordinary shell are observed, not managed
([ADR 0051](adr/0051-passive-agent-observation.md)). A `ForegroundProbe`
adapter reads batches of PTY roots in one pass and registers exit waits; it
answers each root with one of six states (no foreground, other process,
candidate, one-shot, unavailable, failed), and its capability is separate
from any read. `ObservationHub` in `tauminus-app` keeps at most one run per claimed
pane, fences every report by the pane's run generation, gives managed
agents exact precedence, and publishes coalesced, numbered upserts and
removals that a consumer follows from a snapshot. The desktop serializes
them as `ObservedAgentView`, whose fields are an allowlist with no process
detail. `ObserverMode` is the one switch between this path and the legacy
`ForegroundWatch`, and each pane is claimed by one detector for its life.

The port, the hub with its fakes, the wire views and their fixtures exist,
and so do the five `observed_agents_*` commands and the desktop's
ephemeral store that carry the views to the webview (#1047, described in
ADR 0051). Production runs `ObserverMode::Passive` (#1046): the session
manager's feed (`observer::feed`) sends each local pane's output marks,
mode switches, OSC 7501 reports and submits to the observer task
(`observer::driver`). The task follows session lifecycles and runs
`RunTracker` (`observer::engine`, #1091), which decides when to read a
root, what a read means for the pane's run, and when to stop. Only local
panes ever have `ForegroundWatch`: one the observer or the managed path
claims drops it, and a local pane the observer does not claim keeps it (a
stream with no probe root, such as a WSL shell, and every pane on a host
whose probe is unsupported, macOS until #1052). Remote panes have neither.

### Concurrency

| Shared state | Protected by |
|---|---|
| Session registry (`HashMap<SessionId, SessionEntry>`) | `std::sync::Mutex`, never held across `.await` or a process launch |
| Ended sessions (`EndedSessions`) | `std::sync::Mutex`, taken after the registry's, never before it |
| Session count | `tokio::sync::Semaphore`; the permit lives in each pump task |
| Acknowledged bytes, close signal (`SessionControl`) | `AtomicUsize` and two `Notify`s, read by the pump |
| Batcher and flow control state | Owned by one pump task, no lock |
| PTY reader, writer, and waiter | One OS thread each, communicating by channel |
| Shell reaped or alive (`ProcessGuard`) | `Mutex<bool>`, held while signalling and while reaping |
| PTY master | `Mutex`, shared by the writer (resize) and the terminator (foreground group) |
| Observed runs (`ObservationHub`) | `std::sync::Mutex`, never held across `.await`; changes go out on a bounded `broadcast` under it |

### Workspace

`HostTree` groups tabs by host and project in the sidebar. `HostLinkStatus`
gives each connection state an accessible name. `TabStrip` displays the open
tabs above the work area. `Workspace` (`features/workspace/workspace.ts`)
holds the tabs and, per tab, an immutable split-pane tree (`layout.ts`) with
unique ids. Every split has at least two children with positive sizes that
sum to 100. A split in the same direction as its parent is flattened.
A seeded property test applies 2000 random sequences of splits, closes and
resizes and checks every invariant after each step. Spatial focus (`neighbor`) maps the tree to unit rectangles and picks
the pane beyond the current edge with the smallest gap, then the largest
overlap.

The workspace allows 16 panes per tab (`MAX_PANES_PER_TAB`) and 64 panes
in total (`MAX_PANES`), matching the backend's session limit. A pane closes
when its shell exits with code 0. Any other exit leaves the message visible.

The backend keeps tabs, pane trees and layout on this device in `state.db`
([ADR 0042](adr/0042-device-state.md)). The Workspaces use case
(`crates/tauminus-app/src/workspaces.rs`) batches changes to the open tabs
at 500 ms intervals. A pane records how to reopen it. For a saved host it
stores the host id and reads the connection details from `hosts.json` on
restore. A connection entered by hand comes back as an unavailable pane.

`SavedWorkspaces` restores tabs at launch or holds them for **Restore session**
when the user chooses to start with a new terminal. A missing host or folder
leaves an error in the saved tab. A session pane that v0.1.0 saved opens a new
terminal on its host ([ADR 0052](adr/0052-remove-tmux-and-herdr.md)).

App shortcuts avoid keys the shell needs, with one table per platform in
[ADR 0040](adr/0040-shortcuts-leave-shell-keys.md): Ctrl+Shift on Linux and
Windows, Cmd on macOS. Plain Ctrl+K stays with the shell (kill to end of
line), so the palette is Ctrl+Shift+P on Linux and Windows and Cmd+Shift+P on
macOS, where Cmd+K clears the scrollback. The bindings are in
`features/keymap/keymap.ts` (`palette.open`). Chords match on
`KeyboardEvent.code`, so an input method such as Telex cannot move them.

### SSH sessions

An SSH session enters the same pump as a local shell: `SshSessions` reserves
a slot, `RusshConnector` returns a `TerminalStream`, and `SessionManager`
attaches it. Batching, flow control, and close escalation are shared.

A connect walks the hops in order. The first goes over the target's route
(direct TCP, `ProxyCommand`, SOCKS5, HTTP CONNECT); each later hop runs over a
`direct-tcpip` channel of the one before, as `ProxyJump` does. Every hop
checks its own host key and authenticates on its own.

Host keys follow OpenSSH, with the rules in
[ADR 0004](adr/0004-ssh-host-keys-and-auth.md):

- Any recorded key that does not match, whatever its type, stops the connect.
  The client offers recorded key types first, so a server that still has its
  recorded key presents it.
- `@revoked` stops the connect, for a plain key, a certificate's key, or its
  authority. A certificate that fails for any other reason falls back to its
  plain key.
- Only a host with nothing on record gets a prompt. Tauminus reads the user's
  and the system's `known_hosts` files and writes only its own, hashed, mode
  0600.

Key files are offered by their public half. The server asks for a signature
only for a key it accepts, so a passphrase is asked only then. Decryption runs
on the blocking pool: bcrypt takes about 200 ms per attempt.

The bridge reads and writes on separate tasks. A write waits while the
server's window is full, and the window reopens only after russh reads what
came before. One task doing both deadlocks after a paste larger than the
window (2 MiB with OpenSSH) into a program that echoes it.

Bounds per SSH session: 1 output chunk waiting in the bridge, 4 in the queue
to the pump, and 32 packets of at most 32 KiB in russh, so at most 1.2 MiB
while the view is paused, on top of the pump's 832 KiB. Prompts are bounded
too: 3 passphrase tries per key, 3 passwords, 10 keyboard-interactive rounds,
4 passes over the method list after partial successes.

### Session options

A host or group may forward the agent (`ssh -A`) and send environment
variables (`SetEnv`); importing `~/.ssh/config` reads both. Forwarding is the
nearest level's choice; variables add up from the root group down, and a
nearer level's value for a name wins. Both apply to the last hop only.
Variables go out without asking for a reply, as OpenSSH sends them, so a
name the server's `AcceptEnv` refuses is dropped, not an error.

The agent request goes out only for a host that forwards it, and the client
refuses any agent channel a server opens otherwise. Each accepted channel is
relayed to the local agent on its own task, with at most 16 open per
connection. The agent signs; no key leaves the machine. Anyone with root on
the server can use those signatures while connected, and the host editor
says so.

### Vault

`vault.json` holds identities (a user, a password, a private key, its
passphrase) encrypted with XChaCha20-Poly1305 under one random data key.
The master password (Argon2id) and, if the user turns it on, a key in the OS
keychain each wrap that data key. A host or group names an identity; the
nearest one wins. `host_connect` asks the vault for its credentials and
fails with `vault_locked` while it is locked. The identity's key and
password are tried on the last hop only, before any prompt. Secrets go into
the backend and never come back to the view. Details in
[ADR 0007](adr/0007-vault.md).

Unlocking with the keychain can ask the OS to confirm the user is present
first: Touch ID on macOS, Windows Hello, polkit on Linux, each behind the
`Presence` port in `tauminus-presence`. The backend runs the check, and the
keychain slot's kind, bound into its additional data, says whether it asks.
It guards the app's own unlock, not the keychain entry. Details in
[ADR 0009](adr/0009-presence-unlock.md).

An identity's key can be pasted (import) or generated in the backend:
Ed25519 by default, ECDSA P-256/384/521, or RSA 3072/4096. A generated key
is stored without a passphrase, since the vault encrypts it. "Install on
host" adds the public key to `~/.ssh/authorized_keys` on a saved host, as
`ssh-copy-id` does: the client signs in with that host's own settings and
prompts, opens an exec channel running `sh -s`, and sends a script on
stdin, so nothing is quoted twice. The key line is checked to hold nothing
a shell reads inside single quotes. The script creates `~/.ssh` (0700) and
the file (0600) when missing and adds the line once.

Costs: unlocking runs Argon2id once (64 MiB, about 0.3 s) off the async
workers. Listing, saving, and connecting decrypt the identity records, O(n)
for n ≤ 1000 identities, and a save rewrites the file.

### History

The view records each command it sees run, with its output, through
`history_record`; the backend drops it when the host records no history.
With the vault open, entries go into `history.db` (SQLite with FTS5,
encrypted by SQLCipher). With it locked, each is sealed to the history's
X25519 public key and appended to `history.pending`; the next unlock
imports them. Searching needs the vault open. Details in
[ADR 0008](adr/0008-history.md).

A command's full output, from its C mark to its D, is kept by the backend
in `outputs/<id>.out.sealed`, sealed to the vault's recordings key, and the
history entry names it ([ADR 0048](adr/0048-full-command-output.md)). A
third tap on the pump, `TapKind::Outputs`, put on each shell pane as its
session attaches, reads the OSC 133 marks, numbers commands from the first
byte as the view does, and, while the pane is watched, hands each command's
output to one writer thread for every pane:

```
Pump ─tap─► Archiver (never waits) ─bounded queue (8 MiB a session, 32 MiB in all, 4096 jobs)─► outputs-writer
               │ MarkScanner, CommandCounter                                                       │ seals 64 KiB, flushes ≤ 1 s
               ▼                                                                                   ▼
        table of finished outputs ◄── claim(session, number, status) from history_record     outputs/<id>.out.sealed
```

The view claims an output when it records the command; a status that
differs from the backend's turns the pane's keeping off. Outputs not claimed
in a minute are deleted, and forgetting history deletes the outputs its
deleted rows name. Retention (30 days, 2 GiB, 20,000 files) is applied on a
thread of its own, never on the writer.

Costs: a search is an FTS5 match read newest first, so it stops at the
result limit: each of 13 queries has a 95th percentile under 3 ms over a
million lines, and CI fails over 100 ms ([ADR 0008](adr/0008-history.md)). Recording
one command is one insert, or one seal and fsync while locked. Pruning is
O(n) and runs on unlock and every 500 commands.

### Saved hosts

A host sets what it needs and inherits the rest from its group, then from
that group's parents: the nearest value wins. Jump hosts and the route
(ProxyCommand or a proxy) are one choice, so both come from the nearest
level that sets either. `Inventory` keeps four invariants on every write:
unique ids, existing groups, no cycles, depth at most 16. Deleting a group
moves its hosts and subgroups up a level with the settings they inherited,
so no host changes how it connects. Details in
[ADR 0005](adr/0005-saved-hosts.md).

`HostBook` applies each change to a copy, saves it, and only then shows it.
The store writes a temporary file, flushes it, and renames it over the old
one, so a crash leaves the old list or the new one. Before writing it
checks that the file still holds what it last read; if another window
changed it, the save is refused and the list reloaded.

Importing `~/.ssh/config` lists the `Host` aliases (with `Include`, which
OpenSSH applies conditionally) and resolves each one with `ssh -G`, so the
result is what `ssh` itself would use. Without an `ssh` binary a built-in
resolver handles the keywords Tauminus imports; a corpus of 33 configs
checks it against `ssh -G`. Reading is capped at 256 files and 8 MiB; each
`ssh -G` at 5 s, the whole import at 30 s.

A ProxyCommand reaches a shell, so only the store and the importer write
one. `host_test`, which tries a host before it is saved, refuses one from the
view, and saving a host may keep a stored ProxyCommand but not add or change
it; saved hosts connect through `host_connect`, which reads the target from
the store.

### Production hosts

A host tagged `prod` shows the tag, a Production pill and a 2 px line at the
top of the work area. The tag changes no behaviour: Enter, paste, saving and
agent launches work as on any other host. Issue #815 took the prod guard out
of the first release, and [#814](https://github.com/KKloudTarus/tauminus/issues/814) brings it back
([ADR 0006](adr/0006-prod-guard.md), [ADR 0038](adr/0038-agents-on-guarded-hosts.md)).

### Complexity

| Operation | Time | Space |
|---|---|---|
| Registry lookup per write, resize, or ack | O(1) expected | O(s) for s sessions |
| Batching a chunk of c bytes | O(c); full chunks pass through uncopied, others are copied into the buffer and once more into the batch | O(F) per session |
| Flow control update | O(1) | O(1) |
| Input queue, n bytes in m chunks | O(n + m) | O(n) until sent |
| WebGL budget, acquire or release | O(1) | O(12) |
| Output scheduler: push n bytes, send a chunk, grant or release a turn | O(n / 1 KiB) views, no copy; O(1) amortized per chunk; O(1) per turn | O(p) for p panes, plus what flow control lets each hold |
| Split, close, resize, or spatial focus in a tab | O(n), n ≤ 31 nodes | O(n) for the rebuilt path |
| Shortcut lookup per keystroke | O(1) | O(b) for b bindings |
| Load `known_hosts`, n bytes over all files | O(n), off the async workers | O(n) |
| Check a host key, L lines of k patterns | O(L·k·\|p\|·\|h\|) worst case, linear for plain patterns; one HMAC per hashed line; keys decoded only for matching lines | O(1) beyond the loaded file |
| Glob match of pattern p against host h | O(\|p\|·\|h\|), \|h\| ≤ 261 | O(1) |
| Prompt routing (register, reply, cancel) | O(1) expected | O(c) for c connects waiting |
| Resolve a saved host | O(d), d ≤ 16 | O(d) |
| Move a group | O(G·d) to recheck its subtree | O(1) |
| Save the host list | O(H + G): copy, serialize, one read for the conflict check, write; 44 ms at H = 10 000 | O(H + G) |
| Search saved hosts, T words | O(H·T·L), most fields rejected in O(1) by a letter mask; under 60 ms at H = 10 000 with every field at its limit | O(H) cached haystacks |
| Read ssh_config | O(n) in bytes read, at most 256 files and 8 MiB | O(n) |
| Agent screen, feed n bytes | O(n) plus the grid work the bytes ask for | O(rows·cols), no scrollback |
| Agent screen rules, R rules of U unless patterns over L bytes of tail | O(rows·cols) to read the tail, plus O(R·(1+U)·L) | O(L) reused between runs |

### The view side

Each desktop window has one `Workbench` (`app/workbench.ts`). It wires the
workspace, stores and feature controllers together and owns the shared
`WindowState`. React 19 views subscribe through `useSyncExternalStore`.
Keyboard shortcuts and palette actions use the command registry in
`app/commands.ts`, which checks availability before calling a handler.
`Root.tsx` mounts feature dialogs and supplies the content to `ResponsiveFrame`,
which switches between the desktop `Frame` and `PhoneFrame`.
The main window has no native title bar (`decorations: false`): the header
holds the window buttons and is the drag region (`data-tauri-drag-region`;
`capabilities/window.json` grants the drag and double-click maximise commands).
On macOS the window keeps its system frame for the rounded corners and
shadow, with a transparent title bar under the page
(`tauri.macos.conf.json`); `mac_window.rs` hides the native traffic lights
so the header's own buttons are the only ones. It also turns native full
screen off, because hiding a full-screen window to the tray would leave its
Space black. The macOS app menu is built there too. It has no Close Window
item, so Cmd+W reaches the page as Close tab. Its Quit (Cmd+Q) is a plain
item that opens the Quit confirmation, as the tray's Quit does, instead of
AppKit's `terminate:`, which would quit at once.
The Dock's Quit, logout and shutdown still send `terminate:` and quit without
asking.
The Quit dialog and the app update's restart confirmation share one impact
list (`features/lifecycle/quit-impact.ts`). It names open files with unsaved
text, which quitting loses.
`design/primitives.css` styles the shared controls with colours from
`design/tokens.css`.

`features/` holds one folder per feature:

| Folder | Holds |
|---|---|
| `terminal` | `TerminalController`, `TerminalView`, broadcast input, input queue, ack batching, output scheduler, WebGL budget, zmodem and trigger watchers |
| `workspace` | `TabController`, split-pane layout tree, `PaneTree`, tab strip and saved workspaces |
| `agents`, `lifecycle` | Agent sessions and activity, notification targets and window lifecycle events |
| `sidebar`, `inspector`, `editor` | Window layout, file browsing and project editing |
| `hosts` | saved hosts sidebar, search, Add host, host and group editors, cloud and file import menus |
| `ssh` | destination parsing, host key and secret prompts |
| `keymap` | shortcut parsing, defaults per platform, user overrides |
| `vault`, `history`, `recording`, `snippets` | Keys, history, session logs, playback and snippets |
| `settings-dialog`, `sync`, `triggers`, `updates` | App and Host settings, sync, highlights, captures and updates |
| `files`, `forwards`, `preview`, `serial` | File transfers, tunnels, web previews and the serial port dialog |
| `start`, `mobile`, `complete` | Start screen, phone controls and command completion |

`TerminalController` lives outside React and owns the `Terminal` and its
session. `TerminalView` attaches it to a DOM node on mount and detaches it on
unmount; moving a pane remounts the view without touching the session. Terminal
bytes never enter React state.

To measure the uncompressed JavaScript entry loaded by `index.html`, run the
desktop production build with Vite's manifest and read the file it names.
This reports the path and byte count for the entry alone.

```sh
cd apps/desktop
pnpm run build --manifest
node -e "const file = 'dist/' + require('./dist/.vite/manifest.json')['index.html'].file; console.log(file, require('node:fs').statSync(file).size, 'bytes')"
```

Every pane parses its output on the one main thread. xterm.js parses for up
to 12 ms before it yields, so three panes flooding at once ran back to back,
dropped 41% of frames and delayed a keystroke echo by up to 91 ms.
`OutputScheduler` gives one pane at a time a turn of about 6 ms. A turn keeps
two 1 KiB chunks with xterm.js and sends the next from each chunk's parse
callback, so chunks within a turn cost no timer hop, and it ends on time,
not on bytes: `yes` parses far slower per byte than long lines. Turns go
round robin and pass on through a `MessageChannel` task, which the browser
never clamps the way it clamps nested timers. A write of at most 4 KiB to a
pane with nothing queued skips the line, so typing in a quiet pane stays
fast, and so does every write while the window is hidden.

A turn never waits on xterm.js for good: after 250 ms without a parsed
chunk it ends, and that pane gets no new turn until its chunk is back.
xterm.js 6 stops parsing for good after a throw inside its parser, and
without this rule one such pane would stop every pane. The REP sequence
(`CSI n b`) was one such throw: xterm.js allocates n cells at once, so
`CSI 2147483647 b` asks for 8 GiB. The terminal drops a REP longer than one
screenful. [benchmarks.md](benchmarks.md) has the numbers before and after.

Browsers cap live WebGL contexts at about 16 and silently drop the oldest.
`WebglBudget` hands out 12 slots and evicts the least recently attached
terminal instead. A terminal that loses its slot or its context moves to the
DOM renderer for good, because loading a second WebGL addon into the same
terminal renders nothing on WebKitGTK.

## Where new code goes

| Kind of code | Place |
|---|---|
| A rule that holds for any transport (size limits, flow control) | `tauminus-domain` |
| A use case (open, write, close a session) | `tauminus-app` |
| A port a use case needs (launcher, store, clock) | `tauminus-app/src/ports.rs` |
| Talking to the OS, network, or a library | a new or existing adapter crate under `crates/`, listed in the ADR 0003 table and in `xtask` first |
| An IPC command or wire type | `apps/desktop/src-tauri/src/` (`commands.rs`, `ipc.rs`, a module per area), then `cargo xtask bindings` |
| A UI feature | `apps/desktop/src/features/<feature>/`, with colours from `design/tokens.css` |
| A backend call from the UI | `apps/desktop/src/ipc/` |

### Adding a transport

SSH, Telnet, serial and Mosh went in this way. The next transport follows
the same steps.

1. An adapter crate turns the transport into a `TerminalStream`: bounded
   input and event channels plus a `Terminator`.
2. A connector port in `tauminus-app::ports` and a use case next to
   `LocalShells` that reserves a slot, connects, and calls
   `SessionManager::attach`. The pump, batching, and flow control are reused
   as they are.
3. A `deny.toml` ban keeps the transport library inside its crate.
4. A command in the desktop shell, then regenerated bindings.
