<!-- SPDX-FileCopyrightText: 2026 Tauminus contributors -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Wry 0.58.2 custom protocols and IPC

The workspace patches the already-transitive Wry 0.58.2 release from crates.io
(Apache-2.0 OR MIT). Its public custom-protocol callback takes an owned
`Request<Vec<u8>>`. The local hook passes the native stream to the host before
Wry takes ownership of the bytes. The hook serves GTK's GInputStream,
WebView2's IStream, and WKWebView's NSData and NSInputStream. An exhausted
budget returns a Tauri error response before command dispatch.

The host may return separate accounting for parsing and for the command-owned
payload. Tauri drops the HTTP request parts after parsing or a parse error,
freeing the ingress slot and scratch bytes. The payload debit follows the
synchronous handler and its asynchronous responder until both release it.

With a policy installed, native script messages only wake the host with the
source URI and trusted webview ID. The host pulls bounded frames. Without a
policy, Wry retains its normal message API. The shipped Tauminus targets are
Linux, Windows and macOS. The mobile-width layout runs in the desktop webview.

The same policy checks custom-protocol and wake URLs before copying native
strings into Rust. The UTF-8 limit is 65,534 bytes, the maximum accepted by
`http::Uri`. WebView2's HTTP(S) scheme workaround can lengthen a protocol URL
before Wry restores it. Its intermediate representation has a separate native
limit of three times the canonical URL limit. Windows checks COM-owned UTF-16
buffers, macOS checks NSString lengths, and GTK borrows WebKit's C strings.

With the policy installed, all three backends check custom-protocol HTTP
methods against a 64-byte UTF-8 limit before copying or parsing them. The
limit leaves room for extension methods such as `VERSION-CONTROL`.

The patch can be removed when both the custom protocol and script-message
APIs expose a pre-allocation hook on all three desktop backends. Preserve the
application's bounds and transport contract tests when updating Wry.

Run `cargo test --locked -p tauminus-desktop --test wry_protocol` to exercise
the patched native adapters with the application's locked dependencies. A
desktop dev-dependency enables the test helpers. The CI matrix checks the
individual receipt, method and URI results, including Windows URL remapping.
The manifests register Wry’s existing optional WebKitGTK 2.42 check with
rustc, and the `macos_12_unavailable` cfg its build script sets for debug
builds on macOS before 12. GTK keeps its pre-2.40 JavaScript API at the call sites that
support older installations when CI treats warnings as errors.
