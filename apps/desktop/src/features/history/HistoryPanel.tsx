// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { FieldControl, TextInput } from "@/design/Field.tsx";
import { type ReactNode, useEffect, useId, useMemo, useRef, useState } from "react";

import { messageOf } from "@/features/hosts/hosts-store.ts";
import { Button, IconButton } from "@/design/Button.tsx";
import { Select } from "@/design/Select.tsx";
import {
  ArrowDown,
  Copy,
  FileText,
  History,
  KeyMark,
  Locked,
  ScrollMark,
  Search,
  TerminalMark,
  Trash,
} from "@/design/icons.tsx";
import "@/features/snippets/term-tools.css";
import { sizeText } from "@/features/command-output/records.ts";
import {
  type ExitFilterSpec,
  type FullOutputSpec,
  type HistoryClient,
  type HistoryHitSpec,
  SessionCommandError,
} from "@/ipc/index.ts";

const FIELD = "tm-input";

/** Results asked for per search; the backend allows up to 500. */
const PAGE = 50;
/** Typing pauses this long before a search runs. */
const DEBOUNCE_MS = 150;

const HOUR = 60 * 60 * 1000;
const SINCE: readonly { label: string; ms: number | null }[] = [
  { label: "Any time", ms: null },
  { label: "Last 24 hours", ms: 24 * HOUR },
  { label: "Last 7 days", ms: 7 * 24 * HOUR },
  { label: "Last 30 days", ms: 30 * 24 * HOUR },
];

interface HistoryPanelProps {
  client: HistoryClient;
  host: string | null;
  savedHosts?: readonly { id: string }[];
  projects: readonly { id: string; name: string }[];
  currentSession: string | null;
  /** Types the command into the focused terminal, without running it. */
  onInsert: (command: string) => void;
  onCopy: (text: string) => void;
  /** Opens the vault, then searches again. */
  onUnlock: (retry: () => void) => void;
  /** Shows a command's full output, when it was kept. */
  onOpenOutput?: (output: FullOutputSpec, command: string) => void;
  now?: () => number;
}

type Results =
  | { kind: "loading" }
  | { kind: "ready"; hits: HistoryHitSpec[] }
  | { kind: "locked" }
  | { kind: "failed"; text: string };

/** Searches the command history for the selected Host tools target. */
export function HistoryPanel({
  client,
  host,
  savedHosts,
  projects,
  currentSession,
  onInsert,
  onCopy,
  onUnlock,
  onOpenOutput,
  now = Date.now,
}: HistoryPanelProps) {
  const searchRef = useRef<HTMLInputElement>(null);
  const titleId = useId();
  const [text, setText] = useState("");
  const [project, setProject] = useState("");
  const [session, setSession] = useState("");
  const projectList = useId();
  const sessionList = useId();
  const [since, setSince] = useState(0);
  const [exit, setExit] = useState<ExitFilterSpec>("any");
  const [generation, setGeneration] = useState(0);
  const [archive, setArchive] = useState<{ id: string; label: string }>();
  const [clearState, setClearState] = useState<"idle" | "confirm" | "deleting">("idle");
  const [clearError, setClearError] = useState("");
  const searchHost = archive?.id ?? host;
  // A search per pause in typing, not per keystroke.
  const [deferredText, setDeferredText] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => setDeferredText(text), text === "" ? 0 : DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [text]);

  useEffect(() => {
    searchRef.current?.focus();
  }, []);

  // The search to run: changes with the filters, and with `generation`,
  // which a retry after an unlock or a clear bumps.
  const query = useMemo(() => {
    const window = SINCE[since]?.ms ?? null;
    return {
      text: deferredText,
      host: searchHost,
      project: project || null,
      session: session || null,
      fromMs: window === null ? null : now() - window,
      toMs: null,
      exit,
      limit: PAGE,
      generation,
    };
  }, [deferredText, searchHost, project, session, since, exit, generation, now]);

  const [response, setResponse] = useState<{ query: typeof query; results: Results }>();
  const results: Results = response?.query === query ? response.results : { kind: "loading" };

  useEffect(() => {
    const setResults = (value: Results) => setResponse({ query, results: value });
    // Only the newest search's answer is shown.
    let current = true;
    const { generation: _again, ...search } = query;
    client
      .search(search)
      .then((hits) => {
        if (current) setResults({ kind: "ready", hits });
      })
      .catch((failure: unknown) => {
        if (!current) return;
        if (failure instanceof SessionCommandError && failure.code === "vault_locked") {
          setResults({ kind: "locked" });
        } else {
          setResults({ kind: "failed", text: messageOf(failure) });
        }
      });
    return () => {
      current = false;
    };
  }, [client, query]);

  const retry = () => setGeneration((g) => g + 1);
  const removedHosts = new Map<string, string>();
  if (archive) removedHosts.set(archive.id, archive.label);
  if (host === null && results.kind === "ready" && savedHosts) {
    for (const hit of results.hits) {
      if (hit.host && !savedHosts.some((item) => item.id === hit.host))
        removedHosts.set(hit.host, hit.label);
    }
  }
  const clearArchive = async () => {
    if (!archive || clearState !== "confirm") return;
    setClearState("deleting");
    try {
      await client.clear(archive.id);
      setArchive(undefined);
      retry();
    } catch (failure) {
      setClearError(messageOf(failure));
    } finally {
      setClearState("idle");
    }
  };

  return (
    <section role="tabpanel" aria-labelledby={titleId} className="tm-tt min-h-0">
      <h2 id={titleId}>
        <History />
        Command history
      </h2>
      {removedHosts.size > 0 && (
        <div className="tm-tt-bar">
          <Select
            aria-label="Saved history from removed hosts"
            className="tm-tt-field"
            value={archive?.id ?? ""}
            disabled={clearState === "deleting"}
            options={[
              { value: "", label: "All hosts" },
              ...Array.from(removedHosts, ([id, label]) => ({
                value: id,
                label: `${label} (${id})`,
              })),
            ]}
            onChange={(id) => {
              setArchive(id ? { id, label: removedHosts.get(id)! } : undefined);
              setClearState("idle");
              setClearError("");
            }}
          />
          {archive && clearState === "idle" && (
            <Button
              size="sm"
              variant="danger"
              icon={<Trash />}
              onClick={() => setClearState("confirm")}
            >
              Delete history for {archive.label}
            </Button>
          )}
        </div>
      )}
      {archive && clearState !== "idle" && (
        <div className="tm-tt-box">
          <p>
            Delete all command history for {archive.label} ({archive.id}), including commands
            outside these filters?
          </p>
          <div className="tm-tt-acts">
            <Button
              size="sm"
              disabled={clearState === "deleting"}
              onClick={() => setClearState("idle")}
            >
              Cancel
            </Button>
            <Button
              size="sm"
              variant="danger"
              icon={<Trash />}
              disabled={clearState === "deleting"}
              onClick={() => void clearArchive()}
            >
              Confirm delete history
            </Button>
          </div>
        </div>
      )}
      {clearError && (
        <p role="alert" className="tm-tt-error">
          {clearError}
        </p>
      )}
      <div className="tm-tt-bar">
        <FieldControl icon={<Search />}>
          <TextInput
            ref={searchRef}
            type="search"
            aria-label="Search commands and output"
            placeholder="Search commands and output"
            value={text}
            onChange={(e) => setText(e.target.value)}
            spellCheck={false}
          />
        </FieldControl>
        <input
          aria-label="Project filter"
          placeholder="All projects"
          className={`${FIELD} tm-tt-field`}
          list={projectList}
          value={project}
          onChange={(event) => setProject(event.target.value)}
        />
        <datalist id={projectList}>
          {projects.map((item) => (
            <option key={item.id} value={item.id}>
              {item.name}
            </option>
          ))}
        </datalist>
        <input
          aria-label="Session filter"
          placeholder="All sessions"
          className={`${FIELD} tm-tt-field`}
          list={sessionList}
          value={session}
          onChange={(event) => setSession(event.target.value)}
        />
        <datalist id={sessionList}>
          {currentSession && <option value={currentSession}>Current session</option>}
          {results.kind === "ready" &&
            Array.from(new Set(results.hits.map((hit) => hit.session)))
              .filter((id): id is string => id !== null && id !== currentSession)
              .map((id) => (
                <option key={id} value={id}>
                  {id}
                </option>
              ))}
        </datalist>
        <Select
          aria-label="Time"
          className="tm-tt-field"
          value={String(since)}
          options={SINCE.map((s, n) => ({ value: String(n), label: s.label }))}
          onChange={(value) => setSince(Number(value))}
        />
        <Select
          aria-label="Exit status"
          className="tm-tt-field"
          value={exit}
          options={[
            { value: "any", label: "Any exit" },
            { value: "success", label: "Succeeded" },
            { value: "failure", label: "Failed" },
          ]}
          onChange={(value) => {
            const chosen = (["any", "success", "failure"] as const).find((v) => v === value);
            if (chosen) setExit(chosen);
          }}
        />
      </div>
      <div className="min-h-32 flex-1 overflow-auto">
        <Body
          results={results}
          client={client}
          now={now}
          onInsert={onInsert}
          onCopy={onCopy}
          onUnlock={() => onUnlock(retry)}
          onOpenOutput={onOpenOutput}
        />
      </div>
    </section>
  );
}

function Body({
  results,
  client,
  now,
  onInsert,
  onCopy,
  onUnlock,
  onOpenOutput,
}: {
  results: Results;
  client: HistoryClient;
  now: () => number;
  onInsert: (command: string) => void;
  onCopy: (text: string) => void;
  onUnlock: () => void;
  onOpenOutput: ((output: FullOutputSpec, command: string) => void) | undefined;
}) {
  switch (results.kind) {
    case "loading":
      return <p className="tm-tt-hint">Searching…</p>;
    case "locked":
      return (
        <div className="tm-tt-empty">
          <Locked />
          <p data-tip="Commands are still recorded while it is locked.">
            The history is encrypted with the vault.
          </p>
          <Button variant="primary" icon={<KeyMark />} onClick={onUnlock}>
            Unlock the vault
          </Button>
        </div>
      );
    case "failed":
      return (
        <p role="alert" className="tm-tt-error">
          {results.text}
        </p>
      );
    case "ready":
      if (results.hits.length === 0) {
        return (
          <div className="tm-tt-empty">
            <History />
            <p>No commands match.</p>
          </div>
        );
      }
      return (
        <ul aria-label="Commands" className="tm-tt-rows">
          {results.hits.map((hit) => (
            <Hit
              key={hit.id}
              hit={hit}
              client={client}
              now={now}
              onInsert={onInsert}
              onCopy={onCopy}
              onOpenOutput={onOpenOutput}
            />
          ))}
        </ul>
      );
    default:
      return null;
  }
}

function Hit({
  hit,
  client,
  now,
  onInsert,
  onCopy,
  onOpenOutput,
}: {
  hit: HistoryHitSpec;
  client: HistoryClient;
  now: () => number;
  onInsert: (command: string) => void;
  onCopy: (text: string) => void;
  onOpenOutput: ((output: FullOutputSpec, command: string) => void) | undefined;
}) {
  const full = hit.fullOutput;
  const [output, setOutput] = useState<string | undefined>();
  const [error, setError] = useState<string | undefined>();
  return (
    <li>
      <TerminalMark />
      <div className="tm-tt-main">
        <code className="font-mono text-xs break-all whitespace-pre-wrap">{hit.command}</code>
        <small>
          {hit.label} ·{" "}
          <time dateTime={new Date(hit.at * 1000).toISOString()}>{ago(now() - hit.at * 1000)}</time>
        </small>
        {hit.snippet && (
          <small className="tm-tt-code">
            <Marked text={hit.snippet} />
          </small>
        )}
      </div>
      <ExitBadge exit={hit.exit} />
      <div className="tm-tt-acts">
        <Button size="sm" icon={<ArrowDown />} onClick={() => onInsert(hit.command)}>
          Put on input line
        </Button>
        <IconButton size="sm" label="Copy" icon={<Copy />} onClick={() => onCopy(hit.command)} />
        <Button
          size="sm"
          variant="ghost"
          icon={<FileText />}
          aria-expanded={output !== undefined}
          onClick={() => {
            if (output !== undefined) {
              setOutput(undefined);
              return;
            }
            client
              .output(hit.id)
              .then((text) => setOutput(text ?? ""))
              .catch((failure: unknown) => setError(messageOf(failure)));
          }}
        >
          {output === undefined ? "Show output" : "Hide output"}
        </Button>
        {full && onOpenOutput && (
          <Button
            size="sm"
            variant="ghost"
            icon={<ScrollMark />}
            disabled={!full.kept}
            reason="Full output no longer kept"
            data-tip={full.kept ? sizeText(full.bytes ?? 0) : undefined}
            onClick={() => onOpenOutput(full, hit.command)}
          >
            Full output
          </Button>
        )}
      </div>
      {error && (
        <p role="alert" className="tm-tt-error basis-full">
          {error}
        </p>
      )}
      {output !== undefined && <pre className="tm-tt-pre">{output || "(no output)"}</pre>}
    </li>
  );
}

function ExitBadge({ exit }: { exit: number | null }) {
  if (exit === null) return null;
  const ok = exit === 0;
  return (
    <span data-tip={`exit ${exit}`} className="tm-tt-exit" data-ok={ok}>
      {ok ? "ok" : `exit ${exit}`}
    </span>
  );
}

/** Text with the backend's match markers (U+0001 … U+0002) shown as marks. */
function Marked({ text }: { text: string }) {
  const parts: ReactNode[] = [];
  let rest = text;
  let key = 0;
  while (rest) {
    const start = rest.indexOf("\u0001");
    if (start < 0) {
      parts.push(rest);
      break;
    }
    const end = rest.indexOf("\u0002", start);
    parts.push(rest.slice(0, start));
    const marked = end < 0 ? rest.slice(start + 1) : rest.slice(start + 1, end);
    parts.push(
      <mark key={key++} className="rounded bg-warn/30 text-current">
        {marked}
      </mark>,
    );
    rest = end < 0 ? "" : rest.slice(end + 1);
  }
  return <>{parts}</>;
}

/** "3 min ago", "2 h ago", "5 d ago". */
function ago(ms: number): string {
  const minutes = Math.max(0, Math.round(ms / 60_000));
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 48) return `${hours} h ago`;
  return `${Math.round(hours / 24)} d ago`;
}
