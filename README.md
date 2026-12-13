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
- **Production hosts marked.** A host tagged `prod` shows its tag and a
  Production mark. The command guard v0.2 shipped is out of the first release
  of the rebuild and returns with [#814](https://github.com/KKloudTarus/tauminus/issues/814).
- **Hosts, vault and history.** Saved hosts with groups and `~/.ssh/config`
  import, an encrypted vault, searchable encrypted history and session
  recordings.
- **Files and tunnels.** SFTP, port forwarding, snippets, broadcast input,
  reattachment to surviving tmux sessions, triggers and command completion.
- **Local-first.** No account. Secrets stay in the vault on your device. Sync
  is end-to-end encrypted through a folder, a git remote or S3-compatible
  storage you choose.
- **Updates.** Signed builds update in place when you ask.

The development build also includes the rebuilt workspace.

- **Agents.** Start a supported coding agent on this computer or a saved SSH
  host. The Agents list shows its session and the status evidence available.
- **Workspace tools.** Browse and edit files, review Git diffs, transfer files
  between hosts and preview forwarded ports. The phone layout exposes the
  same workspace at a smaller window width.
- **Host setup.** Review the plan before installing a host dependency.

## Status

v0.1 to v0.5 shipped the terminal and SSH client described above.

The rebuild spans eleven milestones. The roadmap records how many plan issues
have closed. Each milestone also has exit criteria and a demo, including
platform and performance checks. See the [roadmap](docs/roadmap.md) and
[EPIC #91](https://github.com/KKloudTarus/tauminus/issues/91).

| Milestone | After it, you can |
|---|---|
| M1 Clear the ground | Launch into a local terminal in the new window and themes |
| M2 Workspace tree and tabs | Organise work as Host, Project and Tab, split panes, restore the workspace |
| M3 Hosts and connections | Add an SSH host step by step and keep working through a network drop |
| M4 Runtimes and session discovery | See and attach the tmux and Herdr sessions of a host |
| M5 Agents and the Agents list | Start agents on any host and follow their true status in one list |
| M6 Guarded hosts and agent safety | Run agents on saved SSH hosts in supervised mode only. On This computer, enabling full access as the default for new launches requires confirmation in a native dialog (the guard is deferred to #814) |
| M7 Files, editor and Git | Browse and edit files, review diffs, stage and commit |
| M8 Transfers, tunnels and preview | Move files between hosts, open tunnels, preview web apps |
| M9 Host tools, Settings and updates | Manage hosts, keys and settings, and update in place |
| M10 Phone layout | Use the same workspace on a phone-sized screen |
| M11 Security and performance | Rely on measured budgets and a reviewed threat model |

The look and behaviour of every screen come from the UI reference,
[nghiadaulau/remote-workbench](https://github.com/nghiadaulau/remote-workbench)
([live prototype](https://remote-workbench.pages.dev)).

## Installing an unsigned build

Linux builds are unsigned. Windows and macOS builds are signed once the
project's signing for them is set up (see the
[code signing policy](#code-signing-policy)); until then they are unsigned
too, and each system warns before the first start. Download builds only
from this repository's
[releases page](https://github.com/KKloudTarus/tauminus/releases), or from
the same files at `https://download.kkloudtarus.net/tauminus/<tag>/` that
a release's notes link to.

- **macOS.** Open the `.dmg` and drag Tauminus to Applications. The first
  start is blocked. Open System Settings, then Privacy & Security, find the
  message about Tauminus, and choose Open Anyway. On macOS 14 and earlier,
  Control-click the app and choose Open instead.
- **Windows.** Run the `.msi` or the `-setup.exe`. A signed installer
  names SignPath Foundation as its publisher; check that it does. For an
  unsigned one, or while a new release's signature builds reputation,
  SmartScreen may say it protected your PC: choose More info, then Run
  anyway.
- **Linux.** Tauminus uses WebKitGTK 2.40 or later with the 4.1 API.
  Install the `.deb` with `sudo apt install ./Tauminus_*.deb`, or
  the `.rpm` with `sudo dnf install ./Tauminus-*.rpm`. The `.AppImage` runs
  after `chmod +x`; it needs FUSE 2 (`libfuse2` on Debian and Ubuntu).

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io/),
certificate by [SignPath Foundation](https://signpath.org/).

- **What is signed.** The Windows installers (`.msi` and `-setup.exe`),
  and the app and the local approval helper inside them. Each is built
  from this repository's source by the
  [release workflow](.github/workflows/release.yml) on GitHub-hosted
  runners, and SignPath checks that origin before it signs. The signing
  rules are in [.signpath](.signpath/artifact-configurations/) and
  [ADR 0033](docs/adr/0033-updates.md).
- **Committers and reviewers:** [nghiadaulau](https://github.com/nghiadaulau)
  and [pho-veteran](https://github.com/pho-veteran), the code owners. A
  change from anyone else is reviewed by one of them before it is merged.
- **Approvers:** [nghiadaulau](https://github.com/nghiadaulau) and
  [pho-veteran](https://github.com/pho-veteran) approve each signing
  request.

### Privacy

Tauminus has no account, telemetry, analytics or crash reporting. It
connects to the hosts and services you set up, when you use them, and
otherwise only as follows.

- **Update check.** At start, at most once a day, it reads the latest
  release's `latest.json` from github.com, which serves it from GitHub's
  release download host. Turn this off with the command
  palette action "Check for updates at start". An update downloads, from
  github.com or download.kkloudtarus.net, only when you choose to install
  it.
- **Repository avatars.** For a project whose Git remote is on GitHub, it
  fetches the owner's avatar from github.com (served from
  avatars.githubusercontent.com), sending only the owner's name, and keeps
  it for 7 days. Turn this off with Settings, Appearance,
  Show repository avatars.
- **Sync.** Once you choose a sync target, it syncs with that target on a
  schedule, end-to-end encrypted, and with nothing else.
- **Windows installers** download Microsoft's WebView2 runtime when the
  system lacks it.

Coding agents and command-line tools you start from Tauminus connect to
their own services under their own policies.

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
