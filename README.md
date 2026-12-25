# Tauminus

A terminal and coding-agent workspace across all your hosts.

Tauminus is an open-source desktop app for Linux, macOS and Windows, built with
Rust, Tauri 2 and React. It opens a local shell at once and adds SSH hosts when
you need them. Work is organised as Host, Project and Tab, so every terminal,
coding agent, file and diff sits on the host where it runs. It is built for
people who run agents and services on real servers, production included.

The current release is [v0.1.0](https://github.com/KKloudTarus/tauminus/releases/tag/v0.1.0),
the first release of the rebuilt app. [CHANGELOG.md](CHANGELOG.md) lists what
each release changes.

## Features

- **Workspace.** A Host, Project and Tab tree with an icon rail, tabs, split
  panes and named workspaces that restore on start. A command palette with a
  shortcut editor. A phone layout at a small window width.
- **Terminal.** Local shells, SSH, Telnet, serial and Mosh. Shell integration
  for bash, zsh, fish and PowerShell marks each command with its exit status
  and run time. Command and file suggestions, recordings, triggers and
  highlight rules. On macOS and Linux, terminals and agents keep running when
  the app quits, crashes or updates
  ([ADR 0053](docs/adr/0053-session-holders.md)).
- **Hosts and SSH.** Add a host step by step with connection checks, or import
  from SSH config, PuTTY, MobaXterm, SecureCRT, CSV or a cloud. Keys,
  certificates, agents, FIDO2, ProxyJump, ProxyCommand and proxies. After a
  network drop Tauminus reconnects. With the guard helper on the host, the same
  shell or agent goes on; without it, a new shell opens
  ([ADR 0053](docs/adr/0053-session-holders.md)).
- **Agents.** Start Claude Code, Codex, OpenCode, Gemini CLI or a command you
  set up, on this computer or on a saved SSH host. One Agents list shows each
  session's status and the evidence for it. Task worktrees come with a review
  loop.
- **Files, Git and preview.** A project file tree and editor, Git changes,
  diff, stage and commit. Transfers between hosts, port forwarding and a web
  preview of forwarded ports.
- **Local data.** No account. Secrets stay in an encrypted vault on your
  device, and command history is encrypted. Sync is end-to-end encrypted
  through a folder, a git remote or S3-compatible storage you choose.

Agents on a saved SSH host always run in supervised mode: the agent asks before
each action its CLI holds for approval. Full access is available on This
computer only, after a confirmation in a system dialog.

A host tagged `prod` shows a Production mark. The command guard that checked
commands on production hosts is not part of v0.1.0; it returns with
[#814](https://github.com/KKloudTarus/tauminus/issues/814).

## Download

| Platform | Architecture | Package |
|---|---|---|
| Windows 10 and 11 | x64 | [Tauminus_0.1.0_x64-setup.exe](https://download.kkloudtarus.net/tauminus/v0.1.0/Tauminus_0.1.0_x64-setup.exe) or [Tauminus_0.1.0_x64_en-US.msi](https://download.kkloudtarus.net/tauminus/v0.1.0/Tauminus_0.1.0_x64_en-US.msi) |
| macOS | Apple silicon and Intel (universal) | [Tauminus_0.1.0_universal.dmg](https://download.kkloudtarus.net/tauminus/v0.1.0/Tauminus_0.1.0_universal.dmg) |
| Debian, Ubuntu | x86_64 | [Tauminus_0.1.0_amd64.deb](https://download.kkloudtarus.net/tauminus/v0.1.0/Tauminus_0.1.0_amd64.deb) |
| Fedora, openSUSE | x86_64 | [Tauminus-0.1.0-1.x86_64.rpm](https://download.kkloudtarus.net/tauminus/v0.1.0/Tauminus-0.1.0-1.x86_64.rpm) |
| Other Linux | x86_64 | [Tauminus_0.1.0_amd64.AppImage](https://download.kkloudtarus.net/tauminus/v0.1.0/Tauminus_0.1.0_amd64.AppImage) |

The same files are attached to the
[GitHub release](https://github.com/KKloudTarus/tauminus/releases/tag/v0.1.0).
Download Tauminus only from these two places.

[docs/install.md](docs/install.md) has the install steps for each package,
the system requirements, updates, uninstalling and where Tauminus keeps its
data.

## Installing an unsigned build

The v0.1.0 builds are not code-signed, so macOS and Windows warn before the
first start. [docs/install.md](docs/install.md#unsigned-builds) explains how to
open them: Open Anyway on macOS, More info and Run anyway in Windows
SmartScreen. Windows Smart App Control blocks unsigned apps and has no
exception for one app. The [code signing policy](#code-signing-policy) says
what is signed and by whom.

## Requirements

- **Windows:** Windows 10 or 11 on x64, with the Microsoft Edge WebView2
  runtime. The installers download WebView2 when it is missing.
- **macOS:** one universal app for Apple silicon and Intel Macs. It declares
  macOS 10.13 as its minimum; releases are tested on current macOS only.
- **Linux:** x86_64 with the glibc of Ubuntu 22.04 or newer, and WebKitGTK
  2.40 or newer with the 4.1 API. The AppImage also needs FUSE 2.
- **Agents:** each agent CLI is installed on the host where it runs. Tauminus
  starts it; it does not install it.

[docs/install.md](docs/install.md#system-requirements) has the details.

## Updates

Tauminus looks for a new version when it starts, at most once a day. It
installs nothing until you choose to. Open Settings, then Updates &
dependencies, to check, download and restart. Each update is checked against
the project's update signing key before it installs, whether or not the
installer itself is code-signed. To stop the check at start, run "Check for
updates at start: turn on or off" from the command palette.

## Building from source

You need Rust (the toolchain in `rust-toolchain.toml` installs itself), Node.js
24 or later, pnpm through `corepack enable`, and the platform libraries listed
in [CONTRIBUTING.md](CONTRIBUTING.md#prerequisites).

```sh
pnpm install
pnpm dev            # run the app with hot reload
pnpm build          # build the installers for this platform
cargo xtask ci      # every check CI runs
```

## Documentation

[docs/README.md](docs/README.md) indexes the documentation: the install guide,
the functional spec, the architecture, the decision records, the plan and the
roadmap. What comes next is in [docs/roadmap.md](docs/roadmap.md).

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io/),
certificate by [SignPath Foundation](https://signpath.org/).

- **What is signed.** The Windows installers (`.msi` and `-setup.exe`), and
  the app and the `tauminus-guard` host helper inside them. Each is built from
  this repository's source by the
  [release workflow](.github/workflows/release.yml) on GitHub-hosted runners,
  and SignPath checks that origin before it signs. The signing rules are in
  [.signpath](.signpath/artifact-configurations/) and
  [ADR 0033](docs/adr/0033-updates.md).
- **Status.** The release workflow gained SignPath signing after v0.1.0
  ([#915](https://github.com/KKloudTarus/tauminus/pull/915)), so the v0.1.0
  Windows installers are unsigned. A signed installer names SignPath
  Foundation as its publisher; check that it does. macOS builds are not
  signed yet, and Linux packages are not signed.
- **Committers and reviewers:** [nghiadaulau](https://github.com/nghiadaulau)
  and [pho-veteran](https://github.com/pho-veteran), the code owners. A change
  from anyone else is reviewed by one of them before it is merged.
- **Approvers:** [nghiadaulau](https://github.com/nghiadaulau) and
  [pho-veteran](https://github.com/pho-veteran) approve each signing request.
- **Privacy:** see [Privacy](#privacy).

## Privacy

Tauminus has no account, telemetry, analytics or crash reporting. It connects
to the hosts and services you set up, when you use them, and otherwise only as
follows.

- **Update check.** At start, at most once a day, it reads the latest
  release's `latest.json` from github.com, which serves it from GitHub's
  release download host. Turn this off with the command palette action "Check
  for updates at start: turn on or off". An update downloads, from github.com
  or download.kkloudtarus.net, only when you choose to install it.
- **Repository avatars.** For a project whose Git remote is on GitHub, it
  fetches the owner's avatar from github.com (served from
  avatars.githubusercontent.com), sending only the owner's name, and keeps it
  for 7 days. Turn this off with Settings, Appearance & preferences, Show
  repository avatars.
- **Agent CLI versions.** When you click Check dependencies for a host, it
  reads the latest version of Claude Code, Codex, OpenCode and Gemini CLI
  from registry.npmjs.org, from this device, sending only the four package
  names. It asks for all four on every check, whatever the host has.
- **Sync.** Once you choose a sync target, it syncs with that target on a
  schedule, end-to-end encrypted, and with nothing else.
- **Windows installers** download Microsoft's WebView2 runtime when the system
  lacks it.

Coding agents and command-line tools you start from Tauminus connect to their
own services under their own policies.

## Contributing

Bug reports, ideas and pull requests are welcome.
[CONTRIBUTING.md](CONTRIBUTING.md) covers the setup, the checks and the
workflow. Everyone taking part follows the
[code of conduct](CODE_OF_CONDUCT.md).

## Security

Report a vulnerability privately through a
[security advisory](https://github.com/KKloudTarus/tauminus/security/advisories/new).
[SECURITY.md](SECURITY.md) lists the supported versions and the scope.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
