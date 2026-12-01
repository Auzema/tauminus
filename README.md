# Tauminus

A terminal and coding-agent workspace across all your hosts.

Tauminus is an open-source desktop app built with Rust and Tauri. It opens a
local shell at once and adds SSH hosts when you need them. Work is organised
as Host, Project and Tab, so every terminal, coding agent, file and diff sits
where it runs. It is built for people who run agents and services on real
servers, production included:

- **Agents on every host.** Run Claude Code, Codex, OpenCode, Gemini CLI or any
  other agent CLI on this computer or on a remote host, inside tmux or Herdr so
  it survives a lost connection. One Agents list shows every session on every
  host, with a status taken from the agent's own events, never guessed from a
  timer.
- **A guard for production.** Commands typed on a host tagged `prod` are
  checked before they are sent, and so are the shell commands an agent runs
  there. A check that fails or times out denies the command.
- **A real workspace.** File tree and editor, Git changes and diffs, SFTP
  transfers, port forwards with web previews, snippets, broadcast input,
  searchable history and session recordings, all without leaving the session.
- **Local-first.** No account. Secrets stay in an encrypted vault on your
  device. Sync, when you turn it on, is end-to-end encrypted through storage
  you choose (git, S3 or a folder).
- **Your hosts stay yours.** Nothing is installed or changed on a host without
  your yes, and nothing is required on it beyond SSH.

## Status

v0.1 to v0.5 shipped the terminal and SSH foundation: local shells and SSH
(keys, certificates, agent, passwords, FIDO2, ProxyJump, ProxyCommand, SOCKS5
and HTTP proxies, OpenSSH `known_hosts` rules), tabs and split panes, saved
hosts with `~/.ssh/config` import, the prod guard on typed commands, encrypted
vault and searchable history, SFTP, port forwarding, snippets, broadcast,
auto-reconnect with tmux, Telnet, serial, Mosh, session recording, triggers,
command completion, end-to-end encrypted sync and auto-update.

The app is now being rebuilt into the agent workspace described above. The
work is tracked in [EPIC #91](https://github.com/KKloudTarus/tauminus/issues/91),
in eleven milestones:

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
Code layout and data flow: [docs/architecture.md](docs/architecture.md).

## Documents

- What each feature does: [docs/spec.md](docs/spec.md).
- The delivery plan, decisions and coverage: [docs/plan/epic.md](docs/plan/epic.md).
- Versions and exit criteria: [docs/roadmap.md](docs/roadmap.md).
- Decisions and their reasons: [docs/adr/](docs/adr/).
- Visual rules: [docs/design.md](docs/design.md).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
