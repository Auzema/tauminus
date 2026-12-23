# ADR 0043: Installing tmux and Herdr Core on a host

- Status: accepted, amended 2026-12-04 (the Homebrew path is manual only, accepted by the repository owner on 2026-12-04) and 2026-12-05 (Alpine, multicall layouts and FreeBSD are manual only, accepted by the repository owner on 2026-12-05) and 2026-12-11 (the typed host name on a `prod` host is deferred to #814), see the last sections; superseded by [ADR 0052](0052-remove-tmux-and-herdr.md) on 2026-12-22
- Date: 2026-12-01

## Context

[Spec 4.5](../spec.md#45-preflight-and-environment) offers **Install tmux**
and **Install Herdr Core** when preflight finds no runtime. [Spec
22.3](../spec.md#223-updates) adds updates from Host tools. Both say the same
four things: the install runs only on request, goes through the method that
fits the OS and the existing install source, ends with a version check, and
never replaces a manual install with another mechanism. [Spec
25](../spec.md#25-rules-that-apply-everywhere) rule 7 forbids any install,
upgrade or reconfiguration that the user did not start.

The code installs nothing today. `crates/tauminus-app/src/tmux.rs` fails with
`NotStarted` ("is it installed, and on the login shell's PATH?") and stops.
[ADR 0017](0017-reconnect.md) names tmux as the thing that keeps the work. The
plan adds a `HostExec` port (run an argv on a host, output capped at 1 MiB, 15
s deadline by default) and a preflight that reads the host through it.

An install changes a machine the user may share, and it runs as root or as the
owner of a package prefix. The decisions below bound what Tauminus may run
there and what it trusts.

## Decisions

### One action, one confirmation, one list of commands

An install or update starts only from a click on **Install** or **Update** in
the launcher, Add host or Host tools, on the host the click names. Nothing
else reaches the install code:

- Preflight, the inventory refresh, a reconnect, a wake, a restore and sync
  run read-only probes. They have no call into the install path. A test runs
  each of them against a `HostExec` fake and fails if any executed argv is in
  the install set (plan requirements 4.5-R6 and 4.6-R9: "Preflight and every
  background check never upgrade a runtime" and "A background connection never
  ... installs"; spec 25.7).
- Agents and the `tauminus` command have no install call ([ADR
  0038](0038-agents-on-guarded-hosts.md)). A worker never gains it.
- The backend builds an install plan and keeps it as a single-use approval.
  The plan carries: host id, the effective account (the uid the commands run
  as, after `sudo -n` or the Homebrew owner is resolved), the guard policy
  revision of the host, the inventory revision, the package manager and the
  package, the approved scope (below), and a SHA-256 digest of the ordered
  argv list. The dialog shows the argv list verbatim with the host name and
  that account.
- The run call takes the plan id. The backend claims the plan with one atomic
  state change from `open` to `claimed`. One claim wins. A second call with
  the same id, from the same or another window, is refused and runs nothing. A
  claimed plan is never reopened, whatever the outcome.
- Between the click and the first command the backend recomputes host id,
  account, policy revision, inventory revision, package manager, package and
  the argv digest. The recompute reads the host (`id -u`, the manager's path)
  and the guard policy, and changes nothing. Any difference rejects the run
  before a command executes. A plan also expires 5 minutes after it was built.
- On a rejection the dialog closes the run view and shows what differs ("The
  account changed from deploy to root", "The host's guard policy changed",
  "The host changed since this plan") and the old and new values. It offers
  **Review again**, which builds a new plan and asks for a new confirmation,
  including the typed host name on a `prod` host. A rejected plan is never
  executed in part.
- A host with the `prod` tag also asks the user to type the host name, as for
  any large-impact command (spec 25 rule 4, [ADR 0006](0006-prod-guard.md)).

An install needs a live link. In any Connection state other than Connected
(Connecting, Reconnecting, Needs attention, Unreachable, Disabled), the
buttons are disabled and say why. The cached inventory stays visible with its
time.

### Methods per OS family

Preflight reports the OS family. The method is the package manager of that
family, run by the host. Tauminus downloads no file, runs no `curl | sh`,
starts no source build of its own and installs no language package (npm, pip,
cargo). The package manager checks signatures against keys the host already
trusts (repository keys, checksums of bottles).

Installing a package also installs the dependencies the manager resolves for
it. The dialog says so for every family. Homebrew can additionally compile
from source and change other formulae, so its scope is spelled out below.

| Family | Install | Update | Permission |
|---|---|---|---|
| Debian, Ubuntu (apt) | `apt-get update`, then `apt-get install -y tmux` | `apt-get update`, then `apt-get install -y --only-upgrade tmux` | root |
| Fedora, RHEL family | `dnf install -y tmux` (`yum` when `dnf` is absent) | `dnf upgrade -y tmux` | root |
| SUSE | `zypper --non-interactive install tmux` | `zypper --non-interactive update tmux` | root |
| Alpine | manual only (see the amendment of 2026-12-05) | manual only | root |
| Arch | `pacman -S --noconfirm --needed tmux` | refused | root |
| FreeBSD | manual only (see the amendment of 2026-12-05) | manual only | root |
| macOS with Homebrew | `brew install --force-bottle tmux` | `brew upgrade --force-bottle tmux` | the user who owns the prefix, never root |
| macOS with MacPorts | `port install tmux` | `port upgrade tmux` | root |

`DEBIAN_FRONTEND=noninteractive` is set for apt. Both Homebrew commands run
with `HOMEBREW_NO_INSTALL_UPGRADE=1` and
`HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK=1`. Commands run in the order shown.
The first non-zero exit stops the plan.

### Homebrew scope

By its documentation, `brew install` upgrades an installed but outdated
formula and, with outdated dependents or broken linkage present, runs `brew
upgrade` or `brew reinstall` on them. `--force-bottle` installs from a bottle
when one exists. Homebrew documents no option or variable that forbids a
source build, so Tauminus cannot guarantee that none happens.

The plan therefore carries an explicit scope:

- It runs `brew install --dry-run --force-bottle tmux` (or `brew upgrade
  --dry-run --force-bottle tmux`) while it is built. The dry run changes
  nothing. Its list of formulae to install or upgrade is the approved scope
  and is shown in the dialog.
- The two environment variables above turn off the upgrade of an already
  installed formula and the upgrade or reinstall of dependents. The list then
  holds the target (tmux, which an Update lists because it is installed) and
  any dependency that is not installed yet. A list with any other formula,
  such as an installed dependency or a dependent, is refused ("Homebrew would
  change other packages"). The dialog then shows the manual instructions.
- The dialog states that Homebrew may compile a formula from source when no
  bottle exists for this macOS, that a compile runs the formula's build steps
  and can pass the 10 minute deadline, and that the user confirms this scope.
- The run repeats the dry run as its first step. A list that differs from the
  approved scope aborts the run before the install command, like any other
  rejection above: the dialog shows what differs and offers **Review again**.
  The manual instructions appear only for a mismatch found when the plan is
  built.

The scope of the other managers is the package and the dependencies the
manager resolves. Their dry-run output is not read, which is a known gap
recorded under Consequences.

Root means uid 0, or `sudo -n`. The plan probes `sudo -n true` while it is
built, which changes nothing. Tauminus never types a password into `sudo` or
`su`, and never stores one for this. A host where `sudo -n` asks for a
password gets the refusal below. The user can copy the command and run it in a
terminal tab, where they type the password themselves.

Arch refuses an update because the supported way to refresh its index is a
full system upgrade, and a single-package upgrade against a stale index leaves
the system in a state the distribution does not support.

No package-manager source for Herdr Core is known. **Install Herdr Core** and
its update stay Unsupported on every family, and the dependency shows the
manual instructions. The licence and protocol check of Herdr is recorded by
ADR 0044 (pull request 254). Until that ADR names a source, Install and Update
of Herdr Core stay Unsupported. The install path of this ADR serves tmux only
until then.

### The existing install source decides

Before it offers a command, the plan finds the owner of the binary that
`command -v tmux` resolves:

- A package manager owns it (`dpkg -S`, `rpm -qf`, `apk info -W`, `pacman
  -Qo`, `pkg which`, `brew --prefix tmux`, `port provides`): only that manager
  updates it.
- A Nix store path, a conda or asdf prefix, `~/.local`, a path under
  `/usr/local` that no manager owns, or any binary whose owner cannot be
  determined counts as a manual install. Install and Update are both refused.
  The dependency shows the path, the version and the manual instructions.
- No `tmux` on `PATH`: the manager of the OS family installs it.

A second copy is never added beside a manual one, because a second copy
changes which binary `PATH` finds and which version a running server meets.
Replacing a manual install is the user's own step.

### Cases that are refused

Each refusal shows its cause, the manual instructions for the family, and the
ways forward of spec 4.5: retry, another runtime, or a plain terminal.

| Case | Reason shown |
|---|---|
| Windows host, or an OS not in the table (NixOS, Gentoo, Void, OpenBSD, unknown) | no supported method on this OS |
| Alpine, or a host whose basic tools are BusyBox, toybox or another multicall binary | install tmux yourself (manual only) |
| FreeBSD | install tmux yourself (manual only) |
| Not root and `sudo -n` fails | needs root, `sudo` asks for a password |
| Homebrew absent, or the prefix is not writable by the user, or the user is root | no usable Homebrew |
| Homebrew dry run lists a formula other than tmux and its missing dependencies | Homebrew would change other packages |
| Plan rejected at the claim (account, policy, inventory, package or digest changed, expired, or already claimed) | the host or the approval changed |
| Manual or unowned binary (above) | managed outside a package manager |
| Arch update | needs a full system upgrade |
| Link not Connected | no live link |
| Another install running on the same host (below) | install in progress |
| Plan built from an older inventory | host changed since the plan |

A refusal runs nothing on the host. A plan whose probe fails keeps its cause
in the dialog and writes nothing to `state.db`.

### A run, its log and its end

- The run starts one `HostExec` call per command, with a 10 minute deadline
  for the whole plan in place of the 15 s default. Output streams to the
  dialog line by line. The dialog keeps the last 1 MiB and marks a cut. After
  120 s with no output it says "Still running".
- The log is device-only. It is never synced and never sent anywhere
  automatically. The user can copy it.
- Success needs two things: exit 0 on every command, and a version check in a
  new exec channel afterwards. The check runs `tmux -V` and, when a server is
  running, reads the server's `#{version}`. A result below `TmuxVersion::MIN`
  (3.2, `crates/tauminus-domain/src/tmux_control.rs`) is not success.
- The check then writes the same inventory as preflight (spec 4.5). It is the
  only source of the dependency status:

| Outcome | Dependency status | Runtime axis |
|---|---|---|
| Exit 0, version 3.2 or later | Up to date | Running or Not running, per the host |
| Exit 0, version below 3.2 | Update available when the manager offers a newer one, else Unsupported, with the version | Needs update |
| Exit 0, the check fails | Check failed, with the cause | Check failed |
| Non-zero exit, check shows no tmux | Not installed, with the log tail | unchanged |
| Non-zero exit, check shows an older tmux | its previous status | unchanged |
| Link lost or deadline hit | Unknown, "install interrupted at HH:MM" | unchanged |

A failed install never reads as Up to date, and an interrupted one never reads
as Not installed (spec 25 rule 10).

Tauminus offers no rollback. The package manager's own history is the only
undo, and the instructions name it per family.

### Interrupted, concurrent and repeated installs

- **Link lost mid-install.** The run is not detached from the channel: no
  `nohup`, no `systemd-run`. A detached package manager would keep working on
  the host with no owner and no log, which breaks spec 25 rule 7. The outcome
  is Unknown. The package manager decides what the host holds. The link
  reconnects by the ladder of [ADR 0017](0017-reconnect.md), fetches the full
  state, and its read-only check sets the status. The install is never resumed
  or retried by itself.
- **The app stops mid-install.** The run writes a row in `state.db` ([ADR
  0042](0042-device-state.md)) before the first command: host id, runtime,
  effective account, argv, digest, start time. It writes the end time and
  outcome after the check. At the next start a row with no end time becomes
  `interrupted`, and the host's dependency shows Unknown with that time until
  a check runs. The row holds no log text and never syncs.
- **Partial result.** A half-configured package (an interrupted dpkg, a held
  package, a locked database) fails the next run with the manager's own
  message, which the dialog shows. Tauminus runs no repair command, removes no
  lock file, and never unholds a package. It shows the repair command for the
  user to run.
- **Two clicks on one host.** The backend allows one install at a time per
  host id. The second request is refused with "install in progress" and the
  dialog of the first run opens. Two Tauminus devices, or a person on a shell,
  are arbitrated by the package manager's own lock. A lock failure is a
  non-zero exit. The loser reports the manager's message and ends by the
  outcome table: the check runs, and with no tmux found the status is Not
  installed with the log tail.
- **Repeat after success.** `install` of an installed package is a no-op or an
  upgrade. The plan checks the status first, so a click on an Up to date host
  is refused.

### Versions and sessions that are running

- Updates never lower a version. The commands install or upgrade only. A held
  or pinned package fails with the manager's message.
- tmux refuses a client whose protocol version differs from the server's.
  After an update with a server running, the binary is new and the server is
  old. The inventory shows both versions. The dialog says new attaches may be
  refused until the server's last session ends. Tauminus never kills the
  server and never restarts the runtime (spec 22.3). Panes already attached
  stay attached.
- With sessions running, the Update dialog lists them first (spec 22.3) and
  offers **Postpone**. The default button is Postpone.
- A repository that carries tmux older than 3.2 installs it and the check
  reports Needs update. Control-mode tabs (path A of
  [ADR 0044](0044-runtimes-and-herdr.md)) stay off for that host with the
  reason. Existing sessions attach by path B and plain terminals keep working.
  ADR 0044 removes the named-session shortcut of ADR 0017. No source build is
  offered.
- A host that cannot reach its repositories fails in the package manager and
  shows its message. Tauminus does not push a package from this computer over
  SFTP, because that makes Tauminus the distributor of a binary for each
  distribution and architecture.

### This computer

This computer follows the same rules and the same table with a local process
behind `HostExec`. The click and the shown argv are the same.

## Alternatives rejected

- **Install during preflight or Add host.** Breaks spec 25 rule 7 and plan
  requirement 4.5-R6.
- **A static tmux binary shipped by Tauminus.** Tauminus would own security
  fixes for each architecture, and the host's package manager would not know
  the binary exists.
- **`curl | sh` or a source build.** No signature chain that Tauminus
  controls, and a compiler is needed. The failure modes are open-ended.
- **Typing the sudo password through the app.** The app would hold a root
  credential for a host. `sudo -n` needs none, and a terminal tab covers the
  rest.
- **A detached install that outlives the link.** Rejected above: no owner, no
  log, and the user cannot say what runs on their host.
- **A rollback step.** Package managers differ in what they can undo. A button
  that works on three families and fails on five promises more than it can
  keep.
- **Update all.** Spec 22.3 keeps the app update and each host's dependencies
  as separate actions on a named host.

## Consequences

- A host with a manual tmux gets no Install or Update button. The user keeps
  full control and does the update by hand.
- Debian-family installs run `apt-get update`, which changes the host's
  package index. The dialog lists it with the install command.
- An interrupted install leaves the status Unknown until a check runs. The
  user sees one extra step instead of a wrong answer.
- Outside Homebrew the dialog does not list the dependencies a manager would
  pull in. A later change can read each manager's dry run, once its output
  format is verified per family.
- Herdr Core gets no install or update here. ADR 0044 (pull request 254) owns
  that decision.
- Unverified, to check on a Mac and a Linux host before `M3-05` starts: that
  `brew upgrade` accepts `--force-bottle` (if it does not, the Homebrew Update
  row stays refused), and that tmux refuses a client whose protocol version
  differs from the server's (if it does not, the version-skew warning is
  removed and the inventory still shows both versions).
- `HostExec` gains a streaming mode and a per-call deadline. The 1 MiB cap
  stays.
- The install path, the plan store, the `state.db` table and the refusal table
  each need tests in the change that implements them (`M3-05`). The tests
  include the no-install-without-a-click test of milestone M3.

## Amendment: Homebrew is manual only

2026-12-04, proposed in PR 316 and accepted by the repository owner on 2026-12-04. Issue 127
records the same scope decision. This replaces the scoped Homebrew install of the sections
"Methods per OS family" (the macOS with Homebrew row), "Homebrew scope" and the Homebrew rows
of "Cases that are refused".

The scoped install rested on one claim: that `brew install --dry-run` changes nothing, so its
list of formulae can be read while a plan is built and before anything is approved. Homebrew
7.0.19 does not keep that claim. Read at that tag:

- `Library/Homebrew/install.rb`, `bottle_download_size`, lines 448 to 458: the dry run calls
  `bottle.fetch_tab`, which fetches the bottle's manifest from the network when it is not in the
  cache and writes it there.
- `Library/Homebrew/install/check.rb`, lines 197 to 205: for a formula that is installed and
  unlinked, the install check sets `installed_on_request` in the keg's install receipt and
  writes it (`tab.write`), which the dry run reaches too.

Earlier checks of the same dry run showed more writes: the preflight check creates missing prefix
directories, the periodic cleanup check creates a marker file in the cache, and the package index
is fetched and written when it is not cached. Each guard added for one of them left another
open, and a guard that proves the dry run read-only cannot be written from outside Homebrew.

So Tauminus does not run Homebrew itself. A Mac whose only manager is Homebrew, with no tmux,
gets an Unsupported entry for tmux with the reason and the manual command `brew install tmux`,
to run as the owner of the prefix in a terminal tab and not through `sudo`. No dry run, no
scope list and no install command go to the host, and planning sends only the read-only read of
the host. The environment variables of the scoped install, the dry run, the scope reader, the
prefix and cache checks and the Homebrew update row are removed with it.

Unchanged: the other managers of the table, the refusal for a manual or unowned tmux, MacPorts as
a manager (with Homebrew beside it, the two are still ambiguous), and Herdr Core.

## Amendment: programs that run as root, and how a stop is confirmed

2026-12-04, from the security review of PR 316.

- The package manager is found only at its fixed location (`/usr/bin/apt-get`, `dnf`, `yum`,
  `zypper` and `pacman` in `/usr/bin` or `/bin`, `apk` in `/sbin` and `/usr/sbin`, `pkg` in
  `/usr/sbin` or `/sbin`, `port` in `/opt/local/bin`), never through `PATH`. What runs as root
  (the manager, `sudo` and `env`) is named by its canonical path, the one `readlink -f` (or
  `realpath`) gives, with no link left in it. That file must be root's and closed to a group and
  to anyone, and so must every directory above it up to `/` (a sticky directory counts only when
  root owns it). The plan shows and runs that canonical path, in the dialog and in the digest, so
  the words shown are the words executed and no link on the way can be swapped after the check.
  A host that cannot say what a path resolves to, or a path that fails the check, is refused with
  the manual way; a manager found only through `PATH` is not seen. Two spellings of one
  executable (a merged `/usr`) have one canonical path and are one manager; two different files
  are an ambiguity.
- The guard of a writing step gathers its checksum evidence with the account's own rights. A
  copy only root can read gives none and reads as manual, so it is refused.
- The steps set `NEEDRESTART_MODE=l` and `NEEDRESTART_SUSPEND=1` beside
  `DEBIAN_FRONTEND=noninteractive`, so `needrestart` lists what it would restart and restarts
  nothing.
- The facts read and the stop check are framed by a begin line and an end line that carry a
  token Tauminus passes as a word after the script; a candidate path with a control character or
  a space is never printed, and the read says it skipped one.
- Every step has its own token: 32 hex digits from the same source as the plan ids, made right
  before the step is sent. The run's record carries it (`step_token`, `step_sent_ms`) and the
  store must acknowledge that very write before the step goes out. A refused or late (10 s) write
  ends the run unsent, as a rejection before the first step and as an interruption after one,
  and the binding and the guard are read again after the wait. The step's command line carries
  the token as the `$0` of its shell (`tauminus-step-<token>`), and that shell stays above the
  program until it exits, so the token is in the process list for as long as the installer runs.
  The command line is a loader of under 64 bytes, `eval "$(printf %b "$TAUMINUS_SCRIPT")"`, then
  the token: the script travels in the environment (as the text `printf %b` reads back), so the
  token is within the first 256 bytes of what `ps` shows whatever the length of the script, and a
  `ps` that cuts lines at 2 KiB (BusyBox) still shows it. The shell prints
  `tauminus-marker <token> <pid>` first. Only the line that carries this step's own token is the
  marker: any other line, whatever its shape, is log text. The marker says the step started
  (`dispatched_ms`) and decides nothing else.
- The shell of the step is bash, found in `/bin` or `/usr/bin`, and no other. It runs the program
  as a child and blocks in `wait` on that child, so it leaves when the program does, whatever a
  descendant of the program holds: the program inherits none of the shell's fifos. A stop the
  shell gets is passed to the program by the shell, once per signal, as `kill -TERM %1`, a job
  specification and never a pid. bash looks the job up and signals its processes in a section
  where `SIGCHLD` is blocked, and skips a process it has already reaped (`kill_pid` in `jobs.c`,
  "avoid pid recycling problem"). A reaped job no longer exists, so the `kill` fails instead of
  reaching a pid the kernel gave to something else. dash is not supported: its `kill %1` does not
  reach a child without job control, and reading a pid from `jobs` leaves a window between the
  listing and the `kill` in which the child can be reaped and the number reused. A signal that
  lands between the child's fork and the point where the child runs the shell's own code would be
  lost, so nothing starts until the child says `ready` and the shell answers `go` on a second
  fifo; a stop that came before `go` answers `stop` and the child ends without the program. An
  interrupted `wait` is repeated until the child's own status is read. There is no helper process,
  no delay, no replay and no look at `/proc`. `mkfifo` and `rm` are tools the plan records. A host
  with no trusted bash has no recovery: the plan is refused with the manual way.
- The stop of a run is confirmed by looking for `tauminus-step-<token>` in the first 256 bytes of
  each line of `ps -A -ww -o pid= -o ppid= -o args=` (the plain `ps -o pid,ppid,args` where that
  is all there is). The check believes the listing only when its own pid is in the pid column,
  which no `ps` cuts, and it leaves out its own process and the ones above it by pid, not by what
  their lines say. A process with the token means the step is running and the slot stays held. No
  such process means the step is gone, whether or not it ever printed anything and after a restart
  too (the token is in the record). A step that was recorded and never dispatched is read the same
  way, so it never locks the host. The check receives the token in two halves and joins them
  inside.
- Nothing that runs as root, and nothing that vouches for what runs as root, depends on the
  inherited environment or `PATH`. Every script that does either (the facts read, the guard of a
  writing step, the stop check) starts by fixing `PATH`, unsetting `ENV`, `BASH_ENV`, `CDPATH` and
  `IFS`, dropping aliases, and finding each program it uses at a fixed absolute location as a real
  file (no link): `/usr/bin`, `/bin`, `/usr/sbin` and `/sbin`, and no other directory (never
  `/usr/local`, `/opt`, a home directory or `PATH`). The trust anchor is those directories and `/`:
  root's, closed to a group and to anyone, which an account cannot make otherwise. If that is false
  the host is already compromised, and nothing a script on it says is worth more than what the
  compromise lets it say. The anchor is not taken on the word of one tool. The programs that check
  the others are checked first, by two different utilities that do not rest on each other's answer
  (`find` by `ls` and `ls` by `find`), then every other by `find`: root's, closed to a group and
  to anyone, every directory above it closed. A program that is a separate file in more than one of
  the directories is accepted only when the copies are the same file (`-ef`, as on a merged
  `/usr`) or each passes the check. A host where one fails, or that lacks one the read cannot do
  without, is refused as untrusted with the manual way. The privileged commands get a `PATH` made
  of the verified canonical directories and nothing else: each of the four, resolved with
  `readlink -f`, deduplicated (a merged `/usr` gives `/usr/bin:/usr/sbin`), each root's and closed to
  a group and to anyone with every directory above it up to `/`. The plan shows it in every command
  (`env -i PATH=...`), the recovery check uses it, and it never carries the spelling of `/bin` and
  the rest. A name that is there but that the account cannot follow (a link into a directory it
  cannot traverse, a `readlink -f` that fails or answers nothing) fails the check, and so does a link
  on the way that sits in a directory others can write (`/bin` to `/w/x` to `/usr/bin` with `/w`
  writable): the host is refused as untrusted with the manual way, never skipped. A host without
  `readlink` cannot read those links one at a time (`realpath` names only where they end), so there
  any of the four that is a link, or sits below one, fails the check the same way. Only a directory
  that is not there at all is left out. A manager's maintainer script that runs an unqualified
  `ldconfig` would otherwise run a program a group supplied, as root. The facts read makes the
  check once. The guard of every writing step validates exactly what the approved command will
  use: it reads the approved `PATH` from the command's own words, derives the canonical `PATH`
  again, and requires it identical (same directories, same order) with each approved directory
  resolving to itself, and requires `sudo`, `env` and the manager to be the canonical, root's,
  closed files the words name. Every resolution, in the read and in each guard, is the one
  resolver, `readlink -f` and `realpath` when there is no `readlink -f`, so a host that has only
  `realpath` answers the same at the plan and at the write. The privilege prefix is what the plan
  approved and sent to the guard (`TAUMINUS_ELEVATE`, the canonical path of `sudo` or `none`), not
  what a name says: a `sudo` that resolves to an executable called `sudo.ws` is the prefix, and
  words that start with a prefix nobody approved stop the step. If anything differs (an administrator retargeted `/sbin` during
  `apt-get update` and made its old target group-writable, which the root install would still
  search) the step stops before the write with a fixed message, "build the plan again", and
  nothing is run. The inherited `PATH` reaches the
  facts script as data, `TAUMINUS_OLDPATH`, and the script uses it for one thing: naming a candidate
  `<dir>/tmux` for each directory in it, split by hand so spaces, glob characters and newlines
  stay in the name, so that an unowned tmux in a custom directory is found before anything is
  offered. A `PATH` entry with a space or a control character is a copy only when a tmux exists
  there (the existence test comes first, quoted): an empty `/mnt/c/Program Files/Tools` does not
  stop an install, and a tmux that does exist at such a path is refused with the manual way, the
  read and the guard alike. Nothing is looked up or run through the account's `PATH`, and it is
  unset at once, so no child sees it. A test fails on any bare command name in any of these
  scripts.
- The facts read itself starts under fixed launchers: `/usr/bin/env -i PATH=<fixed>
  TAUMINUS_OLDPATH=<the account's PATH> /bin/sh -c <script>`, absolute, so the account's
  environment and `PATH` are gone before the interpreter starts. Over SSH the account's `PATH` is
  the one word the login shell expands, in double quotes; locally the adapter puts it in. The
  install path (the facts read, the steps and the stop check) is the only one with the absolute SSH
  wrapper `/bin/sh -c 'exec "$@"' sh /usr/bin/env ...`, asked for by the request. Every other remote
  command (git, preflight, the tmux scan) keeps the wrapper it always had, `sh` and `env` as the
  login shell finds them, so a host without `/usr/bin/env` is served for them as before. On such a
  host the install read fails closed (exit 126 or 127), reported as no supported method with the
  manual way. The account's home, which `env -i` drops, is read from the passwd file when the
  environment has none, so a manual tmux under it is still seen.
- Every program of the check, of the sudo check and of the step shell is found by the facts read
  at one of the fixed locations with the rules of the package manager (canonical file root's and
  closed, every directory above it). The plan records them (`env`, `sh`, `ps`, `awk`, `id`,
  `mkfifo`, `rm`, and `sudo` when the plan uses it) in the run's record, so a restart has them;
  `true`, the program of the sudo check, is found the same way and needs no record. The shell is
  bash from `/bin` or `/usr/bin` and no other: a host without one has no recovery and is refused,
  and a record of any other shell does not decode. It runs with `--noprofile --norc --posix`. Every command of
  a plan has one form, `[sudo -n] <env> -i PATH=<canonical directories> [VAR=value ...]
  <program> <args>`, each program by an absolute path, and the sudo check is the same form ending
  in `true` (`sudo -n <env> -i PATH=<fixed> <true>`), so the account's `PATH` reaches no program
  that runs as root and the check answers for the commands that will run. The step shell itself is
  started as `<env> -u SHELLOPTS -u BASHOPTS -u BASH_ENV -u ENV <bash> --noprofile --norc --posix`,
  by absolute paths, so an exported `SHELLOPTS=monitor` never reaches it, and its first statements
  are `set +m; set +o monitor` and a self-check that ends with status 125 if `$-` still has `m`: with
  job control on, `kill %1` could signal a process group id that is no longer the child's. bash
  keeps its job table with monitor off, so `kill %1` stays bound to the job. The check is `[sudo -n] <env> -i PATH=...
  <sh> -c <loader> tauminus-probe <script> <ps> <awk> <id> ...`: `env -i` empties the environment
  before any shell starts, so a `BASH_ENV` or `ENV` that a `sudo` policy kept is never read by the
  shell that runs as root. The loader sets `PATH` again and unsets the same names, and the script
  names no program but through the absolute paths it is given.
- A plan whose recovery cannot run is never offered. At the plan and again at the claim the read
  must find every program, and a dry run of the same command (`sudo -n` and `env -i` and all, mode `dry`) must
  come back with its frame. Otherwise the plan is refused as recovery unavailable, with the manual
  way, and nothing is sent. A record from before the recovery was kept cannot run the check and
  holds its slot.
- The token is carried by the account's shell, which a host that hides other accounts' processes
  (hidepid) still shows. The installer under `sudo` is root's, and is not. So the check also needs
  a view that reaches the installer's privilege: a root-owned process with a name in the owner
  listing, with a token or without. A plan that ran through `sudo` runs the check through `sudo -n`,
  so root's processes are listed. A `sudo` that asks for a password gives no answer, which reads as
  unknown. An account that is root needs no `sudo`. A package manager found by name or by file still
  holds the slot beside the token, and only holds it. A view that cannot show whether the installer
  is there answers unknown and the slot stays held, and the dialog says so.
- The held dialog offers Check again, which makes the same look at once and releases the host
  when the installer is gone. A look that the backend refuses (the watcher released the slot
  first) is followed by a read of the slot, so the dialog never keeps a warning that no longer
  holds. There is no action that releases a host on the person's word. Such a release would
  override the one fact the slot exists for, an installer that may still be changing the host.
- Limit: the program runs as a child of the shell, and a shell that is killed outright (SIGKILL)
  leaves it with no token in any command line. The ordinary stops keep the token: the shell leaves
  only after the program has.

## Amendment: Alpine and multicall layouts are manual only

2026-12-05, proposed in PR 316 and accepted by the repository owner on 2026-12-05. Issue 127
records the same scope decision. This replaces the Alpine row of "Methods per OS family" and
removes the multicall handling of the section above.

A BusyBox, toybox or uutils-coreutils layout has every basic tool (`env`, `sh`, `ps`, `awk`, `id`,
`mkfifo`, `rm`) as a link to one binary that does nothing under its canonical name. Running them
meant a second rule (`<canonical> <applet>`), recording the applet beside each path, a model event
for it and a split-layout discovery. BusyBox and multicall layouts multiply the trust surface of
the privileged recovery: each applet is another way for the check and the step shell to run a
program as root that the read only vouched for by name. Supporting them is a separate piece of
work and is not part of this change.

So Tauminus does not install on Alpine, and it does not run on a host whose basic tools are
multicall applets. A host whose only manager is `apk`, or whose bootstrap or helper programs
exist only as applets of `busybox`, `toybox` or `coreutils`, gets an Unsupported entry for tmux
with the reason and the manual command (`sudo apk add tmux` on Alpine), to run in a terminal tab.
Nothing is sent to the host but the read-only read of it. The `<canonical> <applet>` rule, the
recorded applets, the applet words of the stop check and the install steps of `apk` are removed.

Unchanged: the other managers of the table, the refusal for a manual or unowned tmux (a tmux
that is already there is still reported as installed on an Alpine host), and Herdr Core.

## Amendment: FreeBSD is manual only

2026-12-05, proposed in PR 316 and accepted by the repository owner on 2026-12-05. Issue 127
records the same scope decision. This replaces the FreeBSD row of "Methods per OS family".

The step shell and the recovery shell are bash, because only bash binds a stop to the child
through its job table (`kill %1` fails on a reaped job instead of reaching a reused pid). FreeBSD's
base shell is not bash and not dash, and the safe stop path rests on job-table semantics that
are proven on bash only. Supporting FreeBSD is separate work.

So Tauminus does not install on FreeBSD. A host whose manager is `pkg` gets an Unsupported entry
for tmux with the reason and the manual command `sudo pkg install tmux`, to run in a terminal tab.
Nothing is sent to the host but the read-only read of it. The `pkg install` steps and the FreeBSD
special cases of the read (the `sudo` location, the shell and the process listing) are removed. The
read keeps the `pkg` record, also when it stops at its bootstrap, so the refusal shows the exact
command.

Unchanged: the other managers of the table, the refusal for a manual or unowned tmux, MacPorts on
macOS (whose process listing is the BSD one), and Herdr Core.

## Amendment: the typed host name is deferred to #814

Amended 2026-12-11 for issue #815, which takes the prod guard out of the first
release. A host tagged `prod` no longer asks for the typed host name before an
install, and the plan carries no guard policy revision; both return with
[#814](https://github.com/KKloudTarus/tauminus/issues/814). The dialog, the
plan digest and the single-use claim are unchanged.
