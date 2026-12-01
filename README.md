# Tauminus

A terminal and coding-agent workspace across all your hosts.

Tauminus is an open-source desktop app built with Rust, Tauri 2 and React. It
opens a local shell at once and adds SSH hosts when you need them. Work is
organised as Host, Project and Tab, so every terminal, coding agent, file and
diff sits where it runs. It is built for people who run agents and services on
real servers, production included.

## What it does

Shipped in v0.1 to v0.5 and in the current build:

- **Terminal and SSH.** Local shells and SSH with keys, certificates, agent,
  passwords, FIDO2, ProxyJump, ProxyCommand, SOCKS5 and HTTP proxies, and
  OpenSSH `known_hosts` rules. Tabs and split panes. Telnet, serial and Mosh.
- **A guard for production.** Commands typed on a host tagged `prod` are
  checked before Enter reaches the host. A check that fails or times out
  denies the command.
- **Hosts, vault and history.** Saved hosts with groups and `~/.ssh/config`
  import, an encrypted vault, searchable encrypted history and session
  recordings.
- **Files and tunnels.** SFTP, port forwarding, snippets, broadcast input,
  auto-reconnect with tmux, triggers and command completion.
- **Local-first.** No account. Secrets stay in the vault on your device. Sync
  is end-to-end encrypted through a folder, a git remote or S3-compatible
  storage you choose.
- **Updates.** Signed builds update in place when you ask.

Planned in the rebuild below, not in the app yet:

- **Agents on every host.** Run any coding agent CLI on this computer or on a
  remote host, inside tmux or Herdr so it survives a lost connection. One
  Agents list shows every session on every host, with a status taken from the
  agent's own events and never guessed from a timer.
- **The guard on agent commands.** Every shell command an agent runs on a
  guarded host is checked first, and a high-impact command on a production
  host waits for the typed host name.
- **A real workspace.** File tree and editor, Git changes and diffs, transfers
  between hosts, tunnels with web previews, and the same workspace at phone
  width.
- **Your hosts stay yours.** Nothing is installed or changed on a host without
  your yes, and nothing is required on it beyond SSH.

## Status

v0.1 to v0.5 shipped the terminal and SSH client described above.

The app is being rebuilt into the agent workspace in
[EPIC #91](https://github.com/KKloudTarus/tauminus/issues/91), in eleven
milestones. M1 is in progress: the AI assistant and the external editor flow
for remote files are removed, the design tokens and the Geist font are in, and
the adapter dependency check runs in CI. The state database, the settings
store, the control primitives and the new window frame are next. M2 to M11 are
planned. [docs/roadmap.md](docs/roadmap.md) has the status of each.

| Milestone | After it, you can |
|---|---|
| M1 Clear the ground | Launch into a local terminal in the new window and themes |
| M2 Workspace tree and tabs | Organise work as Host, Project and Tab, split panes, restore the workspace |
| M3 Hosts and connections | Add an SSH host step by step and keep working through a network drop |
| M4 Runtimes and session discovery | See and attach the tmux and Herdr sessions of a host |
| M5 Agents and the Agents list | Start agents on any host and follow their true status in one list |
| M6 Guarded hosts and agent safety | Run agents on production hosts with every shell call checked |
| M7 Files, editor and Git | Browse and edit files, review diffs, stage and commit |
| M8 Transfers, tunnels and preview | Move files between hosts, open tunnels, preview web apps |
| M9 Host tools, Settings and updates | Manage hosts, keys and settings, and update in place |
| M10 Phone layout | Use the same workspace on a phone-sized screen |
| M11 Security and performance | Rely on measured budgets and a reviewed threat model |

The look and behaviour of every screen come from the UI reference,
[nghiadaulau/remote-workbench](https://github.com/nghiadaulau/remote-workbench)
([live prototype](https://remote-workbench.pages.dev)).

## Installing an unsigned build

Release builds are not signed yet, so each system warns before the first
start. Download them only from this repository's
[releases page](https://github.com/KKloudTarus/tauminus/releases).

- **macOS.** Open the `.dmg` and drag Tauminus to Applications. The first
  start is blocked. Open System Settings, then Privacy & Security, find the
  message about Tauminus, and choose Open Anyway. On macOS 14 and earlier,
  Control-click the app and choose Open instead.
- **Windows.** Run the `.msi` or the `-setup.exe`. When SmartScreen says it
  protected your PC, choose More info, then Run anyway.
- **Linux.** Install the `.deb` with `sudo apt install ./Tauminus_*.deb`, or
  the `.rpm` with `sudo dnf install ./Tauminus-*.rpm`. The `.AppImage` runs
  after `chmod +x`; it needs FUSE 2 (`libfuse2` on Debian and Ubuntu).

## Development

```sh
pnpm install
pnpm exec playwright install chromium
pnpm dev            # run the app
cargo xtask ci      # every check CI runs
```

Setup details and contribution rules: [CONTRIBUTING.md](CONTRIBUTING.md).

## Documents

- What each feature does: [docs/spec.md](docs/spec.md).
- The delivery plan, decisions and coverage: [docs/plan/epic.md](docs/plan/epic.md).
- Milestones, their status and the shipped versions: [docs/roadmap.md](docs/roadmap.md).
- Code layout, data flow and storage: [docs/architecture.md](docs/architecture.md).
- Open technical risks: [docs/feature-parity.md](docs/feature-parity.md).
- Decisions and their reasons: [docs/adr/](docs/adr/).
- Visual rules: [docs/design.md](docs/design.md).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
