# Requirements and rules

Every requirement of [the functional spec](../spec.md), one line each, with an id that issues cite.
The spec stays the source: this file only labels its lines. It was taken from `docs/spec.md` at
commit `0ac58f0`.

- `spec:NNN` is a line number in `docs/spec.md` at that commit.
- An id such as `4.6-R3` is section 4.6, requirement 3. The spec's own numbering is kept.
- "about" in a timing is the spec's own word; the number is quoted as written.
- Where the spec and an ADR disagree, the ADR records the decision and the spec is corrected.
- Part 2 lists the rules every change must respect, with ids such as `H3` and `S1`.
- "Deferred to #N" marks a requirement, or the named part of one, that is out of release 0.1.0 and tracked by that issue: #807 worker limits, #808 automations, #809 GitHub and Linear workflows, #810 relay, phone and several devices (split on 2026-12-15 into #986 to #991), #811 chat view, Design Mode and the emulator view, #814 the prod guard.
- [ADR 0052](../adr/0052-remove-tmux-and-herdr.md) removes the session runtimes on a host. "Withdrawn by ADR 0052" keeps the id and the old text of a requirement that no longer holds. "Deferred until a runtime exists" keeps one that needs a replacement runtime. No id is reused.

# Part 1. Spec requirements by section

Spec header (spec:1-20): the spec defines features, behaviour and business rules. Visual design is in `design.md`; the spec fixes only three visual cues: group colours in the Agents list, project names brighter than host names, dimmed panes without focus. Sections 0 to 25 keep the team spec's numbering; 26 to 31 are added for the agent-workspace scope. Decisions applied on 2026-11-30: full agent-workspace scope (ADR 0036), diffs as tabs, mobile tabs Terminal, Agents, Hosts, More, shortcuts that leave shell keys alone (ADR 0040).

## 0 Overview (spec:57-92)

- 0-R1 Desktop opens a shell on **This computer** at once, with no account, SSH host or runtime to install. SSH hosts are added when needed.
- 0-R2 Mobile is a client for sessions that run on a computer or a remote host. A phone has no native shell.
- 0-R3 Hosts, projects, terminals, agents, files, Git changes, transfers, tunnels and services share one workspace and one data set.
- 0-R4 Target users: developers running several coding agents (Claude Code, Codex, OpenCode, others) locally and on SSH hosts.
- 0-R5 The user can always answer three questions: which host and project am I in; which machine and session does this action touch; what is running and what waits for me.
- Section groups: Foundation 1-2; Getting started 3; Connections 4; Working context 5-7; Terminal and agents 8-10; Source code 11-12, 26; Data and network 13-14; Productivity 15-17; Security and teams 18-20, 27; Configuration 21-22; Devices 23; Rules 24-25; Agent workspace 26-31.

## 1 Object model (spec:94-128)

Fixed structure: **Host → Project → Tab → Pane**.

- 1-R1 Host: This computer or a remote machine; has connection settings, an identity, a default shell, projects.
- 1-R2 Project: a working directory on one host; holds tabs and the context of files, Git and services; has an origin: *Added manually*. A project that an earlier version found or assigned on a host looks and behaves like one added manually.
- 1-R3 Tab: a terminal, a coding agent, a web preview or a file diff, in exactly one project.
- 1-R4 Pane: an area inside a tab attached to its own session or process.
- 1-R5 Session: a terminal or agent session on a host; lives as long as its process or connection and never outlives them; has a stable identity, a link to a project, its own connection state.
- 1-R6 Runtime: *Plain terminal* (shell or SSH directly) is the only one.
- 1-R7 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* Discovered session: a tmux or Herdr session already on the host, seen before it is assigned to a project or opened as a tab.
- 1-R8 Worktree: a Git worktree of a project with its own branch and folder, used for one task (section 26).
- 1-R9 Identity: reusable sign-in data for many hosts.
- 1-R10 Vault: personal or team resources (hosts, identities, keys, snippets, more) with its own access rights and sync policy.
- 1-R11 The same repository on two hosts is two projects.
- 1-R12 Project origin and session kind are separate attributes. A project's origin never decides which tabs it can hold.
- 1-R13 Session identity = host + the id Tauminus gives the session when it opens it. Renaming creates no copy; opening a tab, a row or a restored layout never reruns a task. A runtime instance and session id saved by an earlier version are kept as a record and never used to attach.
- 1-R14 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* When a host's runtime is reinstalled, or another runtime answers at the same place, the user is told and old sessions are never merged with new ones.
- 1-R15 The agent CLI's conversation reference (`claude --resume`, `codex resume` id) is stored apart, used only to resume that conversation, never as session identity.
- 1-R16 Every action that runs a command, starts an agent, reads or writes a file or forwards a port has a definite target host and project.
- 1-R17 Changing context (another project, closing a dialog, collapsing the tree) never closes a session, stops an agent or cancels a transfer.

## 2 Status vocabulary (spec:130-234)

The sets are independent; one never stands in for another. An agent session always has two layers: activity now and result of the last turn (ADR 0037).

### 2.1 Activity now (spec:136-153)

- 2.1-R1 Values: Starting (launch requested, readiness not confirmed); Working (agent confirmed processing; never inferred from a live process); Needs input (agent waits for the user, with kind *permission*, *question* or *sign-in* when the source gives one; never inferred from a screen that does not clearly match an interaction request); Idle (alive, waits for a new task; never inferred from silent output); Cancelling… (cancel sent, confirmation pending); Unknown (not enough reliable data, e.g. only a process is seen).
- 2.1-R2 Idle does not allow input to be sent on its own; sending still needs the user. When unsure, status is Unknown.
- 2.1-R3 Cancel shows Cancelling… while waiting, records Cancelled only on confirmation, otherwise returns to the previous activity with the reason.
- 2.1-R4 A host with no status source still runs agents in a terminal when the CLI is available; status shows Unknown.

### 2.2 Result of the last turn (spec:155-170)

- 2.2-R1 Values: Completed (ended with evidence of success; the agent may still run); Failed (confirmed error, with its cause and a fitting action); Cancelled (user cancelled and the cancel was confirmed); Interrupted (agent stopped or died without anyone asking); Unconfirmed (turn ended with no evidence of its result).
- 2.2-R2 No result means not known, never success.
- 2.2-R3 Closing a tab is not Completed; a lost connection is not Cancelled and not Interrupted.
- 2.2-R4 Completed and Failed stay **unseen** until the user opens the session. Seen is per device: looking on the phone does not clear the mark on the desktop.

### 2.3 Status sources and trust (spec:172-201)

- 2.3-R1 Precedence: (1) the agent CLI's hooks or official integration; (2) OSC 7501 (`idle`, `working`, `done`, `blocked`, `error`, with `kind` `permission`, `question` or `auth` where sent); (3) screen rules per agent, matched against the end of the buffer, never the part the user scrolled to; (4) only a known running process.
- 2.3-R2 An OSC 7501 report can carry the kind of a Needs input. Which agent CLIs send it is checked per agent. Without a kind from any source, Needs input shows no kind.
- 2.3-R3 A live hook beats screen rules. When the process exits, the hook loses precedence.
- 2.3-R4 A report older than one already applied from the same source is ignored.
- 2.3-R5 Screen rules may set activity, never a Completed result: a turn they see end is Unconfirmed. OSC 9, OSC 777 and BEL are weak evidence of Needs input only.
- 2.3-R6 Each agent's rule set is versioned, updatable, and overridable per host (22.2).
- 2.3-R7 **Explain status** in Session info shows the source in use, the rule that matched, the evidence, and the rule set's version.
- 2.3-R8 Each session records when its status last changed and when its current source last confirmed it. A repeat report updates the confirmation time. A status stays as its source reported it; a lost connection marks it stale.
- 2.3-R9 The same words and icons appear in the Agents list, tabs, panes and notifications. Project cards carry no status (7.4). The Needs input count is one number everywhere.

### 2.4 Host status (spec:203-220)

- 2.4-R1 Two independent axes. Connection: Connecting; Connected; Reconnecting (with attempt count and time of next try); Needs attention (with reason); Unreachable (since when, why); Disabled. Freshness: Live, or Cached with the time last known. The third axis of ADR 0036, the runtime on the host, is withdrawn.
- 2.4-R2 Connection Needs attention is an error the user must fix: authentication, host key, unsupported platform, missing permission. A passing fault is Reconnecting.
- 2.4-R3 A host that is Connected but cannot open a terminal shows the reason and keeps its connection state.
- 2.4-R4 A lost connection does not show that processes stopped.

### 2.5 Other sets (spec:222-234)

- 2.5-R1 Process: Live; Exited with cause (closed by the user, exited by itself, killed by a signal); Unverifiable.
- 2.5-R2 Transfer: Queued, Transferring, Paused, Completed, Failed, Cancelled.
- 2.5-R3 Tunnel: Saved (not running), Active, Error, Destination not responding.
- 2.5-R4 Host dependency: Not installed, Up to date, Update available, Unsupported, Unknown, Check failed.
- 2.5-R5 Sync: Syncing, Up to date, Offline, Error, Conflict.
- 2.5-R6 Git file: Modified, Added, Deleted, Renamed, Untracked, Conflicted; staged or unstaged.
- 2.5-R7 Only the host that holds a process can prove it exited. If that cannot be checked, the process is not taken as exited.

## 3 Launch and the start screen (spec:236-262)

- 3-R1 The desktop names the machine in use **This computer**.
- 3-R2 Launch opens work, never a menu. With a saved workspace and **Restore last workspace** on (default), the app restores it. Otherwise it opens a local terminal on This computer at once, default shell, home folder. The start screen never appears at launch.
- 3-R3 Startup choice in Settings: **Restore last workspace** (default) or **New local terminal**.
- 3-R4 A restore that cannot fully happen never blocks the screen. A tab whose folder is gone keeps its place with an error (10). A session pane that v0.1.0 saved keeps its place and opens a new terminal on its host. The other panes of the tab restore as usual.
- 3-R5 **Start** opens from the app menu or the palette ("Open start screen"). Four ways in: **Open local terminal**, **Connect host**, **Open project**, **Restore session**.
- 3-R6 On Start, recent projects show host and path; recent agent sessions show host, status and time of last update.
- 3-R7 Choosing an item opens the exact context: the project, or the pane that holds the session.
- 3-R8 Start orients; it is not a dashboard of statistics.
- 3-R9 After the first local terminal, a dismissible hint offers: connect an SSH host, import hosts from `~/.ssh/config`, or open a project.
- 3-R10 "Restore session" is the name on Start. "Resume conversation" (9.1) is the separate action that resumes an agent's own conversation.

## 4 Hosts (spec:264-399)

### 4.1 Managing hosts (spec:266-281)

- 4.1-R1 Add, view, edit, rename, duplicate, delete hosts. A host keeps name, address, port, user name, protocol, identity, tags, notes.
- 4.1-R2 This computer is pinned in the tree, set apart from SSH hosts, has its own shells and projects and no reconnect action.
- 4.1-R3 Groups, nested groups, filter by tag, favourite hosts.
- 4.1-R4 A host inherits identity, connection settings, jump host and environment variables from its group and can override them. Inherited value and own value are shown apart. Moving a host to another group keeps its overrides.
- 4.1-R5 Test a connection. A host can be saved while offline.
- 4.1-R6 Deleting a host deletes nothing on the machine. Before it, the app lists the host's open sessions, tabs, tunnels and transfers, says that its open sessions end, and asks to delete or cancel. The host's tabs then close.

### 4.2 Protocols and authentication (spec:283-300)

- 4.2-R1 SSH auth: password; private key with or without passphrase; OpenSSH user certificate; keyboard-interactive (one-time codes, 2FA).
- 4.2-R2 System SSH agent and Pageant; FIDO2 security keys; keys bound to hardware where the platform supports them.
- 4.2-R3 Jump host chains, ProxyJump, ProxyCommand, SOCKS5 and HTTP CONNECT proxies.
- 4.2-R4 Per host: agent forwarding, environment variables, working directory, shell, timeout, keepalive.
- 4.2-R5 Known hosts: fingerprint checked on first connect, stored, compared on every later connect. A changed or revoked host key is **blocked**; stored key and offered key are both shown; a trusted key is never replaced automatically.
- 4.2-R6 Mosh, Telnet and Serial where the environment allows, naming the missing precondition otherwise. Serial settings: device, baud rate, data bits, parity, stop bits, flow control.
- 4.2-R7 Disconnect; reconnect by hand or automatically by setting; cancel a reconnect.

### 4.3 Connection error classes (spec:302-313)

- 4.3-R1 Classes, each with its own message and action: network or DNS; timeout; authentication; host key; proxy or jump host; missing permission; unsupported platform.
- 4.3-R2 Authentication, host key, unsupported platform and missing connection permission are Needs attention: fast retries stop and the app waits for the user.
- 4.3-R3 Network or DNS, timeout, proxy or jump host are passing faults: Reconnecting, with automatic retries.

### 4.4 Add host (spec:315-339)

- 4.4-R1 Two modes. **Create connection**: Quick connect fills the form from `user@host[:port]` or an address (IPv6 in square brackets); every parsed value is shown and editable. Full form: name, host name or IP, port, user name, authentication method, identity. **Advanced** holds jump host or proxy, keepalive, timeout, other SSH options. Core fields never sit in Advanced.
- 4.4-R2 **Import from SSH config**: lists alias, address, port, IdentityFile; hosts already added are marked; several can be chosen.
- 4.4-R3 Two actions: **Save host** (saved, not connected, waiting for the environment check) and **Connect & check environment**.
- 4.4-R4 Validation shows at the wrong field, never as one generic toast.
- 4.4-R5 Steps: 1 Connection, 2 Verify identity, 3 Preflight, 4 Choose environment, 5 Ready. Progress is shown. Going back keeps the data, and so does a failure.
- 4.4-R6 A wrong credential offers another identity and a retry.
- 4.4-R7 A changed fingerprint shows the old and new key before the user decides.
- 4.4-R8 **Ready** sums up target, shell, agents found. A terminal opens only after verification and preflight. Ready never shows after a failed check.
- 4.4-R9 Cases to handle: success, host offline, wrong credentials, changed fingerprint, check failed, retry.

### 4.5 Preflight and environment (spec:341-365)

- 4.5-R1 Checks OS, architecture, access rights, and what connections and sessions need.
- 4.5-R2 Shells: finds shells that really exist, their executables, the current login shell. Default shell chosen among valid ones (bash, zsh, fish, pwsh, cmd, custom). Neither bash nor pwsh is assumed. Default is stored per host, applies to new terminals, never changes a running session.
- 4.5-R3 Agent CLIs: which are installed, executables, versions, whether they run for the connected account. *Installed* is told apart from *signed in and ready* where the CLI allows the check.
- 4.5-R4 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* Runtimes: finds tmux and Herdr, compatible versions, existing sessions. Choices: **Reuse installed**, **Install tmux**, **Install Herdr Core**, **Continue without persistence**. Before confirming, the choice says what survives a lost connection.
- 4.5-R5 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* An install runs only after the user's explicit action, with progress, a log, and a version check afterwards. Missing permission and errors are reported, with retry, another runtime, or plain SSH as ways forward.
- 4.5-R6 Preflight and every background check never install or upgrade anything, change host configuration, or end a session by themselves (25.7). The one change preflight makes is an agent hook entry in the agent's config, only after the user's yes (ADR 0037).
- 4.5-R7 Preflight can run again at any time. Results go into **one shared inventory** read by the launcher, Settings and session capabilities.

### 4.6 Connecting and watching a host (spec:367-399)

- 4.6-R1 Application heartbeat besides SSH keepalive: checks after a short silence (about 5 s); link is lost when no answer comes (about 10 s). First data must arrive in time (about 60 s) or the connect reports an error.
- 4.6-R2 Automatic retry for passing faults starts fast (about 0.5 s) and grows to at most about 2 minutes.
- 4.6-R3 A connection must stay up about 60 s before the delay resets (no retry storm on a flapping link).
- 4.6-R4 A machine that just woke from sleep retries quickly. **Reconnect** by hand skips the wait.
- 4.6-R5 After an authentication failure retries are very slow (about 2, 5, then 10 minutes) so the server does not lock the account. The user can retry at once.
- 4.6-R6 While disconnected: workspace, tabs and last known agents stay, marked **Cached** with the time.
- 4.6-R7 While disconnected: input is locked in a pane that shows old data until the connection and a fresh screen are back.
- 4.6-R8 Reconnecting never changes the host, tab or pane the user has selected.
- 4.6-R9 A background connection never answers a prompt and never installs, updates or restarts anything on the host.
- 4.6-R10 Compatibility by capability, not by version match. A host that lacks an optional capability loses only that feature, with the reason.
- 4.6-R11 State sync: after each connect the full current state of the host is fetched before changes are followed. When events are lost, the full state is fetched again. A command that may already have changed the host is never sent again by itself.
- 4.6-R12 No status, dialog or notice claims that a session survives a lost connection, a logout or a reboot of its host.

## 5 Projects (spec:401-424)

- 5-R1 Add a project by its path on a host; the path is checked for existence and access.
- 5-R2 Name it, change its path, open recent projects, remove it from the workspace. Removing deletes no folder or repository.
- 5-R3 Finds the Git root and branch. A folder without Git still works; the Inspector opens on **Files**.
- 5-R4 Origin: Added manually. A project that an earlier version found or assigned on a host is shown like one added manually. Nothing found on a host creates a project by itself.
- 5-R5 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* A host loads the Herdr projects that exist on that same host. A project can hold at once: tabs loaded from Herdr, tabs opened fresh in Tauminus, tmux tabs opened in it.
- 5-R6 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* The project row shows a Herdr marker when the project comes from Herdr and a tmux marker when it holds at least one tmux tab; it can show both.
- 5-R7 A project with no tab shows an empty state with its host and path, plus **Open terminal** and **New tab**.
- 5-R8 A project keeps its path, tabs, panes and services. It runs several terminals and agents at once.
- 5-R9 Leaving a project and coming back keeps its tabs and the selected tab.
- 5-R10 A folder that moved, was deleted or lost permissions is reported with the cause; the user can choose the path again.
- 5-R11 A shell can open in any folder on the host, not only a repository.

## 6 Session discovery (spec:426-480)

### 6.1 Inventory (spec:428-436)

- 6.1-R1 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* Each host has an inventory: runtimes, versions, tmux and Herdr sessions, last scan.
- 6.1-R2 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* **Rescan** updates the inventory of a connected host. A failed scan shows its cause and offers a retry; it is never read as "no runtime".
- 6.1-R3 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* Each session records two working directories: the one it started in, and the current one of the foreground process when the OS reports it. Matching uses the start directory or a mapping the user confirmed.

### 6.2 Matching a session to a project (spec:438-451)

- 6.2-R1 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* Only within the same host. Never across hosts by project or repository name.
- 6.2-R2 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* Paths are normalised for the host's OS: Windows accepts `/` and `\` and ignores case; Linux is case sensitive. `~` resolves to the host's home.
- 6.2-R3 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* Paths are compared on directory boundaries, never as string prefixes (`/src/app` does not match `/src/app2`). The project with the deepest matching root wins.
- 6.2-R4 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* A match is suggested only when every window of the session points to the same project.
- 6.2-R5 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* The **Home** project takes no session by default.
- 6.2-R6 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* A mapping the user confirmed is stored and respected across restarts. A later `cd` never moves the session to another project.

### 6.3 Unassigned sessions (spec:453-460)

- 6.3-R1 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* A session without a working directory, outside every project, or spread across several projects goes into an **Unassigned** group under its host, with the reason. The group holds sessions waiting to be assigned; it is not a fake project.
- 6.3-R2 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* **Assign session** shows each window and its working directory. The user picks a project on the same host or creates one from a path found.

### 6.4 Session actions (spec:462-480)

- 6.4-R1 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* Create, attach, detach, rename, end sessions where the runtime allows. Attaching an identity already open selects its tab instead of opening another.
- 6.4-R2 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* A tmux session with one clear context attaches as a terminal tab with a tmux marker in that project, keeping its window and pane structure where the runtime allows. A session with more windows than fit gets a window switcher in the tab.
- 6.4-R3 **Session info**: host, project, session id, connection state, working directory, what a disconnect does to it, and Explain status (2.3).
- 6.4-R4 A plain terminal records its real lifecycle (tied to its process or connection) and never implies persistence.
- 6.4-R5 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* Cases to handle: a project from Herdr; tmux matching a project; tmux unassigned or spanning several working directories; a plain terminal in a project; metadata that cannot be read.
- 6.4-R6 The user always knows which host and project a session belongs to. A session is never moved to another project by a guess.

## 7 Workspace: tabs, panes, navigation (spec:482-573)

### 7.1 Tabs and panes (spec:484-500)

- 7.1-R1 Create, select, rename, reorder, close tabs; each tab belongs to exactly one host and project.
- 7.1-R2 One shared tab row; panes live inside a tab. Split horizontally or vertically, resize, move focus, maximise and restore, close one pane.
- 7.1-R3 Maximise then restore keeps the split ratio, selected tab, content and focus.
- 7.1-R4 Closing a tab or pane ends a local process and a kept terminal, on a host too, or the connection to a host, whose remote process is then unverified. The question before it says so for each kind of session and offers no way to keep one running.
- 7.1-R5 Duplicate tab names are told apart the way terminals do ("pwsh", "pwsh (2)").
- 7.1-R6 A terminal pane shows only what the shell or CLI prints. No pane title bar; nothing injected into the terminal area. Pane-header actions (maximise, close pane, share, cancel the agent's task, connection state) live in the tab's menu, shortcuts and the status bar.
- 7.1-R7 In a split, panes without focus are slightly dimmed; no frame is drawn around the focused pane.

### 7.2 New tab, the launcher (spec:502-513)

- 7.2-R1 A quick menu anchored to its button, not a second command palette.
- 7.2-R2 Groups: **Terminal** (shells preflight found, default marked), **Coding agents**, **Preview & settings**.
- 7.2-R3 List agent CLIs found on the selected computer or host. Omit confirmed missing CLIs. If a CLI hasn't been checked or its check failed or is unsupported, disable its row and explain why. End the agent list with any **Custom command** followed by the muted **Agent CLI settings…** action. Keep this action during a check, after failure and when no agents were found. It opens **Agents & sessions** for the same computer or host, where missing CLIs remain listed. Disable it only when settings are unavailable. Use the same list on project rows, phones and in the task worktree picker.
- 7.2-R4 Another shell can be chosen for the new session only. An agent starts in the project folder.
- 7.2-R5 Opening a preview again selects the project's existing preview tab.
- 7.2-R6 **Host settings** opens Settings scoped to the current host.
- 7.2-R7 New tab has no Open file and no Open diff.

### 7.3 Local terminal shortcut (spec:515-522)

- 7.3-R1 **Ctrl+Shift+T** (Windows, Linux) or **⌘T** (macOS) opens a local terminal: in a local project it uses the project folder; in an SSH project it uses the Home project on This computer.
- 7.3-R2 A shell on the selected host opens from **New tab**.
- 7.3-R3 By default app shortcuts leave shell editing keys alone. A user can bind such a key; Settings warns the terminal will no longer receive it (ADR 0040).

### 7.4 Sidebar and Inspector, desktop (spec:524-547)

- 7.4-R1 A tree **Hosts → Projects → Tabs**, host rows and project rows at the same indent. Each project is a card listing its tabs inside it.
- 7.4-R2 A project's tab list starts collapsed. An arrow at the card's right edge, shown on hover and on keyboard focus, opens and closes it, and only the arrow does. Clicking a host row opens or closes its projects.
- 7.4-R3 Project names are brighter than host names. Project cards show no agent status and no tab count. A host row shows its connection state and why it cannot open a terminal, when it cannot.
- 7.4-R4 A collapsible **Agents** region below Hosts (9.2), and a contextual **Inspector** with **Files**, **Changes**, **Ports**.
- 7.4-R5 The sidebar takes two forms, the **full tree** or an **icon rail**, and never disappears. Dragging it below a threshold switches to the rail. The toggle shortcut (`Ctrl+Shift+H`, `⌘⇧H` on macOS) switches between the two forms.
- 7.4-R6 The rail holds: expand the sidebar; frequent hosts (tooltip with name and state); Agents (badge with the Needs input count); Host tools; Settings; Add host. Choosing a host on the rail opens a flyout with its projects and tabs.
- 7.4-R7 Separate actions: collapse one host, collapse one project, collapse the sidebar. **Collapse all**, **Expand all**, **Reveal active tab**. Collapsing the tree never closes a session.
- 7.4-R8 Going to a tab from the palette opens the branch that holds it. Going to a session from Agents switches to it without expanding its project in the tree (9.2).

### 7.5 Saving the layout (spec:549-557)

- 7.5-R1 Saved per device: sidebar width, Inspector width, open branches. Saved per tab: pane split ratios.
- 7.5-R2 **Reset layout** returns sizes to defaults and keeps the tabs.
- 7.5-R3 Save, name and restore workspaces (hosts and projects, tabs and panes, how each was launched). Restoring opens new shells and never starts an agent or attaches a session.
- 7.5-R4 Desktop sizes are never synced to mobile.

### 7.6 Command palette (spec:559-573)

- 7.6-R1 Opens with **Ctrl+Shift+P** (Windows, Linux) or **⌘⇧P** (macOS). Finds hosts, projects, tabs, agents, actions, settings. Empty query starts with recent items.
- 7.6-R2 Groups with headings: **Recent**, **Navigate**, **Terminal & agents**, **Project & sessions**, **Host tools**, **Settings**. While typing, results are ranked by relevance and keep their group label.
- 7.6-R3 Each command answers to the words a user would type ("add host", "new host", "connect", "ssh").
- 7.6-R4 Each row: the action's name, the host or path apart from the name, the shortcut for the platform.
- 7.6-R5 An unavailable command gives its reason and never pretends to run. An empty result suggests something concrete.
- 7.6-R6 Keyboard: Up, Down, Enter, Escape. A terminal or agent opens fully by keyboard. The palette stays at a fixed place while results change.

## 8 Terminal (spec:575-593)

- 8-R1 Runs local and remote shells, CLIs, TUIs, foreground and background processes.
- 8-R2 Command input, control keys, interrupt and EOF, resize (the terminal viewport follows the pane).
- 8-R3 Unicode, IME input including Vietnamese, other character encodings when a host needs them.
- 8-R4 Select, copy and paste, search the output, scrollback, clear the screen, open links.
- 8-R5 Clipboard access follows permissions and settings. By default no session may write to the system clipboard (OSC 52) or read from it; the user allows it per host or per session.
- 8-R6 Font, size, colour scheme, cursor, shortcuts.
- 8-R7 Shell integration where supported: working directory, command boundaries, completion time, exit code.
- 8-R8 New output, errors and interaction requests are marked.
- 8-R9 Pasting several lines, or sending input to another session, always shows the target. On a production host a multi-line paste asks first. Deferred to #814.

## 9 Coding agents and the Agents list (spec:595-665)

### 9.1 Running agents (spec:597-624)

- 9.1-R1 Claude Code, Codex, OpenCode, Gemini CLI and other agent CLIs found on, or configured for, a host.
- 9.1-R2 The executable and its arguments are stored and checked again when not found or failing to start.
- 9.1-R3 Several sessions of one agent, and several kinds of agent, in one project. Sessions are never merged.
- 9.1-R4 Prompts, answers, confirmations and interrupts go straight into the agent's terminal. An answer updates the session and the Needs input count.
- 9.1-R5 Sign-in, model and execution rights follow what each CLI offers; agents are never assumed alike. Each agent has a capability matrix (launch, status source, structured mode, resume, pre-tool hook). A missing capability shows as unavailable, never as faked.
- 9.1-R6 Paths, snippets and diffs can be sent to an agent when the user chooses and the CLI supports it. Files and images can be uploaded to the host so the agent gets their path; the location and result are reported.
  **Send path** from the tree or editor, **Paste path** after upload, and **Send notes** require verified bracketed paste in the receiving pane and insert the text without Enter. If the mode is unknown or off, the send writes zero bytes. A completed upload remains at the reported location, which **Copy path** copies. Unsent multiline diff notes stay saved.
- 9.1-R7 Opening a terminal and **Resume conversation** are separate actions. A session that ended is never attached again.
- 9.1-R8 When the terminal session is gone but the agent's reference remains, Resume conversation is offered (e.g. `claude --resume <id>`). It runs only when the user clicks. A broken reference opens a plain shell and says why.
- 9.1-R9 No automatic input (snippet, broadcast, a prompt from another device, a startup command) goes into an agent in Needs input without a separate confirmation for that session (ADR 0038).
- 9.1-R10 Check the target and its current status at the point of sending. Skip an agent whose status is Unknown or cached and report the reason.

### 9.2 The Agents list (spec:626-665)

- 9.2-R1 Gathers the agent sessions Tauminus opened on every host the user has access to, not only the selected project.
- 9.2-R2 Groups in this order; a session sits in the first it matches: (1) **Need attention**: activity Needs input, or last result Failed or Interrupted. (2) **In progress**: Starting, Working, Cancelling…. (3) **Completed**: Idle with last result Completed or Cancelled. (4) **Idle**: Idle with no result or Unconfirmed. (5) **Unknown**: activity Unknown, never shown under Idle.
- 9.2-R3 Empty groups are hidden. Heading colours: the attention colour (Need attention), the accent (In progress), aqua (Completed), grey (Idle and Unknown).
- 9.2-R4 Each row: the agent, the session or task name, the project on its host, the time of the last update.
- 9.2-R5 Rows repeat no status word the heading gives. A row's status icon names its exact status (Needs input, Failed or Interrupted; Starting, Working or Cancelling…; Completed or Cancelled; no result or Unconfirmed) to screen readers and in its tooltip. On touch screens the word shows beside the icon.
- 9.2-R6 A result not seen yet carries an unseen mark. Needs input shows its kind when the source gives one.
- 9.2-R7 No filter bar and no search field in the Agents region. The command palette finds sessions by name, agent, host or project.
- 9.2-R8 Within a group: unseen results first, then the rest by start time, oldest first. The order is stable and never jumps with each line of output.
- 9.2-R9 Several sessions of one agent are several rows.
- 9.2-R10 Clicking a row switches to that session: it focuses the pane that holds it, even when that pane is disconnected or its agent has ended. With no such pane it opens a tab on the agent's running session. Only when that session is known to be over it says "This agent's terminal is closed."; an agent whose link was lost may still run, and it says that instead. When nothing says what became of the session, it says "No running terminal was found for this agent." When the sessions cannot be listed or the tab cannot open, it says why. It never starts a new agent. It does not expand the project in the Hosts tree, and the row is not highlighted.
- 9.2-R11 A host that lost its connection keeps its rows, with the last known result marked stale. Connection errors show apart and never replace the work status.
- 9.2-R12 The list never claims to show every AI process without discovery data. A host that cannot report says what is tracked there.
- 9.2-R13 A session looks the same everywhere. Going to a session never duplicates a process. A lost connection never makes a session disappear or look finished.

## 10 Session and app lifecycle (spec:667-722)

- 10-R1 A kept terminal ([ADR 0053](../adr/0053-session-holders.md)), and an agent in one, goes on when the app quits, crashes or updates, and on a saved host also when the connection is lost. Any other terminal lives as long as its process or connection: a remote process left behind is unverified and cannot be attached again.
- 10-R2 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* After reconnecting, verify the stored runtime instance and session ID before attaching. If either differs or the session is gone, keep the old tab and offer an explicit action to open a new session. If verification fails, keep the cached tab and show the error so the user can retry.
- 10-R3 Once a runtime that keeps sessions exists, a session can continue from another device, as rights and its multi-client support allow. Restoring a layout is separate from checking, attaching or starting processes. Deferred to #987.
- 10-R4 One user, several devices, one session: one device **controls** (sends input, sets size); the others **watch** until control moves. Deferred to #987.
- 10-R5 A watching device takes control with **Take control**. Once control transfers, the runtime accepts input and resize only from the new holder. Deferred to #987.
- 10-R6 Moving focus on one device never changes another device's view. Deferred to #987.
- 10-R7 Survival table (expected defaults):

| Event | Kept, on this computer or a host | Other local terminal or agent | Other SSH terminal or agent |
|---|---|---|---|
| Close the tab | Process ends; on a host out of reach, once it is back | Process ends | Connection closed; remote process ends |
| Network lost | Goes on | Unaffected | Connection lost; remote process unverified |
| Quit the app | Goes on, unless the user ends it in the dialog | Process lost | Connection closed; remote process unverified |
| App crash or update | Goes on | Process lost | Connection closed; remote process unverified |
| Host reboot | Process lost | Process lost | Process lost |

- 10-R8 Every "lost" case keeps layout, tabs and metadata. The tab shows that the connection or session was lost and why, and offers a new session or Resume conversation when a reference exists. The process is Unverifiable until its host confirms what happened.
- 10-R9 A tab whose folder no longer exists when restored stays in place with an error; it never moves to the home folder by itself.
- 10-R10 **Agent sleep** (optional, off by default): stops an agent session that finished and saw no interaction for a user-set time, when the agent can be resumed. Opening the tab again resumes the conversation. Never applied to a session on screen, in Needs input, or controlled from another device. Ships for plain agents of this device (#810). The exclusion of a session controlled from another device is verified with #987.
- 10-R11 Window buttons: **Minimize** goes to the taskbar (or the tray, by setting). **Close** goes to the tray by default; it can be set to quit with a confirmation. **Quit** exits for good, as its own action.
- 10-R12 In the tray, connections, agents, transfers and forwarding keep running. Restoring the window keeps tabs and panes.
- 10-R13 **Quit** lists what it affects: local terminals and agents, forwarding, transfers, SSH sessions and agents per host. It names the kept terminals apart, says that they go on and offers to end them too, and says so of no other session.
- 10-R14 On the next launch: kept terminals and agents are in their tabs again, with their screen and scrollback; other local shells and SSH terminals start new shells; a disconnected host shows its last known state; other agents must be started again by the user.

## 11 Files and the light editor (spec:724-768)

- 11-R1 Browse local and remote folders, open by path, refresh.
- 11-R2 Files, folders, symlinks and entries without permission are told apart.
- 11-R3 Search and filter by name, show or hide hidden files, copy relative or absolute path, **Reveal in tree**.
- 11-R4 Create, rename, move, copy, with name conflicts handled. The file tree offers no Delete; files are deleted from a terminal.
- 11-R5 Metadata: size, modification time, permissions, owner where the source provides them.
- 11-R6 The tree lists folders first, then files, each in alphabetical order; single click on a folder expands it, on a file opens it; chevrons on folders only; indentation with faint guides; a path at the top of the tree for its root.
- 11-R7 Tree keyboard: Up and Down move; Right expands or enters; Left collapses or goes to the parent; Enter opens.
- 11-R8 Git letters sit at the right edge; a closed folder shows how many files inside changed.
- 11-R9 Open branches are kept per project. Loading, permission errors, empty folders and retry each have their own state.
- 11-R10 Previews for text, code and images; metadata for formats that cannot be shown. A file too large or binary shows its information or can be downloaded.
- 11-R11 Editor: syntax highlighting per language, line numbers, find and replace, undo and redo, save, save as; knows encoding, line endings, read-only files, unsaved changes (ADR 0041). Enter keeps the indent and adds a level after an opener. Status bar shows language, line and column, indent, encoding, line endings.
- 11-R12 Auto save writes shortly after typing stops and can be turned off. The backend checks eligibility before starting the save and again before replacing the destination.
- 11-R13 Failed saves require manual save. A host tagged `prod` saves as any other host; the save rules for guarded and production hosts are deferred to #814 (ADR 0041 amendment). A read-only file can only be saved to a new writable path. If eligibility cannot be verified, the edits stay unsaved.
- 11-R14 Save state reads Saved with the time, Saving, Unsaved, or Not saved.
- 11-R15 Files up to 10 MB open for editing, up to 100 MB read-only; larger or binary files show their information, **Download** and **Open in terminal**.
- 11-R16 Before replacing a file, check for external changes against its last confirmed saved version or, if not saved yet, the opened version. On a conflict, keep the edits and offer Reload, Compare or Overwrite.
- 11-R17 If the transport cannot replace the existing file without deleting it first, keep the original and the unsaved edits and offer **Save as** to a new path.
- 11-R18 A remote save that fails keeps the edited content. Success is reported only once the host confirms it.
- 11-R19 The editor is a contextual view over the project's work area, not a tab. Closing it returns to the session the user was in. Unsaved content asks first. Changing view never loses edits.

## 12 Git changes and diff (spec:770-790)

- 12-R1 Finds the repository and branch. Git state is kept apart from session and agent state.
- 12-R2 Lists files by Git state (2.5), split into staged and unstaged; refreshes when the user or an agent changes a file.
- 12-R3 Diff per file and per hunk: additions and deletions, line numbers, syntax highlighting, unified and side by side, a layout that adapts when narrow. Shows the current and the original version. Binary and very large files are handled apart.
- 12-R4 Move between files, open a file to edit it, copy part of a diff, send context to an agent.
- 12-R5 Line notes on a diff are sent together, in one go, to an agent chosen in the same project. Notes are kept across view changes until sent or deleted.
- 12-R6 Viewing a diff never changes the repository. Stage, unstage and commit are separate actions; a commit needs staged files and a message.
- 12-R7 Merge, push and conflict resolution are separate actions with a review.
- 12-R8 A diff opens as a **new tab** in its project, one tab per file; opening the same file's diff again focuses that tab. The tab the user was on stays as it was; closing the diff tab returns to it.

## 13 File transfer (SFTP) and the queue (spec:792-823)

### 13.1 Transfers

- 13.1-R1 SFTP on its own, or reusing a host already signed in.
- 13.1-R2 Source and destination are local or remote, host to host included. On desktop both sides sit side by side; on narrow screens the steps are: choose the source (and the files), choose the destination, send.
- 13.1-R3 Upload and download files, folders and many items, by drag and drop or by picking files on the device.
- 13.1-R4 Browse folders, type a path, go up, refresh, create the destination folder.
- 13.1-R5 Name conflicts: **Replace**, **Skip**, **Keep both**, per file or for the whole group; undecided items keep waiting.
- 13.1-R6 View and change permissions where the account allows; report missing permission, a full disk and a missing destination. Metadata is kept when both ends support it.
- 13.1-R7 Zmodem and trzsz through the terminal when compatible.
- 13.1-R8 A transfer keeps going when the user switches terminal or project or closes Host tools.

### 13.2 The transfer queue

- 13.2-R1 Each item: name, source, destination, size, progress, result; speed and time left when there is enough data.
- 13.2-R2 Cancel one item or a group. Pause and resume where the protocol allows; otherwise the item says it must transfer again.
- 13.2-R3 Retry, see the cause of a failure, change how name conflicts are handled.
- 13.2-R4 A lost connection never marks an item complete.
- 13.2-R5 Collapsed by default, still showing total, progress and errors. Adding a job never opens the queue. Opening or collapsing it never stops a task. The status bar shows running work and opens the queue.
- 13.2-R6 Clearing the history never deletes transferred files.

## 14 Port forwarding, services and web preview (spec:825-875)

### 14.1 Tunnels

- 14.1-R1 Create, view, edit, name, duplicate, delete and save rules.
- 14.1-R2 Three kinds: **Local** (listener on the client to a service the SSH host can reach), **Remote** (listener on the host to a target on the client side), **Dynamic** (a SOCKS endpoint).
- 14.1-R3 Settings: host, bind address, listen port, destination host and port, the related project.
- 14.1-R4 Start and stop each rule; optionally start on connect and come back after a reconnect.
- 14.1-R5 Checks for invalid or busy ports, missing permission to bind, a refusal from the server. A busy port names the process that holds it when known, suggests a free port, and lets the user type another.
- 14.1-R6 Changing a running tunnel needs an explicit **Apply** or **Restart**.
- 14.1-R7 A tunnel never binds every interface when the user only needs access on this device.
- 14.1-R8 A local forward belongs to the client that runs it; another device needs its own listener.
- 14.1-R9 A saved rule, a running tunnel, and whether the target service answers are three separate facts ("Tunnel running, service not responding on dev-box:3000").

### 14.2 Services and preview

- 14.2-R1 Declare a project's services and ports; detect them where the environment allows. Link a service to a tunnel; choose another port on a conflict.
- 14.2-R2 Scan the ports listening on the host and suggest a forward in one action. A suggestion never creates a tunnel by itself.
- 14.2-R3 Open a preview from a URL or a service as a tab of the project. Reload, navigate, copy the address, open in the external browser.
- 14.2-R4 DNS errors, TLS errors, a tunnel that is not running and a service that does not respond are told apart.
- 14.2-R5 Closing a preview never stops the dev server, an agent or a tunnel.
- 14.2-R6 Endpoints are per device: the desktop's localhost is not the phone's.

### 14.3 In-app browser and Design Mode

- 14.3-R1 The preview runs in an isolated view with no access to the app: no app commands, its own cookie store, nothing it can call in the desktop.
- 14.3-R2 Remote dev servers load through Tauminus forwards. The forward checks that each request's Host header names the preview's address, so a page cannot rebind a name to reach other services.
- 14.3-R3 **Design Mode**: pick an element and send its selector, HTML and computed styles to an agent in the same project. The payload is shown before sending, with scripts, comments and hidden nodes removed and a size cap, and labelled to the agent as untrusted page content. Deferred to #811.
- 14.3-R4 A mobile emulator view shows an Android emulator, or iOS Simulator on macOS, running on the user's machine. Deferred to #811.
- 14.3-R5 Rich previews of images, PDF and Markdown open in the work area.

## 15 Snippets, autocomplete, broadcast (spec:877-901)

- 15-R1 Snippets: create, edit, delete, search, group in folders; content, description and input variables, all of which must be filled before a run.
- 15-R2 Paste a snippet into the input to edit it, or run it by an explicit action. Run on one or many sessions, with results kept apart per target.
- 15-R3 A startup snippet is not run again on each reconnect unless asked. Snippets are shared through a vault according to its rights.
- 15-R4 Autocomplete per shell and host from commands, arguments, history, snippets and literal paths. The shortcut lists files and directories inside the pane's project when the marked prompt reports its working directory. Shell integration can be turned off. [ADR 0023](../adr/0023-command-completion.md#project-file-and-directory-suggestions)
- 15-R5 On bash and sh, a suggestion from the host's history shows in dim text after the cursor; Right or End accepts it, Ctrl+Right one word. Shells with their own suggestions (fish, zsh, PowerShell) get none from Tauminus; Tab, Up, Down and Ctrl+R stay the shell's (ADR 0023).
- 15-R6 Only the source pane shows the preview. Accepting inserts text without Enter and follows the same target rules as typed broadcast input.
- 15-R7 Credential suggestions appear only at a matching prompt and need the user to pick one. Secrets are never written to output or history.
- 15-R8 Broadcast runs only when turned on and with an explicit list of receiving sessions: add or remove targets, stop, send an interrupt. It never sends a credential or input beyond what sharing allows.
- 15-R9 At a detected sign-in prompt, input including interrupts stays local. A destination at such a prompt is skipped, and the app reports the skipped input.
- 15-R10 Snippets and broadcast skip agent sessions in Needs input and report the skipped sessions, unless the user confirms that session separately.

## 16 History, logs, recording (spec:903-915)

- 16-R1 Command history by host, project, session, time and result. Copy an old command or put it into the input; searching never runs it again.
- 16-R2 Turn recording off, delete part or all of the history, set retention.
- 16-R3 Recording: start and stop, a mark while recording; replay, pause, seek, change speed, keeping the order of output and resizes.
- 16-R4 Search in logs and recordings; bookmarks and notes; import and export.
- 16-R5 An agent run's recording shows its tool calls, approvals and denials on the timeline (section 27). The approvals and denials are deferred to #814.
- 16-R6 Personal data is kept apart from team logs; viewing, notes, export and deletion follow the policy.
- 16-R7 Secret sign-in input is never recorded.

## 17 Activity and notifications (spec:917-932)

- 17-R1 One place gathers running sessions, unread output, Needs input, errors and lost connections. From an event, go straight to its host, project and tab.
- 17-R2 Notifications for agents (Needs input, Completed, Failed, Interrupted), transfers and reconnects, each by setting.
- 17-R3 Wait about 1.5 s before reporting that an agent finished, so an agent that flips between done and working raises nothing.
- 17-R4 Rate limit per session and project: about 5 s between two notifications.
- 17-R5 No notification for the pane the user is looking at on that device.
- 17-R6 Drop a notification if the user saw the session before it went out.
- 17-R7 No notification when the user cancelled or stopped the agent.
- 17-R8 Mute per session or host; sound; OS notifications; quiet mode.
- 17-R9 Patterns and regexes highlight output. A trigger runs only the action it was set up for; running a command from output must be turned on explicitly.

## 18 Keys, identities, vault, sync (spec:934-972)

### 18.1 Keys and identities

- 18.1-R1 Create, import, rename, view metadata of and delete SSH keys; passphrase, private and public key, OpenSSH certificate.
- 18.1-R2 Copy or export a public key. Exporting a private key needs an explicit action and authentication.
- 18.1-R3 Install a public key on a host already signed in, without overwriting other keys.
- 18.1-R4 An identity is a user name plus a sign-in method, used by hosts and groups and overridable.
- 18.1-R5 ssh-agent, FIDO2 security keys, keys bound to the device; touch, PIN or biometrics where supported.
- 18.1-R6 Known hosts: fingerprints, trust source, changed and revoked keys.
- 18.1-R7 Credentials can come from a password manager or secret provider without copying the secret into the vault.
- 18.1-R8 A missing credential, an expired certificate or a missing security device asks for what is needed and never switches identity by itself.

### 18.2 Vault, sync, backup

- 18.2-R1 A personal vault for hosts, identities, keys, snippets and settings. Locked and unlocked with the platform's methods; locks itself after a time or by policy.
- 18.2-R2 Locking the vault and ending a session are separate.
- 18.2-R3 Local features need no service account.
- 18.2-R4 Optional sync to a place the user controls: a folder, Git, S3. End-to-end encrypted; the user chooses what syncs and can leave credentials and keys out.
- 18.2-R5 Shared settings are kept apart from device-only data (local paths, forwarding listeners, installed fonts, layout).
- 18.2-R6 Sync status as in 2.5; retry; conflict resolution; offline changes kept; explicit rules for how deletes spread.
- 18.2-R7 Backup and restore of settings and the vault; a copy that holds secrets is protected.
- 18.2-R8 Syncing session metadata never moves a process to another machine.
- 18.2-R9 Agent modes, automation settings, agent tokens and cloud settings never sync (ADR 0038).

## 19 Collaboration and team administration (spec:974-997)

- 19-R1 Several team vaults; invite, grant, change and revoke rights. Roles per vault: admin, edit, use or view.
- 19-R2 Share hosts, settings and snippets with or without credentials, as the policy allows.
- 19-R3 Revoking blocks new use and handles live shares; it never promises to take back data already copied out.
- 19-R4 Live terminal sharing: invite a person, or share a link with an expiry; a link is view-only by default. Deferred to #988.
- 19-R5 One controller at a time: request, grant, hand over and revoke input. A participant with the control role sends input only after the owner grants it. Deferred to #988.
- 19-R6 Participants, their connection, and who holds input are shown. Deferred to #988.
- 19-R7 The owner takes control back, removes a participant, ends the share. Deferred to #988.
- 19-R8 A viewer sends no input and runs no snippet or broadcast. Deferred to #988.
- 19-R9 A lost connection or reconnect updates control and participant state. Deferred to #988.
- 19-R10 Team logs: viewing and export rights, retention. Team sign-in policy, 2FA, SSO, member lifecycle.
- 19-R11 An admin log (rights changes, shares) is searchable by those allowed and holds no secret.
- 19-R12 Admins can enforce prod guard rules for the team, and they apply to agents too. Moved to #814.

## 20 Import, export, cloud inventory (spec:999-1011)

- 20-R1 Import OpenSSH config, CSV, PuTTY, MobaXterm, SecureCRT.
- 20-R2 Preview, map fields, choose items and resolve duplicates before applying. Skipped items and fields are reported; a partial import is never reported as a full success.
- 20-R3 Cloud inventory: AWS, Azure, DigitalOcean, GCP; choose the account, project or subscription, and region. A refresh never removes customisations of saved hosts.
- 20-R4 Export hosts, groups, snippets and workspaces; credentials are not exported in clear by default.
- 20-R5 Import and export never connect, run commands or install software by themselves.

## 21 Host tools (spec:1013-1025)

- 21-R1 One surface for desktop and mobile with five parts: **Hosts**, **SFTP**, **Keys & vaults**, **Tunnels**, **Terminal tools** (snippets, session logs).
- 21-R2 The target host is always chosen and its connection state visible before an action.
- 21-R3 Opening Host tools never leaves the workspace. On desktop it is a large dialog over the workspace; on a small screen it is full screen with a back stack from detail to group.
- 21-R4 Adding or editing from Host tools happens inside Host tools, never in a second stacked dialog.
- 21-R5 Closing Host tools never stops a transfer, tunnel or agent, and returns to the exact tab, pane and position. Running tasks stay visible somewhere.

## 22 Settings and updates (spec:1027-1102)

### 22.1 Access and structure

- 22.1-R1 Opens from the app menu, the command palette, a shortcut, the end of the sidebar or rail, or **Host settings** in the launcher (the Terminal group, scoped to the current host). One Settings dialog.
- 22.1-R2 Search by name, keyword or group.
- 22.1-R3 Groups and contents:
  - Appearance: theme **System, Dark, Light** (System follows the OS), interface font, size, density, reduced motion, language (English or Vietnamese for the settings catalog and main navigation, #810). Interface font is separate from the terminal font.
  - Workspace & navigation: restore last workspace or new local terminal at launch, layout and reset, tree state, rail, Agents, Close and Minimize behaviour.
  - Terminal: monospace font, size, line height, ligatures, colour scheme, cursor, scrollback, copy and paste, bell, shell integration, default shell per host, clipboard access.
  - Connections & hosts: defaults for reconnect, timeout, keepalive, jump host or proxy, inherited identity; links to a host's settings and to running preflight again.
  - Agents & sessions: agent CLIs found, executables and arguments, restore, status sources, agent modes (section 27).
  - Files & transfers: hidden files, open and preview behaviour, editor and auto save, conflict confirmation, default destination folder, concurrent transfers, queue history.
  - Notifications: Needs input, completed, failed, transfer, connection; sound, OS notifications, mute, quiet mode.
  - Keyboard shortcuts: search commands, view and edit, conflict detection naming the clashing command, reset; keys for the app told apart from keys passed to the terminal.
  - Security, vault & sync: auto-lock, identities and known hosts, secret sources, sync scope and status, conflicts; links to the tools that manage them, never a second form.
  - History & recordings: on or off, retention, storage location, export, deletion with an explicit scope.
  - Updates & dependencies: see 22.3.
  - About & diagnostics: version and build, environment, support links; view and copy diagnostics with addresses, user names and secrets removed. Logs are never sent by themselves.

### 22.2 Scope and when a change applies

- 22.2-R1 **App** holds shared values. **Host** inherits App or **Overrides** it; removing the override brings back the App value. A change in Host scope never changes the App value.
- 22.2-R2 **Stored on the host**: a setting that belongs to the host itself is shared by every device that connects, is marked as such in Settings, and can be changed only while the host is connected. No setting is stored there now: the default runtime is withdrawn, its stored file is left on the host unread, and overridden agent screen rules are deferred to #986.
- 22.2-R3 Settings shows where each value comes from and which settings apply to the whole app or to one device. A font missing on a device uses its fallback and says so.
- 22.2-R4 Reset per group within the selected scope, keeping settings outside it.
- 22.2-R5 Each setting says when it takes effect: now, after **Apply**, in new sessions, after a reconnect, after a restart. Instant settings preview; settings that need Apply show an unsaved state; cancelling with pending changes asks whether to keep or drop them.
- 22.2-R6 Shortcuts follow the platform (Ctrl on Windows and Linux, ⌘ on macOS). The label shown always matches the key that works.

### 22.3 Updates

- 22.3-R1 The app update and the host dependency check are separate actions.
- 22.3-R2 Application update (this device): current and latest version, release notes, Check for updates, download progress, errors and retry, Up to date, Offline, **Ready to restart**. The restart can be postponed.
- 22.3-R3 Before the restart, the sessions and tasks it affects on this device are listed (local terminals and agents, transfers, forwarding, SSH sessions). It never says that everything is safe.
- 22.3-R4 Host dependencies (choose the host first): the agent CLIs with version, time of the check, install source, compatibility, status as in 2.5.
- 22.3-R5 A failed check keeps the last known data and differs from "not installed".
- 22.3-R6 Users install and update agent CLIs themselves on the chosen host.
- 22.3-R7 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* With sessions running, the impact is shown and the update can be postponed or continued; the tmux server is never killed and the runtime never restarted by itself.
- 22.3-R8 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* A runtime that can hand sessions over keeps them through the update. Otherwise the sessions that would be lost are listed first.
- 22.3-R9 Users can retry a failed check.
- 22.3-R10 Results go into the same inventory as preflight (4.5).
- 22.3-R11 Each agent CLI row shows its status and its install source when known. **Open instructions** shows how to update it manually.
- 22.3-R12 Cases to handle: up to date, update available, host offline, missing permission, check failed.

## 23 Desktop and mobile (spec:1104-1134)

- 23-R1 Same model of hosts, projects and sessions and the same features, as far as each device allows; a layout per device, never a shrunken desktop. Features that depend on hardware or the OS state their conditions.
- 23-R2 Mobile bottom navigation: **Terminal**, **Agents**, **Hosts**, **More**.
- 23-R3 Terminal tab: the open session; its header names the tab, opens a sheet of the project's tabs and panes, swipes to the previous or next tab, and has a New tab button that opens the launcher (7.2).
- 23-R4 Agents tab: the same groups as on desktop, with a badge counting agents in Needs input.
- 23-R5 Hosts tab: hosts with their connection state, projects as cards with their markers and tabs; a project's menu opens its Files and Changes; Add host at the end.
- 23-R6 More tab: Files, Changes, Ports and forwarding, transfers, preview, Host tools, Settings, session sharing (deferred to #988), Start.
- 23-R7 Extra terminal keys and an area for writing long prompts; that area shows the target host and project before sending to the selected pane. Copy and paste, picking files and images, voice input where the device supports them. Picking files from the device and voice input are deferred to #990.
- 23-R8 When the OS suspends the app: state is kept, and the app reconnects on return. Processes on a host are told apart from tasks that need the client running (a transfer from the device, a local forward). Deferred to #990.
- 23-R9 A push message carries only a wake-up (31). By setting, the notification shown can hold no details, only "a session needs you", so project names and agent output never show on the lock screen. Deferred to #991.
- 23-R10 Opening a session also open on the desktop follows the control and watch rules of section 10. Deferred to #987.
- 23-R11 Nothing works only on hover. Landscape works; the on-screen keyboard never covers an input or the continue button.

## 24 Interaction and accessibility (spec:1136-1151)

- 24-R1 Every main feature works by keyboard, resizing work areas included.
- 24-R2 A dialog keeps focus inside while open and returns it to where it was opened from when closed. Escape closes when that is safe. Unsaved content asks before closing.
- 24-R3 Icon controls have names for screen readers. Status is never told by colour alone.
- 24-R4 An unavailable action stays visible and gives its reason where needed.
- 24-R5 The OS setting for reduced motion is respected.
- 24-R6 An empty state always leads to an action: no host → Add host; no project → Open folder; no session → New terminal; no changes → a clean state; an access error → Retry or fixing permissions.
- 24-R7 The app's own content is kept apart from terminal output; characters a CLI renders are never changed.

## 25 Rules that apply everywhere (spec:1153-1178)

- 25.1 Saved configuration, the client connection, the remote process and a running task are four separate states.
- 25.2 A state is shown only with data that confirms it; without that data the app says Unknown or "last known at…".
- 25.3 Overwriting or deleting data, ending a process, changing rights and running a command on several targets always state their scope.
- 25.4 A command with a large impact on a production host shows the command and its project and asks the user to type the host name. This holds for commands an agent runs as well as commands a person types (section 27). Deferred to #814.
- 25.5 Losing the network or a permission keeps unsaved data and reports the cause; a failed action is never reported as done.
- 25.6 Viewing a file or a diff, changing project, closing a preview or a dialog, or collapsing the queue runs no command, changes no data on the host and changes no task's lifecycle.
- 25.7 Nothing is installed, upgraded or reconfigured on a host, and no session is ended, by itself.
- 25.8 No agent gains rights by itself. Orchestration (worktrees, fan-out, workers an agent starts, automations) runs only on the user's action or an automation the user set up. Fan-out, workers and worktrees an agent creates are unavailable until a runtime exists ([ADR 0052](../adr/0052-remove-tmux-and-herdr.md)). A worker never gets more rights than the agent that started it. Automations are deferred to #808. An automation always runs supervised and never targets a host the prod guard protects (sections 26, 27, 29). The prod guard clause is deferred to #814.
- 25.9 Every action targets the right host and scope.
- 25.10 "Not known" is never shown as "stopped", "done" or "succeeded".

## 26 Worktrees and the task loop (spec:1180-1207)

- 26-R1 A worktree per task, on this computer or on a remote host, with its own branch and folder. The user chooses the agent and the host for each worktree. A project can declare setup commands that run in a new worktree.
- 26-R2 A worktree is created on the user's action, from New tab, from the palette or from an issue (section 29, deferred to #809). It shows in the tree under its project. *Creation by an agent through the `tauminus` command is deferred until a runtime exists ([ADR 0052](../adr/0052-remove-tmux-and-herdr.md)).*
- 26-R3 *Deferred until a runtime exists ([ADR 0052](../adr/0052-remove-tmux-and-herdr.md)).* Fan-out: one prompt sent to several agents, each in its own worktree, with a view that compares their results and diffs.
- 26-R4 *Deferred until a runtime exists ([ADR 0052](../adr/0052-remove-tmux-and-herdr.md)).* The `tauminus` command: an agent can create worktrees and start workers through it. A worker stays on its parent's host and project, never gets more rights than its parent (never YOLO). No limit caps how many workers run at once; #807 revisits that.
- 26-R5 *Deferred until a runtime exists ([ADR 0052](../adr/0052-remove-tmux-and-herdr.md)).* Starting a run with orchestration enabled authorizes it for that run and project, including the project's configured setup commands. The backend verifies each request against the authorized parent session. The grant ends when the run ends or the user revokes it.
- 26-R6 Review loop: the diff of a worktree (section 12), line notes sent back to the agent, a drafted commit message and pull request from the diff, failing checks and review comments sent back to the agent (section 29). Sending failing checks and review comments is deferred to #809.
- 26-R7 An agent run can be replayed from its recording, with its tool calls on the timeline (section 16).
- 26-R8 Removing a worktree asks first and states whether its branch and changes are kept.
- 26-R9 Worktrees isolate files, not shared resources: two worktrees can still compete for a port, a database or a service, and the app says so when it sees a conflict.

## 27 Agent modes and safety (spec:1209-1242, ADR 0038)

- 27-R1 Interactive starts use Normal mode unless a local full access grant applies. Normal mode uses the CLI's approval settings. Grants stay on this device and never sync.
- 27-R2 Interactive starts on saved hosts use Normal mode, until 27-R3 brings supervised mode back for guarded hosts. Full access (YOLO) applies only to selected tools on This computer. The user confirms the grant in a native dialog that names this computer and the tools. The web view cannot grant it.
- 27-R3 The prod guard covers agents. On a guarded host the agent runs only in supervised mode, and full access is refused. Deferred to #814.
- 27-R4 On a guarded host every shell command an agent's tool call would run is checked by the same rules as a typed command, through the agent's approval step. A flagged command waits for confirmation on the desktop or the phone. Other tools (file edits, MCP calls) go through the CLI's supervised approval. Deferred to #814.
- 27-R5 If the check is missing, fails, times out or cannot verify the current policy revision, the call is denied. Approval from an older revision requires another check. If the policy owner is offline, the agent gets the reason and the refused call is not replayed on reconnect. Deferred to #814.
- 27-R6 An agent CLI that cannot enforce the required approvals or disable unsupported tools cannot run on a guarded host. Deferred to #814.
- 27-R7 Normal mode adds no approval flags. When supervision is required, the adapter supplies the approval flags it supports. Codex uses flags for stable releases before 0.149.0. Newer releases need a verified helper and an exact version match. For each CLI, a test checks that an edit to the agent's own settings file cannot turn required approvals off; a CLI where it can is treated as having no approval step.
- 27-R8 Agent sessions get no agent forwarding, no password fill and no vault secret in their environment.
- 27-R9 Agent CLI tokens stay in the vault. Copying a token to a host needs a per-host confirmation that warns when the host has other users. Tokens never sync.
- 27-R10 Every tool call, approval and denial is recorded as a sealed event, written even while the vault is locked. Deferred to #814.
- 27-R11 `@skill` invokes a skill the agent CLI provides.

## 28 Chat view (spec:1244-1255)

Deferred to #811.

- 28-R1 Each agent session can show the **raw CLI** (default) or a **chat view**.
- 28-R2 The chat view is a second process that resumes the same conversation from the agent's structured output; switching view stops one and resumes the other. An agent without a structured mode and resume is CLI only, and the view says so.
- 28-R3 The chat view is never built by reading the CLI's screen.
- 28-R4 Chat content is rendered without raw HTML and sanitised; links ask before opening; remote images do not load.
- 28-R5 Line notes from a diff go to the CLI as a paste and to the chat view as a message.

## 29 Forges and automations (spec:1257-1273)

- 29-R1 GitHub and Linear: issues listed per project, a worktree started from an issue, commit messages and pull requests drafted from the diff, failing checks and review comments sent to the agent. Tokens are vault records the web view never reads back. Deferred to #809.
- 29-R2 Automations: GitHub, Linear and Slack events, schedules and webhooks can start an agent run. Deferred to #808.
- 29-R3 Without a hosted service, the app polls through the user's own `gh` and `linear` CLIs. Webhooks need the Hub, self-hosted or hosted (section 31). Deferred to #808.
- 29-R4 Webhooks are checked by HMAC in constant time, with a replay window and an idempotency key per delivery. Deferred to #808.
- 29-R5 Only listed actors can trigger a run (for example repository members). Deferred to #808.
- 29-R6 A triggered run is always supervised, never targets a guarded host, and never runs in full access. Deferred to #808.
- 29-R7 Automations are separate from triggers (17): a trigger acts on terminal output, an automation on outside events. Deferred to #808.

## 30 Cloud machines (spec:1275-1284)

- 30-R1 A cloud VM per worktree, created through the user's own cloud CLI (`aws`, `gcloud`, `az`, `doctl`) on the desktop. The VM never receives the user's cloud credentials.
- 30-R2 Each VM has a quota, an expiry and a tag; leftover tagged VMs are listed at start for cleanup. An agent cannot create a VM without the user's approval.
- 30-R3 The VM's host key is pinned from its console output, never trusted on first use.
- 30-R4 The hosted offering (section 31) can provide managed VMs instead.

## 31 Hosted and self-hosted services (spec:1286-1316, ADR 0039)

- 31-R1 The desktop app works fully with no service.
- 31-R2 The relay lets phones and devices reach hosts behind NAT: self-hosted or hosted. Push notifications for the official phone apps go through keys the publisher holds, so they come from the hosted relay only. With a self-hosted relay the official apps fetch updates when opened; a self-built app can use its own push keys. Deferred to #987 (reaching hosts) and #991 (push keys).
- 31-R3 The Hub for teams (section 19): self-hosted or hosted.
- 31-R4 Webhook intake and automations that run while the laptop is closed: on a self-hosted Hub or hosted; without either, the app polls through the user's own CLIs. Deferred to #808.
- 31-R5 Cloud VMs: through the user's own cloud CLI for free, or managed VMs in the hosted offering.
- 31-R6 The relay and the Hub keep end-to-end encryption: they store and log only ciphertext and wrapped keys; their operator cannot read vault contents, terminal output or agent transcripts. The relay part is deferred to #989.
- 31-R7 Webhook intake and automations necessarily read event payloads and hold the tokens the user grants; a managed VM runs the user's code on the operator's machines. Each says so where the user turns it on, and keeps only what it needs. The webhook intake and automation part is deferred to #808.
- 31-R8 Push payloads carry only a wake-up; content is fetched over the encrypted channel. Deferred to #991.
- 31-R9 Pairing a device uses a QR code with a short code to compare; each device can be revoked. Deferred to #987.
- 31-R10 A phone's approval is signed by its device key and bound to the exact action, with a nonce and a short expiry; approving on a guarded host needs biometrics on the phone. Deferred to #987.
- 31-R11 A self-hosted deployment and the hosted one speak the same protocol; moving between them is a setting.

# Part 2. Cross-cutting rules every feature must respect

Each rule lists its source. Treat these as acceptance criteria on every issue.

## 2.1 Honesty of status

- H1 A state is shown only with data that confirms it; otherwise Unknown or "last known at…" (25.2). "Not known" is never shown as stopped, done or succeeded (25.10). No result means not known, never success (2.2).
- H2 Saved configuration, client connection, remote process and running task are four separate states (25.1). Host status keeps two axes apart: connection and freshness (2.4).
- H3 No timer and no silence changes agent status; only evidence does (ADR 0037). Closing a tab is not Completed; a lost connection is not Cancelled or Interrupted; a live process is not Working.
- H4 A lost connection marks data stale or Cached with its time and never makes a session disappear or look finished (4.6, 9.2). Only the host that holds a process can prove it exited (2.5).
- H5 A failed action is never reported as done (25.5). Success of a remote save is reported only once the host confirms (11). A lost connection never marks a transfer complete (13.2). A partial import is never reported as a full success (20). A failed dependency check differs from "not installed" (22.3).
- H6 A missing capability shows as unavailable with its reason, never as faked (9.1, 24). An unavailable command gives its reason and never pretends to run (7.6).
- H7 The same status words and icons everywhere; the Needs input count is one number everywhere (2.3). Unseen is per device (2.2).
- H8 Explain status always names source, rule, evidence and rule-set version (2.3).

## 2.2 Never losing sessions or work

- S1 Changing context (project, dialog, tree collapse, Host tools, queue, preview) never closes a session, stops an agent, cancels a transfer or stops a tunnel (1, 7.4, 13.2, 14.2, 21, 25.6).
- S2 Viewing a file or a diff runs no command and changes nothing on the host (12, 25.6).
- S3 Session identity is host + the id Tauminus gives the session. Going to a session never duplicates a process; restoring never starts another agent and never reruns a task; sessions are never merged (1, 7.5, 9.1, 9.2).
- S4 *Withdrawn by [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).* After reconnect, verify runtime instance and session ID before attaching; on mismatch keep the old tab and offer an explicit new session (10, ADR 0017 amendment).
- S5 A command that may already have changed the host is never sent again by itself (4.6). A refused agent call is not replayed on reconnect (27).
- S6 Every "lost" case keeps layout, tabs and metadata (10). A tab whose folder is gone stays in place with an error (3, 10).
- S7 Reconnecting never changes the selected host, tab or pane (4.6). Input is locked in a pane showing old data (4.6).
- S8 Losing the network or a permission keeps unsaved data and reports the cause (25.5). Editor edits survive failed saves and view changes (11).
- S9 Close, Quit, app restart and Delete host list what they affect and claim that a session survives only of a kept one (4.1, 7.1, 10, 22.3).
- S10 A webview remount must not close a session: long-lived objects live outside React (ADR 0001).

## 2.3 Nothing happens on a host by itself

- N1 Nothing is installed, upgraded or reconfigured on a host, and no session is ended, by itself (25.7, 4.5, 22.3). Tauminus never ends, restarts or replaces a session it did not open.
- N2 A background connection never answers a prompt (4.6).
- N3 The only preflight change is an agent hook entry after the user's yes, listed in host settings for removal (4.5, ADR 0037). Tauminus does not write user config on the host without asking.
- N4 Import and export never connect, run commands or install software (20). A port-scan suggestion never creates a tunnel (14.2). Deleting a host or removing a project deletes nothing on the machine (4.1, 5).
- N5 Nothing found on a host creates a project, and no session is moved to another project by a guess (5, 6).

## 2.4 Targets and scope

- T1 Every action that runs a command, starts an agent, reads or writes a file or forwards a port has a definite target host and project, visible before the action (1, 21, 25.9).
- T2 Overwrite, delete, ending a process, changing rights and multi-target commands always state their scope (25.3).
- T3 Multi-line paste and input sent to another session always show the target (8).
- T4 Matching and placement stay within one host; never across hosts by name (6.2). Endpoints are per device (14.2).

## 2.5 Prod guard

Issue #815 takes the prod guard out of the first release, and #814 brings it back. A production host keeps its `prod` tag as a visual cue only. G3 stays in force.

- G1 A guarded host (`prod` tag or guard set On) checks every Enter; a multi-line paste always asks; the dialog shows the exact command and host; Cancel has focus (ADR 0006). Deferred to #814.
- G2 A command with a large impact on a production host shows the command and its project and asks the user to type the host name, for typed and agent-run commands alike (25.4). Deferred to #814.
- G3 Every path that types into a pane goes through `TerminalController.type` so the history sees it: snippets, startup snippets, broadcast, trigger send, completion and suggestion accept (ADR 0011, 0012, 0020, 0023). The AI command path left with the AI assistant (ADR 0022).
- G4 The guard never logs a line it checks (ADR 0006). A refused command is never recorded in history (ADR 0008). Deferred to #814.
- G5 On a guarded host agents run supervised only; every shell command of a tool call is checked by the same rules; the helper fails closed; a policy change invalidates a held approval (27, ADR 0038). Deferred to #814.
- G6 Automations and triggered runs are always supervised, never target a guarded host, never run in full access (25.8, 29, ADR 0039). Deferred to #808 with automations.
- G7 Auto save is off on guarded and production hosts (11, ADR 0041). Deferred to #814.
- G8 A cloud tag never sets `prod`; only the user does (ADR 0032). A host waiting for sync review keeps the guard on without allow patterns (ADR 0030); this part is deferred to #814.
- G9 Admin-enforced guard rules apply to agents too (19). Moved to #814 with 19-R12.

## 2.6 Agents and input

- A1 No agent gains rights by itself. Orchestration runs only on the user's action or an automation the user set up, and what needs a runtime is unavailable until one exists ([ADR 0052](../adr/0052-remove-tmux-and-herdr.md)). A worker never gets more rights than its parent (25.8, 26).
- A2 No automatic input goes into a session in Needs input without a confirmation for that session. Re-check status at the point of sending; skip Unknown or cached and report why (9.1, 15, ADR 0038). Idle does not authorise sending (2.1).
- A3 When you open an agent on a saved host, the CLI controls approvals. Full access (YOLO) needs confirmation in a native dialog that names this computer and the tools. The grant stays on this device and never syncs. The web view cannot grant full access (27).
- A4 Agent sessions get no agent forwarding, no password fill, no vault secret in the environment (27).
- A5 Every tool call, approval and denial is a sealed event, written even while the vault is locked (27). Deferred to #814 with 27-R10.
- A6 Chat view is never built from the CLI's screen; content is sanitised, links ask, remote images do not load (28). Design Mode payloads are labelled untrusted (14.3). Deferred to #811.
- A7 Broadcast input at an authentication prompt stays local; destinations at such a prompt are skipped and reported (15, ADR 0012).

## 2.7 Secrets and trust boundaries

- X1 Secrets never reach the webview, logs, crash reports, output or history (ADR 0007, 0008, spec 15, 16). Secret sign-in input is never recorded.
- X2 Tokens (forge, agent CLI, sync, S3) are vault records the webview never reads back (29, ADR 0030). The AI key left with the AI assistant (ADR 0022). Agent tokens never sync; copying one to a host needs a per-host confirmation (27).
- X3 Never synced: agent modes, automation settings, agent tokens, cloud settings, the identity share flag (18.2, ADR 0030, 0038). Credentials are not exported in clear by default (20).
- X4 A changed or revoked host key blocks; a trusted key is never replaced automatically (4.2, ADR 0004). A VM's host key is pinned from console output (30). Identity is never switched by itself (18.1).
- X5 Clipboard: no session may read or write the system clipboard by default (8).
- X6 Hosted relay and Hub store and log only ciphertext and wrapped keys; push carries only a wake-up; each hosted part has a canary test (31, ADR 0039). The relay part is deferred to #989 and the push part to #991. The app works fully with no service (31, ADR 0002).
- X7 Host-written content is hostile input: names from servers are sanitised before becoming local paths; no transfer starts before the user agrees; nothing sent to a host can run as a shell line (ADR 0010, 0025, 0026, 0031). Marks and prompts a host prints gate convenience, never a secret (ADR 0023).
- X8 The backend, not the view, makes security decisions: presence check, password fill, file dialogs, updater, full access (ADR 0009, 0021, 0026, 0033, 0038). The AI leave decision left with the AI assistant (ADR 0022). The guard policy decision returns with #814.
- X9 A tunnel never binds every interface when only this device needs access; non-loopback binds are marked (14.1, ADR 0010).
- X10 Diagnostics are copied with addresses, user names and secrets removed; logs are never sent by themselves (22.1).

## 2.8 Interaction and accessibility

- I1 Every main feature works by keyboard, resizing included (24). A terminal or agent opens fully by keyboard (7.6). The editor is not a keyboard trap: Esc then Tab leaves it (ADR 0041).
- I2 Dialogs trap focus and return it on close; Escape closes when safe; unsaved content asks first (24).
- I3 Icon controls have screen-reader names. Status is never told by colour alone (24). Agents list icons name their exact status to screen readers and in tooltips; on touch the word shows (9.2).
- I4 An unavailable action stays visible with its reason (24).
- I5 Reduced motion is respected (24). No `backdrop-filter`, no `filter`. The only repeating animation is a busy spinner: 16 px or less, `transform` only, outside the terminal surface, stopped under reduced motion (`docs/design.md`).
- I6 Every empty state leads to an action (24).
- I7 App content is kept apart from terminal output; characters a CLI renders are never changed; nothing is injected into the terminal area; no pane title bar (24, 7.1). Suggestions are decorations, never buffer writes (ADR 0023).
- I8 App shortcuts leave shell keys alone; labels always match the binding in effect; Settings names clashes (7.3, 22.2, ADR 0040).
- I9 Nothing works only on hover; coarse pointers get 40 px targets; landscape works; the on-screen keyboard never covers an input (23, `docs/design.md`).
- I10 Validation shows at the wrong field, never as one generic toast (4.4). Add or edit inside Host tools never opens a second stacked dialog (21). One Settings dialog (22.1).
- I11 Text tokens keep 4.5:1 contrast on every surface; UI uses design tokens, never raw colours (`docs/design.md`).

## 2.9 Engineering rules

- E1 Terminal bytes and editor text never enter React state (ADR 0001, 0041, AGENTS.md).
- E2 Dependency direction and the adapter edge list hold; the domain stays pure (ADR 0003, AGENTS.md).
- E3 Only `src/ipc` imports `@tauri-apps/*`; bindings are regenerated after IPC changes (AGENTS.md).
- E4 Every behaviour change ships with tests; every new source file carries the SPDX header; new dependencies state purpose, license and maintenance status (AGENTS.md).
- E5 Everything read from a file, a host or a remote is bounded and validated (the limits are in each ADR).
- E6 The performance budgets of `docs/benchmarks.md` are regression gates: dropped frames under 5%, input latency under 50 ms at p99, webview RSS stable within 50 MB.
