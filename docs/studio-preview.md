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

Open a Claude Code tab from the launcher on **This computer**. Home works
for local delegation. Try “Split this review among three Gemini workers
and summarize their findings.” Claude can use the Studio helper to look up
models through Antigravity, assign tasks and wait for replies. An enabled
parent can start built-in workers and follow up from the same tab without
another Studio dialog. Each CLI can still ask you to approve actions.
If a CLI is missing, use **Scan CLIs** on the intended host.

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

Select a child to interact with its terminal. Paste is disabled. Closing
the viewer leaves work running. When the worker finishes, the terminal
becomes read-only. Open **Agent runs and CLIs → Runs** to send a new
message after the batch finishes. Each turn starts with fresh context.
You can explicitly include the previous task and answer.

**Needs input** means the CLI is waiting for you. In particular, Antigravity
may ask whether you trust a project. Review the folder before answering in
the terminal. A read-only task description does not restrict CLI permissions.
**Queued** workers start automatically when a slot is free. An open,
idle coordinator still occupies a slot. Hiding its terminal keeps it open.

Use **Delete worker** after the batch finishes to remove that worker's
terminal and reply. Deleting the last worker also removes its run. Ending
the parent session requests cancellation and clears that tab's runs.
Files, worktrees, branches and the CLI's own history remain in place.

The agent in your tab proposes workers for each request. Use **CLIs & accounts**
to limit what each CLI can do on each host. Manual runs and manual
follow-ups still show a review dialog. For parallel edits, ask for separate
Git worktrees. Review the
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

### Astra Persistent Fast

Open **Codex → Details** on the destination. If its model catalog lists
`gpt-6.3-astra-gservices` with both Persistent reasoning and Fast service,
ask the coordinator to use `astra-persistent-fast`. Studio applies the
reasoning and priority settings to that worker only. The destination must
already have its provider configured. A catalog listing does not verify
quota or access. Fast service may cost more. Studio keeps the workspace
sandbox and never copies the coordinator's provider configuration to SSH.

## OpenCode credit fallback

For a manually reviewed run, specify an OpenCode model as `provider/model`. You can name fallback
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
- A batch contains one to six tasks. Studio shares four slots across
  enrolled local coordinator tabs and their workers, including SSH workers.
  With one coordinator up to three workers run at once. A second coordinator
  leaves two worker slots. Studio reserves one place for workers, so a
  fourth coordinator cannot occupy the last slot. Local workers retry for
  two minutes under memory pressure without holding up other hosts. You can cancel
  a queued worker from Agents. This limit does
  not count unrelated CLIs started outside Studio.
  Interactive turns have a 30-minute limit. A CLI that omits its requested
  report may stay open. Check its terminal before stopping or retrying it.
- OpenCode with explicit fallback models uses structured events to check
  prior tool use, so it shows events and results without a live terminal.
  Follow-ups include only your new message unless you choose to include
  the previous task and answer.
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
