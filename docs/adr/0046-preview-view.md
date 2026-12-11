# ADR 0046: The preview is a bare child webview behind a checked forward

- Status: accepted, amended 2026-12-11 (the prod guard is deferred to #814)
- Date: 2026-12-01

## Context

[Spec 14.2](../spec.md#142-services-and-preview) opens a service as a tab of the
project. [Spec 14.3](../spec.md#143-in-app-browser-and-design-mode) says the
preview "runs in an isolated view with no access to the app" (14.3-R1) and that
remote dev servers load through Tauminus forwards, which check each request's
Host header (14.3-R2). [Spec 25](../spec.md#25-rules-that-apply-everywhere) rule 6
says closing a preview runs no command and changes no task.

A preview renders a page that a project, a dependency or a stranger's repository
wrote. The page runs script. The app holds the vault, the sessions and 106
commands. The decisions below keep the first from reaching the second.

What exists today:

- `apps/desktop/src-tauri/capabilities/main.json` grants 106 commands to
  `"windows": ["main"]`. Tauri matches a capability by window label or webview
  label (`RuntimeAuthority::resolve_access`, `tauri-2.12.5/src/ipc/authority.rs`).
  A child webview of window `main` therefore matches that capability by its
  window label. Only the origin check stops it today: a page at an `http://`
  address is a remote origin, and no capability lists `remote` URLs.
- Tauri prepends its bridge to the initialization scripts of every webview it
  creates, remote pages included (`manager/webview.rs`, lines 168 to 204). The
  script defines `window.isTauri` and `window.__TAURI_INTERNALS__` with
  `Object.defineProperty` and no `configurable`, so no later script can delete
  them. `withGlobalTauri` is `false` in `tauri.conf.json`, so `window.__TAURI__`
  does not exist.
- A page whose address is relative to `devUrl` (`http://localhost:1420` in a
  debug build), to `tauri://localhost`, or to a custom scheme the app registered
  counts as local (`is_local_url`). The app registers no custom scheme.
- The app CSP in `tauri.conf.json` applies to responses of the `tauri://`
  protocol. It does not apply to a page loaded from the network.
- No code calls `emit` on the app handle, so no event reaches every webview.
- `Window::add_child` is behind the `unstable` feature of `tauri`
  (`window/mod.rs`, line 1224). The workspace does not enable it.
- A forward is a listener on the client plus a `direct-tcpip` channel per
  connection ([ADR 0010](0010-connections-and-forwarding.md),
  `crates/tauminus-ssh/src/tunnel.rs`). It copies bytes and parses none of them.
  The path named in plan item `M8-10` as `forward.rs` is the agent relay. The
  tunnel code lives in `tunnel.rs`.

## Decisions

### One webview, one origin, no way back into the app

The backend creates the preview as a child webview of the main window, with
label `preview-<n>`. The frontend never creates it and never passes a URL.
`preview_open` takes a project id and a rule or service id. The backend
resolves host and destination from its own state. The tab only reports where to
place the view (a rectangle in logical pixels). The backend clamps it to the
window.

The webview is built with:

| Setting | Value | Why |
|---|---|---|
| Capability | none | The ACL then denies every command and plugin call. |
| `incognito` | true | Cookies and storage stay in memory on every OS. |
| `data_directory` | `<app local data>/preview/<uuid>`, mode 0700 | The engine's own files stay apart from the main webview. macOS ignores it and uses the non-persistent store. |
| `devtools` | false, in debug builds too | A debug build enables it by default. |
| `on_navigation` | allow the preview origin only (below) | Covers links, scripts and redirects. |
| `on_new_window` | deny | `window.open` and `target=_blank`. |
| `on_download` | return false | A page does not write into the user's folders. |
| `on_permission_request` | deny every kind | Camera, microphone, location, notifications, clipboard read. |
| `disable_drag_drop_handler` | set | A file dropped on the view cannot reach the transfer code (epic rule X7: no transfer starts before the user agrees). |
| Initialization script | none | Nothing of ours runs in the page. |

`devtools` stays off because the external browser covers inspection and the
view then has one surface less. The owner may overrule this for debug builds.

The data directory is per preview, not per app. Cookies ignore the port, so two
previews at `127.0.0.1:41000` and `127.0.0.1:41001` would share one jar, and a
page from one service could set or read the session of another. A close deletes
the directory. The start of the app deletes the whole `preview/` directory,
because no preview survives a restart. A crash leaves at most the empty engine
files of a view that held no persistent cookies.

**Capabilities.** `main.json` changes from `"windows": ["main"]` to
`"webviews": ["main"]`. The main window's own webview carries the label `main`.
A child webview `preview-<n>` of the same window then matches nothing, even if
its origin were ever taken for a local one. The change goes in one commit, in
this order:

1. Add the scan test below. It fails on the current file, since `windows:
   ["main"]` matches the pair.
2. Change the one key in `main.json`. No permission entry changes.
3. Run the scan and the e2e suite. The main webview keeps all 106 commands.

The scan test mirrors the runtime rule of `resolve_access`: a capability matches
a webview if one of its `webviews` patterns matches the webview label OR one of
its `windows` patterns matches the label of the window that holds the webview.
It uses the real pair, parent window `main` and webview `preview-<n>`, and runs
for n in 1 to 8. For every file in `capabilities/` it asserts:

- no `webviews` pattern matches `preview-<n>`,
- no `windows` pattern matches `main`, so a capability scoped to the parent
  window cannot reach the child,
- there is no `remote` key.

A positive control runs in the same test: the main webview, with window `main`
and webview `main`, is matched by `main.json`. A scan that matches nothing would
otherwise pass. The patterns use the glob the runtime uses, not string equality.

**The bridge stays inert, not absent.** Tauri 2.12.5 offers no switch to leave
the bridge out of a webview, and `__TAURI_INTERNALS__` cannot be deleted
(Context). The control is the denial, so the isolation tests (below) prove the
denial for every command rather than the absence of the object. Plan exit
criterion 6 of M8 and the first test of issue #195 said "undefined" for
`__TAURI_INTERNALS__`. `docs/plan/epic.md` is amended with this ADR to the tests
below, and issue #195 takes the same text. If a test shows any
command or event reachable from the preview, the fallback is a plain `wry`
child webview that Tauri's manager never touches, which has no bridge at all.
That costs a raw-window-handle path per OS and is not taken before a test fails.

**The origin.** The only origin the view may load is `http://127.0.0.1:<P>`, the
address of its own preview listener (next section). The backend builds URLs from
a path and a query: `preview_navigate` takes a string that must start with one
`/` and not `//`, the backend appends it to the origin, and parses the result
again to compare origin, scheme and port. The check in `on_navigation` allows a
URL if and only if:

- the scheme is `http`,
- the host is the literal `127.0.0.1`,
- the port is `P`,
- there is no user or password part.

The first load of `about:blank` is allowed. Everything else is blocked and
reported to the tab with the URL, sanitised and cut to 200 bytes: other hosts,
`localhost`, `[::1]`, `https:`, `file:`, `data:`, `blob:`, `javascript:`,
`ipc:`, `asset:`, `tauri:` and `http://tauri.localhost`. The tab offers **Open in
external browser** for an `http` or `https` target, through `open_link` and its
scheme check, after one click. Nothing opens by itself.

The address is always the IP literal, so the webview never resolves a name to
reach the listener. In a debug build `http://localhost:1420` is a local origin
for Tauri, and `127.0.0.1` is a different host string, so the preview origin
never matches `devUrl`. A rule or service whose destination is the `devUrl`
origin is refused for preview in debug builds.

An address typed in the tab is accepted if its origin is the preview origin or
the destination of the rule, which the tab shows. It is rewritten to a path.
Any other address is refused with "outside this preview".

Redirects count as navigations. A `Location` that names another origin ends as
a blocked navigation, and the tab shows it. Whether each OS webview calls
`on_navigation` for a server redirect and for a frame is a platform fact that
the tests below check on Linux, Windows and macOS. A redirect that slipped
through would land in a webview that has no capability, so the damage is bounded
by the isolation above.

Previews load plain `http`. Tauminus does not terminate TLS for the page. A
destination that answers TLS to a plain request is reported (see Failure
classes). The tab offers the external browser for it.

### The preview listener

A preview does not reuse the tunnel's own listener. Checking Host on the shared
listener would break `curl`, an IDE and every other client of the same tunnel
that sends another Host. A preview opens a second listener, in preview mode,
for the same destination. Closing the view closes only that listener. The
tunnel rule keeps its state, its listener and its connections, which is what
spec 25 rule 6 and the M8 demo ("close it, see the tunnel still Active")
require.

The address bar and navigation history follow top-level document loads. If a
page changes its route with the History API, Copy address and Open in external
browser use the address of the last document load.

| Property | Value |
|---|---|
| Kinds | Local rules only. Remote and Dynamic rules have no preview mode. |
| Bind | `127.0.0.1`, port 0 (the OS picks), one address only. No `::1`. |
| Upstream | A `direct-tcpip` channel on the host's shared connection to the rule's destination. For This computer, a TCP connection to a loopback destination (127.0.0.0/8, `::1`, `localhost`). The upstream never comes from a request. |
| Lifetime | Opens with `preview_open`, closes with `preview_close`, with the window, with the app, and when the connection `watch` fires. |
| Connections | At most 64 at once (the tunnel allows 256). The slot is taken at accept. A connection that sends nothing holds it for at most 10 s. |
| Previews | At most 8 open at once, one per project. A ninth is refused with a message. |
| Needs | The rule is Active. A rule that is Stopped, Starting or Failed refuses the open and the tab says "Tunnel not running". |
| Agents | `preview_*` commands exist in `main.json` only. No agent tool and no `tauminus` command opens a preview. |

A listener that serves This computer has no SSH connection and no `Connections`
entry. The Host check, the limits and the classification are the same code. The
upstream is a trait the SSH adapter and a local connector both implement, so the
head rules sit in `tauminus-domain` and run without a network (below).

### The Host check and the head rules

The check runs on the client-to-upstream direction only. The reply direction is
the existing `pipe` with its 4 MiB per channel, 64 MiB per connection and 30 s
limits, unchanged except for the TLS check of the first reply bytes (see Failure
classes). The forward adds, removes and rewrites no header, so the dev
server sees the Host the page used and builds correct absolute URLs.

Each request head is read into a buffer of 16 384 bytes, terminator included,
and judged by a pure function in `tauminus-domain`:
`judge_head(bytes, origin, policy) -> Pass | Refuse { status, reply }`. It is
O(h) for a head of h bytes, h at most 16 384, once per request. No byte of a
head reaches the host before the verdict.

**Host.** Exactly one `Host` header, and its value equals `127.0.0.1:<P>` when
compared ASCII case-insensitively after trimming optional whitespace. A missing
or repeated header is 400. Any other value is 421. A bare `127.0.0.1` without
the port fails, `localhost:<P>` fails, and so does the literal of another
loopback address. A dev server that redirects to `http://localhost:3000/` ends
in a blocked navigation. The tab shows the cause, and the user fixes the
server's configured host.

**Refused heads.** Each row sends a fixed reply of at most 160 bytes with
`Connection: close`, then closes. The reply echoes nothing from the request.

| Input | Reply |
|---|---|
| First bytes are not a request line (a TLS ClientHello, binary, a SOCKS greeting) | none, close |
| 16 384 bytes with no `CRLF CRLF` | 431, close |
| No complete head after 10 s | none, close |
| Bare LF, NUL, another control byte, obsolete line folding, a space before a colon, a header name that is not an RFC 9110 token | 400 |
| Version other than `HTTP/1.1`: `HTTP/1.0`, `HTTP/2.0` including the `PRI * HTTP/2.0` preface | 505 |
| Method `CONNECT` or `TRACE` | 405 |
| Request target in absolute or authority form | 400 |
| `Host` missing or repeated | 400 |
| `Host` is not `127.0.0.1:<P>` | 421 |
| `Sec-Fetch-Site` is `cross-site` | 403 |
| `Content-Length` repeated, not all digits, or sent with `Transfer-Encoding` | 400 |
| `Transfer-Encoding` other than exactly `chunked` | 501 |
| `Upgrade` other than exactly `websocket`, or an upgrade with a body | 501 |
| On a prod host without Allow writes: a method other than `GET`, `HEAD`, `OPTIONS`, or any `Upgrade` (below) | 405 with `Allow` |

A synthetic reply is sent only while no byte has gone upstream on that
connection. On a later request of a kept-alive connection the upstream may be
sending the previous response, and an inserted reply would corrupt its framing.
There the forward closes without a reply.

`Sec-Fetch-Site: cross-site` stops a page in another browser from posting to the
loopback port. Host alone does not, since such a request carries the right Host.
Clients that send no `Sec-Fetch-Site` pass, as they do for any local port.
Another local process can always connect to a loopback port. The port is random
per preview and open only while the view is, which narrows the window and does
not close it (as for a tunnel in ADR 0010).

**DNS rebinding.** A rebinding page needs a name that resolves to
`127.0.0.1`. The webview loads an IP literal, so no name is resolved on its way
to the listener. A request that does arrive with a rebound name, from the
external browser or from a frame, carries that name in Host and gets 421 before
any byte reaches the host. The destination name is resolved by the SSH server
and never by this machine. The request cannot choose it.

**Framing.** After a head passes, the forward copies the body and finds the
next head, so it judges every request on a kept-alive or pipelined connection:

- No `Content-Length` and no `Transfer-Encoding`: no body.
- `Content-Length: n`: the next n bytes are body. Counting costs nothing per
  byte. There is no cap, so uploads work.
- `chunked`: the forward reads chunk-size lines of at most 128 bytes (up to 16
  hex digits and an extension), skips each chunk by its length, and reads
  trailers up to 16 384 bytes. A malformed size line closes the connection.
- Bytes that arrive after the body are held in the head buffer. More than 16 384
  of them without a terminator is 431.

Content-Length with Transfer-Encoding, repeated Content-Length, bare LF and
folding are the inputs that make two parsers disagree about where a request ends.
They are refused, so the host never sees a body this check framed differently.
A host parser that is lax about something else still sees only heads that
passed.

**HTTP/2.** The listener speaks HTTP/1.1 only. A page loaded over `http://` is
not offered HTTP/2 by the webview. The `PRI` preface gets 505, and `Upgrade: h2c`
gets 501, so the host never sees h2.

**Upgrade and WebSocket.** Hot reload needs WebSocket, so an upgrade to
`websocket` is allowed after the same head checks, including Host and
`Sec-Fetch-Site`, except on a prod host without Allow writes, where it is
refused (below). The connection then enters upgrade mode:

- Client bytes that arrive before the first upstream byte close the connection.
  A client waits for the 101, so a pipelined request or a second head hidden
  behind the upgrade never passes.
- If the first upstream bytes are `HTTP/1.1 101`, both directions relay raw
  until either ends. The forward parses no frames.
- Any other first reply is relayed to its end while client bytes stay refused.
  The connection ends after that reply.

**Idle and slow peers.** 10 s to complete a head. 120 s with no bytes in either
direction between requests closes the connection. A peer that does not read
loses its connection after 30 s, by the existing reset rule. Per connection the
forward holds one 16 384-byte head buffer and one 16 KiB read buffer. That is 2
MiB for 64 connections, 16 MiB for 8 previews. The response budget of ADR 0010
is separate.

**Logging.** The forward counts refusals by class and keeps the last Host value
it refused, stripped of control and bidirectional characters and cut to 64
bytes. It never logs or stores cookies, `Authorization`, paths or queries. The
dialog shows the counts, as it shows resets today.

### Failure classes

The webview gives no reason when a load fails. The forward sees why each
connection failed, so it reports the class:

| Class | Source |
|---|---|
| Tunnel not running | The rule is not Active when the view opens, or the connection `watch` fired. The listener closes. No probe runs. |
| DNS error | The server's channel-open refusal names a failed name lookup. Matched on the lookup error texts of the platform resolvers ("Name or service not known", "Temporary failure in name resolution", "nodename nor servname provided"). An IP-literal destination cannot produce it. |
| TLS error | The first reply bytes on a connection are a TLS record (`15 03` or `16 03`) to a plain request. The forward drops them and closes. |
| Service not responding | The channel open is refused or times out (15 s), the connect fails, or a probe fails, and the text is not a lookup failure. |

A refusal text that matches nothing reads Service not responding with the
server's text. It never reads DNS error by guess.

Over SSH the cause is not available at all: the SSH library drops the
description that comes with a channel-open refusal. A refused open over SSH
therefore reads as a fifth state, **Remote cause unknown**, with the text
"The remote host did not answer; the cause is not known over SSH, so a DNS
failure cannot be told from a stopped service." It is typed
(`PreviewFailure::RemoteUnknown`, `remoteUnknown` in the bindings) and it
triggers the same rate-limited service probe. DNS error appears only for a
destination on this machine, where the resolver's own error text is
visible. A failure triggers one
service probe ([ADR 0010](0010-connections-and-forwarding.md), amendment), at
most one per rule every 2 s, so a Reload loop does not hit the service.

### A preview of a prod host

Opening a preview runs no command (spec 25 rule 6). The page can still send
requests to a service on a prod host as the user, and the guard of
[ADR 0006](0006-prod-guard.md) reads commands, not HTTP. For a host with the
`prod` tag (`PROD_TAG` in `tauminus-domain`):

- The first open of a given destination in an app run asks for confirmation. The
  dialog names the host, the project and the destination, and says the page can
  send requests to that service. The default button is Cancel.
- The preview has a method restriction. Its forward passes `GET`, `HEAD` and
  `OPTIONS` and refuses other methods with 405. It also refuses a WebSocket
  upgrade with 405, since the frames after a 101 are outside the method check
  and carry any request the page chooses.
- **Allow writes** is per view. It needs the host name typed, as for any
  large-impact command (spec 25 rule 4). It lifts both the method restriction
  and the upgrade refusal. It resets when the view closes.
- Without writes, a dev server's hot reload does not connect. The tab says that
  the socket was refused and offers Allow writes.
- The tab shows the prod mark for as long as it is open.

A service can change state on a `GET`, so the restriction is not a read-only
guarantee. It removes the common write verbs and the socket channel. It does
not make a prod service safe to browse.

### Cookies, storage, downloads, popups, permissions, devtools, schemes

- **Cookies and storage.** `incognito` plus a directory of its own per preview.
  Nothing set by a page is visible to the main webview, to another preview or to
  the next open of the same preview. The tab's reload keeps them. A close
  discards them.
- **Downloads.** Refused. The tab says a download was blocked and names the
  file. The user can open the address in the external browser.
- **Popups.** Refused. The tab shows the blocked URL with the external-browser
  button.
- **Permission prompts.** Every kind is denied without a prompt.
- **Devtools.** Off, as above.
- **`file://`, `data:`, `blob:`, custom schemes.** Not navigable (above). The
  page may use `blob:` and `data:` URLs it creates for itself, as any page
  does. That does not change the top-level origin.
- **File input.** A file chooser the user opens lets the page read the one file
  the user picks. The page cannot pick files by itself.
- **Clipboard.** Read is denied. A page can still write the clipboard after a
  click, which the web platform allows and the view cannot stop. Text pasted
  into a terminal meets the prod guard at Enter (ADR 0006). The residue is
  listed under Consequences.
- **Events and channels.** The backend sends no data with an app-wide `emit`.
  Output goes through channels registered by the main webview. A test fails if
  `emit` on the app handle appears in `src-tauri`.

### Isolation tests

These ship with the implementation (`M8-10`). They run against a fixture dev
server, in the same process that runs the e2e tests. The fixture page runs
checks in the preview and posts the results to the fixture server.

| Test | Pass condition |
|---|---|
| Globals | `typeof window.__TAURI__` is `undefined` in the preview. `window.__TAURI_INTERNALS__` has no working `invoke`. |
| Invoke fails | `invoke` of each name in `command_names.rs`, and of `plugin:event\|listen`, `plugin:webview\|webview_close`, `plugin:window\|close`, rejects with an ACL error. A `fetch` to `ipc://localhost/<command>` and a call of `window.ipc.postMessage` change nothing and return no data. |
| Local origin | A navigation to `tauri://localhost/`, to `http://tauri.localhost/` (Windows), and in a debug build to `http://localhost:1420/` is blocked, and `invoke` still fails in the view after each attempt. |
| Capability scan | For the pair (window `main`, webview `preview-1` to `preview-8`), no file in `capabilities/` matches by webview label or by window label, and none has `remote`. `main.json` still matches (`main`, `main`). |
| Cookie store | A cookie set in the preview is absent from the main webview and from a second preview, and a cookie set in the main webview is absent from the preview. After close and reopen, the first preview's cookie is gone. |
| Navigation | A link, `location.assign`, a meta refresh, a 302 and a frame to each blocked origin of the list above do not load, and each is reported with its URL. |
| Popups, downloads, permissions | `window.open`, `target=_blank`, a `Content-Disposition: attachment` response and `getUserMedia`, `Notification.requestPermission`, `navigator.geolocation` and `navigator.clipboard.readText` each produce a denial and no prompt. |
| Drop | A file dropped on the view starts no transfer. |
| Host rule | See Host check tests below. |
| Close | Closing the view frees the webview (the label is gone, the data directory is gone) and the tunnel stays Active and its connections stay open. |
| Restart | A start after a kill with a preview open removes `preview/`. |

Host check tests, run against the `judge_head` function and against a live
listener with a counting upstream:

- `Host: internal.example` gets 421 and the upstream count stays 0.
- A head of 16 385 bytes gets 431. A head of 16 384 passes.
- Content-Length with Transfer-Encoding, two Content-Length headers, bare LF,
  folding and a space before a colon each get 400.
- Two pipelined requests, the second with a bad Host, close the connection
  without reply, and the upstream sees only the first.
- A chunked upload of 1 GiB passes, and the forward holds no more than its
  two 16 KiB buffers for it.
- A TLS ClientHello and a SOCKS greeting close the connection with no reply.
- An upgrade followed by a pipelined request closes the connection.
- A 101 response relays frames both ways.
- On a prod host without Allow writes, `POST` gets 405, `GET` passes, and a
  WebSocket upgrade gets 405 and reaches no upstream byte. With Allow writes the
  upgrade passes.

### Native engine checks

Unit tests cannot show what the native engine does with a page. The preview
is therefore off on a platform until a person has run the list below on that
platform's engine (WebKitGTK on Linux, WebView2 on Windows, WKWebView on
macOS) against the fixture dev server, and has set that platform's
`NATIVE_CHECKED` constant in `apps/desktop/src-tauri/src/preview.rs` to true.
While it is false, `preview_open` answers `unsupported_platform`,
`preview_available` gives the reason, and the tab offers the external
browser.

Run on each platform:

1. Cookies: a cookie set by the page is absent from the main webview and from
   a second preview. After close and reopen, the first preview's cookie is
   gone. A cookie set in the main webview is absent from the preview.
2. Redirect: a 302 to another origin and to `tauri://localhost/` is blocked
   and reported with its URL.
3. Frame navigation: an iframe that navigates to a blocked origin. wry 0.57
   routes every WebKitGTK and WKWebView frame navigation through the
   navigation handler, so it is expected to be blocked there. On Windows wry
   wires WebView2's `NavigationStarting` only, which is the main frame. A
   subframe navigation there is not covered by `on_navigation`. A page in a
   frame still has no capability and no way into the app, so record what the
   check shows and keep the limit in Consequences.
4. Popup: `window.open` and `target=_blank` open nothing and are reported.
5. Download: a `Content-Disposition: attachment` response saves nothing and
   is reported.
6. Permission prompt: `getUserMedia`, `Notification.requestPermission`,
   `navigator.geolocation` and `navigator.clipboard.readText` each end in a
   denial with no prompt shown.
7. Globals: `typeof window.__TAURI__` is `undefined`, and `invoke` of any
   command, `plugin:event|listen` and `plugin:window|close` rejects.
8. Drop: a file dropped on the view starts no transfer.

Record the engine version and the date next to the constant when it is set.
The Linux fixture passed all eight checks on WebKitGTK 2.52.6 on 2026-12-07
UTC, including isolation from the main webview, a second preview and a
reopened preview. Windows and macOS still await their native runs.

## Alternatives rejected

- **One listener per rule with a Host check on it.** It breaks every other
  client of that tunnel, and the tunnel exists before any preview.
- **A Tauri window with the main window's capability.** The capability would
  match by window label. The origin check would be the only barrier.
- **An iframe in the main webview.** The page would sit inside the webview that
  holds the IPC. The CSP `frame-ancestors 'none'` and `default-src 'self'` of the
  app would have to loosen.
- **A proxy for every request of the webview** (`proxy_url` to a local HTTP
  proxy). It would also block subresources on other origins. It needs a proxy
  protocol (absolute-form requests, `CONNECT` for TLS) and a per-OS feature on
  macOS, and its failure modes are not covered by tests here. Subresource
  requests to other origins stay unblocked, as in any browser.
- **Rewriting Host to the destination's.** It would hide the real origin from
  the dev server and break redirects and absolute URLs.
- **Closing after every request to avoid framing.** It costs one SSH channel
  open per request, one round trip each, and a page of 100 modules on a 50 ms
  link waits 5 s more over six connections.
- **TLS termination in the forward.** Tauminus would hold a private CA or
  accept any certificate, and either is a decision of its own.
- **A persistent profile per project.** Cookies of a prod admin page would
  stay on disk between runs.
- **Loading This computer's dev server directly.** The view would then have two
  allowed shapes of origin, no Host check and no uniform failure classes.

## Out of scope

Design Mode and its payload rules (14.3-R3, plan milestone M11), the mobile
emulator view (14.3-R4), PDF and Markdown previews in the work area (14.3-R5).
Browser features such as history, bookmarks, tabs inside the preview, find in
page and printing. Previews of remote origins that are not a Tauminus forward.

## Consequences

- The preview loads dev servers that speak plain HTTP. A server that serves only
  HTTPS shows a TLS error and an external-browser button.
- A dev server that insists on another Host (`localhost`, a project domain)
  fails with a blocked navigation until its configuration allows
  `127.0.0.1`. The tab says so.
- Hot reload by WebSocket works, except on a prod host without Allow writes. Server-sent events and long polling work, since
  the reply direction is a raw relay.
- Subresource requests from a page to other origins are not blocked. A page can
  `fetch` another origin the webview can reach, including other loopback ports,
  subject to that origin's CORS answer. The webview holds no secret of Tauminus.
  Another service on this machine is protected by its own checks.
- A page can write the clipboard after a click.
- `tauri` gains the `unstable` feature for `Window::add_child`. The API can
  change in a minor release, so `Cargo.lock` pins it and the version bump of
  `tauri` re-runs the isolation tests. Whether `add_child` works on the main
  window created from `tauri.conf.json` on all three desktop OSes is not
  proven here. Issue #195 proves it first, before any other work.
- A native child webview draws over the main webview's DOM. A palette, menu or
  dialog that opens above the preview rectangle is hidden by it. The backend
  hides the view while a modal is open and shows it when the modal closes.
  Issue #196 owns it.
- Each preview adds a webview. On Windows each data directory is its own
  WebView2 environment, which can mean its own process group. The limit of 8
  bounds it. The memory cost per view is not measured.
- The permission hook, the navigation hook for redirects and frames, and the
  incognito store differ by OS webview. Each has a test in the table, run on
  Linux, Windows and macOS. A hook an OS lacks fails its test there, and issue
  #195 reports it instead of weakening the test.
- Each preview adds a listener, at most 64 connections and 2 MiB of head
  buffers, and up to 64 channels on the host's connection. A busy preview
  shares the connection with SFTP and forwards, with the effects ADR 0010
  records.
- `main.json` changes its matcher from windows to webviews. Every command
  keeps working in the main webview. The capability scan test guards the
  change.
- `main.json` must never gain `remote` URLs without a new ADR.
- The head rules sit in `tauminus-domain` with no dependency added. The
  upstream trait and the listener sit in `tauminus-ssh`. The webview and its
  handlers sit in `apps/desktop/src-tauri`, the only crate that knows Tauri.
- Tests ship in `M8-10`: the table above, the head cases, and a fixture server
  with a page that reports its own checks.

## Amendment: the prod guard is deferred to #814

Amended 2026-12-11 for issue #815. The prod guard is deferred to
[#814](https://github.com/KKloudTarus/tauminus/issues/814), so text a preview
page writes to the clipboard and the user pastes into a terminal on a `prod`
host meets no guard at Enter. The confirmation and method restriction of "A
preview of a prod host" are unchanged.
