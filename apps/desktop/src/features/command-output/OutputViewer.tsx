// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { FieldControl, TextInput } from "@/design/Field.tsx";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import { type IMarker, Terminal } from "@xterm/xterm";
import { useEffect, useRef, useState } from "react";

import { Spinner } from "@/design/Button.tsx";
import { Button, Dialog, IconButton } from "@/design/index.ts";
import {
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  Copy,
  Download,
  KeyMark,
  Locked,
  Search,
} from "@/design/icons.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import {
  DEFAULT_TERMINAL_CONFIG,
  type TerminalConfig,
  fontStack,
} from "@/features/terminal/config.ts";
import { themeFrom } from "@/features/terminal/controller.ts";
import { type MakeRunner, UNAVAILABLE } from "@/features/terminal/find-session.ts";
import { hardenParser } from "@/features/terminal/repeat-guard.ts";
import "@/features/snippets/term-tools.css";
import {
  type CommandOutputsClient,
  type FullOutputSpec,
  type OutputFormatSpec,
  SessionCommandError,
} from "@/ipc/index.ts";

import { type FoundAt, OutputFind, selectHit } from "./output-find.ts";
import { MAX_SCREEN_ROWS, Parts, partText } from "./pages.ts";
import { type OutputRecord, RecordReader, omissionText, sizeText } from "./records.ts";
import "./output-viewer.css";

/** Lines the viewer keeps of one part; a part is made to fit in them. */
const VIEW_LINES = 50_000;
/** Most text Copy puts on the clipboard. */
const MAX_COPY = 32 * 1024 * 1024;
/**
 * Most bytes handed to xterm.js and not yet parsed: it drops writes past
 * 50 MB queued, and a long parse would hold up the live panes.
 */
const MAX_UNPARSED = 2 * 1024 * 1024;
/** A row's height in pixels, about, at the viewer's font: for fitting the dialog. */
const ROW_PX = 18;

/** What is running: one Copy or Save at a time. */
type Busy = "copy" | "text" | "raw" | undefined;

type Shown =
  | { kind: "loading" }
  | { kind: "locked" }
  | { kind: "gone" }
  | { kind: "failed"; text: string }
  | { kind: "ready"; complete: boolean; exit: number | null | undefined; clipped: boolean };

interface Props {
  client: CommandOutputsClient;
  output: FullOutputSpec;
  /** The command, as its block or history entry shows it. */
  title: string;
  /** The window's terminal settings, for the font. */
  config?: TerminalConfig;
  /** Puts text on the clipboard; rejects when it could not. */
  copy: (text: string) => Promise<void>;
  /** Opens the vault, then shows the output again. */
  onUnlock: () => void;
  onClose: () => void;
  /** Where Find searches; the pane's find worker unless a test gives another. */
  findRunner?: MakeRunner;
}

/**
 * A command's full output, drawn as the terminal drew it, at the width it
 * ran at, one part at a time so a long one keeps its first lines. Find goes
 * from part to part; Copy (up to 32 MiB of text), and Save as text or as a
 * terminal log. Reading needs the vault open.
 */
export function OutputViewer({
  client,
  output,
  title,
  config = DEFAULT_TERMINAL_CONFIG,
  copy,
  onUnlock,
  onClose,
  findRunner,
}: Props) {
  const host = useRef<HTMLDivElement>(null);
  const screen = useRef<HTMLElement>(null);
  const lockedState = useRef<HTMLDivElement>(null);
  const findField = useRef<HTMLInputElement>(null);
  /** The match Find last selected in the part shown. */
  const found = useRef<FoundAt | undefined>(undefined);
  /** Find, in the pane's find worker; made with the terminal. */
  const finder = useRef<OutputFind | undefined>(undefined);
  /** A Find runs: the next waits for it. */
  const seeking = useRef(false);
  /** A Find asked for while one ran, and which way: it runs next. */
  const again = useRef<boolean | undefined>(undefined);
  /**
   * The query as typed, and how many times it changed: an answer for an
   * older one applies nothing.
   */
  const asked = useRef({ text: "", changes: 0 });
  /** The part shown, as the last drawing settled it. */
  const partShown = useRef(0);
  /** The buffer row the part shown starts on: the rows above are the parts before. */
  const partTop = useRef<() => number>(() => 0);
  /**
   * The buffer row Find reads the part shown from: its first, or the
   * highest row above it on the screen that the part wrote over.
   */
  const findTop = useRef<() => number>(() => 0);
  const terminal = useRef<Terminal | undefined>(undefined);
  const parts = useRef<Parts | undefined>(undefined);
  /** Draws part `index`; resolves once it is drawn. */
  const showPart = useRef<((index: number) => Promise<void>) | undefined>(undefined);
  /** Which parts have the text Find looks for, as it was last asked. */
  const hits = useRef<{ query: string; has: Map<number, boolean> }>({ query: "", has: new Map() });
  const [shown, setShown] = useState<Shown>({ kind: "loading" });
  const [part, setPart] = useState(0);
  const [partCount, setPartCount] = useState(1);
  const [drawing, setDrawing] = useState(false);
  const [find, setFind] = useState("");
  const [noMatch, setNoMatch] = useState(false);
  const [said, setSaid] = useState("");
  const [busy, setBusy] = useState<Busy>(undefined);
  const [error, setError] = useState("");
  const fontFamily = fontStack(config.font);
  const fontSize = config.size;

  useEffect(() => {
    const element = host.current;
    if (!element) return undefined;
    const term = new Terminal({
      cols: 80,
      rows: 24,
      scrollback: VIEW_LINES,
      disableStdin: true,
      cursorBlink: false,
      cursorInactiveStyle: "none",
      allowProposedApi: true,
      fontFamily,
      fontSize,
      theme: themeFrom(element),
      // Kept output is a record, not a session: its links open nothing.
      linkHandler: { activate: () => {}, allowNonHttpProtocols: false },
    });
    term.loadAddon(new Unicode11Addon());
    term.unicode.activeVersion = "11";
    hardenParser(term);
    terminal.current = term;
    term.open(element);
    // As many rows as the dialog has room for; the lines above scroll.
    const fit = (rows: number) =>
      Math.max(
        4,
        Math.min(rows, MAX_SCREEN_ROWS, Math.floor((window.innerHeight * 0.55) / ROW_PX)),
      );
    const reader = new RecordReader();
    const pager = new Parts();
    parts.current = pager;
    hits.current = { query: "", has: new Map() };
    /** Reading or drawing stopped: the view went, or the read failed. */
    let stopped = false;
    /** The part drawn. */
    let current = 0;
    /**
     * Where the part drawn starts in the buffer. The parts before stay
     * above it, as the terminal kept them, and only the scrollback's bound
     * trims them: a part never fills it, so its own rows are never trimmed.
     */
    let start: IMarker | undefined = term.registerMarker(0);
    partTop.current = () => (start && !start.isDisposed ? start.line : 0);
    /**
     * The screen's rows above the part drawn, from the screen's top, as
     * they were before it wrote: no write reaches above the screen's top,
     * which only moves down, so of the rows before the part only these can
     * be written over by it. Unset until it writes.
     */
    let above: { type: "normal" | "alternate"; rows: string[] } | undefined;
    findTop.current = () => {
      const top = partTop.current();
      if (!above || !start || start.isDisposed) return top;
      const buffer = term.buffer[above.type];
      const { rows } = above;
      // The marker and the rows above it move up together as the
      // scrollback's bound trims, so each row keeps its place before it.
      for (let row = top - rows.length; row < top; row += 1) {
        if (
          row >= 0 &&
          buffer.getLine(row)?.translateToString(true) !== rows[row - top + rows.length]
        )
          return row;
      }
      return top;
    };
    /** Notes the screen's rows above the part drawn, before it writes. */
    const noteAbove = () => {
      const buffer = term.buffer.active;
      const rows: string[] = [];
      for (let row = buffer.baseY; row < partTop.current(); row += 1)
        rows.push(buffer.getLine(row)?.translateToString(true) ?? "");
      above = { type: buffer.type, rows };
    };
    /**
     * What the terminal is given, in order: the parts before the one drawn
     * when it is drawn anew, for the state they leave (tab stops, modes,
     * colours, where the cursor is), then the part drawn. Each list is a
     * part's own, which grows while the output is read.
     */
    let plan: OutputRecord[][] = [pager.parts[0]?.records ?? []];
    /** The list being given, and its next record. */
    let list = 0;
    let next = 0;
    let unparsed = 0;
    let exit: number | null | undefined;
    /** Whether the read ended whole; unset until it ends. */
    let ended: boolean | undefined;
    /** The part shown is drawn, and the whole output read. */
    let settled = false;
    let drawn: (() => void) | undefined;
    const fail = (failure: unknown) => {
      if (stopped) return;
      stopped = true;
      if (failure instanceof SessionCommandError && failure.code === "vault_locked")
        setShown({ kind: "locked" });
      else if (failure instanceof SessionCommandError && failure.code === "not_found")
        setShown({ kind: "gone" });
      else setShown({ kind: "failed", text: messageOf(failure) });
    };
    const settle = () => {
      if (settled || ended === undefined) return;
      settled = true;
      setShown({
        kind: "ready",
        complete: ended,
        exit,
        // Its first row went with the scrollback's bound.
        clipped: start?.isDisposed ?? false,
      });
      setPartCount(pager.parts.length);
      setPart(current);
      partShown.current = current;
      setDrawing(false);
      const done = drawn;
      drawn = undefined;
      if (done) done();
      else term.scrollToLine(partTop.current());
    };
    /** The part drawn starts at the cursor's row. */
    const begin = () => {
      start?.dispose();
      start = term.registerMarker(0);
      above = undefined;
    };
    const written = (length: number) => () => {
      unparsed -= length;
      pump();
    };
    /**
     * Gives the terminal what it may take of the part shown: output while
     * under the bound, and a size only once the output before it is
     * parsed, so each part is drawn at the width it ran at.
     */
    const pump = () => {
      if (stopped) return;
      // The parts before the one drawn are read for the state they leave;
      // the part drawn starts where they end.
      while (list < plan.length - 1 && next >= (plan[list]?.length ?? 0)) {
        if (unparsed > 0) return;
        list += 1;
        next = 0;
        if (list === plan.length - 1) begin();
      }
      const records = plan[list] ?? [];
      for (let record = records[next]; record; record = records[next]) {
        const writes = record.kind === "bytes" || record.kind === "omitted";
        if (writes && !above && list === plan.length - 1) {
          // The part drawn writes for the first time: the screen above it
          // is noted once all before it is parsed, after any new width.
          if (unparsed > 0) return;
          noteAbove();
        }
        if (record.kind === "bytes") {
          if (unparsed > 0 && unparsed + record.bytes.length > MAX_UNPARSED) return;
          next += 1;
          unparsed += record.bytes.length;
          term.write(record.bytes, written(record.bytes.length));
          continue;
        }
        if ((record.kind === "begin" || record.kind === "resize") && unparsed > 0) return;
        next += 1;
        switch (record.kind) {
          case "begin":
            term.resize(Math.max(2, record.cols), fit(record.rows));
            break;
          case "resize":
            // Of sizes with no output between them, only the last is drawn at.
            if (records[next]?.kind !== "resize") term.resize(Math.max(2, record.cols), term.rows);
            break;
          case "omitted": {
            const note = `\u001b[0m\r\n\u001b[2m${omissionText(record.why, record.bytes)}\u001b[0m\r\n`;
            unparsed += note.length;
            term.write(note, written(note.length));
            break;
          }
          case "end":
            break;
        }
      }
      if (list < plan.length - 1) {
        pump();
        return;
      }
      if (unparsed === 0) settle();
    };
    const outputFind = new OutputFind(findRunner ? { runner: findRunner } : {});
    finder.current = outputFind;
    showPart.current = (index: number) =>
      new Promise<void>((resolve) => {
        const target = pager.parts[index];
        // One part at a time, and only once the one shown is drawn.
        if (stopped || !settled || !target || index === current) {
          resolve();
          return;
        }
        settled = false;
        drawn = resolve;
        found.current = undefined;
        // Any search on its way was for the part going.
        outputFind.drawn();
        setDrawing(true);
        if (index === current + 1) {
          // The next part goes on from the terminal as the part shown left it.
          plan = [target.records];
        } else {
          // Any other is drawn anew, after the parts before it, as the
          // terminal drew them all: the same state, its saved cursor too.
          term.reset();
          plan = pager.parts.slice(0, index + 1).map((before) => before.records);
        }
        current = index;
        list = 0;
        next = 0;
        if (plan.length === 1) begin();
        pump();
      });
    setShown({ kind: "loading" });
    const read: OutputRecord[] = [];
    client
      .read(output.id, "records", (chunk) => {
        if (stopped) return;
        try {
          reader.push(chunk, read);
        } catch (failure) {
          fail(failure);
          return;
        }
        for (const record of read) {
          if (record.kind === "end") exit = record.exit;
          pager.add(record);
        }
        read.length = 0;
        pump();
      })
      .then((complete) => {
        if (stopped) return;
        ended = complete;
        pump();
      }, fail);
    return () => {
      stopped = true;
      drawn?.();
      drawn = undefined;
      found.current = undefined;
      outputFind.dispose();
      finder.current = undefined;
      terminal.current = undefined;
      parts.current = undefined;
      showPart.current = undefined;
      term.dispose();
    };
  }, [client, output.id, fontFamily, fontSize, findRunner]);

  const ready = shown.kind === "ready";
  const locked = shown.kind === "locked";
  useEffect(() => {
    // The keys go where there is something to do: Find once drawn, Unlock when locked.
    if (ready) findField.current?.focus();
    if (locked) lockedState.current?.querySelector("button")?.focus();
  }, [ready, locked]);

  /** Says `text` to a screen reader, again even when it is what was said last. */
  const say = (text: string) => {
    setSaid("");
    // After the clear has rendered: an update batched with it would not
    // change the text, and nothing would be announced.
    setTimeout(() => setSaid(text), 60);
  };

  const readAll = async (
    format: OutputFormatSpec,
  ): Promise<{ chunks: Uint8Array<ArrayBuffer>[]; complete: boolean }> => {
    const chunks: Uint8Array<ArrayBuffer>[] = [];
    const complete = await client.read(output.id, format, (chunk) => chunks.push(chunk));
    return { chunks, complete };
  };

  /** Runs one Copy or Save at a time, and says what went wrong. */
  const act = async (what: Exclude<Busy, undefined>, work: () => Promise<string>) => {
    if (busy) return;
    setBusy(what);
    setError("");
    try {
      say(await work());
    } catch (failure) {
      if (failure instanceof SessionCommandError && failure.code === "vault_locked") onUnlock();
      else setError(messageOf(failure));
    } finally {
      setBusy(undefined);
    }
  };

  const copyText = () =>
    act("copy", async () => {
      const { chunks, complete } = await readAll("text");
      const decoder = new TextDecoder();
      await copy(
        chunks.map((chunk) => decoder.decode(chunk, { stream: true })).join("") + decoder.decode(),
      );
      return complete ? "Copied output" : "Copied output; it ends early";
    });

  const save = (format: "text" | "raw") =>
    act(format, async () => {
      const { chunks, complete } = await readAll(format);
      const url = URL.createObjectURL(
        new Blob(chunks, { type: format === "text" ? "text/plain" : "application/octet-stream" }),
      );
      const link = document.createElement("a");
      link.href = url;
      link.download = `${fileName(title)}-${output.id.slice(0, 8)}.${format === "text" ? "txt" : "log"}`;
      link.click();
      // The download reads the blob after the click returns.
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      return complete ? "Saved output" : "Saved output; it ends early";
    });

  /** Whether part `index` has `query`, lower-cased; worked out once per query. */
  const partHas = (index: number, query: string): boolean => {
    const pager = parts.current;
    const target = pager?.parts[index];
    if (!target) return false;
    if (hits.current.query !== query) hits.current = { query, has: new Map() };
    let has = hits.current.has.get(index);
    if (has === undefined) {
      has = partText(target).includes(query);
      hits.current.has.set(index, has);
    }
    return has;
  };

  /** The find worker could not answer: nothing is selected, and that is said. */
  const unavailable = (term: Terminal) => {
    found.current = undefined;
    term.clearSelection();
    setNoMatch(true);
    say(UNAVAILABLE);
  };

  const seek = async (term: Terminal, search: OutputFind, back: boolean) => {
    const count = parts.current?.parts.length ?? 1;
    const origin = partShown.current;
    const { text, changes } = asked.current;
    if (!text) return;
    // The viewer closed, or the query changed, while it searched: the
    // answer is for something no longer asked.
    const gone = () => terminal.current !== term || asked.current.changes !== changes;
    const first = await search.find(term, text, found.current, back, findTop.current());
    // Another part was drawn while it searched: its answer is not this part's.
    if (first === "stale" || gone()) return;
    if (first === "failed") {
      unavailable(term);
      return;
    }
    let result = first;
    // Past the part's last match, the search goes on in the next part with
    // the text, round to the first.
    if (count > 1 && (!result || result.wrapped)) {
      let shownAt = origin;
      let other: typeof result;
      for (let step = 1; step < count; step += 1) {
        const index = (origin + (back ? count - step : step)) % count;
        if (!partHas(index, text.toLowerCase())) continue;
        // oxlint-disable-next-line no-await-in-loop -- one part is drawn at a time
        await showPart.current?.(index);
        if (gone()) return;
        shownAt = index;
        // oxlint-disable-next-line no-await-in-loop -- each part is searched once drawn
        const there = await search.find(term, text, undefined, back, findTop.current());
        if (there === "stale" || gone()) return;
        if (there === "failed") {
          unavailable(term);
          return;
        }
        if (there) {
          other = there;
          break;
        }
      }
      if (other) result = other;
      else if (shownAt !== origin) {
        // No other part draws it: back to the part the search began in.
        await showPart.current?.(origin);
        if (gone()) return;
      }
    }
    found.current = result && { line: result.hit.line, start: result.hit.start };
    setNoMatch(!result);
    if (!result) {
      term.clearSelection();
      say("No match");
      return;
    }
    selectHit(term, result.hit);
    showSelection();
  };

  /**
   * Finds the next or the previous match in the part shown, and past its
   * last one, in the next part that has the text, round to the first. One
   * asked for while another runs runs after it, for the query as it is then.
   */
  const findNext = async (back: boolean) => {
    const term = terminal.current;
    const search = finder.current;
    if (!asked.current.text || drawing || !term || !search) return;
    if (seeking.current) {
      again.current = back;
      return;
    }
    seeking.current = true;
    try {
      let next: boolean | undefined = back;
      while (next !== undefined) {
        again.current = undefined;
        // oxlint-disable-next-line no-await-in-loop -- one Find at a time, the latest last
        await seek(term, search, next);
        next = again.current;
      }
    } finally {
      seeking.current = false;
    }
  };

  /** Shows the part before or after the one shown, from its top. */
  const movePart = async (by: -1 | 1) => {
    if (drawing) return;
    await showPart.current?.(part + by);
    terminal.current?.scrollToLine(partTop.current());
  };

  /** Scrolls a wide output sideways to the match Find selected. */
  const showSelection = () => {
    const term = terminal.current;
    const box = screen.current;
    const at = term?.getSelectionPosition();
    if (!term || !box || !at || !host.current) return;
    const cell = host.current.scrollWidth / term.cols;
    const left = at.start.x * cell;
    const right = (at.end.y === at.start.y ? at.end.x : term.cols) * cell;
    if (left >= box.scrollLeft && right <= box.scrollLeft + box.clientWidth) return;
    box.scrollLeft = Math.max(0, left - box.clientWidth / 3);
  };

  // A float on the wire, which specta allows to be null.
  const bytes = output.bytes ?? 0;
  const meta = [sizeText(bytes)];
  if (ready && shown.exit !== undefined && shown.exit !== null) meta.push(`exit ${shown.exit}`);
  if (output.cut) meta.push("some left out");
  if (ready && !shown.complete) meta.push("ended early");
  if (ready && partCount > 1) meta.push(`part ${part + 1} of ${partCount}`);
  if (ready && shown.clipped) meta.push(`last ${VIEW_LINES.toLocaleString()} lines shown`);
  return (
    <Dialog
      size="lg"
      title={<code className="tm-ov-title">{title || "Command output"}</code>}
      label="Command output"
      onClose={onClose}
    >
      <div className="tm-tt-bar">
        <FieldControl icon={<Search />}>
          <TextInput
            ref={findField}
            type="search"
            aria-label="Find in output"
            placeholder="Find"

            spellCheck={false}
            value={find}
            disabled={!ready}
            onChange={(event) => {
              setFind(event.target.value);
              asked.current = {
                text: event.target.value,
                changes: asked.current.changes + 1,
              };
              found.current = undefined;
              setNoMatch(false);
            }}
            onKeyDown={(event) => {
              if (event.key !== "Enter") return;
              event.preventDefault();
              void findNext(event.shiftKey);
            }}
          />
        </FieldControl>
        <IconButton
          size="sm"
          label="Previous match"
          icon={<ArrowUp />}
          disabled={!ready || !find || drawing}
          onClick={() => void findNext(true)}
        />
        <IconButton
          size="sm"
          label="Next match"
          icon={<ArrowDown />}
          disabled={!ready || !find || drawing}
          onClick={() => void findNext(false)}
        />
        {noMatch && <span className="tm-ov-nomatch">No match</span>}
        <span className="tm-tt-push" />
        {partCount > 1 && (
          <>
            <IconButton
              size="sm"
              label="Earlier part"
              icon={<ArrowLeft />}
              disabled={!ready || drawing || part === 0}
              onClick={() => void movePart(-1)}
            />
            <IconButton
              size="sm"
              label="Later part"
              icon={<ArrowRight />}
              disabled={!ready || drawing || part === partCount - 1}
              onClick={() => void movePart(1)}
            />
          </>
        )}
        <IconButton
          size="sm"
          label="Copy output"
          icon={busy === "copy" ? <Spinner /> : <Copy />}
          aria-busy={busy === "copy" || undefined}
          disabled={!ready || busy !== undefined || bytes > MAX_COPY}
          {...(bytes > MAX_COPY ? { reason: "Too large to copy; save it instead" } : {})}
          onClick={() => void copyText()}
        />
        <Button
          size="sm"
          icon={<Download />}
          busy={busy === "text"}
          disabled={!ready || (busy !== undefined && busy !== "text")}
          onClick={() => void save("text")}
        >
          Save text
        </Button>
        <Button
          size="sm"
          variant="ghost"
          busy={busy === "raw"}
          disabled={!ready || (busy !== undefined && busy !== "raw")}
          onClick={() => void save("raw")}
        >
          Save log
        </Button>
      </div>
      {(ready || shown.kind === "loading") && <p className="tm-ov-meta">{meta.join(" · ")}</p>}
      {error && (
        <p role="alert" className="tm-tt-error">
          {error}
        </p>
      )}
      <section
        ref={screen}
        className="tm-ov-screen"
        aria-label="Output"
        // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- the keys scroll an output wider than the dialog
        tabIndex={0}
        hidden={!ready && shown.kind !== "loading"}
      >
        <div ref={host} />
      </section>
      {shown.kind === "loading" && <p className="tm-tt-hint">Loading…</p>}
      {shown.kind === "locked" && (
        <div ref={lockedState} className="tm-tt-empty">
          <Locked />
          <p>Full output is encrypted with the vault.</p>
          <Button variant="primary" icon={<KeyMark />} onClick={onUnlock}>
            Unlock the vault
          </Button>
        </div>
      )}
      {shown.kind === "gone" && <p className="tm-tt-hint">Full output no longer kept.</p>}
      {shown.kind === "failed" && (
        <p role="alert" className="tm-tt-error">
          {shown.text}
        </p>
      )}
      <output aria-live="polite" className="sr-only">
        {said}
      </output>
    </Dialog>
  );
}

/** A file name from the command: letters, digits, dots and dashes. */
function fileName(title: string): string {
  return title.replace(/[^\p{L}\p{N}._-]+/gu, "-").slice(0, 60) || "output";
}
