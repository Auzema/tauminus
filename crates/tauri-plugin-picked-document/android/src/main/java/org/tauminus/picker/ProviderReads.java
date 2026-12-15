// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

package org.tauminus.picker;

import android.content.ContentResolver;
import android.content.res.AssetFileDescriptor;
import android.net.Uri;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;

import java.io.Closeable;
import java.io.IOException;
import java.io.OutputStream;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.FutureTask;
import java.util.concurrent.Semaphore;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;

final class ProviderReads {
    interface Reply {
        void complete(String name);
        void reject(String message);
    }

    static final class Control {
        final CancellationSignal signal = new CancellationSignal();
        private AssetFileDescriptor active;
        private boolean cancelled;

        synchronized void attach(AssetFileDescriptor descriptor) throws IOException {
            check();
            active = descriptor;
        }

        synchronized void detach() { active = null; }

        synchronized void check() throws IOException {
            if (cancelled) throw new IOException("Selection cancelled");
        }

        synchronized AssetFileDescriptor stop() {
            cancelled = true;
            AssetFileDescriptor descriptor = active;
            active = null;
            return descriptor;
        }
    }

    private static final String BUSY = "A document selection is already in progress.";
    private static final String UNAVAILABLE = "The selected document could not be read.";
    // One current selection, with room for one cancelled provider to finish unwinding.
    // A provider that ignores cancellation retains its slot; requests never queue.
    private final Semaphore slots = new Semaphore(2);
    private final long timeoutMillis;
    private Thread current;

    ProviderReads(long timeoutMillis) { this.timeoutMillis = timeoutMillis; }

    synchronized void start(ContentResolver resolver, Uri uri, int destinationFd, long limit, Reply reply) {
        if (current != null || !slots.tryAcquire()) {
            reply.reject(BUSY);
            return;
        }
        final ParcelFileDescriptor destination;
        try {
            // The Rust call still owns this exact open file until we answer.
            // Take our own duplicate before any timeout can wake that caller.
            destination = ParcelFileDescriptor.fromFd(destinationFd);
        } catch (IOException | RuntimeException invalid) {
            slots.release();
            reply.reject(UNAVAILABLE);
            return;
        }
        Control control = new Control();
        FutureTask<String> copy = new FutureTask<>(() -> {
            try (OutputStream output = new ParcelFileDescriptor.AutoCloseOutputStream(destination)) {
                return PickedDocument.copy(resolver, uri, output, limit, control);
            }
        });
        Thread worker = thread("document-provider-read", copy);
        current = thread("document-provider-deadline", () -> supervise(copy, worker, control, destination, reply));
        worker.start();
        current.start();
    }

    synchronized void cancel() {
        if (current != null) current.interrupt();
    }

    private void supervise(FutureTask<String> copy, Thread worker, Control control,
                           ParcelFileDescriptor destination, Reply reply) {
        try {
            String name;
            try {
                name = copy.get(timeoutMillis, TimeUnit.MILLISECONDS);
            } catch (TimeoutException | InterruptedException cancelled) {
                AssetFileDescriptor selected = control.stop();
                releaseCaller();
                try {
                    reply.reject("The document selection was cancelled or timed out.");
                } finally {
                    // Binder cancellation and a provider close may themselves block.
                    // The caller and the next selection are independent of both.
                    worker.interrupt();
                    close(selected);
                    close(destination);
                    control.signal.cancel();
                }
                return;
            } catch (ExecutionException failure) {
                releaseCaller();
                reply.reject(UNAVAILABLE);
                return;
            }
            releaseCaller();
            reply.complete(name);
        } finally {
            // Keep the worker bound even when a provider ignores close or cancellation.
            while (worker.isAlive()) {
                try { worker.join(); } catch (InterruptedException ignored) { /* keep the slot */ }
            }
            slots.release();
        }
    }

    private synchronized void releaseCaller() {
        if (current == Thread.currentThread()) current = null;
    }

    private static Thread thread(String name, Runnable runnable) {
        Thread thread = new Thread(runnable, name);
        thread.setDaemon(true);
        return thread;
    }

    private static void close(Closeable selected) {
        if (selected != null) {
            try { selected.close(); } catch (IOException ignored) { /* cancellation */ }
        }
    }
}
