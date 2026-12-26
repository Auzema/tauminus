# Changelog

All notable changes to Tauminus are recorded in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- A `claude`, `codex` or `opencode` typed into a local terminal shows in its
  row whether it works, waits for you or finished, with no setup and no hooks.
  The terminal now answers the OSC 7501 status query Claude Code asks when it
  starts. A report is applied over a hook's, a question before any work (a
  folder trust prompt) leaves no result, and **Send text** stays refused while
  a hook says the agent waits, until a later hook report or a later OSC 7501
  `working`. A terminal that goes on without the app keeps its status
  ([#1181](https://github.com/KKloudTarus/tauminus/issues/1181)).
- Terminals and agents go on when Tauminus quits, crashes or updates, on macOS
  and Linux ([ADR 0053](docs/adr/0053-session-holders.md)). They come back in
  their tabs with their screen, colours and scrollback, and with what was
  printed meanwhile. Quit names them and offers to end them.
  - On a saved host with the guard helper they also go on without a network. The
    host's page says why a terminal there is not kept.
  - **Updates & dependencies** moves running terminals to a new version of the
    helper without stopping what runs in them.
  - **History after a restart** sets how much scrollback a new terminal keeps.
  - On Windows a terminal still ends with the app
    ([#1143](https://github.com/KKloudTarus/tauminus/issues/1143)).

### Changed

- On Windows, local terminals run in Microsoft's console host from Windows
  Terminal 1.25 (`conpty.dll` and `OpenConsole.exe`, MIT), shipped with the
  app, instead of the one built into Windows. Tauminus no longer loads a
  `conpty.dll` found in the current folder or on `PATH`
  ([#1181](https://github.com/KKloudTarus/tauminus/issues/1181)).
- **New tab** hides missing agent CLIs. Choose **Agent CLI settings…** to see
  the full list or rescan the selected computer or host.

### Security

- YOLO starts the exact program you granted, such as Codex's native binary,
  instead of the npm launcher that finds it, and checks its contents right
  before it starts. On Windows nothing can swap it in between. Grants from
  earlier versions need a new review, and a tool started by a wrapper script,
  a version manager's shim or a mapped network drive is no longer offered YOLO
  ([#1144](https://github.com/KKloudTarus/tauminus/issues/1144)).

### Removed

- The tmux and Herdr integrations
  ([#1079](https://github.com/KKloudTarus/tauminus/issues/1079),
  [ADR 0052](docs/adr/0052-remove-tmux-and-herdr.md)).
  - Tauminus no longer finds, attaches to, creates or installs tmux or Herdr
    sessions. An SSH terminal or remote agent on a host without the guard helper
    now ends with its connection.
  - Agents can no longer create worktrees or start workers. Task worktrees you
    create stay.
  - Sessions already on your hosts keep running. Open a terminal on the host and
    run `tmux attach` to reach a tmux session.
  - A saved tab that showed such a session stays and opens a new terminal on
    that host.
  - The notice about dropped tmux settings, the tmux command completions and
    the Herdr project origin are gone
    ([#1159](https://github.com/KKloudTarus/tauminus/issues/1159)).

### Fixed

- **Transfers** says when a file's folder has not been published yet. A
  collapsed queue stays collapsed when you switch hosts or sections in
  **Host tools** ([#1158](https://github.com/KKloudTarus/tauminus/issues/1158)).
- Changing how a long **Agents** list is grouped no longer stutters
  ([#1028](https://github.com/KKloudTarus/tauminus/issues/1028)).
- Reloading the window no longer ends the terminals in it. Each tab shows its
  running session again, with its screen, title, folder and command blocks.
  The scrollback above the screen comes back only in a terminal that is kept.
- Tauminus now shows Aider, goose, Hermes Agent and Oh My Pi started by hand in
  a local terminal on Linux, and marks the tab of a Kiro CLI that asks you to
  sign in. Another program of the same name in `~/.local/bin` is not taken for
  one
  ([#1130](https://github.com/KKloudTarus/tauminus/issues/1130)).
- Tauminus now shows an agent CLI started from `pwsh` in a local terminal on
  Linux. An agent inside a `&` or `Start-Job` job of that shell is not shown
  ([#1152](https://github.com/KKloudTarus/tauminus/issues/1152)).
- On Windows, Tauminus now shows Codex installed by its own installer, and an
  agent CLI started from Nushell or through a launcher of the same name. An
  agent opened in a window of its own (`Start-Process`) no longer marks the
  pane it was started from
  ([#1154](https://github.com/KKloudTarus/tauminus/issues/1154)).
- Closing an SSH, Mosh or Telnet tab says that the connection ends and the
  remote process is unverified, instead of promising that the process ends.
  For a terminal that is kept on its host it says that the process ends
  ([#1159](https://github.com/KKloudTarus/tauminus/issues/1159)).
- Command-block copy waits for the clipboard write and reports a copy that
  failed, instead of announcing a copy that left older text on the clipboard
  ([#892](https://github.com/KKloudTarus/tauminus/pull/892)).
- A saved pane that cannot reopen says why, and no longer blames the network
  or offers a retry that cannot work
  ([#894](https://github.com/KKloudTarus/tauminus/pull/894)).
- Changes keeps per-file line counts when Git converts line endings
  (`core.autocrlf`) ([#901](https://github.com/KKloudTarus/tauminus/pull/901)).
- Host connection actions in Settings stay inside the pane at small window
  sizes ([#903](https://github.com/KKloudTarus/tauminus/pull/903)).
- Command-block hover actions fit inside the pane when the project path is
  long ([#904](https://github.com/KKloudTarus/tauminus/pull/904)).
- Supervised Codex on Windows explains when the profile path makes its socket
  path too long ([#905](https://github.com/KKloudTarus/tauminus/pull/905)).
- Git status, diff and file paging work on macOS, FreeBSD and BusyBox hosts.
  Launches from Windows network folders that cannot be listed work, and
  reviewed pushes to a `git://` remote no longer stall on Windows
  ([#909](https://github.com/KKloudTarus/tauminus/pull/909)).
- Saved workspaces restore the pane names set with Rename Pane
  ([#918](https://github.com/KKloudTarus/tauminus/pull/918)).
- The Broadcast paused badge stays readable beside the pane controls
  ([#936](https://github.com/KKloudTarus/tauminus/pull/936)).

## [0.1.0] - 2026-12-13

The first release of the rebuilt Tauminus: a terminal and coding-agent
workspace across your hosts, organised as Host, Project and Tab. Builds are not
code-signed; see [docs/install.md](docs/install.md#unsigned-builds).

### Added

- Workspace: a Host, Project and Tab tree with an icon rail, drag to reorder,
  tabs, split panes with maximise, named workspaces and restore on start.
- Command palette with a shortcut editor, and a Start screen with a launch
  choice.
- Phone layout with the same workspace at a small window width.
- Terminal: local shells, SSH, Telnet, serial and Mosh.
- Automatic shell integration for bash, zsh, fish and PowerShell: command
  blocks with exit status and run time, Ctrl+Up and Ctrl+Down (Cmd on macOS)
  to move between commands, a sticky command header, and copying a command or
  its output from the palette.
- Command and file suggestions, gated clipboard access, recordings, triggers
  and highlight rules.
- Add host step by step with connection checks and identity verification.
  Import from SSH config, PuTTY, MobaXterm, SecureCRT, CSV or a cloud.
- SSH keys, certificates, agents, FIDO2, ProxyJump, ProxyCommand and proxies.
  Sessions reconnect after network drops.
- Host tools: hosts, keys and vaults, tunnels, two-pane file transfers, scoped
  history and session logs.
- tmux and Herdr session discovery and reattachment.
- Agents: start supported coding agents, such as Codex, on this computer or a
  saved SSH host. Saved hosts run agents in supervised mode; full access is
  available on This computer only.
- One Agents list with each session's status evidence. Send paths, diff lines
  and files to an agent.
- Task worktrees from New tab or the palette, with a review loop.
- Project file tree and editor, Git changes, diff, stage and commit.
- Transfers between hosts, port forwarding and a web preview of forwarded
  ports.
- An encrypted vault on your device for secrets, encrypted history, and no
  account.
- Sync, end-to-end encrypted, through a folder, a git remote or S3-compatible
  storage.
- Production hosts are marked. The command guard is not in this release and
  returns with [#814](https://github.com/KKloudTarus/tauminus/issues/814).
- Signed updates that install in place when you ask. Installers and updates
  are served from download.kkloudtarus.net.

[Unreleased]: https://github.com/KKloudTarus/tauminus/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/KKloudTarus/tauminus/releases/tag/v0.1.0
