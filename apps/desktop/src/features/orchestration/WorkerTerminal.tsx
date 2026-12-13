// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Unicode11Addon } from "@xterm/addon-unicode11";
import { Terminal, type ITheme } from "@xterm/xterm";
import { useEffectEvent, useLayoutEffect, useRef, useState } from "react";
import { Button } from "@/design/index.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { hardenParser } from "@/features/terminal/repeat-guard.ts";
import { readWorkerTerminal, sendWorkerKeys } from "@/ipc/orchestra.ts";
import "./worker-terminal.css";

// A full screen reply may have more retained bytes behind it (orchestra/terminal.rs).
const pageSize = 32 * 1024;

function terminalTheme(style: CSSStyleDeclaration): ITheme {
  const color = (name: string) => style.getPropertyValue("--terminal-" + name).trim();
  const palette: Record<string, string> = {};
  for (const name of ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"]) {
    palette[name] = color(name);
    palette["bright" + name.charAt(0).toUpperCase() + name.slice(1)] = color("bright-" + name);
  }
  return {
    ...palette,
    background: color("background"),
    foreground: color("foreground"),
    cursor: color("cursor"),
    selectionBackground: color("selection"),
  };
}

function openTerminal(host: HTMLElement, live: boolean, send: (key: string) => void) {
  const style = getComputedStyle(host);
  const term = new Terminal({
    cols: 100,
    rows: 28,
    scrollback: 2000,
    disableStdin: true,
    allowProposedApi: true,
    fontFamily: style.getPropertyValue("--font-mono").trim() || "monospace",
    fontSize: 13,
    theme: terminalTheme(style),
  });
  term.loadAddon(new Unicode11Addon());
  term.unicode.activeVersion = "11";
  hardenParser(term);
  // Worker output has no access to the desktop clipboard or external links.
  term.parser.registerOscHandler(52, () => true);
  term.parser.registerOscHandler(8, () => true);
  term.open(host);
  term.textarea?.setAttribute(
    "aria-label",
    live ? "Worker terminal input" : "Worker terminal history",
  );

  // Keep Shift+Tab for leaving the terminal. Paste shortcuts must not become control keys.
  term.attachCustomKeyEventHandler((event) => {
    if (
      term.options.disableStdin ||
      event.defaultPrevented ||
      (event.shiftKey && event.key === "Tab")
    )
      return false;
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "v") return false;
    if (event.shiftKey && event.key === "Insert") return false;
    return !(event.ctrlKey && event.key.toLowerCase() === "c" && term.hasSelection());
  });
  // onData also carries the emulator's answers to queries in the output.
  term.onKey(({ key, domEvent }) => {
    if (domEvent.isTrusted && !domEvent.isComposing && document.activeElement === term.textarea)
      send(key);
  });
  return term;
}

interface WorkerTerminalProps {
  runId: string;
  nodeId: string;
  live: boolean;
  onFinish: () => void;
}

export function WorkerTerminal(props: WorkerTerminalProps) {
  const [attempt, setAttempt] = useState(0);
  const { runId, nodeId, live } = props;
  return (
    <AttachedTerminal
      {...props}
      key={JSON.stringify([runId, nodeId, live, attempt])}
      reconnect={() => setAttempt((n) => n + 1)}
    />
  );
}

function AttachedTerminal({
  runId,
  nodeId,
  live,
  onFinish,
  reconnect,
}: WorkerTerminalProps & { reconnect: () => void }) {
  const host = useRef<HTMLDivElement>(null);
  const [error, setError] = useState("");
  const [ready, setReady] = useState(false);
  const finish = useEffectEvent(onFinish);

  useLayoutEffect(() => {
    const element = host.current!;
    let term = openTerminal(element, live, send);
    let offset = 0;
    let generation: number | undefined;
    let reading = false;
    let stopped = false;
    let visible = false;
    let timer: number | undefined;
    const canRead = () => visible && !document.hidden && !stopped;

    // A fresh queue per attachment prevents late keys crossing a restart, reset or hide.
    let input: { generation: number; pending: Promise<void> } | undefined;
    function disable() {
      input = undefined;
      term.options.disableStdin = true;
    }
    function fail(reason: unknown) {
      stopped = true;
      window.clearTimeout(timer);
      disable();
      setError(messageOf(reason));
    }

    function send(key: string) {
      const target = input;
      if (!target || !canRead()) return;
      target.pending = target.pending
        .then(async () => {
          if (target === input && canRead())
            await sendWorkerKeys(runId, nodeId, target.generation, key);
        })
        .catch((reason: unknown) => {
          if (target === input) fail(reason);
        });
    }

    async function read() {
      if (!canRead() || reading) return;
      reading = true;
      let delay = 160;
      try {
        const page = await readWorkerTerminal(runId, nodeId, offset);
        if (!canRead()) return;
        // The run list can lag detach, including when the worker finished
        // between selecting its row and receiving the very first page.
        if (live && !page.live) {
          disable();
          stopped = true;
          finish();
          return;
        }
        const bytes = Uint8Array.from(atob(page.data), (c) => c.charCodeAt(0));
        if (generation !== undefined && (page.reset || generation !== page.generation)) {
          // xterm.reset() preserves any incomplete escape sequence in the parser.
          // No part of the previous stream may consume bytes from the new one.
          disable();
          const fontSize = term.options.fontSize;
          term.dispose();
          term = openTerminal(element, live, send);
          if (fontSize) term.options.fontSize = fontSize;
        }
        generation = page.generation;
        // Preserve incomplete UTF-8 and VT sequences across IPC pages. Wait for
        // xterm to consume this page before advancing the cursor or resetting.
        if (bytes.length) await new Promise<void>((done) => term.write(bytes, done));
        offset = page.offset;
        if (!canRead()) return;
        if (bytes.length === pageSize) {
          delay = 0;
          return;
        }
        if (!live) {
          stopped = true;
          setReady(true);
        } else if (!input) {
          input = { generation: page.generation, pending: Promise.resolve() };
          term.options.disableStdin = false;
          setReady(true);
        }
      } catch (reason) {
        if (canRead()) fail(reason);
      } finally {
        reading = false;
        if (canRead()) timer = window.setTimeout(() => void read(), delay);
      }
    }

    function resume() {
      if (stopped) return;
      window.clearTimeout(timer);
      if (canRead()) void read();
      else disable();
    }
    const visibility = new IntersectionObserver(([entry]) => {
      visible = !!entry?.isIntersecting;
      resume();
    });
    visibility.observe(element);
    document.addEventListener("visibilitychange", resume);

    // 100 JetBrains Mono cells take 60 em. Reserve the scrollbar and keep
    // the worker's grid unchanged even if the dialog cannot fit all columns.
    const size = new ResizeObserver(([entry]) => {
      if (!entry) return;
      const font = Math.max(11, Math.min(13, Math.floor((entry.contentRect.width - 16) / 60)));
      if (term.options.fontSize !== font) term.options.fontSize = font;
    });
    size.observe(element);
    return () => {
      stopped = true;
      input = undefined;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", resume);
      visibility.disconnect();
      size.disconnect();
      term.dispose();
    };
  }, [runId, nodeId, live]);

  return (
    <section className="worker-terminal" aria-label="Worker terminal">
      {error ? (
        <div className="flex flex-wrap items-center gap-2">
          <p role="alert" className="orchestra-error">
            {error}
          </p>
          <Button size="sm" onClick={reconnect}>
            Reconnect
          </Button>
        </div>
      ) : (
        <p className="orchestra-hint" aria-live="polite">
          {!ready
            ? "Loading terminal…"
            : live
              ? "Type in the terminal to interact. Paste is disabled."
              : "Read-only terminal history"}
        </p>
      )}
      <div
        className="worker-terminal-screen tm-scroll-page"
        ref={host}
        onPasteCapture={(event) => {
          event.preventDefault();
          event.stopPropagation();
        }}
        onDropCapture={(event) => event.preventDefault()}
      />
    </section>
  );
}
