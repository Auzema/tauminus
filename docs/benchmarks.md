# Benchmarks

Measurements that back performance claims. Each entry records the build, the
machine, and the exact command, so it can be repeated.

## Four-pane mixed load

The opt-in Linux `Mixed-load bench` workflow builds the release desktop with
`VITE_TAUMINUS_BENCH=1 pnpm exec vite build --mode bench-mixed`. Three panes run
`xtask flood yes 60` while the fourth measures input-to-paint latency. One local
fixture process reports Working through its agent PTY once a second. The Files
queue copies a selected remote file into an empty local folder using the Files
page's copy command. The read-only loopback SFTP server paces the 32 MiB download at 256 KiB/s.
The measured desktop has only the loopback network interface.

The runner samples the backend and its WebKit descendants about once per second.
The RSS budget applies to the sum of WebKit RSS. Every in-flood sample must be
within 50,000,000 bytes of the four-pane idle median taken before starting the
agent and download. The process identities must match throughout both windows.
Dropped frames must stay below 5% using per-gap drops, lost frames relative to
60 Hz, and the fraction of completed 60 Hz deadlines with no matching callback.
Timing the origin and each callback to the nearest millisecond leaves up to
1 ms of uncertainty in their difference. If either neighboring refresh is
plausible, the callback matches the earliest available one. The
window ends when the last of the three panes parses its flood completion marker.
An input already in flight contributes its observed latency. Input p99 must stay below 50 ms. At least 100 probes
must span the timed flood, with gaps no longer than three seconds. Adjacent readings
must show fresh parsed writes and render events in every visible flooding pane and simultaneous progress on
the agent PTY and download with no interior gaps. The continuous interval must
reach within 2.5 s of both ends of the flood (one sample plus scheduling). The report records
the actual values, terminal session IDs, agent key, transfer ID and timed progress
samples. It also checks that all three flood commands finish and verifies the
published download against the source. Run the workflow manually or push a
`measure/mixed-load/**` branch. Its artifact contains `mixed.json` and the logs.

## Large-list budgets

The List performance job runs one Chromium worker against a production build of the desktop
shell with the in-memory E2E adapters. Each case gets a fresh browser context.

| Interaction | Fixture and measurement | Budget |
| --- | --- | --- |
| Host search | 10,000 hosts and 2,000 projects, p95 of 24 searches from input to layout of the matching row | < 60 ms |
| Host tree scroll | The same tree, 180 animation-frame intervals while scrolling, dropped share at 60 Hz | < 5% |
| Palette keystroke | Exactly 2,000 commands, p95 of 24 one-character edits alternating broad and narrow matches, through layout of the active option | < 16 ms |
| Agents regroup | 500 sessions, p95 from delivery of each of 50 status changes scheduled 20 ms apart to the updated group in the DOM | < 16 ms |
| File tree open | 5,000 entries, from delivery of the directory listing to layout of the first file | < 100 ms |
| Changes open | 5,000 modified files, from delivery of Git status to layout of the first change | < 100 ms |

The Changes panel uses the file tree's open budget. The checks also exercise the last host,
file and change, wrap keyboard selection in the palette, and check session identity and order
during the burst. The Playwright log prints each measured value.

The commands run from `apps/desktop` with the pinned dependencies and Playwright Chromium installed.

```sh
export TAUMINUS_LIST_BENCH=1
pnpm exec vite build --mode e2e --config e2e/list-bench.config.ts
pnpm exec playwright test --workers=1
```

### Hosted Chromium measurements

Three consecutive GitHub-hosted Ubuntu 24.04 jobs ran all five Playwright cases on 8 December
2026. Each job used one Chromium worker and zero retries. The source was `c2c7ba78`; the
verification commit `03ff53b6` changed the workflow’s push branch filter to run the same job
on three separate branches of the fork.

| Run | Host search p95 (ms) | Tree scroll dropped (%) | Palette p95 (ms) | Agents regroup p95 (ms) | Files open (ms) | Changes open (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [1](https://github.com/hofang42/tauminus/actions/runs/48031577056) | 8.80 | 0.00 | 5.90 | 4.60 | 26.00 | 9.90 |
| [2](https://github.com/hofang42/tauminus/actions/runs/48032074897) | 11.00 | 0.00 | 7.30 | 5.50 | 28.90 | 12.50 |
| [3](https://github.com/hofang42/tauminus/actions/runs/48032387472) | 12.00 | 0.00 | 6.80 | 5.70 | 28.40 | 12.40 |

The tree dropped no frames in these samples. The slowest palette p95 was 7.30 ms against
the 16 ms limit. These runs support keeping the existing budgets and zero retries.

## Editor and diff budgets

The native Bench workflow opens 50,000 generated lines through the editor store,
inserts 100 characters into CodeMirror, and opens 5,000 changed Git lines in
each layout. Timers start when the file or diff reply arrives, or when text
input is sent. A task posted from the first frame containing the expected
text samples the time after that rendering update. The editor occupies one
terminal pane's rectangle. The other pane receives `xtask flood text 100 editor`
through its local shell. Each platform
writes its measurements and budget verdicts to `bench-out/editor.md`.

For a diagnostic build, set `VITE_TAUMINUS_BENCH_EDITOR_FRAMES=1` alongside
`VITE_TAUMINUS_BENCH=1` when building the frontend. After the gated workloads
finish, the benchmark reopens the 50,000-line document, observes 100 fresh
insertions and times 100 updates to a visible span at the same cadence.
`bench-out/report.json` records the readiness counts, matched message p95,
span p95, and callback times from the diagnostic edit at p95 under
`editor.frameControl`. A diagnostic failure appears there as an error.
The key budget uses the original 100 inputs in `editor.keys`. Callback times
measure when JavaScript observed the update. Physical display timing is unmeasured.

### 8 December 2026 at `7d7bbf30`

On Ubuntu 24.04, headless Chromium opened the 50,000-line document in
86.9 ms and rendered 100 inputs with a p95 of 17.6 ms, above the 16 ms
budget. The 5,000-line diff opened in 80.0 ms unified and 85.2 ms side by
side. The neighbouring terminal sustained 60.0 fps with 0% dropped frames
both while typing and during a 100 MiB transfer. This fixture wrote the
transfer directly to xterm. [Chromium measurements](https://github.com/hofang42/tauminus/actions/runs/48052274606)

The Ubuntu 22.04 native release build ran in WebKitGTK with the automatic
renderer and sent the transfer through a local PTY. It opened 50,000 lines
in 142 ms, rendered keys in 8 ms at p95, and opened the unified and split
diffs in 162 and 277 ms. The neighbouring terminal measured 109.74 fps
while typing and 61.94 fps during the transfer, with 0% dropped in both
windows. All Linux editor runtime gates passed. Neither macOS job obtained
a runner for this revision. [Linux measurements](https://github.com/hofang42/tauminus/actions/runs/48050246435/job/147421855379)

The Windows WebView2 release build at `7d7bbf30` opened the file in 73.8 ms and the unified
and split diffs in 65.2 and 151.8 ms. Key latency was 18.2 ms at p95 across
100 inputs, above the 16 ms budget. The neighbouring terminal reached
64.04 fps while typing and 64.00 fps during the local PTY flood, with 0%
dropped in both windows. [Windows measurements](https://github.com/hofang42/tauminus/actions/runs/48050246435/job/147421855182)

### Windows key-to-render timing

A WebView2 release build at `9223e73d` measured **18.5 ms p95** over 100 text
insertions in the 50,000-line editor. The Windows budget is **under 16 ms**.
All 100 edits matched in the CodeMirror document and the visible line's DOM text
by the first microtask after insertion. For the edit at p95, insertion returned
at 0.4 ms, both texts matched at 1.3 ms, the first animation-frame callback
ran at 16.2 ms, and the post-frame timer ran at 18.5 ms. All four times start
at the same insertion. [Windows job](https://github.com/hofang42/tauminus/actions/runs/48077726565/job/147517065293)

Changing a visible span outside CodeMirror 100 times at the same cadence took
18.2 ms p95 with the same post-frame check. A `MessageChannel` task posted from
the first frame of each editor input measured 18.4 ms p95. These observations
time JavaScript callbacks. The time at which the display presented the glyph
remains unmeasured. The `bench-windows-latest-auto` artifact contains the native
report and samples. [Windows benchmark run](https://github.com/hofang42/tauminus/actions/runs/48077726565)

### Release measurements on the hosted runners

All four jobs at `b131262d` built the release application and published seven terminal scenarios plus editor measurements. Each job used the standard hosted runner selected by the Bench workflow. [Native matrix 47991569395](https://github.com/hofang42/tauminus/actions/runs/47991569395)

| Runner | Open 50k lines (ms) | Key p95 (ms) | Unified / split diff (ms) | Typing fps / dropped | 100 MiB fps / dropped |
| --- | ---: | ---: | ---: | ---: | ---: |
| Linux, WebKitGTK | 98.0 | 5.0 | 117.0 / 182.0 | 111.75 / 0.00% | 65.81 / 0.00% |
| Windows, WebView2 | 55.8 | 17.5 | 50.3 / 80.9 | 64.00 / 0.00% | 63.95 / 0.08% |
| macOS, auto | 231.0 | 25.0 | 187.0 / 159.0 | 59.91 / 1.38% | 60.01 / 1.09% |
| macOS, DOM | 305.0 | 25.0 | 211.0 / 252.0 | 59.88 / 1.06% | 58.64 / 7.14% |

Linux passed every editor and terminal runtime gate. Windows missed the editor key p95 budget of under 16 ms. Both macOS renderers missed the editor open and key p95 budgets. The DOM renderer also dropped 7.14% of frames during the neighbouring 100 MiB flood, above the 5% limit, and missed separate terminal frame and latency budgets in the 500 MiB flood and simultaneous flood rounds. All four jobs failed the cold JavaScript gate. The previous run at `bf0a891c` also produced all four native reports. [Previous run 47988392655](https://github.com/hofang42/tauminus/actions/runs/47988392655)

### Earlier release measurements on Linux, Windows and Intel macOS

Linux and Windows ran commit `7352b919`. GitHub could not allocate either hosted macOS arm64 runner. The macOS 26 Intel build used the same application code at `23c9657d`, with a change to the runner matrix. [Linux and Windows run](https://github.com/hofang42/tauminus/actions/runs/47955106713) / [macOS Intel run](https://github.com/hofang42/tauminus/actions/runs/47958169429)

| Runner | Open 50k lines (ms) | Key p95 (ms) | Unified / split diff (ms) | Typing fps / dropped | 100 MiB fps / dropped |
| --- | ---: | ---: | ---: | ---: | ---: |
| Linux, WebKitGTK | 163.0 | 9.0 | 170.0 / 188.0 | 107.21 / 0.00% | 61.82 / 0.65% |
| Windows, WebView2 | 68.6 | 18.0 | 72.5 / 84.1 | 64.01 / 0.00% | 64.00 / 0.00% |
| macOS Intel, auto | 1437.0 | 32.0 | 508.0 / 474.0 | 29.98 / 50.37% | 29.58 / 50.70% |
| macOS Intel, DOM | 476.0 | 29.0 | 188.0 / 439.0 | 29.60 / 50.86% | 30.00 / 50.00% |

Linux met every editor runtime budget. Windows missed only the key p95 target of under 16 ms. The Intel auto renderer missed every editor runtime budget. The Intel DOM renderer met the unified diff budget and missed the others. Linux, Windows and macOS DOM published downloadable artifacts. The Intel auto job printed the measurements before its artifact upload failed with `ENOTFOUND`. These runs establish the missed budgets. The native cause of the latency remains open. [macOS auto job log](https://github.com/hofang42/tauminus/actions/runs/47958169429/job/147113354782)

Local comparison on Windows build 26300, Ryzen 5 6600H, Playwright 1.65.1
headless Chromium, using the development frontend and a 32 × 12 xterm.
The browser fixture sent the 100 MiB directly to xterm in 54,272-byte writes.

| Measurement | Windows Chromium | Budget |
| --- | ---: | ---: |
| First text in a 50,000-line file | 118.2 ms | < 200 ms |
| Input to rendered text, p95 of 100 | 19.3 ms | < 16 ms |
| Frames while typing | 60.0 fps, 0.0% dropped | ≥ 57 fps, ≤ 5% dropped |
| Frames during 100 MiB of output | 60.0 fps, 0.0% dropped | ≥ 57 fps, ≤ 5% dropped |
| First changed line, unified / side by side | 216.5 / 125.8 ms | < 300 ms each |

The local p95 exceeded the budget by 3.3 ms. WebView2, WKWebView and
WebKitGTK measurements use the release build and the native terminal path.

### Cold JavaScript downloads

The production bundle test starts at the dynamic import used to open the editor
or select a language. It sums the gzip level 9 sizes of the files reached by
static imports, including any facade. It counts each file once, excluding files
already loaded at startup and, for languages, by the editor.

The same commit, `a0a4ff0b`, produced these uncached gzip sizes in bytes
on Ubuntu 22.04, Windows and macOS 26 (Intel). Each build passed the strict
110,000 B editor limit and 75,000 B language limit. [Measured source](https://github.com/KKloudTarus/tauminus/tree/a0a4ff0b3aca6e50e41cf68be5d4b766348a5041)

| First use | Ubuntu | Windows | macOS (Intel) |
| --- | ---: | ---: | ---: |
| Editor | 109,847 | 109,846 | 109,847 |
| JavaScript and TypeScript | 35,822 | 35,822 | 35,822 |
| Python | 31,509 | 31,509 | 31,509 |
| Rust | 39,068 | 39,068 | 39,068 |
| Go | 24,958 | 24,958 | 24,958 |
| JSON | 10,038 | 10,038 | 10,038 |
| YAML | 13,922 | 13,922 | 13,922 |
| Markdown with automatic preview | 47,928 | 47,930 | 47,928 |
| Markdown with automatic preview and embedded JavaScript | 74,312 | 74,314 | 74,312 |
| CSS | 21,305 | 21,306 | 21,305 |
| HTML | 28,575 | 28,577 | 28,575 |
| HTML with embedded JavaScript | 54,959 | 54,961 | 54,959 |
| SQL | 18,289 | 18,289 | 18,289 |
| Shell | 1,237 | 1,237 | 1,237 |
| TOML | 571 | 571 | 571 |

The largest editor build had 153 B of headroom. Markdown with automatic
preview and embedded JavaScript came closest to the language limit, with 686 B
of headroom. Sign in to GitHub to download `editor-bundles-ubuntu-22.04`,
`editor-bundles-windows-latest` or `editor-bundles-macos-26-intel` from the
run pages. Each artifact includes the production import graph, per-file gzip
sizes and bundle test output. [Ubuntu and Windows run](https://github.com/hofang42/tauminus/actions/runs/48154539528) · [macOS Intel run](https://github.com/hofang42/tauminus/actions/runs/48158031788)

A separate Chromium run at
`682e6234` fetched 74,350 uncached gzip bytes for a document containing
both a script and a style. [Chromium measurement on the PR head](https://github.com/KKloudTarus/tauminus/pull/573)

The earlier build at `7d7bbf30` left 156 B of editor headroom and exceeded
the plain Markdown budget by 22,817 B. [Earlier production bundle results](https://github.com/hofang42/tauminus/actions/runs/48053832248)

Run `pnpm exec vitest run --project build src/features/editor/bundle.test.ts`
from `apps/desktop` to reproduce the totals. Opening Find or selecting text
loads the search extensions. In #528 this brought the editor from 114,218 B
to 109,673 B. That build measured 12,495 B for the automatic preview and
962,826 B for startup, editor and Markdown combined, counting each file
once. [Production build and Chromium search tests](https://github.com/hofang42/tauminus/actions/runs/48041503447)

Before #573, a Windows production build based on `7d7bbf30` delayed loading
JavaScript until the HTML parser encountered a script or event handler. The
table below shows how that changed the cold Markdown costs. Each row includes
the automatic preview. Chromium
requested the same assets that the production import graph predicted.

| Markdown contents | Before (gzip B) | After (gzip B) |
| --- | ---: | ---: |
| Plain Markdown, an HTML section, or a CSS style block | 97,817 | 64,828 |
| A JavaScript block, alone or alongside a CSS style block | 97,817 | 98,216 |

In that earlier build, adding a script to an open Markdown document fetched
another 33,388 B. The production bundle test now enforces the editor and every
language budget on each run, including Markdown and HTML with embedded JavaScript.

## 2026-10-21: local shell output through the full pipeline

- Build: debug (`tauri build --debug --no-bundle`), commit of the skeleton.
- Machine: Linux 6.8, Ubuntu 24.04, WebKitGTK 2.52.6, Xvfb without GPU, so
  xterm.js rendered without hardware acceleration.
- Window: 148 x 50 cells, scrollback 10,000 lines.
- Command, typed into the running app:

  ```sh
  time cat big.txt   # 100,833,334 bytes of base64, 120 columns per line
  ```

| Metric | Result |
|---|---|
| Wall time | 11.4 s (8.8 MB/s end to end) |
| Rust process RSS | 145 MB before, 133 MB after |
| WebKit web process RSS | 297 MB after the run |
| Responsiveness | `echo` typed right after the run printed immediately |

Rust memory did not grow while 100 MB streamed through, which shows the
backpressure path holding. Release builds on real GPUs and on macOS and
Windows webviews are still to be measured, as the v0.1 exit criteria require.

## 2026-10-21: DOM renderer on WebKitGTK

Same command and file size as above, on a second Linux 5.15 machine with
WebKitGTK and Xvfb, after WebGL was found to skip redraws on WebKitGTK.

| Metric | Result |
|---|---|
| Wall time | 13.5 s (7.5 MB/s end to end) |
| Rust process RSS | 158 MB after the run |
| WebKit web process RSS | 222 MB after the run |

The machines differ, so the 15% gap against the WebGL run is indicative.

## 2026-10-21: russh against OpenSSH (spike)

A spike on 2026-10-21 ran `russh` 0.64.1 and `russh-sftp` 3.0.1 against two
OpenSSH 10.6p1 servers on Linux, one acting as a jump host. All 11 checks passed.

| Check | Result |
|---|---|
| `known_hosts` match | pass |
| `known_hosts` changed key | rejected with "server key changed at line 1" |
| Ed25519 public key | pass |
| OpenSSH user certificate | pass; `sshd` logged `ED25519-CERT ... CA ED25519` |
| ssh-agent | pass |
| PTY shell and `window_change` | pass; `stty size` reported `40 132` |
| 256 MiB stdout | 263 to 278 MiB/s in 32 KiB chunks; OpenSSH client measured the same way: 198 to 216 MiB/s |
| Local forward (`direct-tcpip`) | pass |
| ProxyJump | pass |
| Remote forward (`tcpip-forward`) | pass |
| SFTP 4 MiB write, read, list | 64 ms |

Not covered: password and keyboard-interactive (the lab `sshd` ran without root
and without PAM), FIDO2, Windows, macOS.

## 2026-10-21: four panes, cold start, idle memory (v0.1 exit criteria)

- Build: release (`cargo build --release -p tauminus-desktop --features
  tauri/custom-protocol`), DOM renderer.
- Machine: Intel Xeon Platinum 8168, 96 vCPUs shared with other work (load
  average 13 to 15 during the runs), Linux 5.15, Ubuntu 24.04, WebKitGTK
  2.52.6, Xvfb at 1280 x 800 with no GPU. One run per row, so treat
  differences under about 10% as noise.
- Layout: one tab split into four panes of about 57 x 23 cells each,
  scrollback 10,000 lines.
- `big500.txt`: 504,166,667 bytes of base64, 120 columns per line.

Frame and latency numbers come from a probe added to the page for these runs
only and not committed. It counts `requestAnimationFrame` callbacks and
treats each gap of g ms as round(g / 16.7) − 1 dropped frames. For latency
it stamps a keydown in the quiet pane and stops the clock at that pane's
first xterm.js render after output was parsed, so the figure covers the
round trip through the shell. The quiet pane (bottom right) got one keystroke
every 250 ms for the whole run. RSS was sampled every second from
`/proc/<pid>/smaps_rollup`; "first" is about 2 s into the run, "last" about
15 s after it ended.

Before: each pane wrote straight into its own xterm.js instance.

| Run | Wall time | Dropped frames | Latency p50 / p95 / max | WebKit RSS first / peak / last | Rust RSS |
|---|---|---|---|---|---|
| `cat big500.txt`, local, 3 panes idle | 70.5 s (7.2 MB/s) | 4.4% | 15 / 29 / 50 ms | 261 / 326 / 315 MB | 150 MB flat |
| `timeout 60 yes` in 3 panes | 60 s | 41.4% | 41 / 70 / 91 ms | 534 / 747 / 674 MB | 149 to 154 MB |

After: `OutputScheduler` gives one pane a turn at a time, about 6 ms of
parsing each (see [architecture.md](architecture.md#the-view-side)).

| Run | Wall time | Dropped frames | Latency p50 / p95 / max | WebKit RSS first / peak / last | Rust RSS |
|---|---|---|---|---|---|
| `cat big500.txt`, local | 89.6 s (5.6 MB/s) | 4.1% | 18 / 28 / 41 ms | 252 / 306 / 295 MB | 150 to 153 MB |
| `cat big500.txt` over SSH to 127.0.0.1 | 76.5 s (6.6 MB/s) | 2.0% | 16 / 24 / 52 ms | 258 / 352 / 336 MB | 154 to 158 MB |
| `timeout 60 yes` in 3 panes, first run | 60 s | 2.7% | 27 / 34 / 61 ms | 511 / 524 / 516 MB | 149 to 153 MB |
| `timeout 60 yes` in 3 panes, second run | 60 s | 2.2% | 26 / 32 / 60 ms | 514 / 525 / 516 MB | 149 to 153 MB |

Variants tried on the way:

| Variant | Result | Why not |
|---|---|---|
| Fixed 8 KiB per turn | `cat` 138.1 s | one timer hop of about 1 ms per 8 KiB |
| Burst sized from wall time per turn | `cat` 101.7 s | a paint inside the turn made the rate look slow |
| Burst sized from measured parse rate, 6 ms | `cat` 82.7 s, `yes` 3.7% dropped, worst keystroke 39 ms | one stuck pane stopped every pane, and a cheap turn could inflate the next burst |
| Same, 8 ms | `yes` 8.1% dropped, `cat` 81.7 s | more dropped frames, no faster |

The three-pane flood goes from 41% dropped frames to under 3%, and the
worst keystroke from 91 ms to about 60 ms. Single-pane `cat` pays for it:
89.6 s against 70.5 s before, or 76.5 s over SSH. Against the targets on
this machine: dropped frames stay under 5% in every run; input latency is
under 50 ms at p95 in every run, while the worst single keystroke reached
52 to 61 ms in three of the four runs; WebKit RSS at the end is within
50 MB of the start for `yes` and local `cat` and 78 MB above it for `cat`
over SSH.

WebKit memory does not return to its idle level after a flood. Four `cat`
runs back to back in one app, before the scheduler, ended at 315, 378, 380
and 355 MB: it climbs for two runs and then holds, which points to the
JavaScript heap keeping its high-water mark, not to a leak.

### Cold start and idle memory

Cold start is the time from `exec` of the binary to the first render of the
shell prompt, taken as the epoch time stamped right before `exec` and
`performance.timeOrigin + performance.now()` in the page. Seven launches
with a warm page cache: 1089, 1103, 1104, 1106, 1115, 1149 and 1295 ms,
median 1106 ms.

Idle, one local tab, 30 s after launch:

| Process | RSS | PSS |
|---|---|---|
| tauminus-desktop | 143 MB | 74 MB |
| WebKitWebProcess | 179 MB | 113 MB |
| WebKitNetworkProcess | 48 MB | 21 MB |
| Total | 370 MB | 208 MB |

PSS splits shared libraries between the processes that map them, so it is
the fairer total. The macOS and Windows webviews are not measured on
this machine.

## 2026-10-22: all three webviews on GitHub runners (v0.1 exit criteria)

`.github/workflows/bench.yml` builds a benchmark app
(`VITE_TAUMINUS_BENCH=1`) and runs the workload in
`apps/desktop/src/bench/run.ts` on Ubuntu 22.04 (WebKitGTK, Xvfb inside a
D-Bus session), macOS 15 (WKWebView) and Windows Server 2025 (WebView2):

1. 10 s idle, the display's own frame pace;
2. 500 MiB of 120-column text in one of four panes (`cargo xtask flood text 500`);
3. `yes` for 60 s in three of the four panes, three rounds 30 s apart.

The fourth pane has focus. Every 250 ms it gets one key through
`terminal.input` and the time to the painted echo is recorded; the OS
keyboard path is not part of the number. Memory is sampled once a second
from outside. The numbers are from run 39727177991 (commit b1a1586), the
first with every fix below in place; earlier runs on the same commits
agree on Linux and Windows within a few percent.

| Platform | Scenario | Frames per s | Dropped | Latency p50 / p95 / p99 / max | Webview RSS before / after |
|---|---|---|---|---|---|
| Linux | idle 10 s | 70.0 | 0% | 6 / 7 / 10 / 10 ms | 247 / 248 MiB |
| Linux | text 500 MiB (51 s) | 61.9 | 0.1% | 8 / 21 / 23 / 31 ms | 248 / 288 MiB |
| Linux | `yes` ×3, rounds 1 to 3 | 61.5 | 0.9% to 1.0% | 15 / 24 / 30 / 32 ms worst | 288 / 358, 348, 354 MiB |
| Windows | idle 10 s | 64.0 | 0% | 15 / 16 / 16 / 16 ms | 403 / 404 MiB |
| Windows | text 500 MiB (130 s) | 64.0 | 0% | 12 / 14 / 28 / 59 ms | 399 / 427 MiB |
| Windows | `yes` ×3, rounds 1 to 3 | 64.0 | 0% | 12 / 15 / 38 / 48 ms worst | 426 / 455, 364, 343 MiB |
| macOS, WebGL | idle 10 s | 31.3 | 47.3% | 13 / 80 / 84 / 84 ms | 237 / 241 MiB |
| macOS, WebGL | text 500 MiB (154 s) | 38.8 | 34.0% | 11 / 39 / 61 / 897 ms | 241 / 306 MiB |
| macOS, WebGL | `yes` ×3, rounds 1 to 3 | 43.7 to 58.4 | 2.1% to 25.4% | 12 / 35 / 63 / 306 ms worst | 306 / 386 MiB, flat |
| macOS, DOM | idle 10 s | 46.6 | 18.5% | 21 / 38 / 48 / 48 ms | 218 / 273 MiB |
| macOS, DOM | text 500 MiB (139 s) | 44.7 | 21.3% | 5 / 33 / 39 / 109 ms | 273 / 392 MiB |
| macOS, DOM | `yes` ×3, rounds 1 to 3 | 58.9 to 60.0 | 0.5% to 1.2% | 14 / 24 / 33 / 138 ms worst | 392 / 464 to 468 MiB, flat |

Against the targets:

- **Dropped frames under 5%.** Met on Linux (at most 1.0%) and Windows
  (0%). The macOS runner's virtual display does not keep 60 Hz with
  nothing to draw: 31 frames a second idle with WebGL, 47 with the DOM
  renderer. Under load the frame rate never fell below that idle pace, and
  with the DOM renderer the `yes` rounds held 59 to 60 frames a second, so
  the runner, not the app, sets the drop rate there. A real Mac is needed
  to measure it.
- **Input latency under 50 ms.** p99 is under 50 ms on Linux (30 ms or
  less), Windows (38 ms or less) and macOS with the DOM renderer (39 ms or
  less). With WebGL on the macOS runner's emulated GPU, p99 reached 61 and
  63 ms and single keystrokes up to 897 ms. The worst single keystroke
  elsewhere was 59 ms on Windows and 138 ms on macOS with DOM.
- **Webview RSS stable within 50 MB after the run.** After each run the
  webview holds steady: within 1 to 2 MiB over the following 20 s on Linux
  and macOS. WebView2 gives memory back after a flood, so on Windows the
  samples fall by 83 to 145 MiB in that window. Run after run, RSS after a
  round stays within 50 MiB of RSS after the round before on every
  platform, and does not climb.

### Idle, whole process tree

`ci/idle.sh` starts the app and reads the whole process tree 30 s later,
shells left out. This is the total across the app and its webview
processes, a different quantity from the webview-only RSS above. Five runs
on 2026-10-22, four for the macOS DOM build:

| Runner | Window shown after launch | RSS |
|---|---|---|
| Ubuntu 22.04 | 127 to 144 ms | 369 to 372 MiB |
| macOS 15, WebGL | not readable on the runner | 256 to 265 MiB |
| macOS 15, DOM | not readable on the runner | 226 to 231 MiB |

Cold start to the first shell output was 855 ms on Linux, 3.9 to 6.0 s on
macOS and 4.1 s on Windows runners, all unsigned first launches.

### What the benchmark found

- On Windows every pane stayed empty: ConPTY asks for the cursor position
  before cmd.exe starts and holds it until answered, and xterm.js's answer
  went to a session still opening. Fixed by queuing input for an opening
  session.
- A focused pane that floods dropped 6% to 15% of frames on WebKitGTK,
  because xterm.js moved its focused input textarea on every cursor move.
  Fixed by holding the textarea still during bulk output.
- 4 KiB chunks let a turn of the output scheduler run past a frame on a
  slow CPU; chunks are 1 KiB now, for about 3% of throughput.
- Without a D-Bus session bus, WebKitGTK waits out a 25 s timeout before
  the first page; desktops have one, so the Linux job runs in one too.

## 2026-10-22: after the pane resize fix (v0.1 exit criteria met)

The runs above left macOS open: its idle UI drew 31 to 34 frames a second
where a blank page drew 49 to 54. Counting renders and resizes per pane
while idle showed why: 17 to 30 resizes a second in each pane on macOS,
none on Linux or Windows. The terminal host could be widened by its own
terminal, the resize observer fit more columns, and the wider terminal
widened the host again. With the host sized by layout alone (size
containment, `min-width: 0`), run 39733856373 (commit e94815e) shows no
idle resize anywhere and gives these numbers:

| Platform | Scenario | Frames per s | Dropped | Latency p50 / p95 / p99 / max | Webview RSS before / after |
|---|---|---|---|---|---|
| Linux | idle 10 s | 62.0 | 0% | 7 / 7 / 15 / 15 ms | 247 / 251 MiB |
| Linux | text 500 MiB (44 s) | 61.8 | 0.2% | 8 / 19 / 22 / 24 ms | 252 / 288 MiB |
| Linux | `yes` ×3, rounds 1 to 3 | 61.1 | 3.4% to 4.2% | 15 / 25 / 36 / 64 ms worst | 287 / 354, 378, 370 MiB |
| Windows | idle 10 s | 63.9 | 0% | 15 / 16 / 19 / 19 ms | 388 / 402 MiB |
| Windows | text 500 MiB (167 s) | 64.0 | 0% | 11 / 13 / 16 / 219 ms | 399 / 411 MiB |
| Windows | `yes` ×3, rounds 1 to 3 | 64.0 | 0% to 0.1% | 12 / 15 / 32 / 48 ms worst | 403 / 365, 421, 316 MiB |
| macOS, WebGL | idle 10 s | 59.9 | 0% | 14 / 19 / 19 / 19 ms | 198 / 199 MiB |
| macOS, WebGL | text 500 MiB (24 s) | 59.9 | 0.6% | 14 / 20 / 23 / 23 ms | 199 / 285 MiB |
| macOS, WebGL | `yes` ×3, rounds 1 to 3 | 59.7 to 60.0 | 0.4% to 2.0% | 14 / 21 / 29 / 79 ms worst | 285 / 369, 373, 373 MiB |
| macOS, DOM | idle 10 s | 59.1 | 2.1% | 16 / 30 / 93 / 93 ms | 150 / 154 MiB |
| macOS, DOM | text 500 MiB (37 s) | 59.7 | 1.7% | 14 / 20 / 23 / 24 ms | 157 / 262 MiB |
| macOS, DOM | `yes` ×3, rounds 1 to 3 | 59.1 to 59.9 | 1.5% to 2.5% | 14 / 22 / 28 / 248 ms worst | 262 / 322, 323, 324 MiB |

A blank page on the same macOS runner drew 59 to 60 frames a second, so
the idle UI no longer costs a frame. The 500 MiB text run on macOS went
from 133 to 269 s to 24 to 37 s: the resize loop had also eaten the
parsing time.

Against the targets, on all three webviews:

- **Dropped frames under 5%:** at most 4.2% (Linux), 0.1% (Windows),
  2.5% (macOS).
- **Input latency under 50 ms**, read at p99: at most 36 ms (Linux),
  32 ms (Windows), 29 ms (macOS). The slowest single keystroke per
  platform was 64 ms (Linux), 219 ms (Windows) and 248 ms (macOS, DOM).
- **Webview RSS stable within 50 MB after the run:** within 2 MiB over the
  20 s after each run on Linux and macOS, and RSS after a round stays
  within 50 MiB of the round before on every platform. WebView2 gives
  memory back after a flood, so its samples fall in that window.

## 2026-12-07: terminal acceptance in the full desktop frame

The four-pane benchmark opened Hosts, Agents and the Project Inspector. For the
500 MiB workload it measured both a plain pane and a busy indicator beside the
pane. Afterward, three panes ran the 60-second output workload concurrently for
three rounds. Percentages below are rounded for display. Each limit uses the
unrounded measurement. The fork ran the #418 head before #425 added spinner
presentation to the report. That runner required the animated arc to be visible
before starting the spinner flood. [Run 47900883046](https://github.com/hofang42/tauminus/actions/runs/47900883046) · [Commit e7e844b0](https://github.com/hofang42/tauminus/commit/e7e844b0a98ceb045baa5c4853ca32ffab7a622a)

| Platform and renderer | Idle dropped | Plain 500 MiB dropped / p99 | Spinner 500 MiB dropped / p99 | Three flood rounds, worst dropped / p99 | Post-round webview RSS (MiB) | Gate |
|---|---:|---:|---:|---:|---:|---|
| Linux, auto | 0% | 0.2% / 22 ms | Animated, 0.1% / 23 ms | 0.6% / 39 ms | 393, 391, 400 | Passed |
| Windows, auto | — | 0% / 29 ms | — | — | — | Incomplete |
| macOS, auto | — | 2.7% / 65 ms | — | — | — | Incomplete |
| macOS, DOM | — | 2.3% / 42 ms | — | — | — | Incomplete |

Linux completed all seven scenarios. On Windows and both macOS renderers the
last written measurement was the plain 500 MiB flood. Each runner then reached
its deadline without a final report. Dashes indicate measurements the artifacts
did not publish. The macOS auto renderer's recorded p99 exceeded the 50 ms
limit on the plain flood.

The fork next ran the #425 head, which recorded the host's spinner presentation.
Linux measured the animated arc. Windows requested reduced motion and measured
the static mark. The animated-spinner criterion was still open on Windows.
GitHub could not allocate either macOS runner on the first attempt.
[Run 47918569846](https://github.com/hofang42/tauminus/actions/runs/47918569846/attempts/1) · [Commit 193bcce5](https://github.com/hofang42/tauminus/commit/193bcce5464e9c1f14da6c24d339d9cdb312b073)

| Platform and renderer | Idle dropped | Plain 500 MiB dropped / p99 | Spinner 500 MiB dropped / p99 | Three flood rounds, worst dropped / p99 | Post-round webview RSS (MiB) | Gate |
|---|---:|---:|---:|---:|---:|---|
| Linux, auto | 0% | 0.1% / 22 ms | Animated, 0.1% / 24 ms | 0.6% / 30 ms | 392, 369, 376 | Passed |
| Windows, auto | 0% | 0% / 16.5 ms | Static (reduced motion), 0% / 16.1 ms | 0% / 54.7 ms | 365, 337, 320 | Round 3 latency exceeded 50 ms |

## 2026-12-07: full-shell budgets with a verified animated spinner

The benchmark waited for the visible arc in the Inspector to change transform
before starting the second 500 MiB flood. The reports also recorded whether the
host requested reduced motion. Linux and Windows ran the #428 head, whose tree
matches the upstream merge. GitHub could not allocate the macOS arm64 runners.
A separate fork run used the same source and changed only the job matrix to
select standard macOS 26 Intel runners for auto and DOM rendering.
[Linux and Windows run 47926483635](https://github.com/hofang42/tauminus/actions/runs/47926483635) /
[upstream commit 2a6e7a09](https://github.com/KKloudTarus/tauminus/commit/2a6e7a0953124020edea53b9ca10f45a0fa52ff4) /
[macOS Intel run 47928926725](https://github.com/hofang42/tauminus/actions/runs/47928926725) /
[runner selection d1f4884f](https://github.com/hofang42/tauminus/commit/d1f4884ff84419200bb2a7eeba798d054503e63f)

| Platform and renderer | Idle dropped | Plain 500 MiB dropped / p99 | Spinner 500 MiB dropped / p99 | Three flood rounds, worst dropped / p99 | Post-round webview RSS (MiB) | Gate |
|---|---:|---:|---:|---:|---:|---|
| Linux, auto | 0% | 0.274% / 23 ms | Animated, 0.5% / 29 ms | 3.045% / 42 ms | 378, 409, 366 | Passed |
| Windows, auto | 0% | 0% / 16.5 ms | Animated (reduced motion requested), 0% / 29.4 ms | 0.025% / 29.7 ms | 367, 339, 320 | Passed |
| macOS Intel, auto | 50.082% | 50.535% / 121 ms | Animated (reduced motion requested), 50.293% / 80 ms | 51.286% / 205 ms | 339, 339, 340 | Missed budget |
| macOS Intel, DOM | 50.083% | 50.281% / 49 ms | Animated (reduced motion requested), 50.044% / 28 ms | 50.754% / 114 ms | 321, 322, 328 | Missed budget |

The hidden-root baseline on Intel macOS ran at 30.0 fps (auto) and 30.2 fps
(DOM). Both renderers exceeded the dropped-frame limit in every scenario and
the input-latency limit in all three simultaneous flood rounds. Post-round RSS
stayed within 50 MiB on all four jobs. The macOS result blocks the M11-11
sign-off. [Performance follow-up #429](https://github.com/KKloudTarus/tauminus/issues/429)

For a repeat macOS run, `display-power.txt` records the display mode reported
by macOS and the active power policies. A runner can omit the display refresh
rate. The blank-page frame count measures WebKit's actual callback cadence.

Each flood logs the last probe and the actual nearest-rank p99 sample, with
zero-based input indices. Equal durations retain input order. Stage times use
the page's `performance.timeOrigin + performance.now()` clock. In ordinary
floods, `startedAt`, `lastFrameAt` and `endedAt` record when frame callbacks
ran. Frame gaps and dropped frames use the display timestamp supplied to
each animation frame callback. If the pending frame's timestamp predates observed
completion, the benchmark counts one more refresh.

`firstOutputAt` is the first nonempty IPC message on the quiet pane after
input. It can belong to an earlier key or its backspace. `echoOutputAt` is the
arrival of the IPC message that wrote the expected key into the target cell.
`echoParsedAt` records the write callback that changed that cell. The probe
confirms the echo when the cursor is just past the key, even if a later
write moved it there. A missing stage is null. `finishedAt` is the matching
row render when `rendered` is true, or the timeout callback otherwise. Both
outcomes count toward p99.
The completion timestamp is when the benchmark observes the flood marker.

In a native terminal benchmark, `echoMessageIndex` identifies the ordered output
message that wrote the matching cell. A split write retains its parent message
index. Missing metadata and ambiguous echoes leave it null. Match that index
and the quiet channel in `clockStart` and `clockEnd` to `bench echo dispatch` in
`app.log`. Tauri records the sample before dispatching the original raw payload.

The native clock counts milliseconds from a Rust `Instant`. Each calibration
in the timing note brackets its matching native sample by webview times
`before` and `after`. For a calibration at native time C and a dispatch at D,
the dispatch falls between `before + D - C` and `after + D - C` in webview
time, subject to clock drift and the resolution of the webview timer. Compare
both calibrations around the scenario. A round trip reported as zero still has
uncertainty of a timer tick.
Subtract these bounds from `echoOutputAt` to bound dispatch-to-receipt latency.
A missing or nonunique channel/index match, a channel change, or incompatible
clock bounds leaves the split unknown. The input-to-render budget uses the
original webview clock throughout.

Probes alternate two ASCII letters and erase each with a backspace. A
delayed echo of one letter cannot satisfy a probe for the other. If both
letters are outstanding, the probe repeats the latest one, records
`ambiguous: true` and counts a timeout. Seeing that repeat allows the next
probe to use the other letter again because the quiet shell processes input
in order. After a log note, the next probe waits for the note's completion
marker and the new shell prompt before it starts the input clock.

## 2026-12-08: full-shell terminal budgets on the standard hosted runners

Each job at `b131262d` ran four panes with Hosts, Agents and the Inspector open.
All four jobs verified that the busy spinner turned. Windows and both macOS jobs
requested reduced motion. Each row below is one native run. Drops and p99 in the
last three rounds show the largest value of each metric independently. The RSS
limit applies to the change from the preceding round. [Native run 47991569395](https://github.com/hofang42/tauminus/actions/runs/47991569395)

| Platform | Blank / idle dropped | Plain 500 MiB dropped / p99 | Spinner 500 MiB dropped / p99 | Three rounds, worst dropped / p99 | Post-round webview RSS (MiB) | Terminal gate |
|---|---:|---:|---:|---:|---:|---|
| Linux, auto | 0% / 0% | 0% / 25 ms | 0% / 17 ms | 0.237% / 25 ms | 387, 394, 357 | Passed |
| Windows, auto | 0% / 0% | 0% / 17.8 ms | 0% / 17.9 ms | 0.052% / 39.1 ms | 359, 330, 310 | Passed |
| macOS, auto | 0.327% / 0% | 2.613% / 40 ms | 0.476% / 23 ms | 3.315% / 38 ms | 402, 402, 403 | Passed |
| macOS, DOM | 0.654% / 0.818% | 2.509% / 55 ms | 1.959% / 32 ms | 6.28% / 93 ms | 368, 369, 369 | Missed |

Linux and Windows dropped zero frames at full-shell idle. All four jobs stayed
within 50 MiB between successive rounds. macOS DOM exceeded the 50 ms input
p99 limit in the plain flood (55 ms), round two (69 ms) and round three (93 ms).
Round three also dropped 6.280% of frames, above the 5% limit. The macOS
performance investigation remains open. [Issue #429](https://github.com/KKloudTarus/tauminus/issues/429)

The DOM trace splits each over-budget p99 input sample at the arrival of
its matching echo in the webview, the xterm write callback and the matching
row render. Both renderers ran with an animated spinner and reduced motion
requested. DOM used a 31 × 13 grid and auto used 35 × 13.

| macOS DOM scenario | Probe index | Input to echo arrival | Arrival to parse | Parse to render | Total |
|---|---:|---:|---:|---:|---:|
| Plain 500 MiB | 9 | 24 ms | 1 ms | 30 ms | 55 ms |
| Three panes, round 2 | 196 | 49 ms | 0 ms | 20 ms | 69 ms |
| Three panes, round 3 | 122 | 90 ms | 0 ms | 3 ms | 93 ms |

Each row is the single rendered probe at the scenario's nearest-rank p99.
In round three, 90 of 93 ms had elapsed by the first webview output
callback, which also carried the matching echo. That interval includes
the trip through the PTY and scheduling the webview callback. The trace
cannot separate those costs. The blank-page callbacks ran at about 60 Hz
on both runners. Their power reports omit the physical refresh rate.
The traces are in the `bench-macos-latest-dom` and `bench-macos-latest-auto`
artifacts. [Benchmark run](https://github.com/hofang42/tauminus/actions/runs/47991569395)

## 2026-12-09 full-shell terminal budgets on Linux and Windows

Both platforms passed all seven scenarios on release build `9d681984` with
the `auto` renderer. Four panes shared the window with Hosts, Agents and the
Project Inspector open. The second 500 MiB flood verified that the spinner
turned on both platforms, including Windows with reduced motion requested.
[Product commit](https://github.com/pho-veteran/tauminus/commit/9d681984ebe40c24cd13cafcff4c885ce8fa80a1) · [Run 48404104718](https://github.com/pho-veteran/tauminus/actions/runs/48404104718)

| Scenario | Linux dropped / input p99 | Windows dropped / input p99 | Post-round webview RSS, Linux / Windows (MiB) |
|---|---:|---:|---:|
| Blank page, 10 s | 0% / — | 0% / — | — |
| Full shell idle, 10 s | 0% / — | 0% / — | — |
| Plain 500 MiB | 0.186% / 23 ms | 0% / 14.9 ms | — |
| 500 MiB with animated spinner | 0.356% / 26 ms | 0% / 19.4 ms | — |
| Three panes, 60 s, round 1 | 1.193% / 25 ms | 0.052% / 18.3 ms | 318.46 / 321.79 |
| Three panes, 60 s, round 2 | 1.350% / 27 ms | 0% / 27.6 ms | 317.66 / 310.88 |
| Three panes, 60 s, round 3 | 1.090% / 27 ms | 0% / 47.6 ms | 317.59 / 307.05 |

The blank and idle scenarios send no keystrokes. The gate uses unrounded
measurements. Between successive rounds, settled webview RSS changed by at
most 0.80 MiB on Linux and 10.91 MiB on Windows, within the 50 MiB limit.
Ubuntu 22.04 completed on attempt 1. The first Windows job ended before it
published an artifact, and attempt 2 supplied the Windows measurements.
[Linux artifact](https://github.com/pho-veteran/tauminus/actions/runs/48404104718/artifacts/16335823591) · [Windows artifact](https://github.com/pho-veteran/tauminus/actions/runs/48404104718/artifacts/16343171860)

The three-platform gate remains open. In the macOS WebGL comparison, the
instrumented control based on `9d681984` reached 59 ms input p99 when it
ran first and 81 ms when it ran second, both above the 50 ms limit.
[macOS run 48389626204](https://github.com/pho-veteran/tauminus/actions/runs/48389626204) · [Issue #429](https://github.com/KKloudTarus/tauminus/issues/429)

## 2026-12-09 macOS full-shell terminal budgets

Two 60 Hz ARM Macs compared the `9d681984` control from PR #687 with the
experimental echo-paint build `3f67ed13` in opposite launch orders. Each
runner used one release executable with a separate frontend entry for each
build. The first two result columns show the control with timing and renderer
probes at `dfecf609`. The last two columns show the earlier product revision
`cf394a83` with probes at `e5ab241f`. All four runs kept four panes open
and verified a turning spinner with reduced motion requested.
[Current paired run 48419065780](https://github.com/pho-veteran/tauminus/actions/runs/48419065780) · [Earlier matrix 48226285693](https://github.com/pho-veteran/tauminus/actions/runs/48226285693) · [Product PR #687](https://github.com/KKloudTarus/tauminus/pull/687)

Each scenario shows dropped frames and, when the quiet pane received keys,
input p99. The final row gives settled WebKit RSS after each 60-second round.

| Scenario | `9d681984` WebGL, control first | `9d681984` WebGL, control second | `cf394a83` WebGL | `cf394a83` DOM |
|---|---:|---:|---:|---:|
| Blank page, 10 s | 0% | 0.4894% | 0.6536% | 0.3263% |
| Full shell idle, 10 s | 0% | 0% | 0% | 0.3279% |
| Plain 500 MiB | 2.3925% / 57 ms | 2.1935% / 31 ms | 0.6893% / 22 ms | 0.5714% / 21 ms |
| 500 MiB with animated spinner | 2.4519% / 39 ms | 2.9764% / 40 ms | 2.3124% / 45 ms | 0% / 19 ms |
| Three panes, 60 s, round 1 | 2.4054% / 33 ms | 2.3835% / 42 ms | 4.1916% / 33 ms | 0.5763% / 20 ms |
| Three panes, 60 s, round 2 | 3.8544% / 44 ms | 6.2285% / 132 ms | 1.3598% / 24 ms | 0.0552% / 19 ms |
| Three panes, 60 s, round 3 | 3.7517% / 36 ms | 5.5541% / 121 ms | 1.8589% / 26 ms | 0.4390% / 32 ms |
| Post-round RSS 1 / 2 / 3 (MiB) | 415.33 / 417.67 / 424.50 | 408.11 / 408.86 / 409.30 | 410.80 / 411.75 / 412.72 | 366.16 / 366.89 / 367.72 |

Both earlier runs passed. The newer control missed the plain flood's
50 ms input budget when it ran first. When it ran second, rounds two and
three exceeded both the 5% frame limit and the 50 ms input limit. The
terminal gate printed the scenario, measured value and limit, and the job
exited with status 1.
[Control first](https://github.com/pho-veteran/tauminus/actions/runs/48419065780/artifacts/16346141053) · [Control second](https://github.com/pho-veteran/tauminus/actions/runs/48419065780/artifacts/16344979474) · [Failing job log](https://github.com/pho-veteran/tauminus/actions/runs/48419065780/job/148715046089) · [Earlier WebGL](https://github.com/pho-veteran/tauminus/actions/runs/48226285693/artifacts/16248374581) · [Earlier DOM](https://github.com/pho-veteran/tauminus/actions/runs/48226285693/artifacts/16248378478)

A separate repeat of the same `9d681984` control measured a **107.6875 MiB**
increase in settled WebKit RSS in round three with the extra pane trace off.
The limit on the absolute change from the preceding round is 50 MiB.
[Control RSS artifact](https://github.com/pho-veteran/tauminus/actions/runs/48405894813/artifacts/16339661538)

The experimental echo-paint build reached **69 ms and 61 ms** p99 in
rounds one and two when it ran second. When it ran first, frame loss and
input p99 stayed within budget. Settled RSS increased by **57.1094 MiB** in
round three. PR #687 records seven measured optimization variants and requests
a post-merge follow-up using the merged revision and the original budgets.
[Echo-paint second](https://github.com/pho-veteran/tauminus/actions/runs/48419065780/artifacts/16344612344) · [Echo-paint first](https://github.com/pho-veteran/tauminus/actions/runs/48419065780/artifacts/16345706830) · [PR #687](https://github.com/KKloudTarus/tauminus/pull/687)
