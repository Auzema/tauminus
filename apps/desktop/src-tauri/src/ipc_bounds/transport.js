// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Tauri initializes this closure before application scripts in each document.
((maxCount, maxBytes, checkpointBytes) => {
  const key = __INVOKE_KEY__;
  const api = window.__TAURI_INTERNALS__;
  const encode = new TextEncoder();
  const epoch = crypto.getRandomValues(new Uint32Array(4)).join("-");
  const checkpointDocument = Math.floor((globalThis.performance?.timeOrigin ?? Date.now()) * 1000);
  const frame = 24 * 1024;
  const metadata = 48 * 1024;
  // Keep a bounded way to answer prompts and use an existing terminal while other
  // operations wait. The native receiver reserves its own reader and payload budget.
  const controlSlots = Math.min(8, Math.floor(maxCount / 32));
  const controlBytes = Math.min(maxBytes, controlSlots * 64 * 1024);
  const ordinary = [];
  const checkpoints = [];
  const writes = [];
  const awaiting = new Map();
  const approvals = new Set();
  const approvalChanges = new EventTarget();
  let count = 0;
  let retained = 0;
  let checkpointTotal = 0;
  let available;
  let signingKey;
  let serial = 0;

  function busy() {
    return Object.assign(new Error("IPC receiver is busy"), { code: "busy" });
  }

  function room(item) {
    return Math.min(maxBytes - (item.control ? 0 : controlBytes) - retained + item.size,
      item.checkpoint ? checkpointBytes - checkpointTotal + item.size : maxBytes);
  }

  function charge(item, size) {
    if (!Number.isSafeInteger(size) || size < 0 || (size > item.size && size > room(item))) throw busy();
    const difference = size - item.size;
    retained += difference;
    if (item.checkpoint) checkpointTotal += difference;
    item.size = size;
  }

  // Count UTF-8, including JSON escapes when quoted, before allocating a copy.
  function byteLength(text, limit, quoted = false) {
    let size = text.length + (quoted ? 2 : 0);
    if (size > limit) throw busy();
    for (let i = 0; i < text.length; i++) {
      const unit = text.charCodeAt(i);
      if (unit < 128) {
        if (quoted && unit < 32) size += ((unit >= 8 && unit <= 10) || unit === 12 || unit === 13) ? 1 : 5;
        else if (quoted && (unit === 34 || unit === 92)) size++;
        else continue;
      } else if (unit < 2048) size++;
      else if (unit >= 0xd800 && unit <= 0xdbff && i + 1 < text.length &&
        text.charCodeAt(i + 1) >= 0xdc00 && text.charCodeAt(i + 1) <= 0xdfff) {
        size += 2;
        i++;
      } else size += quoted && unit >= 0xd800 && unit <= 0xdfff ? 5 : 2;
      if (size > limit) throw busy();
    }
    return size;
  }

  function serialized(value, item) {
    // JSON.stringify visits every value synchronously. Bound large strings and
    // native-to-JSON expansions before the serializer retains their output.
    let first = true;
    const data = JSON.stringify(value, function (name, original) {
      let val = original;
      if (val && typeof val === "object" && typeof val.__TAURI_TO_IPC_KEY__ === "function")
        val = val.__TAURI_TO_IPC_KEY__();
      // Only directory preparation and sealing carry an operation ID on these
      // commands. Observe the serialized field without re-reading the payload.
      if (name === "operation" && this === value && (item.cmd === "local_change" || item.cmd === "sftp_change"))
        item.transferReceipt = Number.isInteger(val) && val > 0;
      const remaining = room(item) - item.size;
      if (val instanceof Map) {
        if (val.size > 65536 || val.size > remaining / 4) throw busy();
        val = Object.fromEntries(val);
      } else if (val instanceof Uint8Array || val instanceof ArrayBuffer) {
        if (val.byteLength > 65536 || val.byteLength > remaining / 2) throw busy();
        val = Array.from(val instanceof Uint8Array ? val : new Uint8Array(val));
      }
      if (Array.isArray(val) && val.length > 65536) throw busy();
      let cost = first ? 0 : 1; // Conservatively include a comma per child.
      if (!first && !Array.isArray(this)) cost += byteLength(name, remaining, true) + 1;
      first = false;
      if (typeof val === "string") cost += byteLength(val, remaining, true);
      else if (typeof val === "number") cost += Number.isFinite(val) ? String(val).length : 4;
      else if (typeof val === "object" && val !== null) cost += 2;
      else cost += 5;
      charge(item, item.size + cost);
      return val;
    });
    charge(item, byteLength(data, room(item)));
    return data;
  }

  function boundedHeaders(input) {
    const headers = new Headers();
    let count = 0, size = 0;
    function append(name, value) {
      if (typeof name !== "string" || typeof value !== "string") throw new Error("Invalid IPC header");
      size += name.length + value.length;
      if (++count > 64 || size > metadata) throw busy();
      headers.append(name, value);
    }
    if (input?.[Symbol.iterator]) {
      for (const [name, value] of input) append(name, value);
    } else if (input) {
      for (const name in input) {
        if (Object.prototype.hasOwnProperty.call(input, name)) append(name, input[name]);
      }
    }
    return headers;
  }

  function capture(item, payload) {
    if (item.checkpoint && typeof payload?.checkpoints === "string") {
      if (typeof payload.id !== "string" || payload.id.length !== 32) throw new Error("Invalid recording ID");
      item.headers.set("x-tauminus-recording-id", payload.id);
      charge(item, byteLength(payload.checkpoints, room(item)));
      item.wire = encode.encode(payload.checkpoints);
    } else if (payload instanceof ArrayBuffer || ArrayBuffer.isView(payload) || Array.isArray(payload)) {
      charge(item, Array.isArray(payload) ? payload.length : payload.byteLength);
      item.wire = Array.isArray(payload) ? Uint8Array.from(payload)
        : payload instanceof ArrayBuffer ? new Uint8Array(payload.slice(0))
        : new Uint8Array(payload.buffer, payload.byteOffset, payload.byteLength).slice();
    } else {
      item.wire = serialized(payload, item);
    }
    item.headers.set("Content-Type", typeof item.wire === "string" ? "application/json" : "application/octet-stream");
    let names = 0, size = 0;
    for (const [name, value] of item.headers) {
      size += name.length + value.length;
      if (++names > 64 || size > metadata) throw busy();
    }
  }

  function removeHead(queue, item) {
    const index = queue.indexOf(item);
    if (index !== -1) queue.splice(index, 1);
    return index === 0;
  }

  function unqueue(item) {
    const lane = item.checkpoint ? checkpoints : ordinary;
    if (removeHead(lane, item) && lane[0]?.ready) window.ipc.postMessage("");
  }

  function finish(item) {
    if (!item.live) return false;
    item.live = false;
    clearTimeout(item.timer);
    unqueue(item);
    awaiting.delete(item.callback);
    awaiting.delete(item.error);
    charge(item, 0);
    retained -= metadata;
    count--;
    item.wire = null;
    if (item.checkpoint && removeHead(writes, item) && writes.length)
      void dispatch(writes[0]);
    if (item.stopWaiting) {
      approvals.delete(item.stopWaiting);
      approvalChanges.dispatchEvent(new Event("change"));
    }
    return true;
  }

  function failed(item, cause) {
    if (finish(item)) api.runCallback(item.error, {
      code: cause?.code ?? "invalid_argument", message: String(cause?.message ?? "IPC request failed"),
    });
  }

  // A lost native reply can outlive the human dialog. The SFTP page, including
  // a reopened page, can dismiss only the request represented by its button.
  Object.defineProperty(window, "__TAUMINUS_TRANSFER_APPROVAL__", {
    value: Object.freeze({
      getSnapshot() { return approvals.values().next().value; },
      subscribe(listener) {
        approvalChanges.addEventListener("change", listener);
        return () => approvalChanges.removeEventListener("change", listener);
      },
    }),
  });

  function watchHandoff(item) {
    clearTimeout(item.timer);
    item.timer = setTimeout(() => {
      if (item.abort) available = Promise.resolve(false);
      item.abort?.abort();
      failed(item, { code: item.transferReceipt ? "unconfirmed" : "unavailable", message: "IPC receiver unavailable" });
    }, item.cleanup || item.cmd === "transfer_receipt" ? 5000 : 120000);
  }

  Object.defineProperty(window, "__TAUMINUS_PULL__", {
    value(ticket, offset, permit, checkpoint) {
      const head = (checkpoint ? checkpoints : ordinary)[0];
      if (!head?.ready) return null;
      if (ticket === null) return head.meta;
      if (ticket !== head.ticket || permit !== head.permit) return null;
      if (offset === -1) {
        // The native eval callback can be lost even after this dequeue runs.
        // Keep the watchdog until the receiver confirms it got the ticket.
        watchHandoff(head);
        unqueue(head);
        head.wire = null;
        charge(head, 0);
        return ticket;
      }
      return btoa(String.fromCharCode(...head.wire.subarray(offset, offset + frame)));
    },
  });

  Object.defineProperty(window, "__TAUMINUS_REPLY__", {
    value: Object.freeze({
      epoch,
      owns(id, ticket) { return awaiting.get(id)?.ticket === ticket; },
      accepted(id) {
        const item = awaiting.get(id);
        // An interactive command can remain open until the user responds.
        // Checkpoints, transfer receipts and noninteractive cleanup keep their watchdog.
        if (item && !item.checkpoint && !item.cleanup && !item.transferReceipt) clearTimeout(item.timer);
      },
      deliver(id, value) {
        const item = awaiting.get(id);
        if (item && finish(item)) api.runCallback(id, value);
      },
    }),
  });

  function protocol() {
    // HEAD is CORS-safelisted. Tauri returns 405 without running a command.
    available ??= new Promise(resolve => {
      const timeout = setTimeout(() => resolve(false), 5000);
      Promise.resolve().then(() => fetch(api.convertFileSrc("transport", "ipc"), { method: "HEAD" }))
        .then(response => resolve(response.status === 405), () => resolve(false))
        .finally(() => clearTimeout(timeout));
    });
    return available;
  }

  async function sign(text) {
    signingKey ??= crypto.subtle.importKey("raw", encode.encode(key),
      { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
    return btoa(String.fromCharCode(...new Uint8Array(await crypto.subtle.sign(
      "HMAC", await signingKey, encode.encode(text),
    ))));
  }

  async function dispatch(item) {
    try {
      // A queued checkpoint gets its own handoff window when it becomes first.
      watchHandoff(item);
      const direct = await protocol();
      if (!item.live) return;
      if (direct) {
        item.headers.set("Tauri-Callback", item.callback);
        item.headers.set("Tauri-Error", item.error);
        item.headers.set("Tauri-Invoke-Key", key);
        if (item.cleanup || item.transferReceipt || item.checkpoint || item.stopWaiting) item.abort = new AbortController();
        if (!item.abort || item.stopWaiting) clearTimeout(item.timer);
        let cancel;
        try {
          const posted = (async () => {
            const response = await fetch(api.convertFileSrc(item.cmd, "ipc"), {
              method: "POST", headers: item.headers, body: item.wire, signal: item.abort?.signal,
            });
            if (!item.live) return null;
            const type = (response.headers.get("content-type") || "").split(",")[0];
            const value = type === "application/json" ? await response.json()
              : type === "text/plain" ? await response.text() : await response.arrayBuffer();
            const id = response.headers.get("Tauri-Response") === "ok" ? item.callback : item.error;
            return [id, value];
          })();
          // A native completion can be lost even after fetch returns headers.
          // Settle the sender independently of the browser honoring abort.
          const result = item.abort ? Promise.race([posted, new Promise((_, reject) => {
            cancel = () => reject(new Error("IPC receiver unavailable"));
            item.abort.signal.addEventListener("abort", cancel, { once: true });
          })]) : posted;
          const reply = await result;
          if (reply && finish(item)) api.runCallback(...reply);
        } catch (cause) {
          if (!item.live) return;
          // The POST may have committed. Only subsequent requests use fallback.
          available = Promise.resolve(false);
          if (item.transferReceipt) throw Object.assign(new Error("Transfer response unavailable"), { code: "unconfirmed" });
          throw cause;
        } finally {
          if (cancel) item.abort.signal.removeEventListener("abort", cancel);
        }
        return;
      }
      // Reserve the lane position before signing so same-lane requests cannot overtake.
      const lane = item.checkpoint ? checkpoints : ordinary;
      lane.push(item);
      if (typeof item.wire === "string") item.wire = encode.encode(item.wire);
      const descriptor = JSON.stringify({ ticket: item.ticket, cmd: item.cmd, callback: item.callback,
        error: item.error, size: item.size, headers: Object.fromEntries(item.headers) });
      if (descriptor.length > metadata) throw busy();
      const [tag, permit] = await Promise.all([sign(descriptor), sign("pull:" + item.ticket)]);
      if (!item.live) return;
      item.meta = JSON.stringify([descriptor, tag]);
      if (item.meta.length > metadata) throw busy();
      item.permit = permit;
      item.ready = true;
      awaiting.set(item.callback, item);
      awaiting.set(item.error, item);
      if (lane[0] === item) window.ipc.postMessage("");
    } catch (cause) {
      failed(item, cause);
    }
  }

  function send({ cmd, callback, error, payload, options }) {
    const checkpoint = cmd === "recording_save_checkpoints";
    const control = cmd === "ssh_prompt_reply" || cmd === "session_write" || cmd === "session_write_bytes" ||
      cmd === "session_acknowledge" || cmd === "session_close" || cmd === "plugin:__TAURI_CHANNEL__|fetch";
    // Reserve count and bounded metadata before serializing, signing or copying
    // any caller-owned bytes. Checkpoints leave capacity for control requests.
    if (count >= maxCount - (control ? 0 : controlSlots) || (checkpoint && writes.length >= Math.min(8, maxCount - 1)) ||
        retained + metadata > maxBytes - (control ? 0 : controlBytes) || typeof cmd !== "string" || cmd.length > 256) {
      api.runCallback(error, { code: "busy", message: "IPC admission limit reached" });
      return Promise.resolve();
    }
    const sequence = ++serial;
    const item = { cmd, callback, error, checkpoint, control, size: 0, live: true, ticket: epoch + "-" + sequence };
    count++;
    retained += metadata;
    try {
      item.headers = boundedHeaders(options?.headers);
      if (checkpoint) item.headers.set("x-tauminus-checkpoint-order", checkpointDocument + "-" + sequence);
      item.transferReceipt = cmd === "transfer_receipt" ||
        ["transfer_local", "transfer_download", "transfer_upload", "transfer_copy", "transfer_sftp_file"].includes(cmd);
      item.cleanup = cmd === "transfer_cancel_group";
      capture(item, payload);
      // Only the empty-path variant releases an already-issued native plan.
      // Inspect the captured wire so interactive approvals keep their open deadline.
      if (cmd === "transfer_authorize" && typeof item.wire === "string" && item.wire.length <= 256) {
        const args = JSON.parse(item.wire);
        item.cleanup = args?.id === null && Array.isArray(args.paths) && !args.paths.length &&
          Number.isInteger(args.plan) && args.plan > 0;
      }
      if (cmd === "transfer_authorize" && !item.cleanup) {
        item.stopWaiting = () => {
          if (!item.live) return;
          item.abort?.abort();
          failed(item, { code: "cancelled", message: "Stopped waiting for transfer approval." });
        };
        approvals.add(item.stopWaiting);
      }
      if (checkpoint) {
        writes.push(item);
        if (writes[0] !== item) return Promise.resolve();
      }
      const dispatched = dispatch(item);
      if (item.stopWaiting) approvalChanges.dispatchEvent(new Event("change"));
      return dispatched;
    } catch (cause) {
      failed(item, cause);
      return Promise.resolve();
    }
  }

  Object.defineProperty(api, "postMessage", { value: send });
})(256, 96 * 1024 * 1024, 64 * 1024 * 1024);
