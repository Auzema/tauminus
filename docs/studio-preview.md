<!-- SPDX-FileCopyrightText: 2026 Tauminus contributors -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Tauminus Studio for Windows

Run the x64 setup and choose Launch Tauminus Studio on the final page. The welcome guide opens automatically on a fresh profile. To replay it, open **Agent runs and CLIs** from the command palette and choose **Guide**. Keep `tauminus-worker.exe` and the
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
[studio-workers.md](studio-workers.md).

## Follow a run

Click the parent session in **Agents** to expand or collapse its workers.
Each row shows the CLI icon and a task ID such as `worker-3`. The same
agent in a different tab has its own list. A new batch opens the tree and
the last worker finishing folds it. Open the parent again to review replies.
Use the session menu to focus the parent terminal.

Select a child to see its terminal, destination, branch, events or result.
You can answer prompts directly in a running terminal. Paste is disabled.
Closing the viewer leaves work running. When a report arrives, Studio
closes that worker's terminal and retains the last 128 KiB for replay.
Open **Agent runs and CLIs → Runs** to compare results, cancel work or
send a follow-up after the batch finishes.

The agent in your tab proposes workers for each request. Use **CLIs & accounts**
to limit what each CLI can do on each host. The native approval dialog shows
the proposed workers, destinations and permissions. Review them before
starting. For parallel edits, ask for separate Git worktrees. Review the
changes before merging.

## What travels where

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

Ask the agent for an OpenCode model as `provider/model`. You can name fallback
providers in order of preference. Review the proposed destinations before approval. A credit or quota
error from OpenCode can trigger a decision by the parent. The parent may decline.
An unapproved model is refused. Each approved provider can be used once for
that assignment. A generic rate limit or authentication error does not switch
accounts. After a tool has run, Studio will only continue a consistent OpenCode
session reported by that worker. Its previous conversation may go to the new
provider. If the session is uncertain, Studio stops for manual review instead
of repeating edits.

## Preview limits

- The helper runs inside a local parent tab launched from Coding agents.
  Claude Code receives a hint to use it. Other supported parents may need
  an explicit request to read `TAUMINUS_WORKER docs`. A background tool
  can notify its parent when it returns. Studio never types into the
  parent prompt. A CLI without background notifications can wait directly.
- A batch contains one to six tasks. Up to two workers run concurrently
  across batches. Windows can refuse a local launch under memory pressure.
  Interactive turns have a 30-minute limit. A CLI that omits its requested
  report may stay open. Check its terminal before stopping or retrying it.
- OpenCode with explicit fallback models uses structured events to check
  prior tool use, so it shows events and results without a live terminal.
  Follow-ups start a fresh turn with the previous task and answer.
- The recent run list is in memory. Keep Studio open while a run is active.
  If an SSH connection is lost, check the host before retrying an edit.
- Usage and sign-in information depend on what the selected CLI exposes.
  The browser test fixtures are simulations. This Windows build uses native IPC.

## Design references

We studied how Herdr links [child terminals](https://github.com/herdrdev/herdr-core/blob/2df14d7dde7cbe1160e536e544d3c96f52bd3225/crates/herdr-core/src/terminals.rs)
to parents, [groups agent rows](https://github.com/herdrdev/herdr-app/blob/3b155aa71d8945d8fc3c5fbeb2be9ac711ce7885/defaults/mods/agents/main.js#L173-L287)
and [accepts agent requests](https://github.com/herdrdev/herdr/blob/fc0f99a5c54e40e60270c4f91c20ebaef03bb924/src/app/api/agents.rs#L140-L250).
Studio uses its own session keys, launcher, SSH connections and helper.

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
