// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Observe the quiet channel at Tauri's dispatch boundary without consuming any message.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use tauri::ipc::{CallbackFn, InvokeMessage};
use tauri::{Builder, Manager, Runtime};

struct Trace {
    clock: Instant,
    channel: AtomicU64,
}

pub(crate) fn configure<R: Runtime>(builder: Builder<R>) -> Builder<R> {
    if std::env::var_os("TAUMINUS_BENCH_OUT").is_none() {
        return builder;
    }
    let trace = Arc::new(Trace {
        clock: Instant::now(),
        channel: AtomicU64::new(u64::MAX),
    });
    builder.manage(Arc::clone(&trace)).channel_interceptor(
        move |view, CallbackFn(channel), index, _| {
            if trace.channel.load(Ordering::Relaxed) == u64::from(channel) && view.label() == "main"
            {
                let native_ms = trace.clock.elapsed().as_secs_f64() * 1000.0;
                tracing::debug!(channel, index, native_ms, "bench echo dispatch");
            }
            false
        },
    )
}

pub(crate) fn calibrate<R: Runtime>(message: &InvokeMessage<R>) {
    if message.command() != "session_acknowledge" {
        return;
    }
    let Some((channel, sequence)) = message
        .headers()
        .get("x-tauminus-bench-output")
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.split_once('/'))
        .and_then(|(id, seq)| Some((id.parse::<u32>().ok()?, seq.parse::<u32>().ok()?)))
    else {
        return;
    };
    let view = message.webview();
    if view.label() == "main"
        && let Some(trace) = view.try_state::<Arc<Trace>>()
    {
        trace.channel.store(u64::from(channel), Ordering::Relaxed);
        let native_ms = trace.clock.elapsed().as_secs_f64() * 1000.0;
        tracing::debug!(channel, sequence, native_ms, "bench echo calibration");
    }
}
