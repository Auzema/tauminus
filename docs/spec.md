# Tauminus functional spec

What Tauminus does: its features, behaviour and business rules. Visual design
lives in [design.md](design.md); this spec names only the few visual cues the
team review fixed (group colours in the Agents list, project names brighter
than host names, dimmed panes without focus). Implementation is in [architecture.md](architecture.md)
and the [ADRs](adr/), and the schedule in [roadmap.md](roadmap.md).

- Source snapshot: `Tauminus-Spec.md` in
  `pho-veteran/tauminus-design@afbc03508224df0de6c916a253622f32cae0165b`.
  The [import commit](https://github.com/KKloudTarus/tauminus/commit/edeb2459e63a408161a5a24991dc0d392b8ae4d5)
  records the owner and Haven decisions incorporated here.
- This copy applies the owner's decisions of 2026-11-30 and the later Haven
  review: the full agent-workspace scope ([ADR 0036](adr/0036-agent-workspace.md)),
  diffs as tabs, the mobile tabs Terminal, Agents, Hosts and More, and
  shortcuts that leave the shell's keys alone ([ADR 0040](adr/0040-shortcuts-leave-shell-keys.md)).
- Sections 0 to 25 keep the numbering of the team spec. Sections 26 to 31 add
  what the agent-workspace scope needs and the team spec does not yet cover.
- Where this spec and an ADR disagree, the ADR records the decision and this
  spec is corrected.
- Release 0.1.0 shipped on 2026-12-13. A passage marked "Deferred to #N" is
  out of that release and tracked by the named issue: #807 worker limits,
  #808 automations, #809 GitHub and Linear workflows, #810 relay, phone and
  several devices, #811 chat view, Design Mode and the emulator view, #814 the
  prod guard.

Contents:

- [0 Overview](#0-overview)
- [1 Object model](#1-object-model)
- [2 Status vocabulary](#2-status-vocabulary)
- [3 Launch](#3-launch-and-the-start-screen)
- [4 Hosts](#4-hosts)
- [5 Projects](#5-projects)
- [6 Session discovery](#6-session-discovery-tmux-and-herdr)
- [7 Workspace](#7-workspace-tabs-panes-navigation)
- [8 Terminal](#8-terminal)
- [9 Coding agents](#9-coding-agents-and-the-agents-list)
- [10 Lifecycle](#10-session-and-app-lifecycle)
- [11 Files](#11-files-and-the-light-editor)
- [12 Git and diff](#12-git-changes-and-diff)
- [13 Transfers](#13-file-transfer-sftp-and-the-queue)
- [14 Forwarding and preview](#14-port-forwarding-services-and-web-preview)
- [15 Snippets](#15-snippets-autocomplete-broadcast)
- [16 History](#16-history-logs-recording)
- [17 Activity](#17-activity-and-notifications)
- [18 Keys and vault](#18-keys-identities-vault-sync)
- [19 Teams](#19-collaboration-and-team-administration)
- [20 Import](#20-import-export-cloud-inventory)
- [21 Host tools](#21-host-tools)
- [22 Settings](#22-settings-and-updates)
- [23 Devices](#23-desktop-and-mobile)
- [24 Interaction](#24-interaction-and-accessibility)
- [25 Rules](#25-rules-that-apply-everywhere)
- [26 Worktrees](#26-worktrees-and-the-task-loop)
- [27 Agent safety](#27-agent-modes-and-safety)
- [28 Chat view](#28-chat-view)
- [29 Integrations](#29-forges-and-automations)
- [30 Cloud machines](#30-cloud-machines)
- [31 Hosted services](#31-hosted-and-self-hosted-services)

## 0 Overview

Tauminus is a terminal workspace for programming with AI coding agents across
many machines.

- **Desktop:** opens a shell on the machine in use (**This computer**) at once,
  with no account, SSH host or runtime to install. SSH hosts are added when
  needed.
- **Mobile:** a client for sessions that run on a computer or a remote host.
  A phone has no native shell.
- Hosts, projects, terminals, agents, files, Git changes, transfers, tunnels
  and services share one workspace and one set of data.

**Target users:** developers who run several coding agents (Claude Code,
Codex, OpenCode and others) on their own machine and on SSH hosts, and who need
to know which agent waits for them and get back to the right session.

**Three questions the user can always answer:** Which host and project am I
in? Which machine and session does this action touch? What is running, and
what is waiting for me?

| Group | Sections | Summary |
|---|---|---|
| Foundation | 1–2 | Host → Project → Tab → Pane, session identity, status sets. |
| Getting started | 3 | Launch straight into a restored workspace or a local terminal, the start screen on demand. |
| Connections | 4 | Host management, SSH protocols and authentication, Add host, environment preflight. |
| Working context | 5–7 | Projects, tmux and Herdr discovery, tabs and panes, sidebar, New tab, command palette. |
| Terminal and agents | 8–10 | Terminal, coding agents, the Agents list across hosts, session and app lifecycle. |
| Source code | 11–12, 26 | File browser, light editor, Git changes, diff review, worktrees and the task loop. |
| Data and network | 13–14 | SFTP, transfer queue, port forwarding, services and web preview. |
| Productivity | 15–17 | Snippets, autocomplete, broadcast, history, recording, notifications. |
| Security and teams | 18–20, 27 | Keys, identities, vault, sync, collaboration, import and export, cloud inventory, agent safety. |
| Configuration | 21–22 | Host tools, Settings, app updates and host dependencies. |
| Devices | 23 | Desktop and mobile. |
| Rules | 24–25 | Interaction, accessibility, and rules that hold everywhere. |
| Agent workspace | 26–31 | Worktrees, agent modes, chat view, forges and automations, cloud machines, hosted services. |

## 1 Object model

The structure is fixed: **Host → Project → Tab → Pane**.

| Object | Definition |
|---|---|
| **Host** | The local machine (**This computer**) or a remote one. Has connection settings, an identity, a default shell, runtimes and projects. |
| **Project** | A working directory on one host. Holds tabs and the context of files, Git and services. Has an **origin**: *Added manually*, *Discovered via Herdr*, or *Created from Assign session*. |
| **Tab** | A terminal, a coding agent, a web preview or a file diff, in exactly one project. |
| **Pane** | An area inside a tab, attached to its own session or process. |
| **Session** | A terminal or agent session on a host. Can outlive its tab and client when the runtime allows. Has a stable identity, a link to a project and its own connection state. |
| **Runtime** | How a session's processes are kept: *Plain terminal* (a shell or SSH directly), *tmux*, *Herdr Core*. A host can have several. |
| **Discovered session** | A tmux or Herdr session already on the host, seen before it is assigned to a project or opened as a tab. |
| **Worktree** | A Git worktree of a project, with its own branch and folder, used for one task (section 26). |
| **Identity** | Reusable sign-in data for many hosts. |
| **Vault** | A set of personal or team resources (hosts, identities, keys, snippets and more) with its own access rights and sync policy. |

Relationship rules:

- The same repository on two hosts is two separate projects.
- A project's origin and a session's runtime are separate attributes. A
  project can hold plain, tmux and Herdr tabs at once; a whole project is never
  labelled "tmux".
- A session's identity is host + runtime instance (an id for each install or
  start of a runtime on that host; a runtime that keeps its sessions across a
  restart keeps its instance) + the id the runtime gives the session.
  Renaming a session creates no copy; attaching again never reruns a task.
- When a host's runtime is reinstalled, or another runtime answers at the same
  place, the user is told, and old sessions are never merged with new ones.
- An agent CLI's own conversation reference (the id `claude --resume` or
  `codex resume` takes) is stored apart and used only to resume that
  conversation, never as a session's identity.
- Every action that runs a command, starts an agent, reads or writes a file or
  forwards a port has a definite target host and project.
- Changing context (another project, closing a dialog, collapsing the tree)
  never closes a session, stops an agent or cancels a transfer.

## 2 Status vocabulary

The sets below are independent. One never stands in for another. An agent
session always has two separate layers: **activity now** and **result of the
last turn** ([ADR 0037](adr/0037-agent-status-from-events.md)).

### 2.1 Activity now

| Status | Meaning | Never inferred from |
|---|---|---|
| Starting | Launch requested, readiness not confirmed. | |
| Working | The agent confirmed it is processing. | A process that is merely alive. |
| Needs input | The agent waits for the user, with its kind (*permission*, *question* or *sign-in*) when the source gives one. | A screen that does not clearly match an interaction request. |
| Idle | The session is alive and waits for a new task. | Silent output. |
| Cancelling… | A cancel was sent; confirmation is pending. | |
| Unknown | Not enough reliable data, for example only a process is seen. | |

- Idle does not allow input to be sent on its own: sending still needs the
  user. When unsure, the status is Unknown.
- Cancel shows Cancelling… while it waits, records the result Cancelled only
  on confirmation, and otherwise returns to the previous activity with the
  reason.
- A host with no status source still runs agents in a terminal when the CLI is
  available; the status shows Unknown.

### 2.2 Result of the last turn

| Result | Meaning |
|---|---|
| Completed | The last turn ended with evidence of success. The agent may still run. |
| Failed | A confirmed error, with its cause and a fitting action. |
| Cancelled | The user cancelled and the cancel was confirmed. |
| Interrupted | The agent stopped or died without anyone asking. |
| Unconfirmed | The turn ended with no evidence of its result. |

- No result means not known, never success.
- Closing a tab is not Completed, a lost connection is not Cancelled, and a
  lost connection is not Interrupted.
- Completed and Failed stay marked **unseen** until the user opens the
  session. Seen is counted per device: looking on the phone does not clear the
  mark on the desktop.

### 2.3 Status sources and trust

Sources, in order of precedence:

1. The agent CLI's hooks or official integration.
2. **OSC 7501**, the open Program Status Protocol that herdr-core reads:
   `idle`, `working`, `done`, `blocked`, `error`, with a `kind` of
   `permission`, `question` or `auth` where the program sends one.
   herdr-core 0.1.22 carries the kind: it stores and reports it on a `blocked`
   status (checked 2026-12-01, [ADR 0044](adr/0044-runtimes-and-herdr.md)).
   Which agent CLIs send it is checked per agent; without a kind from any
   source, Needs input shows no kind.
3. Screen rules per agent, matched against the end of the buffer (never the
   part the user scrolled to).
4. Only a known running process.

- A live hook beats screen rules. When the process exits, the hook loses its
  precedence.
- A report older than one already applied from the same source is ignored.
- Screen rules may set the activity, never a Completed result: a turn they see
  end is Unconfirmed. OSC 9, OSC 777 and BEL count only as weak evidence of
  Needs input.
- Each agent's rule set is versioned, can be updated, and can be overridden
  per host (22.2).
- **Explain status** in Session info shows the source in use, the rule that
  matched and the evidence, and the rule set's version.
- Each session records when its status last changed and when its current
  source last confirmed it. A repeat report updates the confirmation time.
  A status stays as its source reported it; a lost connection marks it stale.
- The same words and icons appear in the Agents list, tabs, panes and
  notifications; project rows carry no status (7.4). The Needs input count is
  one number everywhere.

### 2.4 Host status

A host has three independent axes ([ADR 0036](adr/0036-agent-workspace.md)).

| Axis | Values |
|---|---|
| Connection | Connecting; Connected; Reconnecting (with the attempt count and the time of the next try); Needs attention (with the reason); Unreachable (since when, and why); Disabled |
| Runtime on the host | Running (with its version); Not running; Needs update; Check failed |
| Freshness | Live, or Cached with the time last known |

- Connection **Needs attention** is an error the user must fix to connect:
  authentication, host key, an unsupported platform or missing permission.
  A passing fault is **Reconnecting**.
- A host that is Connected but cannot open a terminal shows the reason and
  keeps its connection state. The host row shows the blocking runtime issue
  alongside that state.
- **Disabled** is the user's choice. A host becomes Disabled only through
  **Disable host** in its menu and leaves that state only through **Enable
  host**. Disable host closes the active client link and cancels pending retries. A
  disabled host makes no connection and no retry. Its tabs and
  Agents rows stay as cached, with the time last known. Nothing makes a host
  Disabled by itself.
- A lost connection does not show that processes stopped. Connection rules are
  in 4.6.

### 2.5 Other sets

| Set | Values |
|---|---|
| Process | Live; Exited, with its cause (closed by the user, exited by itself, killed by a signal); Unverifiable |
| Transfer | Queued, Transferring, Paused, Completed, Failed, Cancelled |
| Tunnel | Saved (not running), Active, Error, Destination not responding |
| Host dependency | Not checked, Not installed, Installed (no newer version known), Up to date, Update available, Unsupported, Unconfirmed (an interrupted install needs a new check), Check failed |
| Sync | Syncing, Up to date, Offline, Error, Conflict |
| Git file | Modified, Added, Deleted, Renamed, Untracked, Conflicted; staged or unstaged |

- Only the host that holds a process can prove the process exited. If that
  cannot be checked, the process is not taken as exited.

## 3 Launch and the start screen

- The desktop knows the machine in use as **This computer**.
- **Launch opens work, never a menu.** With a saved workspace and **Restore
  last workspace** on (the default), the app restores it. Otherwise it opens a
  local terminal on This computer at once, with the default shell in the home
  folder. The start screen never appears at launch.
- **Startup choice** in Settings: **Restore last workspace** (the default) or
  **New local terminal**.
- **A restore that cannot fully happen** shows a banner at the top of the
  affected project's work area, never a blocking screen. For a project whose
  Herdr space no longer exists, the banner says so and offers to open the
  project with fresh terminals, reopen its tmux tabs if those sessions still
  exist, or remove it from recent. A tab whose folder is gone keeps its place
  with an error (10).
- **Start** is a screen the user opens from the app menu or the command palette
  ("Open start screen"). It has four ways in: **Open local terminal**,
  **Connect host**, **Open project**, **Restore session**.
  - Recent projects show their host and path. Recent agent sessions show
    their host, status and the time of the last update.
  - Choosing an item opens the exact context, or attaches the session if it
    still exists.
  - Start orients; it is not a dashboard of statistics.
- After the first local terminal, a hint offers to connect an SSH host, import
  hosts from `~/.ssh/config`, or open a project; it can be dismissed.
- "Restore session" is the name on Start. "Resume conversation" (9.1) is the
  separate action that resumes an agent's own conversation.

## 4 Hosts

### 4.1 Managing hosts

- Add, view, edit, rename, duplicate and delete hosts. A host keeps its name,
  address, port, user name, protocol, identity, tags and notes.
- **This computer** is pinned in the tree and set apart from SSH hosts. It has
  its own shells and projects and no reconnect action.
- Groups, nested groups, filtering by tag, and favourite hosts.
- A host inherits identity, connection settings, jump host and environment
  variables from its group and can override them. The inherited value and the
  host's own value are shown apart; moving a host to another group keeps its
  overrides.
- Test a connection. A host can be saved while it is offline.
- Deleting a host from the app deletes nothing on the machine. Before it, the
  app lists the host's open sessions, tabs, tunnels and transfers and asks
  whether to detach them (tmux and Herdr sessions keep running on the host),
  end them, or cancel. The host's tabs then close.

### 4.2 Protocols and authentication

- SSH: password, private key with or without a passphrase, OpenSSH user
  certificate, keyboard-interactive (one-time codes, 2FA).
- The system SSH agent and Pageant, FIDO2 security keys, and keys bound to
  hardware where the platform supports them.
- Jump host chains, ProxyJump, ProxyCommand, SOCKS5 and HTTP CONNECT proxies.
- Per host: agent forwarding, environment variables, working directory,
  shell, timeout, keepalive.
- Known hosts: the fingerprint is checked on first connect, stored, and
  compared on every later connect. A changed or revoked host key is
  **blocked**; the stored key and the key the server offers are both shown,
  and a trusted key is never replaced automatically.
- Mosh and Telnet where the environment allows, saying which precondition is
  missing otherwise.
- Serial is a device on This computer, not a host. **Open a serial port** in the
  command palette lists the attached ports and opens the choice in a tab of
  the **Home** project on This computer. It is never saved as a host. Its
  settings are device, baud rate, data bits, parity, stop bits and flow
  control, and the workspace keeps them to open the port again. When a port is
  unavailable or access is denied, the tab says which of the two it is and what
  to change.
- Disconnect; reconnect by hand or automatically by setting; cancel a
  reconnect.

### 4.3 Connection error classes

Network or DNS, timeout, authentication, host key, proxy or jump host, missing
permission, runtime needs an update, unsupported platform. Each class has its
own message and action.

- Authentication, host key, unsupported platform and missing connection
  permission are **Needs attention**: fast retries stop and the app waits
  for the user. An established connection can report a separate runtime
  issue, such as **Needs update**.
- Network or DNS, timeout, and proxy or jump host are passing faults:
  **Reconnecting**, with automatic retries.

### 4.4 Add host

- Two separate modes:
  - **Create connection:** **Quick connect** fills the form from
    `user@host[:port]` or an address (IPv6 in square brackets). Every parsed
    value is shown and can be edited. The full form has name, host name or IP,
    port, user name, authentication method and identity. **Advanced** holds
    jump host or proxy, keepalive, timeout and other SSH options. Core fields
    never sit in Advanced.
  - **Import from SSH config:** lists alias, address, port and IdentityFile;
    hosts already added are marked; several can be chosen.
- Two actions: **Save host** (saved, not connected, waiting for the
  environment check) and **Connect & check environment**.
- Validation shows at the field that is wrong, never as one generic toast.
- Steps: 1 Connection, 2 Verify identity, 3 Preflight, 4 Choose environment,
  5 Ready.
  - Progress is shown. Going back keeps the data, and so does a failure.
  - A wrong credential offers another identity and a retry.
  - A changed fingerprint shows the old and the new key before the user
    decides.
- **Ready** sums up the target, shell, runtime and agents found. A terminal
  opens only after verification and preflight. Ready never shows after a
  failed check.
- Cases to handle: success, host offline, wrong credentials, changed
  fingerprint, missing permission to install, install failed, retry.

### 4.5 Preflight and environment

- Checks OS, architecture, access rights and what connections and sessions
  need.
- **Shells:** finds the shells that really exist, their executables and the
  current login shell. The default shell is chosen among valid ones (bash,
  zsh, fish, pwsh, cmd or a custom one). Neither bash nor pwsh is assumed on a
  remote host. On This computer a terminal with no chosen shell starts the
  login shell on macOS and Linux (`$SHELL`, so the user's profile runs) and
  PowerShell on Windows (`pwsh` when installed, else Windows PowerShell, and
  `%ComSpec%` only when neither is found). The default is stored per host,
  applies to new terminals and never changes a running session.
- **Agent CLIs:** finds which are installed, their executables and versions,
  and whether they run for the connected account. *Installed* is told apart
  from *signed in and ready* where the CLI allows the check.
- **Runtimes:** finds tmux and Herdr, compatible versions and existing
  sessions. Choices: **Reuse installed**, **Install tmux**, **Install Herdr
  Core**, **Continue without persistence**. Before the user confirms, the
  choice says what survives a lost connection.
- An install runs only after the user's explicit action, with progress, a log
  and a version check afterwards. Missing permission and errors are reported,
  with retry, another runtime, or plain SSH as ways forward.
- Preflight and every background check never upgrade a runtime, change a
  host's configuration or end an existing session by themselves (25.7). The
  one change preflight makes is an agent hook entry in the agent's config,
  and only after the user's yes ([ADR 0037](adr/0037-agent-status-from-events.md)).
- Preflight can run again at any time. Results go into **one shared
  inventory** that the launcher, Settings and session capabilities all read.

### 4.6 Connecting and watching a host

- **An application heartbeat**, besides SSH keepalive, checks after a short
  silence (about 5 s) and treats the link as lost when no answer comes (about
  10 s). The first data must arrive in time (about 60 s), or the connect
  reports an error.
- **Automatic retry for passing faults:**
  - Starts fast (about 0.5 s) and grows to at most about 2 minutes.
  - A connection must stay up for a while (about 60 s) before the delay
    resets, so a flapping link does not cause a storm of retries.
  - A machine that just woke from sleep retries quickly.
  - **Reconnect** by hand skips the wait.
- **After an authentication failure, retries are very slow** (about 2, 5,
  then 10 minutes) so the server does not lock the account. The user can retry
  at once.
- **While disconnected:**
  - The workspace, tabs and last known agents stay, marked **Cached** with the
    time.
  - Input is locked in a pane that shows old data until the connection and a
    fresh screen are back.
  - Reconnecting never changes the host, tab or pane the user has selected.
- **A background connection never** answers a prompt, installs, updates,
  restarts or replaces a runtime. Replacing a running runtime always asks, and
  the default is **No**.
- **Compatibility by capability**, not by matching versions. A runtime that
  lacks an optional capability turns only that feature off, with the reason.
  A missing required capability shows **Needs update** on the runtime axis.
- **State sync:** after each connect, the full current state of the host is
  fetched before changes are followed. When events are lost, the full state is
  fetched again. A command that may already have changed the host is never
  sent again by itself.
- Host status tells whether a session survives the user logging out of the
  host, and whether it survives a reboot (Yes, No or Unknown).

## 5 Projects

- Add a project by its path on a host; the path is checked for existence and
  access.
- Name it, change its path, open recent projects, remove it from the
  workspace. Removing a project deletes no folder or repository.
- Finds the Git root and branch. A folder without Git still works, and the
  Inspector opens on **Files**.
- Origin: **Added manually**, **Discovered via Herdr**, or created from a path
  in **Assign session**. Finding a runtime or a single session never creates a
  project by itself.
- A host loads the Herdr projects that exist on that same host. A project can
  hold, at once, tabs loaded from Herdr, tabs opened fresh in Tauminus and tmux
  tabs opened in it.
- The project row shows a Herdr marker when the project comes from Herdr and a
  tmux marker when it holds at least one tmux tab; a project can show both.
- A project with no tab shows an empty state with its host and path, and
  **Open terminal** and **New tab**.
- A project keeps its path, tabs, panes, attached sessions and services. It
  runs several terminals and agents at once.
- Leaving a project and coming back keeps its tabs and the selected tab.
- A folder that moved, was deleted or lost its permissions is reported with
  the cause, and the user can choose the path again.
- A shell can open in any folder on the host, not only a repository.

## 6 Session discovery (tmux and Herdr)

### 6.1 Inventory

- Each host has an inventory: runtimes, versions, tmux and Herdr sessions, and
  the last scan.
- **Rescan** updates the inventory of a connected host. A failed scan shows
  its cause and offers a retry; it is never read as "no runtime".
- Each session records two working directories: the one it started in, and
  the current one of the foreground process when the OS reports it. Matching
  to a project uses the start directory or a mapping the user confirmed.

### 6.2 Matching a session to a project

1. Only within **the same host**. Never across hosts by project or repository
   name.
2. Paths are normalised for the host's OS: Windows accepts `/` and `\` and
   ignores case; Linux is case sensitive. `~` resolves to the host's home.
3. Paths are compared on **directory boundaries**, never as string prefixes
   (`/src/app` does not match `/src/app2`). The project with the **deepest**
   matching root wins.
4. A match is suggested only when **every** window of the session points to
   the same project.
5. The **Home** project takes no session by default.
6. A mapping the user confirmed is stored and respected across restarts. A
   later `cd` never moves the session to another project.

### 6.3 Unassigned sessions

- A session without a working directory, outside every project, or spread
  across several projects goes into an **Unassigned** group under its host,
  with the reason. This group holds sessions waiting to be assigned; it is not
  a fake project.
- **Assign session** shows each window and its working directory. The user
  picks a project on the same host, or creates one from a path found.

### 6.4 Session actions

- Create, attach, detach, rename and end sessions where the runtime allows.
  Attaching an identity that is already open selects its tab instead of opening
  another.
- A tmux session with one clear context attaches as a terminal tab with a tmux
  marker in that project, keeping its window and pane structure where the
  runtime allows. A session with more windows than fit gets a window switcher
  in the tab.
- **Session info:** host, project and its origin, runtime and version, session
  and window ids, attach state, each pane's working directory, what a
  disconnect does to it, and Explain status (2.3).
- A plain terminal records its real lifecycle (tied to its process or
  connection) and never implies persistence.
- Cases to handle: a project from Herdr, tmux matching a project, tmux
  unassigned or spanning several working directories, a plain terminal in a
  project, metadata that cannot be read.
- The user always knows where a project or session came from. An ambiguous
  session is never assigned wrongly and can still be attached by hand.

## 7 Workspace: tabs, panes, navigation

### 7.1 Tabs and panes

- Create, select, rename, reorder and close tabs; each tab belongs to exactly
  one host and project.
- One shared tab row; panes live inside a tab. Split horizontally or
  vertically, resize, move focus, maximise and restore, close one pane.
- Keep one 10 px perimeter around the workspace, 2 px interior corners and
  4 px resize gaps. Single and maximised panes retain the full outer radius.
  Terminal focus alone leaves the output clear. Reveal the pane controls on
  hover, when a control has keyboard focus and for coarse pointers.
- Reserve space for tab actions. Keep Close available for unpinned tabs and
  reveal More and secondary tmux marks on hover, keyboard focus, an open menu
  or a coarse pointer. Keep the production cue and accessible description.
  Host tags stay on the host row.
- The **Pane layout** button at the right of the tab strip opens the layout menu.
  Press `Ctrl+Shift+\` (`⌘\` on macOS) to split a single pane or cycle layouts.
  The menu offers **Single** (the focused pane alone, the others keep
  running), **Side by Side**, **Stacked**, **Grid** (2×2) and **Main and
  Side** (60% left). A layout that needs more panes is dimmed with its reason
  ("Needs N or more panes"). The menu also has **Split Right**, **Split Down**
  and **Equalize Sizes**. Every layout can be resized. In a tab of two or more
  panes, hovering a pane shows Maximize and Close in its corner. From the
  palette or shortcuts, **Move pane** left, right, up or down swaps the
  focused pane with its neighbour. No layout change ends a session.
- A plain local shell that runs an agent CLI typed at its prompt (`claude`,
  `codex`, …) shows that CLI's mark on its tab until the CLI exits. The app
  looks at what runs in front of the shell only after the user presses
  Enter, and then while something runs (Windows and Linux). A PowerShell tab
  shows the PowerShell mark.
- Maximise then restore keeps the split ratio, the selected tab, the content
  and the focus.
- Three separate actions: **close tab**, **detach session**, **end process**.
  For tmux and Herdr, closing a tab asks **Detach** or **End process**.
- Duplicate tab names are told apart the way terminals do ("pwsh", "pwsh (2)").
- A terminal pane shows what the shell or CLI prints. There is no pane title
  bar. The actions a pane header would hold (maximise, close pane, share,
  cancel the agent's task, connection state) live in the tab's menu, in the
  pane's corner, in shortcuts and in the status bar. The only additions are
  the command blocks of a shell pane and the find bar, below.
- **Command blocks.** A shell pane is a plain terminal: commands are typed
  at the shell's own prompt, and the app adds no input of its own. When the
  shell marks its prompts (OSC 133), each finished command and its output
  form a block: hovering it tints its rows and shows its folder, run time
  and a non-zero exit, with Copy command and Copy output, and Open output
  when the command's full output was kept (section 16). Ctrl+Up and
  Ctrl+Down (⌘↑, ⌘↓) scroll the previous or next command to the top and
  show its block until a key goes to the shell; past the last command the
  view returns to the end. While a command's output fills the view, a
  header at the top shows its command line, folder and run time, and a
  click scrolls back to it. The palette's Copy command and Copy command
  output take the chosen block, else the last, and say what they copied;
  Open command output takes the chosen block, else the last that kept it.
  Clearing the screen drops the blocks it erased. A shell without OSC 133
  has no blocks. Serial, runtime and agent panes have none.
- **Find in terminal.** Ctrl+Shift+F (⌘F) opens a small bar at the pane's
  top right, below the pane's badges; a selection on one line becomes the
  term when the bar opens or the terminal has the focus, and finding again
  from the bar keeps what was typed. It finds as you type, from the top of
  the view, across wrapped rows, and highlights every match on screen, the
  current one in its own colour. Enter and F3 go to the next match, Shift
  with them to the previous, round past the ends, scrolling a match into
  view, clear of the bar. Match case and Regular expression narrow it; an
  invalid expression says so, one that takes too long is stopped with
  "Pattern too slow", and "Find unavailable" says the search could not
  run. The search runs off the window's thread and waits for typing to
  pause. In this command searches only the chosen block, else the one at
  the top of the view, else the last, and the whole terminal again once
  that block is gone; a full-screen program's screen is searched whole.
  New output is found while the bar is open and the pane in sight, and a
  resize once its size settles, keeping the current match; a screen
  reader hears the count when the user changes the query or steps, not as
  output changes it. A pane hidden by a maximised one or under an open
  file does not search, and Find is not offered while a file covers the
  panes. Escape closes it and gives the terminal the focus; the term stays
  for the next time. In the bar's field, copy, paste and Clear scrollback
  keys act on the field, as in every text field.
- The tab menu starts with Close, Close Other Tabs, Close All Tabs and
  Close Tabs to the Left or Right. Bulk closes skip pinned tabs.
  **Copy Path/Reference…** offers working directory, host and path,
  session name and tab name. Split Right and Split Down create a pane
  in the chosen tab. The menu does not merge tabs. Maximize Pane (or Restore Panes) and Close Pane
  follow in the same group. Pin Tab or Unpin Tab, Rename Tab and Rename
  Pane form one group. Pinned tabs come first and have no Close button.
  **Session** offers Share Session Preview, Session Info, recording and
  Captured Lines. **Agent** groups cancellation and upload when applicable.
  Right or Enter opens a submenu. Back, Left or Escape returns focus to
  its trigger. Escape at the top level returns to the opener.
  A bulk close immediately closes tabs with nothing running. For the
  remaining tabs, one confirmation explains what ends or detaches.
- A project with no tab shows **Open terminal** and **New tab…** side by
  side, the same size.
  In a split, the panes without focus are slightly dimmed; no frame is drawn
  around the focused pane.
- The status bar names the machine (**Local shell** or the host), then the Git
  branch of the shown project (`⑂ main`) when it is a repository on This
  computer, else the project's name. The branch is read again when Git
  changes are refreshed.

### 7.2 New tab (the launcher)

- The 36 by 32 px launcher opens a quick menu. Desktop project launches
  identify the host and project through the menu and action hints. Keep the
  explicit location for task checkouts, standalone hosts and phone launches.
  Always show launch warnings when applicable.
- Groups: **Terminal** (the shells preflight found, the default marked),
  **Coding agents**, **Preview & settings**.
- An agent that is not installed is disabled, with the reason and a link to
  how to install it.
- Another shell can be chosen for the new session only. An agent starts in the
  project folder.
- Opening a preview again selects the project's existing preview tab.
- **Host settings** is a row of the **Preview & settings** group. It opens
  Settings on the **Terminal** group, scoped to the current host.
- New tab has no Open file and no Open diff.

### 7.3 Local terminal shortcut

**Ctrl+Shift+T** (Windows and Linux) or **⌘T** (macOS) opens a local terminal:
in a local project it uses the project folder; in an SSH project it uses the
Home project on This computer. A shell on the selected host opens from **New
tab**. By default, app shortcuts leave the keys a shell uses for editing alone;
a user can bind such a key, and Settings warns that the terminal will no longer
receive it ([ADR 0040](adr/0040-shortcuts-leave-shell-keys.md)).

The defaults for every app action are one table in ADR 0040, read from one
registry that feeds labels, key matching and the Settings editor. A few that a
user meets daily: split right **Ctrl+Shift+D** and split down **Ctrl+Shift+E**
(⌘D and ⌘⇧D), maximise pane **Ctrl+Shift+Enter**, close pane **Ctrl+Shift+X**,
close tab **Ctrl+Shift+W** (⌘W), save **Ctrl+S** or **⌘S** only while the editor
has focus, and Settings **⌘,** on macOS. Windows and Linux leave Settings
unassigned by default. Open it from the sidebar or command palette. `Ctrl+Shift+\` (`⌘\` on macOS) splits
one pane or cycles through layouts. [ADR 0040](adr/0040-shortcuts-leave-shell-keys.md)
Interrupt, clear screen and reverse search go to the terminal and cannot be
rebound.

### 7.4 Sidebar and Inspector (desktop)

- A tree **Hosts → Projects → Tabs**. The hosts form one flat list with **This
  computer** first and no group headings. Projects indent under their host and
  tabs under their project, each level under a faint guide line. Groups stay in
  the data model for inherited settings (4.1) and are edited in Host tools; the
  sidebar does not show them.
- A project's tab list starts collapsed. An arrow before the project name,
  shown on hover and on keyboard focus (always on a touch screen), opens and
  closes it, and only the arrow does. Clicking a project selects it. Clicking
  a host row opens or closes its projects.
- A host row shows its operating system mark, its name, a **prod** tag when it
  has one, and its status at the right edge. The add-project and more buttons
  follow the status on hover and on keyboard focus (always on a touch screen).
- **Reorder:** hosts and projects move by drag and drop, or with Alt+Up and
  Alt+Down on the focused row. This computer always stays first and cannot be
  moved. A project moves only among the projects of its own host. The order
  is saved in the host and project documents and syncs with them.
- Host and project names use the regular weight; project names turn bright
  when selected. Project rows show no agent status and no tab count. A host
  row shows its connection state and any runtime issue that blocks
  terminals.
- Each host row shows its tag after the name, in mono text. Without a tag of
  its own, a production host shows `prod` in the neutral colour and other
  hosts show none. A host sets the tag's text (at most 12 letters, digits,
  dots, dashes or underscores; empty removes it) and one of six colours
  (neutral, red, amber, green, blue, purple) in Settings → Connections &
  hosts, with the host in Scope, or from **Edit Tag…** in the host menu,
  which opens that page. Reset returns to the default. The `prod` tag and the
  production marks are a visual cue only and change no behaviour of the host.
  The prod guard is deferred to [#814](https://github.com/KKloudTarus/tauminus/issues/814).
- Hosts other than the one holding the selected project are shown at 65%
  opacity and return to full on hover or focus. A project's chevron shows
  only on the hovered or focused row. A failed read under a host (sessions
  could not be listed) is one line: a small icon, the cause in a dim colour,
  and a text **Retry** button; the full message is in the tooltip.
- The **Hosts** and **Agents** regions each start with a small heading that
  shows the count and opens or closes the region; collapsing a region hides
  its list and closes nothing. Host search opens from **Search hosts** in the
  Hosts heading's More menu and closes with Escape on an empty field; while it is closed, the
  tree's current row holds the keyboard.
- The bottom of the sidebar holds Host tools, Settings and Add host.
- A collapsible **Agents** region below Hosts (9.2), and a contextual
  **Inspector** with **Files**, **Changes** and **Ports**.
- On macOS the window controls are the traffic lights at the title bar's left
  edge; elsewhere they sit at its right. The app picks the layout from the
  device it runs on.
- The sidebar takes two forms, the **full tree** or an **icon rail**, and never
  disappears. Dragging it below a threshold switches to the rail; the toggle
  shortcut (`Ctrl+Shift+H`, `⌘⇧H` on macOS) switches between the two forms.
- The rail: frequent hosts (tooltip with name and state), Agents (badge
  with the Needs input count), Host tools, Settings, Add host; search stays
  in the window header. Each button shows its name under the icon. The
  header's sidebar button is the only control that expands it.
  Choosing a host on the rail opens a flyout with its projects and tabs.
- Separate actions: collapse one host, collapse one project, collapse the
  sidebar. **Collapse all**, **Expand all**, **Reveal active tab**.
  Collapsing the tree never closes or detaches a session.
- Going to a tab from the palette opens the branch that holds it. Going to a
  session from Agents switches to it without expanding its project in the tree
  (9.2).

### 7.5 Saving the layout

- Saved per device: sidebar width, Inspector width, open branches. Saved per
  tab: pane split ratios.
- **Reset layout** returns sizes to their defaults and keeps the tabs.
- Save, name and restore workspaces (hosts and projects, tabs and panes, how
  each was launched). Restoring attaches sessions that still exist first and
  never starts another agent.
- Desktop sizes are never synced to mobile.

### 7.6 Command palette

- Opens with **Ctrl+Shift+P** (Windows and Linux) or **⌘⇧P** (macOS), as in the
  table of ADR 0040. Finds
  hosts, projects, tabs, agents, actions and settings. With an empty query it
  starts with recent items.
- Groups with headings: **Recent**, **Navigate**, **Terminal & agents**,
  **Project & sessions**, **Host tools**, **Settings**. While typing, results
  are ranked by relevance and keep their group label. Each command answers to
  the words a user would type ("add host", "new host", "connect", "ssh").
- Each row: the action's name, the host or path apart from the name, and the
  shortcut for the platform.
- A command that is unavailable gives its reason and never pretends to run. An
  empty result suggests something concrete.
- Keyboard: Up, Down, Enter, Escape. A terminal or agent opens fully by
  keyboard. The palette stays at a fixed place while results change.

## 8 Terminal

- Runs local and remote shells, CLIs, TUIs, foreground and background
  processes.
- Command input, control keys, interrupt and EOF, resize (the terminal
  viewport follows the pane).
- Unicode, IME input including Vietnamese, and other character encodings when
  a host needs them.
- Select, copy and paste, search the output, scrollback, clear the screen,
  open links.
- Clipboard access follows permissions and settings. By default no session may
  write to the system clipboard (OSC 52) or read from it; the user allows it
  per host or per session.
- Font, size, colour scheme, cursor and shortcuts.
- Ctrl+plus (also Ctrl+=) and Ctrl+minus (Cmd on macOS), or Ctrl+wheel over
  a terminal, change application zoom by ten percentage points. Ctrl+0
  (Cmd+0 on macOS) resets it to 100%. Zoom scales the whole window on this
  device from 50% to 200%. Interface and terminal font sizes stay independent.
- The terminal scrollbar is the app's thin scrollbar, not xterm's grey track.
- Shell integration where supported: working directory, command boundaries,
  completion time, exit code. A local bash, zsh, fish or PowerShell starts
  with the app's integration script while Shell integration is on (ADR 0047);
  the script reads the user's own startup files first. Other shells and SSH
  hosts mark prompts only if the user sets that up.
- New output, errors and interaction requests are marked.
- Pasting several lines, or sending input to another session, always shows the
  target. On a production host a multi-line paste asks first (deferred to
  #814).

## 9 Coding agents and the Agents list

### 9.1 Running agents

- Claude Code, Codex, OpenCode, Gemini CLI and other agent CLIs found on, or
  configured for, a host.
- The executable and its arguments are stored and checked again when they are
  not found or fail to start.
- Several sessions of one agent, and several kinds of agent, in one project.
  Sessions are never merged.
- Prompts, answers, confirmations and interrupts go straight into the agent's
  terminal. An answer updates the session and the Needs input count.
- Sign-in, model and execution rights follow what each CLI offers; agents are
  never assumed to be alike. Each agent has a capability matrix (launch,
  status source, structured mode, resume, pre-tool hook); a missing capability
  shows as unavailable, never as faked.
- Paths, snippets and diffs can be sent to an agent when the user chooses and
  the CLI supports it. Files and images can be uploaded to the host so the
  agent gets their path; the location and result are reported.
  **Send path** from the tree or editor, **Paste path** after an upload, and
  **Send notes** insert text without Enter only when Tauminus can verify that
  the receiving agent pane has enabled bracketed paste. On tmux 3.2 through
  3.6, each fresh control-mode attachment or screen capture requires Tauminus
  to observe that pane enable the mode in live output. On tmux 3.7 and later,
  control mode can also report an already-enabled mode. An ordinary tmux
  attachment cannot verify the pane's mode. If the mode is unknown or off,
  these actions write zero bytes. A completed upload stays available at the
  reported location, and **Copy path** copies that location. Unsent multiline
  diff notes stay saved. See [ADR 0044](adr/0044-runtimes-and-herdr.md).
- **Attach terminal** and **resume conversation** are separate actions.
- When the terminal session is gone but the agent's own reference remains,
  **Resume conversation** is offered (for example `claude --resume <id>`). It
  runs only when the user clicks. A broken reference opens a plain shell and
  says why.
- No automatic input (snippet, broadcast, a prompt from another device, a
  startup command) goes into an agent in **Needs input** without a separate
  confirmation for that session, so a permission request is never answered by
  accident ([ADR 0038](adr/0038-agents-on-guarded-hosts.md)).
- Check the target and its current status at the point of sending. Skip an
  agent whose status is Unknown or cached and report the reason.

### 9.2 The Agents list

- Gathers attached and detached agent sessions on **every host the user has
  access to**, not only the selected project.
- Groups, in this order. A session sits in the first group it matches:
  1. **Need attention:** activity Needs input, or a last result of Failed or
     Interrupted.
  2. **In progress:** activity Starting, Working or Cancelling….
  3. **Completed:** activity Idle with a last result of Completed or
     Cancelled.
  4. **Idle:** activity Idle with no result or an Unconfirmed one.
  5. **Unknown:** activity Unknown. It is never shown under Idle.

  Empty groups are hidden. Colour tells the groups apart on their headings:
  the attention colour, the accent, aqua for Completed, grey for Idle and
  violet for Unknown. On desktop the Agents header can regroup by host.
  This preserves session identities, unseen results and each status colour.
  The first match also applies during a device-local cancel request. An
  outstanding Needs input, Failed or Interrupted match stays under Need
  attention with the Cancelling… label until fresh evidence or timeout.
  This refines the placement described in ADR 0037. The device-local
  request, timeout, evidence and result rules are unchanged.
- Each row: the agent, the session or task name, the project on its host, and
  the time of the last update. Rows repeat no status word the heading already
  gives; a row's status icon names its exact status (Needs input, Failed or
  Interrupted; Starting, Working or Cancelling…; Completed or Cancelled; no
  result or Unconfirmed) to screen readers and in its tooltip, and on touch screens the word shows beside the icon. A
  result not seen yet carries an **unseen** mark, and Needs input names its
  kind, when the source gives one, the same way: in the icon's name and
  tooltip, and as a word on touch screens.
- A desktop row shows the title and time above the project and status.
  Its accessible name and tooltip identify the agent and host. Stronger
  title weight and accessible text identify unseen results. Its menu button shows
  over the row's end on hover or keyboard focus, and always on a touch screen.
  A group heading shows its row count at the heading's end.
- No filter bar and no search field in the Agents region; the command palette
  finds sessions by name, agent, host or project.
- Within a group, unseen results come first, then the rest by start time,
  oldest first. The order stays stable and never jumps with each line of
  output.
- Several sessions of one agent are several rows.
- Clicking a row switches to that session: it focuses the existing pane or
  attaches the detached session, keeping its identity, and never starts a new
  agent. It does not expand the project in the Hosts tree, and the row is not
  highlighted.
- A host that lost its connection keeps its rows, with the last known result
  marked stale. Connection errors show apart and never replace the work
  status.
- The list never claims to show every AI process without discovery data; a
  host that cannot report says what is tracked there.
- A session looks the same everywhere. Going to a session never duplicates a
  process. A lost connection never makes a session disappear or look finished.

## 10 Session and app lifecycle

- tmux and Herdr sessions keep running on the host when the client detaches or
  loses its connection. A local shell and a plain SSH session live as long as
  their process or connection.
- After reconnecting, verify the stored runtime instance and session ID
  before attaching. If either differs, or the session is gone, keep the old
  tab and offer an explicit action to open a new session. If verification
  fails, keep the cached tab and show the error so the user can retry.
- A session can continue from another device, as rights and the runtime's
  multi-client support allow. Restoring a layout is separate from checking,
  attaching or starting processes. Deferred to #810.
- **One user, several devices on one session** (deferred to #810):
  - One device **controls** (sends input, sets the size); the others **watch**
    until control moves.
  - A watching device takes control by choosing **Take control**. Once control
    transfers, the runtime accepts input and resize only from the new holder.
  - Moving focus on one device never changes another device's view.
  - Controller and watcher roles for tmux belong to the daemon and relay
    work of #810 (10-R3 to 10-R6). Until then a tmux session attached from
    two devices has two ordinary tmux clients and accepts input from both
    ([ADR 0044](adr/0044-runtimes-and-herdr.md)).

Survival by runtime (the expected defaults; Session info shows what the
runtime reports):

| Event | Plain local terminal | Plain SSH | tmux | Herdr |
|---|---|---|---|---|
| Detach or close the client | Not applicable (closing ends it) | Not applicable | Keeps running | Keeps running |
| Network lost | Unaffected | Connection lost; remote process unverified | Keeps running | Keeps running |
| Quit the app | Process lost | Connection closed; remote process unverified | Keeps running | Keeps running |
| Runtime update | Not applicable | Not applicable | Survives unless the tmux server restarts | Survives if the runtime hands sessions over |
| Runtime restart | Not applicable | Not applicable | Lost | Depends on the runtime, announced first |
| Host reboot | Process lost | Process lost | Lost | Lost; a new shell can open in the old folder |

- Every "lost" case keeps the layout, tabs and metadata. The tab shows that
  the connection or session was lost and why, and offers a new session or
  **Resume conversation** when a reference exists. The process is shown as
  Unverifiable until its host confirms what happened.
- The exception is a plain local terminal restored after a quit. The table
  says its process always ends there, so the tab opens a new shell in the
  same folder and shows no notice.
- A tab whose folder no longer exists when restored stays in place with an
  error; it never moves to the home folder by itself.
- **Agent sleep** (optional, off by default): stops an agent session that
  finished and saw no interaction for a time the user sets, when the agent can
  be resumed. Opening the tab again resumes the conversation. Never applied to
  a session on screen, in Needs input, or controlled from another device.
  The setting offers Off, 15 minutes, 30 minutes and 1 hour on this device.
  It stops plain agents only, whose process belongs to this device; tmux and
  Herdr agents keep running on their host.
- **The three window buttons mean different things:**
  - **Minimize** goes to the taskbar (or the tray, by setting).
  - **Close** goes to the tray by default; it can be set to quit with a
    confirmation.
  - **Quit** exits for good, as its own action.
- In the tray, connections, agents, transfers and forwarding keep running.
  Restoring the window keeps tabs and panes.
- **One app at a time:** launching Tauminus while it runs, from a shortcut or
  another build that shares its data, opens nothing new. The running window
  comes forward, out of the tray or the taskbar, and the second launch exits
  before it touches the workspace file. A launch from another desktop session
  of the same account, which cannot reach that window, finds the data folder
  locked. It opens no window, says Tauminus is open in another session, and
  exits.
- **Quit** lists what it affects: local terminals and agents, forwarding,
  transfers, plain SSH sessions. Hosts with tmux or Herdr are listed as keeping
  their sessions only when connected and confirmed; a host that is offline is
  shown as last seen, with its state unknown. On the next launch, live tmux
  and Herdr sessions attach again, a disconnected host shows its last known
  state, local shells start new processes, and local agents must be started
  again by the user. Whether a session survives a host reboot depends on the
  runtime and its configuration.

## 11 Files and the light editor

- Browse local and remote folders, open by path, refresh.
- While a shell of the project has focus, the tree starts at the folder that
  shell is in and moves with each `cd` inside the project. **Project root**
  shows the whole project again and holds for that project until the focused
  shell's folder changes, by a `cd` or by focusing a shell of the project in
  another folder. When that shell is in a folder outside the project, the
  tree shows that folder read-only (ADR 0041): it lists, reads and opens
  links inside it, but nothing there is written and Git does not run;
  **Project root** goes back to the project.
- **Collapse all** closes every folder down to the project root row.
  **Expand all folders** in the desktop project menu or the folded phone
  toolbar opens real directories breadth first. Respect hidden-file settings
  and active filter results. Skip symlinks and leave failed folders for Retry.
  After 200 folder attempts, offer **Continue expanding** if more remain.
  Saved expansion limits still apply.
- Files, folders, symlinks and entries without permission are told apart.
- Search and filter by name, show or hide hidden files, copy the relative or
  absolute path, **Reveal in tree**.
- Create, rename, move and copy, with name conflicts handled. The file tree
  offers no Delete; files are deleted from a terminal.
- On a project of a saved host, a row's menu also offers **Download** (a
  file, to the download folder through the transfer queue; a folder
  downloads from Host tools, SFTP), **Open in terminal** (the file in a
  pager on that host) and **Open in SFTP**.
- Metadata: size, modification time, permissions and owner where the source
  provides them.
- The tree lists folders first, then files, each in alphabetical order.
  A single click on a folder expands it and on a file opens it;
  chevrons on folders only; indentation with faint guides; a path at the top
  of the tree for its root, or for the shell's folder while the tree follows
  it. Keyboard: Up and Down move, Right expands or
  enters, Left collapses or goes to the parent, Enter opens. Names take the colour of
  their Git state (modified, added, deleted, renamed, unversioned,
  conflicted), and the row's name says the state; a folder takes the colour
  of the changes below it and says how many there are. What Git ignores
  (`git check-ignore`, asked once per listed folder) is dimmed with its icon
  faded, says "Ignored", and dims everything below it. The file open in the
  editor is marked, files open in diff tabs show brighter, and **Locate
  opened file** reveals and selects the open file. With **Open files with**
  set to **Double click**, a single click only selects a file and a double
  click opens it; folders open on one click either way.
- Open branches are kept per project. Loading, permission errors, empty
  folders and retry each have their own state.
- Previews for text, code and images; metadata for formats that cannot be
  shown. A file too large or binary shows its information or can be
  downloaded.
- Editor: syntax highlighting per language, line numbers, find and replace,
  undo and redo, save, save as; it knows the encoding, the line endings,
  read-only files and unsaved changes ([ADR 0041](adr/0041-editor.md)). Enter
  keeps the indent and adds a level after an opener. A status bar shows the
  language, line and column, indent, encoding and line endings.
- Auto save writes shortly after typing stops, and can be turned off. The
  backend checks eligibility before starting the save and again before
  replacing the destination. Failed saves require manual save. A host tagged
  `prod` saves as any other host; the save rules for guarded and production
  hosts are deferred to #814
  ([ADR 0041 amendment](adr/0041-editor.md#amendment-manual-save-on-production-hosts-is-deferred-to-814)).
  A read-only file can only be saved to a new writable path. If eligibility cannot be verified, the
  edits stay unsaved. The state reads Saved with the time, Saving, Unsaved,
  or Not saved.
- Files up to 10 MB open for editing, up to 100 MB read-only; larger or binary
  files show, centred, an icon, the name, the kind (such as "Gzip archive")
  and size, why there is no preview, and **Open in terminal** and **Copy
  path**; a remote host adds **Download**. A failed save shows a two-line
  banner, "Couldn't save *name*" and then its cause, with **Retry** and
  **Save as…**.
- Before replacing a file, check for external changes against its last
  confirmed saved version or, if it has not been saved yet, the opened version.
  On a conflict, keep the edits and offer Reload, Compare or Overwrite.
- If the transport cannot replace the existing file without deleting it
  first, keep the original and the unsaved edits and offer **Save as** to a
  new path.
- A remote save that fails keeps the edited content. Success is reported only
  once the host confirms it.
- An open file covers the project's work area and shows as a **file tab**
  after the project's terminal tabs, one tab per file. A file opened from the
  tree with a single click is the **preview** tab. Its name is in italics, and
  the next single click on another file reuses it. A double click or Enter
  on a file row keeps its tab. Editing or saving the file, or double-clicking
  its tab, also keeps it. Picking a terminal tab sends the file behind it, and
  picking a file tab brings that file back; each project keeps which of them
  was in front. One file is open in the editor at a time: picking another
  file tab opens that file, asking first when the open one has unsaved
  content. Closing a file tab, or the editor, returns to the session the user
  was in. Unsaved content asks first. Changing view never loses edits.

### 11.1 Markdown view and wrapping

- Markdown files open in Split view: source on the left, rendered preview on
  the right. A segmented control in the editor header switches between
  Source, Split and Preview; the choice is remembered per file kind on this
  device.
- In Split view the panes scroll together, both ways, by source line: each
  preview block knows the line it starts on, and the pane the user is in
  leads.
- Long lines do not soft wrap by default (`files.wrap`, default off). Alt+Z
  or the Word wrap button toggles wrapping for every open document until the
  setting changes. That choice is held in memory only, so a restart also
  ends it.
- Split view soft wraps the source even with `files.wrap` off, unless Alt+Z
  or the Word wrap button turned wrap off since the setting last changed.
- The header shows the save state as quiet text ("Saved HH:MM", "Unsaved"
  with a dot, "Not saved", "Read-only"). Save is a filled button only while
  there are unsaved changes.

## 12 Git changes and diff

- Finds the repository and branch. Git state is kept apart from session and
  agent state. Files heads its tree with the project folder as the first row
  (its name, then its path dimmed), not a breadcrumb.
  Desktop shows **Changes** only after Git verifies a repository, including
  clean repositories. Tabs, keyboard navigation, project actions and restored
  requests use the same check. A confirmed plain folder returns Changes to
  Files. A failed check offers retry and retains the same project's last
  verified context and drafts. Ignore replies for a previous project.
  Phone navigation keeps its Changes screen and explains missing repositories.
  Place the commit message above the changed files.
- Lists changed files once each in **Merge Conflicts**, **Changes** and
  **Unversioned Files** (closed at first), optionally grouped by directory,
  with names coloured by state. A toolbar offers Refresh, Roll back, Show
  diff, one Expand all / Collapse all button and Group by directory; the
  branch shows on the right with ↑N when commits are not pushed. A click
  selects a row, a double click or Enter shows its diff, and a row's menu
  offers Show diff, Reveal in tree and Roll back. Refreshes when the user or
  an agent changes a file.
- Diff per file and per hunk: additions and deletions, line numbers, syntax
  highlighting, unified and side by side, a layout that adapts when narrow.
  Shows the current and the original version. Binary and very large files are
  handled apart.
- Move between files, open a file to edit it, copy part of a diff, send
  context to an agent.
- Line notes on a diff are sent together, in one go, to an agent chosen in the
  same project. Notes are kept across view changes until they are sent or
  deleted.
- Viewing a diff never changes the repository. A tri-state box includes a
  file, a folder or a list in the next commit. The boxes start from Git's
  index: when nothing is staged every tracked change is included and
  unversioned files are not; otherwise they mirror the index, a partly
  staged file showing as mixed. Ticking never changes the index; Commit
  stages and unstages only the files whose box was changed, then commits. A
  commit needs at least one included file and a message; conflicted files
  cannot be included.
- **Amend** replaces the last commit with what is staged and a new message,
  starting from the last commit's message when none is typed; it keeps that
  commit's author. It is offered only while that commit is not yet on the
  branch's upstream:
  amending a pushed commit needs a force push, which is left to a terminal.
- **Push** sends the branch's commits to its configured upstream after a review
  that says where they go; it is never forced, and a branch that is behind, has
  no upstream or is detached says why it cannot push. **Commit and Push** asks
  the same review once, then does both. A clean working tree with unpushed
  commits offers the push in its place.
- **Roll back** returns tracked files to their version in HEAD, after a
  question that names the files and keeps Cancel first, since their local
  changes are lost. Unversioned, newly added, renamed and conflicted files have
  no simple HEAD version to return to and say so. It applies to the selected
  file, or to the modified and deleted files of the selected list or folder.
- Merge and conflict resolution are separate actions with a review.
- A diff opens as a **new tab** in its project, one tab per file; opening the
  same file's diff again focuses that tab. The tab the user was on stays as it
  was, and closing the diff tab returns to it.

## 13 File transfer (SFTP) and the queue

### 13.1 Transfers

- SFTP on its own, or reusing a host already signed in.
- Source and destination are local or remote, host to host included. On the
  desktop both sides sit side by side; on narrow screens the steps are choose
  the source (and the files), choose the destination, send.
- Upload and download files, folders and many items, by drag and drop or by
  picking files on the device.
- Browse folders, type a path, go up, refresh, create the destination folder.
- Name conflicts: **Replace**, **Skip**, **Keep both**, per file or for the
  whole group; undecided items keep waiting.
- View and change permissions where the account allows; report missing
  permission, a full disk and a missing destination. Metadata is kept when
  both ends support it.
- Zmodem and trzsz through the terminal when compatible.
- A transfer keeps going when the user switches terminal or project or closes
  Host tools.

### 13.2 The transfer queue

- Each item: name, source, destination, size, progress, result; speed and time
  left when there is enough data.
- Cancel one item or a group. Pause and resume where the protocol allows;
  otherwise the item says it must transfer again.
- Retry, see the cause of a failure, change how name conflicts are handled.
- A lost connection never marks an item complete.
- Collapsed by default, still showing the total, progress and errors. Adding a
  job never opens the queue. Opening or collapsing it never stops a task. The
  status bar shows running work and opens the queue.
- Clearing the history never deletes transferred files.

## 14 Port forwarding, services and web preview

### 14.1 Tunnels

- Create, view, edit, name, duplicate, delete and save rules.
- Three kinds: **Local** (a listener on the client to a service the SSH host
  can reach), **Remote** (a listener on the host to a target on the client
  side), **Dynamic** (a SOCKS endpoint).
- Settings: host, bind address, listen port, destination host and port, the
  related project.
- Start and stop each rule; optionally start on connect and come back after a
  reconnect.
- Checks for invalid or busy ports, missing permission to bind and a refusal
  from the server. A busy port names the process that holds it when known,
  suggests a free port, and lets the user type another.
- Changing a running tunnel needs an explicit **Apply** or **Restart**.
- A tunnel never binds every interface when the user only needs access on this
  device.
- A local forward belongs to the client that runs it; another device needs its
  own listener.
- A saved rule, a running tunnel, and whether the target service answers are
  three separate facts ("Tunnel running, service not responding on
  dev-box:3000").

### 14.2 Services and preview

- Declare a project's services and ports; detect them where the environment
  allows. Link a service to a tunnel; choose another port on a conflict.
- Scan the ports listening on the host and suggest a forward in one action.
  A suggestion never creates a tunnel by itself.
- Open a preview from a URL or a service as a tab of the project. Reload,
  navigate, copy the address, open in the external browser.
- DNS errors, TLS errors, a tunnel that is not running and a service that does
  not respond are told apart.
- Closing a preview never stops the dev server, an agent or a tunnel.
- Endpoints are per device: the desktop's localhost is not the phone's.

### 14.3 In-app browser and Design Mode

- The preview runs in an isolated view with no access to the app: no app
  commands, its own cookie store, nothing it can call in the desktop.
- Remote dev servers load through Tauminus forwards. The forward checks that
  each request's Host header names the preview's address, so a page cannot
  rebind a name to reach other services.
- **Design Mode:** pick an element on the page and send its selector, HTML and
  computed styles to an agent in the same project. The payload is shown before
  sending, with scripts, comments and hidden nodes removed and a size cap, and
  is labelled to the agent as untrusted page content. Deferred to #811.
- A mobile emulator view shows an Android emulator, or iOS Simulator on macOS,
  running on the user's machine. Deferred to #811.
- Rich previews of images, PDF and Markdown open in the work area.

## 15 Snippets, autocomplete, broadcast

- Snippets: create, edit, delete, search, group in folders; content,
  description and input variables, all of which must be filled before a run.
- Paste a snippet into the input to edit it, or run it by an explicit action.
  Run on one or many sessions, with results kept apart per target.
- A startup snippet is not run again on each reconnect unless asked. Snippets
  are shared through a vault according to its rights.
- Autocomplete per shell and host from commands, arguments, history, snippets
  and literal file and directory names. At a marked prompt reporting its working
  directory inside a local or saved SSH project, the completion shortcut lists
  matching paths. The shell keeps Tab while the list is closed. Shell integration
  can be turned off. [ADR 0023](adr/0023-command-completion.md)
- On bash and sh, a suggestion from the host's history shows in dim text after
  the cursor; Right or End accepts it, Ctrl+Right one word. Shells with their
  own suggestions (fish, zsh, PowerShell) get none from Tauminus, and Tab, Up,
  Down and Ctrl+R stay the shell's ([ADR 0023](adr/0023-command-completion.md)).
  Only the source pane shows the preview. Accepting it inserts text without
  Enter and follows the same target rules as typed broadcast input.
- Credential suggestions appear only at a matching prompt and need the user to
  pick one. Secrets are never written to output or history.
- Broadcast runs only when it is turned on and has an explicit list of
  receiving sessions: add or remove targets, stop, send an interrupt. It never
  sends a credential or input beyond what sharing allows. At a detected
  sign-in prompt, input including interrupts stays local. A destination at
  such a prompt is skipped, and the app reports the skipped input.
- Snippets and broadcast skip agent sessions in **Needs input** and report the
  skipped sessions, unless the user confirms that session separately.

## 16 History, logs, recording

- Command history by host, project, session, time and result. Copy an old
  command or put it into the input; searching never runs it again.
- Turn recording off, delete part or all of the history, set retention.
- Full command output (ADR 0048): with the history on, a shell that marks
  its commands keeps each one's whole output, sealed with the vault, on this
  device only, for 30 days and up to 2 GiB by default, never longer than the
  history. Not for serial, Mosh, tmux or agent panes, and on a host tagged
  `prod` only when that host's own history is on. The block and the history
  entry open it read only, at the width it ran at, with Find, Copy, and Save
  as text or terminal log; output past 64 MiB keeps its last 1 MiB, and what
  was left out is said in place. Reading needs the vault open. Deleting a
  command deletes its output; Settings can delete all of it.
- Recording: start and stop, a mark while recording; replay, pause, seek,
  change speed, keeping the order of output and resizes.
- Search in logs and recordings; bookmarks and notes; import and export.
- An agent run's recording shows its tool calls, approvals and denials on the
  timeline (section 27). The approvals and denials are deferred to #814.
- Personal data is kept apart from team logs; viewing, notes, export and
  deletion follow the policy.
- Secret sign-in input is never recorded.

## 17 Activity and notifications

Triggers cannot request YOLO or inherit local launch grants.

- One place gathers running sessions, unread output, Needs input, errors and
  lost connections. From an event, go straight to its host, project and tab.
- Notifications for agents (Needs input, Completed, Failed, Interrupted),
  transfers, reconnects and runtime installs, each by setting.
- **Against noise:**
  - Wait a short time (about 1.5 s) before reporting that an agent finished,
    so an agent that flips between done and working raises nothing.
  - Rate limit per session and project (about 5 s between two notifications).
  - No notification for the pane the user is looking at on that device.
  - Drop a notification if the user saw the session before it went out.
  - No notification when the user cancelled or stopped the agent.
- Mute per session or host; sound; OS notifications; quiet mode.
- Patterns and regexes highlight output. A trigger runs only the action it was
  set up for; running a command from output must be turned on explicitly.

## 18 Keys, identities, vault, sync

### 18.1 Keys and identities

- Create, import, rename, view the metadata of and delete SSH keys;
  passphrase, private and public key, OpenSSH certificate.
- Copy or export a public key. Exporting a private key needs an explicit
  action and authentication.
- Install a public key on a host already signed in, without overwriting other
  keys.
- An identity is a user name plus a sign-in method, used by hosts and groups
  and overridable.
- ssh-agent, FIDO2 security keys, keys bound to the device; touch, PIN or
  biometrics where supported.
- Known hosts: fingerprints, trust source, changed and revoked keys.
- Credentials can come from a password manager or secret provider without
  copying the secret into the vault.
- A missing credential, an expired certificate or a missing security device
  asks for what is needed and never switches identity by itself.

### 18.2 Vault, sync, backup

- A personal vault for hosts, identities, keys, snippets and settings. Locked
  and unlocked with the platform's methods; locks itself after a time or by
  policy.
- Locking the vault and ending a session are separate.
- Local features need no service account.
- Optional sync to a place the user controls: a folder, Git, S3. End-to-end
  encrypted; the user chooses what syncs and can leave credentials and keys
  out.
- Shared settings are kept apart from device-only data (local paths,
  forwarding listeners, installed fonts, layout).
- Sync status as in 2.5; retry; conflict resolution; offline changes kept;
  explicit rules for how deletes spread.
- Backup and restore of settings and the vault; a copy that holds secrets is
  protected.
- Syncing session metadata never moves a process to another machine.
- Agent modes, automation settings, agent tokens and cloud settings never sync
  ([ADR 0038](adr/0038-agents-on-guarded-hosts.md)).

## 19 Collaboration and team administration

- Several team vaults; invite, grant, change and revoke rights. Roles per
  vault: admin, edit, use or view.
- Share hosts, settings and snippets with or without credentials, as the
  policy allows.
- Revoking blocks new use and handles live shares; it never promises to take
  back data already copied out.
- **Live terminal sharing** (deferred to #810):
  - Invite a person, or share a link with an expiry; a link is view-only by
    default.
  - One controller at a time: request, grant, hand over and revoke input. A
    participant with the control role sends input only after the owner grants
    it.
  - Participants, their connection, and who holds input are shown.
  - The owner takes control back, removes a participant, ends the share.
  - A viewer sends no input and runs no snippet or broadcast.
  - A lost connection or reconnect updates control and participant state.
- Team logs: viewing and export rights, retention. Team sign-in policy, 2FA,
  SSO, member lifecycle.
- An admin log (rights changes, shares) is searchable by those allowed and
  holds no secret.
- Admins can enforce prod guard rules for the team, and they apply to agents
  too. Moved to #814.

## 20 Import, export, cloud inventory

- Import OpenSSH config, CSV, PuTTY, MobaXterm, SecureCRT.
- Preview, map fields, choose items and resolve duplicates before applying.
  Skipped items and fields are reported; a partial import is never reported as
  a full success.
- Cloud inventory: AWS, Azure, DigitalOcean, GCP; choose the account, project
  or subscription, and region. A refresh never removes customisations of saved
  hosts.
- Export hosts, groups, snippets and workspaces; credentials are not exported
  in clear by default.
- Import and export never connect, run commands or install software by
  themselves.

## 21 Host tools

- One surface for desktop and mobile with five parts: **Hosts**, **SFTP**,
  **Keys & vaults**, **Tunnels**, **Terminal tools** (snippets, session logs).
- The target host is always chosen and its connection state visible before an
  action.
- Opening Host tools never leaves the workspace. On a desktop it is a large
  dialog over the workspace; on a small screen it is full screen with a back
  stack from detail to group.
- Adding or editing from Host tools happens inside Host tools, never in a
  second stacked dialog.
- Closing Host tools never stops a transfer, tunnel or agent, and returns to
  the exact tab, pane and position. Running tasks stay visible somewhere.
- The top bar holds **Target host**, a star that marks the host a favourite,
  and a filter button whose panel narrows the target list by tag or to
  favourites. The host's state follows in short form (`user@address,
  connected`, or `Local, <OS>`); the full sentence is its tooltip. A
  production host shows a red PRODUCTION mark.
- Host tools keeps one width for every section, SFTP included.
- The Hosts page is one list of evenly spaced rows: Address
  (`user@host:port`, or "Local, no SSH"), Connection, Runtime, Freshness,
  Identity, Runtimes found, Shells and Projects. What a session survives is the
  Connection row's tooltip. An SSH host that is up offers no Reconnect, and the
  guard helper sits under the actions. The helper serves the agent status
  hooks, the journal and supervised Codex; it runs no guard checks.
- Keys & vaults switches Identities and Known hosts with a segmented control;
  the vault header shows its state (Unlocked, Locked, Not set up) in colour.
  Terminal tools switches Snippets, Session logs and History the same way.

## 22 Settings and updates

The device-local Agent CLIs selection is excluded from sync and import.

### 22.1 Access and structure

- Opens from the app menu, the command palette, a shortcut, the end of the
  sidebar or rail, or **Host settings** in the launcher's Preview & settings
  group, which opens the Terminal group scoped to the current host. One
  Settings dialog.
- Search by name, keyword or group.

| Group | Contents |
|---|---|
| Appearance | Theme **System, Dark, Light** (System follows the OS), language, application zoom, interface font and size (11 to 18 px), density, avatars and reduced motion. The interface font is separate from the terminal font. |
| Workspace & navigation | Restore last workspace or open a new local terminal at launch, layout and reset, tree state, rail, Agents, Close and Minimize behaviour. |
| Terminal | Monospace font, size, regular and bold weights, line height, character spacing, ligatures, colour scheme, cursor, scroll speed, scrollback, copy and paste, bell, shell integration, default shell per host, clipboard access. |
| Connections & hosts | Defaults for reconnect, timeout, keepalive, jump host or proxy, inherited identity; links to a host's settings and to running preflight again. In Host scope, the host's **Tag**: `connections.tag` (text, host-only, synced) and `connections.tagColor` (one of six colours, default neutral); only a host's own values count. |
| Agents & sessions | Agent CLIs found, executables and arguments, default runtime per host, rescan, attach and restore, status sources, agent modes (section 27). |
| Files & transfers | Hidden files, open and preview behaviour, editor and auto save, conflict confirmation, default destination folder, concurrent transfers, queue history. |
| Notifications | Needs input, completed, failed, transfer, connection; sound, OS notifications, mute, quiet mode. |
| Keyboard shortcuts | Search commands, view and edit, conflict detection naming the clashing command, reset; keys for the app told apart from keys passed to the terminal. |
| Security, vault & sync | Auto-lock, identities and known hosts, secret sources, sync scope and status, conflicts; links to the tools that manage them, never a second form. |
| History & recordings | On or off, retention, keeping full command output with its days and size, storage location, export, deletion with an explicit scope, and deleting all full output. |
| Updates & dependencies | See 22.3. |
| About & diagnostics | Version and build, environment, support links; view and copy diagnostics with addresses, user names and secrets removed. Logs are never sent by themselves. |

### 22.2 Scope and when a change applies

- **App** holds shared values. **Host** inherits App or **Overrides** it;
  removing the override brings back the App value. A change in Host scope never
  changes the App value.
- **Stored on the host:** some settings belong to the host itself (the
  default runtime, overridden agent screen rules) and are shared by every
  device that connects to it. Settings says which ones are stored on the host,
  and they can be changed only while the host is connected. The default
  runtime is stored on the host; screen-rule overrides wait for their editor
  (#986). A device that kept its own value for a host before this change
  moves it to the host the first time it reads a host that has never held
  the setting, unless another device stored a value or a removal there
  first. A value removed on the host is cleared on every device.
- Settings shows where each value comes from and which settings apply to the
  whole app or to one device. A font missing on a device uses its fallback and
  says so.
- Reset per group within the selected scope, keeping settings outside it.
- Each setting says when it takes effect: now, after **Apply**, in new
  sessions, after a reconnect, after a restart. Instant settings preview;
  settings that need Apply show an unsaved state; cancelling with pending
  changes asks whether to keep or drop them.
- Shortcuts follow the platform (Ctrl on Windows and Linux, ⌘ on macOS). The
  label shown always matches the key that works.
- A row's meta names its source only in Host scope (Overridden for X /
  Inherited from App). An instant setting says nothing about when it
  applies; others say Applies after reconnecting, after restarting, in new
  sessions or after Apply.
- With no vault yet, Security offers only **Create vault**; the sync card
  says it needs a vault instead of offering a second way in.

### 22.3 Updates

Updating the app and updating a host's dependencies are **two separate
actions**; there is no "Update all".

- **Application update** (this device): current and latest version, release
  notes, Check for updates, download progress, errors and retry, Up to date,
  Offline, **Ready to restart**. The restart can be postponed. Before it, the
  sessions and tasks the restart affects on this device are listed (local
  terminals and agents, transfers, forwarding, plain SSH sessions). It never says everything is safe just
  because tmux is used.
- **Host dependencies** (choose the host first): tmux and Herdr Core with
  version, time of the check, install source, required permission,
  compatibility when it is a problem, and status as in 2.5. A fact is said
  once: the time of the host's last check sits beside its button, and a row
  repeats neither its state nor that time.
  - A failed check keeps the last known data and differs from "not installed".
  - Install or update only on request, on the chosen host, through the method
    that fits the OS and the existing install source; a manual install is never
    replaced by another mechanism.
  - With sessions running, the impact is shown and the update can be postponed
    or continued; the tmux server is never killed and the runtime never
    restarted by itself.
  - A runtime that can hand sessions over keeps them through the update.
    Otherwise the sessions that would be lost are listed first.
  - Logs, a version check after install, retry; instructions for a manual
    install when permission or support is missing. No rollback is promised
    unless the install method supports it.
  - Results go into the same inventory as preflight (4.5).
- **Agent CLIs:** listed with their status and how they are managed. A direct
  Update only when a safe update method is known; otherwise **Open
  instructions** for their install source.
  - Check dependencies also reads the newest release of each catalog
    product's release package (`registry.npmjs.org`, dist-tags `latest`),
    from this device and never from the host, one request per package on
    every check, whatever the host has, so the requests do not tell which
    CLIs it has. A product without a release package adds no request.
    Nothing is read without that click.
  - A found CLI is Up to date or Update available against that release only
    when the check matched its copy to that very package: the file its link
    leads to is one of the package's entry points. Any other copy stays
    Installed and is not compared: a native installer's (Claude Code's
    updates itself), one from the Nix store or a Homebrew formula, another
    package of the same product (OpenCode's `@opencode/cli` is not
    `opencode-ai`), one whose source is unknown (every copy on a Windows
    host until host inventory resolves sources), and one newer than the
    release, whose version cannot be read, or found since that check. A
    failed read keeps a matched copy Installed and says why.
- Cases to handle: success, no update, host offline, missing permission,
  sessions running, update failed.

## 23 Desktop and mobile

- The same model of hosts, projects and sessions and the same features, as far
  as each device allows; a layout per device, never a shrunken desktop.
  Features that depend on hardware or the OS state their conditions.
- **Mobile:**
  - Desktop builds keep desktop navigation at every window size. Narrow
    windows use the icon rail and open Hosts and Inspector as sheets.
    The phone layout remains available for future web use through the
    [build flag](design.md). When enabled it applies below 760 px wide,
    or below 500 px high on a coarse pointer (a phone in landscape).
    Dialogs go full screen under 640 px of container width or 560 px of
    height. Native apps reuse this layout in a later release.
  - Bottom navigation: **Terminal**, **Agents**, **Hosts**, **More**.
    - **Terminal:** the open session; its header names the tab, opens a sheet
      of the project's tabs and panes, swipes to the previous or next tab, and
      has a New tab button that opens the launcher (7.2). The panes of the
      project are part of that sheet; there is no separate Panes screen.
    - **Agents:** the same groups as on desktop, with a badge counting agents
      in Needs input. **Needs input** is the first group of the list.
    - **Hosts:** hosts with their connection state, projects as cards with
      their markers and tabs; a project's menu opens its Files and Changes; Add
      host at the end. A host's settings open Settings in Host scope, and its
      keys are reached through Host tools.
    - **More:** the rows, in this order: **Files**, **Changes**, **Ports**,
      **Transfers**, **Preview**, **Host tools**, **Settings**, **Session
      sharing** and **Start**. Every screen of the phone has a way in from this
      list, the tab sheet or a host row.
  - **Session sharing** is shown disabled, with the reason, until a relay
    exists (section 31, deferred to #810). On the desktop, **Share
    Session…** chooses what viewers see (From now on, or From the start of the session, which warns
    that earlier output can hold secrets) and the link expiry (1 hour, 24
    hours, 7 days) before the link exists. Invite takes team names or emails,
    accents ignored, as chips; an email outside the team is told to use the
    link. A shared pane has a teal outline and a bar (live dot, viewers,
    scope, control requests, Copy link, Manage…, Stop sharing); its tab shows
    a live mark and the viewer count; the status bar shows "Sharing N
    sessions". Nothing is written into the terminal. Until the relay exists
    the share is a preview that lives in the window only. Push notifications and the native apps wait for the
    relay and for the apps themselves
    ([#810](https://github.com/KKloudTarus/tauminus/issues/810)); the layout
    ships first.
  - Extra terminal keys and an area for writing long prompts; that area shows
    the target host and project before sending to the selected pane. Copy and
    paste, picking files and images, and voice input where the device supports
    them. Picking files from the device and voice input are deferred to #810.
  - When the OS suspends the app: state is kept, and the app reconnects and
    reattaches on return. Processes on a host are told apart from tasks that
    need the client running (a transfer from the device, a local forward).
    Deferred to #810.
  - A push message carries only a wake-up (31). By setting, the notification
    shown can hold no details at all, only "a session needs you", so project
    names and agent output never show on the lock screen. Deferred to #810.
  - Opening a session also open on the desktop follows the control and watch
    rules of section 10. Deferred to #810.
  - Nothing works only on hover. Landscape works; the on-screen keyboard never
    covers an input or the continue button.

## 24 Interaction and accessibility

- Every main feature works by keyboard, resizing work areas included.
- A dialog keeps focus inside while open and returns it to where it was opened
  from when closed. Escape closes when that is safe. Unsaved content asks
  before closing.
- Icon controls have names for screen readers. Status is never told by colour
  alone.
- An action that is unavailable stays visible and gives its reason where
  needed.
- The OS setting for reduced motion is respected.
- **An empty state always leads to an action:** no host leads to Add host; no
  project to Open folder; no session to New terminal or Attach; no changes to a
  clean state; an access error to Retry or fixing permissions.
- The app's own content is kept apart from terminal output; characters a CLI
  renders are never changed.

## 25 Rules that apply everywhere

1. Saved configuration, the client connection, the remote process and a
   running task are four separate states.
2. A state is shown only with data that confirms it; without that data the app
   says Unknown or "last known at…".
3. Overwriting or deleting data, ending a process, changing rights and running
   a command on several targets always state their scope.
4. A command with a large impact on a production host shows the command and
   its project and asks the user to type the host name. This holds for
   commands an agent runs as well as for commands a person types (section
   27). Deferred to #814.
5. Losing the network or a permission keeps unsaved data and reports the
   cause; a failed action is never reported as done.
6. Viewing a file or a diff, changing project, closing a preview or a dialog,
   or collapsing the queue runs no command, changes no data on the host and
   changes no task's lifecycle.
7. Nothing is installed, upgraded or reconfigured on a host, and no session is
   ended, by itself.
8. No agent gains rights by itself. Orchestration (worktrees, fan-out, workers
   an agent starts, automations) runs only on the user's action or an
   automation the user set up. A worker never gets more rights than the agent
   that started it, and an automation always enforces mandatory safeguards (sections 26,
   27, 29). Automations are deferred to #808. The clause that it never
   targets a host the prod guard protects is deferred to #814.
9. Every action targets the right host and scope.
10. "Not known" is never shown as "stopped", "done" or "succeeded".

## 26 Worktrees and the task loop

- A **worktree** per task, on this computer or on a remote host, with its own
  branch and folder. The user chooses the agent and the host for each
  worktree. A project can declare setup commands that run in a new worktree.
  For a local project, each repeated `tauminus.worktreeSetup` value in the repository's
  local Git config is a JSON argument array, for example `["/usr/bin/make","setup"]`.
  Each starts with an absolute executable path. The desktop displays the exact arguments
  and destination before creation. Choose Create and run setup, Create without setup,
  or Cancel. Setup stops at the first failed command and keeps the checkout.
- A worktree is created on the user's action, from New tab, from the palette,
  from an issue (section 29, deferred to #809), or by an agent through the
  `tauminus` command below. It shows in the tree under its project.
- **Fan-out:** one prompt sent to several agents, each in its own worktree,
  with a view that compares their results and diffs.
- **The `tauminus` command:** an agent can create worktrees and start workers
  through it. A worker stays on its parent's host and project, never gets more
  rights than its parent (never YOLO). Each
  new worker receives its own session and inherits no orchestration grant.
  No limit caps how many workers run at once; #807 revisits that.
- Starting a run with orchestration enabled authorizes it for that run and
  project, including the project's configured setup commands. The backend
  verifies each request against the authorized parent session. The grant ends
  when the run ends or the user revokes it.
  The desktop currently supports worker launches from tmux parents on Linux SSH
  hosts where it can confirm the launched process through procfs. Foreground
  PTY agents can run without orchestration. An authenticated parent can create a
  task worktree on its original SSH login. Inside the authorized agent,
  `tauminus worker <agent> [mode]` starts a worker and
  `tauminus worktree <name> <setup|skip-setup>` creates a task worktree.
  Both commands exit 0 on success and 2 on refusal. If Git registered the
  worktree and checkout or setup stopped, the command exits 3 and identifies
  the branch. Use `git worktree list` to find its path. Exit 4 means the
  result is unconfirmed. For a worktree, run `git branch --list task/<name>`
  and `git worktree list` before retrying. A failed registration can leave only
  the branch. For a worker, check the project's agent sessions.
  The project launcher offers orchestration for a new tmux run on a supported
  SSH host. The user reviews the host, checkout, agent executable, preset arguments,
  launch mode and setup commands before starting the parent. The launcher must
  enforce the approved mode. Session info lets the user revoke that run's grant.
  Setup uses the commands approved for that project. Agent-created worktrees
  ignore system and user Git configuration. A project that declares a
  checkout filter or includes another Git config file requires manual
  worktree creation.
- Review loop: the diff of a worktree (section 12), line notes sent back to
  the agent, a drafted commit message and pull request from the diff, failing
  checks and review comments sent back to the agent (section 29). Sending
  failing checks and review comments is deferred to #809.
- An agent run can be replayed from its recording, with its tool calls on the
  timeline (section 16).
- Removing a worktree asks first and states whether its branch and changes
  are kept.
- Worktrees isolate files, not shared resources: two worktrees can still
  compete for a port, a database or a service, and the app says so when it
  sees a conflict.

## 27 Agent modes and safety

([ADR 0038](adr/0038-agents-on-guarded-hosts.md))

- **Launch policy (supersedes prior modes in sections 17, 22 and 26):** Normal
  inherits the CLI policy for interactive starts. YOLO applies only to
  explicitly started local processes for installed, version-checked CLIs.
  Native consent names the computer, selected tools and consequences before
  enabling or expanding a device-only selection. Legacy defaults grant nothing.
  Session information reports the launch record or Unknown. Resume never
  inherits elevated rights. Worker and unattended launches retain mandatory
  safeguards, even for a parent with elevated rights. See ADR 0038.
- **The prod guard covers agents** (deferred to #814; a host tagged `prod`
  starts agents like any other host). An agent runs its own tool calls on the
  host, outside the pane's input. On a guarded host:
  - the agent runs only in supervised mode, and full access is refused;
  - every shell command an agent's tool call would run is checked by the same
    rules as a command a person types, through the agent's approval step, and
    a flagged command waits for confirmation on the desktop or the phone;
    other tools (file edits, MCP calls) go through the CLI's supervised
    approval;
  - if the check is missing, fails, times out or cannot verify the current
    policy revision, the call is denied. Approval from an older revision
    requires another check. If the policy owner is offline, the agent gets
    the reason and the refused call is not replayed on reconnect;
  - an agent CLI that cannot enforce the required approvals or disable
    unsupported tools cannot run there.
- For required safeguards, refuse a CLI that cannot enforce them.
- Agent sessions get no agent forwarding, no password fill and no vault secret
  in their environment.
- Agent CLI tokens stay in the vault. Copying a token to a host needs a
  per-host confirmation that warns when the host has other users. Tokens never
  sync.
- Every tool call, approval and denial is recorded as a sealed event,
  written even while the vault is locked. Deferred to #814.
- `@skill` invokes a skill the agent CLI provides.

## 28 Chat view

Deferred to #811.

- Each agent session can show the **raw CLI** (the default) or a **chat view**.
- The chat view is a second process that resumes the same conversation from
  the agent's structured output; switching view stops one and resumes the
  other. An agent without a structured mode and resume is CLI only, and the
  view says so.
- The chat view is never built by reading the CLI's screen.
- Chat content is rendered without raw HTML and sanitised; links ask before
  opening, and remote images do not load.
- Line notes from a diff go to the CLI as a paste and to the chat view as a
  message.

## 29 Forges and automations

- **GitHub and Linear:** issues listed per project, a worktree started from an
  issue, commit messages and pull requests drafted from the diff, failing
  checks and review comments sent to the agent. Tokens are vault records the
  web view never reads back. Deferred to #809.
- **Automations** (deferred to #808): GitHub, Linear and Slack events,
  schedules and webhooks can start an agent run.
  - Without a hosted service, the app polls through the user's own `gh` and
    `linear` CLIs. Webhooks need the Hub, self-hosted or hosted (section 31).
  - Webhooks are checked by HMAC in constant time, with a replay window and an
    idempotency key per delivery.
  - Only listed actors can trigger a run (for example repository members).
  - A triggered run is always subject to mandatory safeguards, never targets a guarded host, and
    never runs in YOLO.
- Automations are separate from triggers (17): a trigger acts on terminal
  output, an automation on outside events. Deferred to #808.

## 30 Cloud machines

- A cloud VM per worktree, created through the user's own cloud CLI (`aws`,
  `gcloud`, `az`, `doctl`) on the desktop. The VM never receives the user's
  cloud credentials.
- Each VM has a quota, an expiry and a tag; leftover tagged VMs are listed at
  start for cleanup. An agent cannot create a VM without the user's approval.
- The VM's host key is pinned from its console output, never trusted on first
  use.
- The hosted offering (section 31) can provide managed VMs instead.

## 31 Hosted and self-hosted services

([ADR 0039](adr/0039-hosted-services.md))

- The desktop app works fully with no service. The server-side parts:
  - the **relay** that lets phones and devices reach hosts behind NAT:
    self-hosted or hosted. Push notifications for the official phone apps go
    through keys the publisher holds, so they come from the hosted relay only;
    with a self-hosted relay, the official apps fetch updates when opened, and
    a self-built app can use its own push keys (deferred to #810);
  - the **Hub** for teams (section 19): self-hosted or hosted;
  - **webhook intake and automations** that run while the laptop is closed:
    on a self-hosted Hub or hosted; without either, the app polls through the
    user's own CLIs (deferred to #808);
  - **cloud VMs:** through the user's own cloud CLI for free, or managed VMs
    in the hosted offering.
- The relay and the Hub keep end-to-end encryption: they store and log only
  ciphertext and wrapped keys, so their operator cannot read vault contents,
  terminal output or agent transcripts. The relay part is deferred to #810.
- Webhook intake and automations necessarily read event payloads and hold the
  tokens the user grants them; a managed VM runs the user's code on the
  operator's machines. Each says so where the user turns it on, and keeps only
  what it needs. The webhook intake and automation part is deferred to #808.
- Push payloads carry only a wake-up; content is fetched over the encrypted
  channel. Deferred to #810.
- Pairing a device uses a QR code with a short code to compare; each device
  can be revoked. A phone's approval is signed by its device key and bound to
  the exact action, with a nonce and a short expiry; approving on a guarded
  host needs biometrics on the phone. Deferred to #810.
- A self-hosted deployment and the hosted one speak the same protocol; moving
  between them is a setting.
