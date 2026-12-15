# Open technical risks

This file lists the technical risks that are still open. The file keeps its
old name, `feature-parity.md`, so links to it keep working. What each feature
does is in
[spec.md](spec.md). What ships when is in [roadmap.md](roadmap.md) and
[plan/epic.md](plan/epic.md). Why each choice was made is in [adr/](adr/).

## Risks

1. **IPC throughput into `xterm.js`.** Tauri sends `Channel` payloads under
   1024 bytes as a JSON number array and larger ones as raw bytes over `fetch`.
   PTY output is coalesced to batches of up to 64 KiB, and a quiet-period
   keystroke echo goes out alone. Measured on WebKitGTK, WKWebView and WebView2
   in [benchmarks.md](benchmarks.md); the budgets there are regression gates
   (plan rule E6).
2. **`ssh_config` fidelity.** Import resolves each alias with `ssh -G`, which
   applies OpenSSH's own rules, `Match` blocks included. On a machine without
   OpenSSH, a built-in resolver covers the imported keywords but skips `Match`
   blocks. Its tests check it against `ssh -G` on a corpus of configs
   (`crates/tauminus-ssh/src/config/tests.rs`).
3. **Hardware-backed auth.** FIDO2 signing ships ([ADR 0027](adr/0027-fido2-direct.md)),
   with real-key runs still owed ([testing/fido2.md](testing/fido2.md)). PKCS#11
   and GSSAPI each need a custom `Signer` or authenticator, tested on three
   operating systems, and are on the roadmap's Later list.
4. **Biometric key binding.** macOS Secure Enclave needs a signed build with
   entitlements. Linux has no hardware binding. Both are open v0.5 items in
   [roadmap.md](roadmap.md#open-from-v05).
5. **Mobile and Mosh.** iOS suspends sockets in the background. Rust Mosh
   clients are pre-alpha. Windows has no upstream `mosh-client`.
6. **`portable-pty` maintenance.** Last release 0.9.0 on 2025-02-11. The
   workspace vendors 0.9.0 with a patch in `vendor/portable-pty`, through
   `[patch.crates-io]` in `Cargo.toml`. Only `tauminus-pty` uses it
   (`deny.toml` bans it elsewhere). Upstream fixes now have to be carried over
   by hand.
7. **Agent CLI formats.** Hook and notify payloads of each supported agent CLI
   belong to those tools and can change between
   versions. Agent status reads only what each tool writes
   ([ADR 0037](adr/0037-agent-status-from-events.md)). The capability matrix
   of M5 (`M5-03`) lists what each tool supports.
8. **Herdr status reporting.** Herdr Core 0.1.22 is Apache-2.0 and carries
   the OSC 7501 `permission`, `question` and `auth` kinds. When no source
   reports a kind, Needs input shows the status alone. Earlier core versions
   and Windows hosts still lack verification. [ADR 0044](adr/0044-runtimes-and-herdr.md#the-herdr-adapter)
