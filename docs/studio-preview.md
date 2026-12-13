<!-- SPDX-FileCopyrightText: 2026 Tauminus contributors -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Tauminus Studio for Windows

Run the x64 setup and choose Launch Tauminus Studio on the final page. The welcome guide opens automatically on a fresh profile. Use the Guide button in Orchestration to replay it. Keep `tauminus-worker.exe` and the
`guard-helper` folder next to `Tauminus-Studio.exe`. The preview uses its own
application identifier for local settings and saved projects. It does not
subscribe to the upstream stable release feed. It requires WebView2.

This preview is unsigned. Obtain it from the matching Auzema/tauminus fork
release and compare the SHA-256 digest before opening it. Windows may display a
SmartScreen warning. If you cannot establish the file's origin, stop.

## Delegate from an open tab

Scan CLIs on This computer. Open a new Claude Code tab with the launcher.
Home works for local delegation. Ask Claude to read the Tauminus worker docs
and split a review among three Gemini workers. Claude can use the bundled
helper to look up Gemini model IDs through Antigravity, assign tasks and wait
for the replies. You review one batch before launch. Open Agents to see the
run and select a worker for its events, folder, branch and result.

For remote work, connect each SSH host, scan it, and add its project. Ask
Claude to name the host and project in each assignment. Only existing live
POSIX SSH connections are eligible. Keep Studio and the parent tab open.
The helper is scoped to the tab and its child processes. Closing the parent
requests cancellation. A lost connection cannot prove that a remote task
stopped. Check its state before repeating work. The portable guide is in
[studio-workers.md](studio-workers.md). Manual Team setup is optional.

## Set up a manual team

1. Add a project on this computer. For a remote worker, add and connect a
   Linux SSH host, verify its identity and register its project separately.
   The two project folders may contain different checkouts.
2. In Agents, open Orchestration. Use the guide or open the CLI settings.
   Scan once per host. Sign in through the selected CLI on that machine.
   Only enable CLIs you trust. Check your provider's usage and billing terms.
3. Choose which CLIs may coordinate work and which may receive it. Review the
   local launch mode. Full access can change files and run tools without asking
   again. Only approve it on a machine and in a project where this is intended.
4. Select a parent and one worker. Start with a small read-only task such as
   finding the project's test command. Review the CLI, folder and model in the
   native confirmation before starting the run.
5. Expand the parent under Agents to see worker branches and hosts. Select a
   row to open that worker's results. Open the run to compare replies and changes. For parallel edits use a
   separate task checkout for each worker. Git worktrees isolate files, but
   share the Git repository and other resources. A checkout remains on disk for
   review. Nothing is automatically merged, committed or pushed.

## What travels where

The desktop sends the request to the selected parent CLI. It asks for a plan,
starts the approved worker processes, then passes their text replies and status
to the parent for review. A worker with an explicit assignment keeps it. Other
workers receive a task from the plan. An interactive parent can propose a different set of workers each time.
The native review fixes the roster, destinations and permission flags for that batch.

The desktop uses each machine's existing CLI account. A model ID selects a model,
not an account. A Codex profile or OpenCode agent name refers to an existing CLI
configuration. Changing a selection does not alter another in-flight process.
Provider calls may incur costs. Tasks, replies and code read by a CLI may leave
that machine. Do not include secrets in the prompt.

## Accounts and model checks

Open Details for the CLI on the intended host. Some CLIs only report a
quota. OpenCode uses a provider and model ID. Test API checks the configured
OpenAI-compatible base URL and lists models. A model test sends a small chat
request that can incur charges. A successful list does not establish model
access. Configure a matching provider ID in OpenCode before launching it.

## OpenCode credit fallback

Select an OpenCode model as `provider/model`. Optionally select an ordered list of
other providers and approve those destinations with the run. A credit or quota
error from OpenCode can trigger a decision by the parent. The parent may decline.
An unapproved model is refused. Each approved provider can be used once for
that assignment. A generic rate limit or authentication error does not switch
accounts. After a tool has run, Studio will only continue a consistent OpenCode
session reported by that worker. Its previous conversation may go to the new
provider. If the session is uncertain, Studio stops for manual review instead
of repeating edits.

## Preview limits

- Orchestration uses a bounded series of headless turns. A follow-up after a
  batch starts a new CLI turn with prior context. It does not attach to an
  arbitrary terminal or resume a provider's interactive session.
- Custom launchers must accept a prompt on standard input and print their
  answer on standard output. Their own configuration controls tool permissions.
- The recent run list is in memory. Keep Studio open while a run is active.
  If an SSH connection is lost, check the host before retrying an edit.
- Usage and sign-in information depend on what the selected CLI exposes.
  The browser test fixtures are simulations. This Windows build uses native IPC.

## Source and licensing

This is a modified build of Tauminus, distributed under GPL-3.0-or-later.
The adjacent LICENSE contains the license text. REVISION.txt identifies the
source commit at https://github.com/Auzema/tauminus. The release includes the
corresponding source, build workflow and dependency lockfiles. See CONTRIBUTING.md
for development setup and .github/workflows/orchestration-demo.yml for packaging.

## Linux build for Windows x64

You can also build the portable preview in Linux using MinGW. Install the pinned
Rust toolchain, Node and pnpm plus Make, Perl, GCC, the x86_64 MinGW compilers
and binutils. From an x86_64 Linux checkout run the following commands.

```sh
rustup target add x86_64-pc-windows-gnu x86_64-unknown-linux-musl aarch64-unknown-linux-musl
pnpm install --frozen-lockfile
pnpm --dir apps/desktop build
bash ci/build-studio-windows.sh
```

With NSIS installed the script also creates Tauminus-Studio-x64-setup.exe in the Cargo target directory. The portable output is in `tauminus-studio-windows` under the Cargo target directory.
Keep the Microsoft WebView2 loader supplied by the locked webview2-com-sys
dependency next to the executable. The loader requires the Microsoft Edge
WebView2 Runtime. The Windows runner uses MSVC and links the loader statically.
The Linux method includes the loader DLL and a SHA256SUMS file.
