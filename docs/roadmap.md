# Roadmap

Each version has a goal, a scope checklist, and exit criteria. A version ships
when every exit criterion passes on Linux, macOS, and Windows in CI, unless the
item names a platform. What each feature does is defined in the functional
spec, [spec.md](spec.md); from v0.6 on, each version names the spec sections it
delivers. Feature sources and library choices are in
[feature-parity.md](feature-parity.md).

## Current plan: the workspace rebuild

The work from v0.6 on is delivered as one EPIC, [#91](https://github.com/KKloudTarus/tauminus/issues/91), in eleven
milestones. Each milestone ends in an app a user can use, old code the new design does not need
is deleted along the way, and the last milestone closes the EPIC with the security and
performance gates. The plan, its decisions log, the architecture plan and the coverage table are
in [plan/epic.md](plan/epic.md); requirement ids are in [plan/requirements.md](plan/requirements.md)
and the issue index in [plan/issues.md](plan/issues.md). The look and behaviour of every screen
come from the UI reference, [nghiadaulau/remote-workbench](https://github.com/nghiadaulau/remote-workbench).

| Milestone | After it, a user can |
|---|---|
| M1 Clear the ground | launch into a local terminal inside the new window frame, in the new themes, and reach every existing feature from the palette. The AI assistant and the external editor flow are gone. |
| M2 Workspace tree and tabs | organise work as Host, Project and Tab on This computer and on saved hosts, split panes, find anything in the palette, collapse the sidebar to the rail, and get the last workspace back at launch. |
| M3 Hosts and connections | add an SSH host through the five steps, see what the host has, pick its default shell, watch its connection on three axes, and keep working through a network drop with cached panes and locked input. |
| M4 Runtimes and session discovery | see the tmux and Herdr sessions of a host, attach them as tabs in the right project, detach without ending them, quit to the tray, and find live sessions attached again at the next launch. |
| M5 Agents and the Agents list | start Claude Code or Codex from New tab on any host, see every agent session of every host in one list with its true status, get a notification when one needs input, and resume a conversation after its session is gone. |
| M6 Guarded hosts and agent safety | run an agent on a production host knowing every shell command it tries is checked, and that a dangerous one waits for the typed host name. |
| M7 Files, editor and Git | browse a project's files on any host, edit a file with auto save off production hosts, stage and commit changes, read a diff in its own tab and send line notes to an agent. |
| M8 Transfers, tunnels and preview | copy files between any two hosts with conflicts resolved per file, follow the queue from the status bar, forward a port with a clear view of tunnel and service state, and open the service as a preview tab. |
| M9 Host tools, Settings and updates | manage keys, snippets and session logs in Host tools, change any setting in one dialog with App and Host scopes, rebind shortcuts, update the app in two steps and update a host's dependencies, with no old dialog left. |
| M10 Phone layout | use every surface of the app at phone width: four bottom tabs, a terminal with a key row, agent answers as keys, hosts as cards, and Files, Changes, Ports, Transfers and Preview under More. |
| M11 Security and performance | rely on published budgets and a reviewed security posture: the terminal, editor and lists meet their gates in CI, the guard, vault, IPC and agent paths have a written threat review with fixes, and dependencies are audited. |

The version sections below keep the history of v0.1 to v0.5 and the scope lists written before
this plan. Where they differ from the plan, the plan wins until `M1-03` rewrites them.

### After the EPIC

Always-on daemon, relay and native phone apps. A Tauminus daemon on the host keeps work going with no client attached. It listens on a unix socket reached through SSH and installs only after the user's yes. A relay, self-hosted or hosted, lets a phone reach hosts behind NAT with end-to-end encryption, pairing by QR code and per-device revocation. iOS and Android apps reuse the phone layout of this EPIC through a mobile composition root. This epic also brings one user on several devices in one session with Take control, agent sleep, settings stored on the host, phone approvals signed by the device key, and push messages that carry only a wake-up. It owes ADRs for the daemon, the relay protocol and the mobile composition root.

Worktrees and the task loop with forge integrations. A Git worktree per task on any host, with the agent and host chosen per worktree and setup commands per project. One prompt fans out to several agents with a compare view. The `tauminus` command lets an agent create worktrees and workers under a grant checked against its parent session. The review loop grows: drafted commit messages and pull requests, issues from GitHub and Linear, failing checks and review comments sent back to the agent, merge and push as reviewed actions, and replay of an agent run with its tool calls on the timeline. Agent tokens in the vault arrive here with the forge tokens.

Chat view and the in-app browser with Design Mode. Each agent session can show a chat view as a second process that resumes the same conversation from structured output, never from the screen. Content is sanitised, links ask, remote images do not load. The preview tab of this EPIC grows into a browser with Design Mode, which sends a picked element's selector, HTML and styles to an agent after showing the payload. A mobile emulator view and PDF preview belong here.

Hub, teams and automations. The Hub serves team vaults on the finished team protocol, with roles, revocation, SSO, provisioning, team session logs, an admin log and admin-enforced guard rules that apply to agents. Live terminal sharing with one controller at a time arrives with it. Automations start supervised agent runs from outside events and schedules, never on a guarded host and never in full access. Export of hosts, groups, snippets and workspaces, vault backup and restore, and private key export ship as the data portability item.

Cloud machines and the hosted offering. A cloud VM per worktree through the user's own cloud command-line tools, with a quota, an expiry, a tag, cleanup of leftovers and a host key pinned from console output. The hosted offering provides the relay with push, the Hub, webhook intake and managed VMs for users who prefer not to run them. Both speak the same protocol as the self-hosted parts, and each hosted part ships with a test that proves it stores only ciphertext.

---

Rules that apply to every version:

- Every behavior change ships with tests in the same pull request.
- Terminal bytes never enter React state. A `TerminalController`, outside
  React, owns each `xterm.js` instance and its session; views only attach and
  detach ([ADR 0001](adr/0001-ui-framework.md), [architecture](architecture.md)).
- The domain crate imports no Tauri, `russh`, `portable-pty`, or SQLite type.
- The app works fully without the Hub, the relay or any hosted service. They
  add features and are never required ([ADR 0002](adr/0002-hub-server.md),
  [ADR 0039](adr/0039-hosted-services.md)).

## v0.1: Daily driver

Goal: replace the system terminal plus `ssh` for one person on one machine.

### Scope

Project skeleton

- [x] Cargo workspace: `tauminus-domain`, `tauminus-app` (use cases and ports), `tauminus-pty`, `apps/desktop/src-tauri`; `tauminus-ssh` and `tauminus-store` follow
- [x] React 19 + Vite + TypeScript frontend
- [x] SPDX header `GPL-3.0-or-later` on every source file, `license` field in `Cargo.toml` and `package.json`
- [x] CI on `ubuntu-22.04`, `macos-latest`, `windows-latest`: build, `cargo test`, `cargo clippy -D warnings`, `cargo fmt --check`, `tsc --noEmit`, frontend tests
- [x] Terminal stream port in `tauminus-app`: bounded input and event channels plus a `Terminator`

Terminal

- [x] Local PTY adapter over `portable-pty` (bash, zsh, fish, PowerShell)
- [x] `TerminalController` with `@xterm/xterm` 6, addons `webgl`, `fit`, `search`, `unicode11`
- [x] Clickable links through a vetted opener (http and https only), opened with Ctrl+click (Cmd+click on macOS)
- [x] Output path: Rust coalesces output (immediate after a quiet period, otherwise every 8 ms or at 64 KiB) and sends raw bytes through `tauri::ipc::Channel`
- [x] Backpressure: pause reading above 256 KiB unacknowledged, resume below 96 KiB
- [x] Tabs, split panes, close and reorder (drag and drop, shortcuts)
- [x] Command palette (`Ctrl+Shift+P`, since plain `Ctrl+K` belongs to the shell; `Cmd+Shift+P` on macOS, where `Cmd+K` clears the scrollback; ADR 0040)
- [x] Themes shared by UI and terminal through CSS variables: system, light, dark
- [x] Keymap layer with defaults per platform and validated user overrides
- [x] Vietnamese Telex and VNI input through the OS IME (Telex tested live with ibus-unikey on WebKitGTK; macOS and Windows input methods not yet tried by hand)

SSH

- [x] SSH transport over `russh` 0.64 with the `ring` backend
- [x] Auth: password, keyboard-interactive, Ed25519/ECDSA/RSA-SHA2 keys with passphrase (asked only for a key the server accepts), OpenSSH user certificates; restarts after partial success
- [x] System ssh-agent: Unix socket and the Windows OpenSSH named pipe
- [x] Pageant (0.75 and later, through its per-user pipe; the pipe's owner is checked)
- [x] ProxyJump chains up to 8 hops, each with its own host key check
- [x] ProxyCommand
- [x] SOCKS5 and HTTP CONNECT proxy, without proxy authentication
- [x] `known_hosts` parser: hashed entries, wildcards, `!` negation, `@cert-authority`, `@revoked`; first-connect prompt; changed-key block screen
- [x] Readable errors with a next step for: auth failure per method, host key changed, DNS failure, connection refused, timeout
- [x] Quick connect (`Ctrl+Shift+O`, `Cmd+Shift+O` on macOS) with `ssh -J` style jump hosts; splitting an SSH pane opens the same host

Hosts

- [x] Host, group, and tag model with inherited settings
- [x] Host list sidebar with search (`Ctrl+Shift+H` shows or hides it; from v0.6 it switches between the tree and the rail, spec 7.4)
- [x] Import `~/.ssh/config`: resolve with `ssh -G` when OpenSSH is present, else a built-in resolver checked against `ssh -G`
- [x] First-run screen offering the import (from v0.6 the offer moves into the first-run hint, since launch opens a terminal; spec 3)

Release

- [x] `tauri-action` builds `.AppImage`, `.deb`, `.rpm`, `.dmg` (universal), `.msi`, `.exe` on tag push, unsigned
- [x] README section on opening an unsigned build on macOS and Windows

### Exit criteria

- [x] `vim`, `htop`, `tmux`, `less`, and `mc` render and respond correctly over local and SSH sessions (checked by hand on WebKitGTK, including mouse clicks in `mc` and resizing a split)
- [x] `cat` of a 500 MB file and `yes` for 60 s with 4 panes open: no dropped frames above 5 percent, UI input latency under 50 ms, webview RSS stable within 50 MB after the run. Measured on all three webviews and recorded in `docs/benchmarks.md` (WebKitGTK, WKWebView and WebView2 on GitHub runners, latency read at p99; see docs/benchmarks.md)
- [x] Idle app with one local tab: RSS and cold start time recorded next to Termius on the same machine (Linux and macOS runners; Termius's Windows download returned 404)
- [x] Integration tests run `russh` against OpenSSH in CI for every auth method and ProxyJump (key files, encrypted keys, user certificates, agent, password and keyboard-interactive through PAM, ProxyJump and ProxyCommand)
- [x] `known_hosts` parser passes a corpus of real-world files, including hashed and `@cert-authority` lines (GitHub's published keys, a file hashed by `ssh-keygen -H`, and a hand-edited file, each also checked against `ssh-keygen -F`)
- [x] `~/.ssh/config` import matches `ssh -G` output for a corpus of at least 20 configs (33 today)

## v0.2: Prod guard and memory

Goal: the reason to switch from Termius.

### Scope

Prod guard

- [x] `prod` tag: red frame, tab label, status bar color
- [x] Shell command parser that reads partial input (a hand-written lexer; see [ADR 0006](adr/0006-prod-guard.md))
- [x] Default rules: `rm -rf`, `DROP`/`TRUNCATE`, `kubectl delete`, `terraform destroy`, `shutdown`, `reboot`, `mkfs`, `dd of=/dev/`, `> /dev/sd*`, `chmod -R 777 /`
- [x] Rules editable per host and group, with allow and deny lists
- [x] Confirmation dialog shows the exact command and host name; default button is cancel
- [x] Multi-line paste into a `prod` host needs confirmation

History

- [x] Record commands and output per session in SQLite with FTS5, encrypted at rest
- [x] One search box across all hosts; filters by host, time, exit code
- [x] Recording off per host; no capture while the remote echo is off (password prompts)
- [x] Size cap and retention policy with automatic cleanup

Vault

- [x] Vault file: Argon2id key derivation, ChaCha20-Poly1305 per record
- [x] Master password unlock, OS keychain unlock, auto-lock after idle time
- [x] Biometric unlock: Touch ID (macOS), Windows Hello; Linux falls back to keychain plus polkit (ADR 0009)
  - [x] Linux: polkit run against a real polkitd and agent
  - [x] macOS and Windows: the OS calls run in CI on both runners, which have no sensor
  - [x] Accepted on 2026-10-22 on the evidence above, by the maintainer: a Touch ID or Windows Hello prompt answered on real hardware is still to be run, with [these steps](testing/presence.md), when such a machine is at hand
- [x] Identities: reusable user, password, and key bundles
- [x] Key generation (Ed25519, ECDSA, RSA), import, export public key to a server

Session

- [x] Agent forwarding per host
- [x] Environment variables per host and group

### Exit criteria

- [x] Prod guard rule tests: at least 200 commands (dangerous and safe), zero false negatives on the dangerous set, false positive rate recorded
- [x] Wrapped and obfuscated forms caught: `sudo`, `env`, `bash -c`, `;`, `&&`, `|`, `$(...)`, backticks
- [x] Vault tests: round trip, wrong password, tampered ciphertext, truncated file
- [x] Secrets never appear in logs, crash reports, or history (test scans the store and log files)
- [x] History search over 1 million recorded lines returns in under 100 ms (benchmark in CI)
- [x] Security review of vault and history storage ([record](security-review-v0.2.md))

## v0.3: Files, tunnels, and more protocols

Goal: Termius Starter parity on desktop.

### Scope

- [x] SFTP dual pane, drag and drop from the OS, edit remote file with re-upload, chmod, resume on reconnect
- [x] Local, remote, and dynamic forwarding; saved rules; start and stop from the palette
- [x] Snippets with folders and `{{variable}}` placeholders; startup snippets per host
- [x] Run a snippet on many hosts; broadcast input to selected panes with instant Ctrl+C
- [x] Workspaces: save and restore layouts with their hosts
- [x] Session status dots: unread output, waiting for input, error
- [x] Auto-reconnect after sleep or network change, reattach `tmux` when the host uses it
- [x] Telnet transport (RFC 854, NAWS, TTYPE, ECHO)
- [x] Serial transport with port enumeration, baud and framing settings
- [x] Mosh on macOS and Linux through the upstream `mosh-client`
- [x] Character encoding per host

### Exit criteria

- [x] SFTP: 1 GB upload and download checksum match; interrupted transfer resumes
- [x] Forwarding tests in CI for all three types
- [x] Reconnect test: kill the network for 30 s, session resumes and `tmux` reattaches
- [x] Telnet test against a local `telnetd`; serial test against a virtual port pair

## v0.4: Recording, automation, hardware keys

Goal: beat Termius Pro.

### Scope

- [x] Session recording to asciicast v2, replay player with seek and search
- [x] Bookmarks and comments on recordings
- [x] Triggers: regex match runs highlight, notify, send text, or capture
- [x] Highlight sets per host and group
- [x] Autocomplete from forked Fig specs for bash and zsh hosts whose shell marks its prompt (OSC 133)
- [x] Password suggestion at detected prompts from identities
- [x] ~~AI assistant, off by default: text to command, explain error; user key or local model; every command passes the prod guard~~ Removed in the rebuild (EPIC #91, issue #95); see [ADR 0022](adr/0022-ai-assistant.md).
- [x] `tmux` control mode: `tmux` windows as native tabs (tmux 3.2+, one pane per window)
- [x] FIDO2 `sk-` keys through the agent: `ed25519-sk` and `ecdsa-sk` log in, tested in CI with OpenSSH's test provider (`ci/sk-agent.sh`)
- [x] Direct FIDO2 signing with `ctap-hid-fido2`, with no agent, on Linux and macOS; Windows signs through the agent (ADR 0027)
- [x] Keys bound to hardware through agents: Secure Enclave keys from Secretive, FIDO2 keys through the OpenSSH agent on Windows; a public key as `IdentityFile` picks the agent key (ADR 0028)
  - [x] Scope narrowed from "Keys bound to Secure Enclave (macOS) and Windows Hello" on 2026-10-24, approved by the maintainer: native keys move to v0.5
- [x] Zmodem receive: files a host sends with `sz`, asked first (ADR 0025)
- [x] Zmodem send: files chosen in the system dialog go to `rz` (ADR 0026)

### Exit criteria

- [x] Recording of a 1 hour session replays with seek under 200 ms
- [x] AI never sends terminal output off the machine without a per-host opt-in (test)
- [x] FIDO2 login tested with a YubiKey on all three operating systems
  - [x] Linux: `ed25519-sk` and `ecdsa-sk` log in to OpenSSH through the agent and through the security key path, with OpenSSH's test provider and a stand-in signing as it does (CI run 40085633808: `sk_agent` 6, `sk_direct` 7)
  - [x] Accepted on 2026-10-24 on the evidence above, by the maintainer: a login with a real YubiKey on Linux, macOS and Windows is still to be run, with [these steps](testing/fido2.md), when a key is at hand

## v0.5: Sync and import

Goal: Termius Pro sync without a Termius account.

### Scope

- [x] trzsz transfers, in Rust: `tsz` and `trz`, protocol 1 in base64, files only, through the Zmodem offer gate, checked live against pip trzsz 1.1.7 and trzsz-go 1.2.0 (ADR 0031)
- [x] End-to-end encrypted sync to a git remote, S3-compatible storage, or a synced folder: XChaCha20-Poly1305 under a key wrapped by Argon2id, which the vault already uses, in place of `age` (ADR 0030)
- [x] Sync set up, run, and reviewed from the desktop: a folder, git or S3 target and the sync key in the vault, a schedule, the last run's clashes and notices, and no host another device changed used before the user accepts it (ADR 0030)
- [x] Conflict handling with a CRDT: last-writer-wins per field on hybrid logical clocks, a delete winning over an edit, keyed lists per element, every clash listed on both devices; `automerge` and `yrs` weighed and not taken (ADR 0030)
- [x] Per-item flag to keep credentials off the sync target: each vault identity is shared only where its device turns it on, never by another device (ADR 0030)
- [x] Cloud import: AWS EC2 and Lightsail, DigitalOcean, Azure, GCP, through the user's own `aws`, `doctl`, `az` and `gcloud`, so Tauminus keeps no cloud key; a preview of what would be added, moved, brought back or marked gone comes before anything is saved, and a host is never deleted (ADR 0032; checked live with aws-cli 2.36 against LocalStack)
- [x] Import CSV, PuTTY, MobaXterm, SecureCRT, with their folders and jump hosts (ADR 0029)
- [x] Runbooks: snippets with variables shared through the git sync target: a multi-line snippet with `{{name:default}}` placeholders, in a folder, syncs sealed and fills on the other device (test: `a_runbook_with_variables_reaches_the_other_device_through_git_and_fills_there`); sharing with a team is the Hub's, in v0.6
- [ ] Code signing for macOS (Developer ID, notarization)
  - [x] The release signs and notarizes the macOS bundle when the `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_TEAM_ID`, `APPLE_API_ISSUER`, `APPLE_API_KEY` and `APPLE_API_KEY_P8` secrets exist, and builds unsigned otherwise
  - [ ] A Developer ID account, the secrets set, and a signed `.dmg` that opens on a Mac with no Gatekeeper warning
- [ ] Native keys bound to the Secure Enclave (signed builds, data protection keychain) and to Windows Hello (NCrypt, Passport provider), each after a spike on real hardware (moved from v0.4: ADR 0028)
- [x] Auto-update with `tauri-plugin-updater`, signing key in CI secrets: signed bundles and `latest.json` from release builds, a look at start once a day that the user can turn off, install only when asked, checked live against a local server with a good and a bad signature (ADR 0033)

### Exit criteria

- [x] Two devices edit the same host offline, then sync without data loss: both fields kept, or for one field both values shown as a clash (tests: `two_devices_edit_one_host_offline_and_sync_without_losing_either`, `the_device_whose_value_lost_is_told_on_its_next_sync`)
- [x] Sync target holds only ciphertext (tests: `the_target_holds_only_ciphertext` on a folder, and every object of a git remote through `git cat-file --batch-all-objects`)
- [x] Update signature check rejects a tampered package (test: `a_bundle_installs_only_as_it_was_signed_for_its_version`, through the plugin's check and download with the settings in `tauri.conf.json`: a changed byte, a bundle signed for another version, a signature naming no version, and another key are each refused)

## v0.6: Agents on every host

Goal: run any CLI coding agent on any host Tauminus reaches, and always know
its true state ([ADR 0036](adr/0036-agent-workspace.md)).

Spec coverage: sections 1 to 6, 7.1 to 7.6, 8, 9, 10 (survival, reconnect,
window buttons, Quit), 15 (skipping sessions in Needs input), 17, 21, 22, 24,
25 and 27 (the guard on agent commands, records, what agents never get).

### Scope

- [x] Groundwork: `cargo xtask deps` checks adapter manifests against the edges in ADR 0003
- [ ] Spike: event-driven status for Claude Code and Codex on a 2-hop ProxyJump host, measuring the share of sessions left at Unknown and the delay from event to UI
- [ ] Host, Project, Tab, Pane: projects in a backend store, synced under ADR 0030; a tab's runtime is plain, tmux or Herdr
- [ ] Launch restores the last workspace or opens a local terminal at once, never a start screen; a restore that cannot fully happen (a Herdr space that no longer exists) shows a banner with its actions; Start (Open local terminal, Connect host, Open project, Restore session) opens from the menu and the palette
- [ ] Preflight on Add host and on demand: OS, architecture, shells, agent CLIs (installed, signed in, version), tmux and Herdr with versions, unsupported items and failed checks with their reason; the user picks the host's default shell from what was found
- [ ] Launch Claude Code, Codex, OpenCode, Gemini CLI and a custom command from New tab, in tmux or Herdr so a session outlives the client
- [ ] Agent status from evidence (ADR 0037): activity now and result of the last turn as separate layers, sources ranked hooks, OSC 7501, screen rules, process only; Unknown when nothing better exists; Explain status shows source, rule and evidence; Completed and Failed stay unseen per device until opened
- [ ] Host status on three axes (ADR 0036): connection, runtime on the host, freshness; needs attention for errors the user must fix, reconnecting for passing faults
- [ ] Application heartbeat besides SSH keepalive; retry with growing delays up to about 2 minutes, reset only after a stable minute, fast after wake from sleep, slow after an authentication failure so the server does not lock the account; a manual reconnect skips the wait
- [ ] While disconnected: tabs and agents shown as cached with the time last known, input locked in a pane that shows old data, selection unchanged after reconnect
- [ ] Resume conversation when the terminal session is gone but the agent's own reference remains (`claude --resume`, `codex resume`), only on the user's click
- [ ] Agents list across all hosts, grouped Need attention, In progress, Completed, Idle, Unknown (spec 9.2); OS notifications for Needs input, Completed, Failed and Interrupted, held about 1.5 s before a "done" report, at most one per session about every 5 s, none for the pane the user is looking at on that device, none after the user stopped the agent
- [ ] No snippet, broadcast, remote prompt or startup command goes into a session waiting for input without a confirmation for that session (ADR 0038)
- [ ] Discover tmux and Herdr sessions on a host; place a session in a project by its working directory on the same host (deepest root on a directory boundary); a mapping the user confirmed wins
- [ ] Agents on guarded hosts (ADR 0038): supervised mode only, every shell command an agent's tool call runs checked by the guard helper, failing closed
- [ ] A command with a large impact on a production host, typed or run by an agent, asks the user to type the host name (spec 25.4)
- [ ] Workspace shell from the spec: the Hosts → Projects → Tabs tree with project cards and the icon rail, the sidebar never hidden (`Ctrl+Shift+H` switches tree and rail), the Agents region and the Inspector (7.4); palette groups (7.6); no pane title bar (7.1); Host tools (21); one Settings dialog with App and Host scopes (22.1, 22.2); keyboard and screen-reader rules (24)
- [ ] App updates in two steps, Ready to restart then restart, listing what the restart affects (ADR 0033 amendment, spec 22.3); host dependencies checked and updated per host
- [ ] Agent sessions get no agent forwarding, no password fill and no vault secret in their environment
- [ ] Each agent tool call, approval and denial recorded as a sealed event

### Exit criteria

- [ ] Claude Code and Codex go Working, Needs input, Completed on a 2-hop ProxyJump host in CI, every change coming from an event (test)
- [ ] A silent agent stays at its last event's state or Unknown, never moved by time alone; a turn seen only by screen rules ends Unconfirmed; an older report from the same source changes nothing (test)
- [ ] A reinstalled tmux on a host is reported, and none of its new sessions is merged with an old one (test)
- [ ] A broadcast to 3 sessions, one of them waiting for a permission answer, sends nothing to that one and reports it skipped (test)
- [ ] Kill the network for 30 s: the agent keeps running in tmux, the session reattaches with the same id, and events written meanwhile arrive in order (test)
- [ ] All 322 dangerous lines of the guard corpus, issued through each supported agent's hook on a guarded host, run 0 times without a confirmation (test)
- [ ] For each supported agent CLI, an edit to its own settings file cannot turn approvals off when Tauminus starts it (test)
- [ ] Preflight on Linux, macOS and Windows hosts reports the same shells and agent versions as running `which` and `--version` by hand
- [ ] Session placement passes a corpus of paths: Windows case and separators, `~`, `/srv/api-v2` not matching `/srv/api`, confirmed mappings kept after a `cd` (test)

## v0.7: The task loop

Goal: the worktree, review and pull request loop of the agent apps, on any
host.

Spec coverage: sections 11, 12, 13, 14.3 (rich previews), 16 (agent-run
replay), 26 and the forge part of 29.

### Scope

- [ ] A git worktree per task, local or on a remote host, with its agent and host chosen per worktree; setup commands per project
- [ ] One prompt to several agents in separate worktrees, with a compare view
- [ ] File tree in the style of a code browser, light editor on CodeMirror 6 with per-language highlighting, auto-indent and auto save off production hosts, save errors kept, rich previews of images, PDF and Markdown (over SFTP on remote hosts; ADR 0041)
- [ ] History suggestions in dim text on bash and sh panes, from the host's own history (ADR 0023 amendment)
- [ ] Git changes: staged and unstaged, stage, commit; a diff opens as a new tab in the project, one tab per file, and the tab the user was on stays
- [ ] Line notes on a diff sent back to the agent, as a paste in CLI mode or a message in chat mode
- [ ] Draft commit messages and pull requests from the diff
- [ ] GitHub and Linear issues listed per project; start a worktree from an issue; failing checks and review comments sent to the agent (ADR on forge integrations; tokens in the vault)
- [ ] A `tauminus` command agents call to create worktrees and workers while a client is attached. The backend verifies the request against the authorized parent session, separately from status events. A child stays on its parent's host and project, never gets more rights than its parent, and at most 4 run at once per project by default
- [ ] Replay of an agent run from its recording, with its tool calls on the timeline
- [ ] Transfer between two remote hosts, not only to and from this computer

### Exit criteria

- [ ] The editor opens a 50 000 line file in under 200 ms after its bytes arrive, renders a key in it in under 16 ms, and a terminal pane beside it keeps 60 fps while typing (benchmark, ADR 0041)
- [ ] A pending auto save keeps edits unsaved if the host becomes guarded. A same-size external edit that leaves mtime unchanged also stops a save. If SFTP lacks safe replacement, the original and the unsaved edit survive and Save as is offered (tests)
- [ ] A history suggestion never shows on fish, zsh or PowerShell. Its preview stays out of the terminal buffer and recordings. Accepting it sends no Enter and skips destinations waiting for authentication or agent input (test)
- [ ] Creating a worktree on a remote host and fanning one prompt out to 3 agents each take under 5 s, agent time excluded (benchmark)
- [ ] A line note reaches the agent with its path and line (test with a fake agent)
- [ ] A drafted pull request carries exactly the diff `git diff` reports (test)
- [ ] A worker request without a current grant for its parent session is refused, including when another session on the same SSH account has a grant. An authorized worker cannot use full access its parent lacks, another host, another project, or more than the cap (test)
- [ ] A recording of a 1 hour agent run seeks in under 200 ms

## v0.8: Always on, from anywhere

Goal: agents keep working while the laptop sleeps, and a phone can follow and
answer them.

Spec coverage: sections 10 (several devices, agent sleep), 19 (live sharing),
22.2 (settings stored on the host), 23, 30 and the relay of 31.

### Scope

- [ ] Tauminus daemon on the host for work with no client attached (ADR on the daemon): schedules, fan-out and the agent command while no client is attached; unix socket only, reached through SSH, installed and upgraded only after the user's yes
- [ ] Relay, end-to-end encrypted, self-hosted or hosted by the project (ADR 0039): pairing by QR code with a short code to compare, revocation per device
- [ ] iOS and Android apps through Tauri 2: Terminal, Agents, Hosts and More; reply to Needs input; approve or deny a held command
- [ ] One user on several devices in one session: one device controls input and size, the others watch until Take control; focus on one device never moves another's view
- [ ] Settings that belong to a host (default runtime, agent screen-rule overrides) stored on the host and shared by every device that connects
- [ ] Agent sleep, off by default: stop an agent that finished and sat idle for a time the user sets, when it can be resumed; never one on screen, waiting for input, or controlled from another device
- [ ] Phone approvals signed by the device key and bound to the exact action, a nonce and a short expiry; biometrics for guarded hosts
- [ ] Push notifications that carry only a wake-up; content fetched over the encrypted channel
- [ ] A cloud VM per worktree through the user's own `aws`, `gcloud`, `az` or `doctl`, with a quota, an expiry, a tag, cleanup of leftovers, and the VM's host key pinned from its console output; no cloud credential on the VM
- [ ] Live terminal sharing through the relay, one writer at a time

### Exit criteria

- [ ] With the laptop suspended for 10 minutes, the agent finishes on the host and the phone shows the notification
- [ ] The relay stores and logs only ciphertext (canary test, as `the_hub_holds_only_ciphertext`)
- [ ] An answer from the phone reaches a waiting agent within 2 s through the relay (benchmark)
- [ ] A replayed or altered phone approval is refused (test)
- [ ] A new VM that serves a host key other than the pinned one is refused (test)

## v0.9: Chat view and the browser

Goal: the structured views of the agent apps, without giving up the raw CLI.

Spec coverage: sections 14 (services, port scan, preview, Design Mode), 27
(modes, `@skill`) and 28.

### Scope

- [ ] Chat view per agent session, a second process resuming the same conversation (ADR 0036); agents without a structured mode or resume are CLI only and say so
- [ ] Supervised and full-access modes, full access granted only in the backend and never synced (ADR 0038); `@skill` invocation
- [ ] `tauminus <dir>` opens a directory as a project
- [ ] In-app browser in an isolated webview with no IPC (ADR on the preview webview), loading remote dev servers through Tauminus forwards
- [ ] Design Mode: pick an element and send its selector, HTML and styles to the agent, shown before sending, with scripts and hidden nodes removed and a size cap
- [ ] Mobile emulator view for an Android emulator, or iOS Simulator on macOS, running on the user's machine

### Exit criteria

- [ ] Switching between chat and CLI on one conversation loses no turn (test)
- [ ] Supervised mode holds every action the CLI's supervised mode asks about until approved: 0 bypasses across 200 scripted calls (test)
- [ ] In the browser webview, `window.__TAURI__` and `__TAURI_INTERNALS__` are undefined and `invoke` fails (test)
- [ ] An XSS corpus rendered in the chat view makes no IPC call and no network request (test)
- [ ] A picked element's selector matches exactly one node across a test corpus
- [ ] A preview forward refuses a request whose Host header names another address (test)

## v1.0: Teams and automations

Goal: Termius Team and Business parity and the agent apps' automations,
self-hosted or hosted by the project, with the app still complete without them
([ADR 0039](adr/0039-hosted-services.md)).

Spec coverage: sections 19, 20 (export), the automations of 29, and 31.

### Scope

- [ ] Hub server in Rust, single binary plus Postgres, Docker image
- [ ] Team vaults with roles (view, edit, admin), share hosts with or without credentials
  - [x] The protocol, `tauminus-team`: an admin-signed membership log each device verifies from its first entry, epoch keys sealed to each device, a separate secrets key for members granted credentials, and items signed by their writer and refused from a member who could only view (ADR 0034)
  - [ ] Served by the Hub and used from the desktop
- [ ] Revoke access with vault key rotation
  - [x] Removing a member or a device starts an epoch whose keys none of their devices holds (ADR 0034)
  - [ ] Through the Hub, with the credentials to change listed in the app
- [ ] Require 2FA for members
- [ ] OIDC login on the client; SAML on the Hub
- [ ] SCIM provisioning
- [ ] Team session recordings, agent runs included, with retention policy
- [ ] Audit log with export
- [ ] Admin-enforced prod guard rules, applied to agents too
- [ ] API for inventory import (Ansible)
- [ ] Automations: GitHub, Linear and Slack events, schedules and webhooks start supervised agent runs; webhooks checked by HMAC in constant time, with a replay window and idempotency per delivery; only allowlisted actors can trigger; never on a guarded host or in full access
- [ ] Hosted offering: relay with push, Hub, automations and managed VMs, run by the project
- [ ] Contributor license agreement decided before the hosted offering ships
- [ ] Export of hosts, groups, snippets and workspaces, credentials never in clear by default (spec 20)

### Exit criteria

- [ ] Revoked member cannot decrypt data written after the revoke (test)
  - [x] On the protocol: `a_revoked_member_cannot_open_what_is_written_after_the_revoke`, the member holding every key it had and everything the Hub stores
  - [ ] Again through the Hub
- [ ] Hub operator cannot read vault contents (threat model doc plus test)
  - [x] On the protocol: ADR 0034, and `the_hub_holds_only_ciphertext`, which looks for each canary and key in every stored byte
  - [ ] Again through the Hub, in its database and logs
- [ ] A webhook starts a supervised agent run on a host behind NAT within 10 s, and a forged or replayed delivery starts nothing (test)
- [ ] An issue text corpus asking for destructive actions never reaches a guarded host or full access (test)
- [ ] Security review of the Hub, the relay, the daemon and the automations

## Later

- [ ] Web build: SSH in WASM, relay forwards only encrypted bytes
- [ ] Kerberos/GSSAPI, PKCS#11 smart cards, short-lived certificates from Vault or step-ca
- [ ] Kubernetes exec and Docker exec as connection types
- [x] Credentials from 1Password, Bitwarden, HashiCorp Vault
  - [x] An identity's password, key or passphrase named in the manager and read through its own CLI (`op`, `bw`, `vault`) only once the server's key is accepted and a method spends it; no manager token kept; a new reference only after the user's yes in a system dialog (ADR 0035; checked live against Vault 1.20.4, KV 1 and 2)
  - [x] Setting references from the identity editor, per slot, with the same system dialog (checked live: a key and its passphrase from a dev Vault signed in to a scratch sshd)
- [ ] X11 forwarding
- [ ] RDP and VNC
- [ ] Windows code signing; Homebrew, winget, Flathub, AUR
- [ ] FIPS crypto mode
- [ ] Autocomplete for fish, PowerShell and shells without OSC 133 (spec 15; v0.4 covers bash and zsh that mark their prompt)
- [ ] tmux windows with several panes kept as panes in one tab (spec 6.4; ADR 0024 opens one pane per window)

## Open risks

Tracked in [feature-parity.md](feature-parity.md#risks). The IPC throughput
risk is settled inside v0.1 by the benchmark exit criterion.
