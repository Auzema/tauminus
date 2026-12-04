# ADR 0043: Installing tmux and Herdr Core on a host

- Status: accepted, amended 2026-12-04 (the Homebrew path is manual only, accepted by the repository owner on 2026-12-04, see the last section)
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
| Alpine | `apk add tmux` | `apk add --upgrade tmux` | root |
| Arch | `pacman -S --noconfirm --needed tmux` | refused | root |
| FreeBSD | `pkg install -y tmux` | `pkg upgrade -y tmux` | root |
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
  `zypper` and `pacman` in `/usr/bin`, `apk` in `/sbin` and `/usr/sbin`, `pkg` in `/usr/sbin`,
  `port` in `/opt/local/bin`), never through `PATH`, and `sudo` and `env` are named by absolute
  path (`/usr/bin/sudo`, `/usr/local/bin/sudo` on FreeBSD, `/usr/bin/env`). A file there counts
  only when root owns it and neither it nor its directory is writable by a group or by anyone;
  otherwise the plan is refused with the manual way. A manager found only through `PATH` is
  not seen.
- The guard of a writing step gathers its checksum evidence with the account's own rights. A
  copy only root can read gives none and reads as manual, so it is refused.
- The steps set `NEEDRESTART_MODE=l` and `NEEDRESTART_SUSPEND=1` beside
  `DEBIAN_FRONTEND=noninteractive`, so `needrestart` lists what it would restart and restarts
  nothing.
- The facts read and the stop check are framed by a begin line and an end line that carry a
  token Tauminus passes as a word after the script; a candidate path with a control character or
  a space is never printed, and the read says it skipped one.
- Every step prints `tauminus-pid N` first, from its own shell, before it becomes the program. The
  stop of a run is confirmed by that pid, which exists as long as the installer does, and not by
  the names of processes. A run found at start has no pid and falls back to the listing.
