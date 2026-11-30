# Tauminus

Open-source SSH terminal for people who run production servers.

Tauminus is a desktop app built with Rust and Tauri. It runs local shells and
SSH sessions in the same window, and it targets three problems other terminals
leave open:

- **Prod guard.** Hosts tagged `prod` get a red frame. Dangerous commands
  (`rm -rf`, `DROP TABLE`, `kubectl delete`, `shutdown`) need confirmation
  before they are sent.
- **Searchable history across hosts.** Commands and output from every session
  are stored locally, encrypted, and searchable from one box.
- **Local-first.** No account. Sync, when it lands, goes through storage you
  choose (git, S3, iCloud, Syncthing) with end-to-end encryption.

## Status

Pre-alpha, working toward v0.1. Local shells, SSH (keys, certificates,
agent, passwords, ProxyJump, ProxyCommand, SOCKS5 and HTTP proxies, OpenSSH
`known_hosts` rules), tabs, split panes, the command palette, saved hosts
with `~/.ssh/config` import, Ctrl+click links, and input methods such as
Vietnamese Telex work today. The prod guard comes in v0.2.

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

## Roadmap

| Version | Goal | Scope |
|---|---|---|
| v0.1 | Daily driver | Local shell, SSH (password, keys, certificates, agent, ProxyJump, ProxyCommand, proxies), `known_hosts`, `~/.ssh/config` import, tabs, panes, command palette |
| v0.2 | Prod guard and memory | Prod guard, searchable history, encrypted vault, identities, biometric unlock |
| v0.3 | Termius Starter parity | SFTP, port forwarding, snippets with variables, broadcast, workspaces, auto-reconnect, Telnet, serial, Mosh |
| v0.4 | Beat Termius Pro | Session recording and replay, triggers, autocomplete, AI with command approval, FIDO2, hardware-bound keys |
| v0.5 | Sync without an account | End-to-end encrypted sync to git, S3, or a folder; cloud and app imports; auto-update |
| v0.6 | Agents on every host | Projects, preflight, any CLI agent in tmux or Herdr, status from agent events, prod guard on agent commands |
| v0.7 | The task loop | Worktrees, diff review with notes to the agent, pull requests, GitHub and Linear |
| v0.8 | Always on, from anywhere | Host daemon, encrypted relay, iOS and Android apps, cloud VMs per worktree |
| v0.9 | Chat view and the browser | Chat or raw CLI per agent, supervised and full-access modes, browser with Design Mode |
| v1.0 | Teams and automations | Hub: team vaults, roles, revocation, OIDC/SAML, SCIM, audit log; Slack, GitHub and Linear automations; optional hosted offering |
| Later | More platforms | Web, Kerberos, smart cards, Kubernetes, RDP |

What each feature does: [docs/spec.md](docs/spec.md).
Details and exit criteria: [docs/roadmap.md](docs/roadmap.md).
Feature comparison with Termius and others: [docs/feature-parity.md](docs/feature-parity.md).
Decisions: [docs/adr/](docs/adr/).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
