// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useEffect, useId, useMemo, useRef, useState } from "react";

import { messageOf } from "@/features/hosts/hosts-store.ts";
import {
  type ExitFilterSpec,
  type HistoryClient,
  type HistoryHitSpec,
  SessionCommandError,
} from "@/ipc/index.ts";

const FIELD = "tm-input";

/** Results asked for per search; the backend allows up to 500. */
export const PAGE = 50;
/** Typing pauses this long before a search runs. */
export const DEBOUNCE_MS = 150;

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
    <section role="tabpanel" aria-labelledby={titleId} className="flex min-h-0 flex-col">
      <h2 id={titleId} className="mb-3 font-semibold">
        Command history
      </h2>
      {removedHosts.size > 0 && (
        <div className="mb-2 flex flex-wrap items-center gap-2">
          <label>
            Saved history from removed hosts{" "}
            <select
              className={FIELD}
              value={archive?.id ?? ""}
              disabled={clearState === "deleting"}
              onChange={(event) => {
                const id = event.target.value;
                setArchive(id ? { id, label: removedHosts.get(id)! } : undefined);
                setClearState("idle");
                setClearError("");
              }}
            >
              <option value="">All hosts</option>
              {Array.from(removedHosts, ([id, label]) => (
                <option key={id} value={id}>
                  {label} ({id})
                </option>
              ))}
            </select>
          </label>
          {archive && clearState === "idle" && (
            <button
              type="button"
              className="tm-btn tm-btn-sm"
              onClick={() => setClearState("confirm")}
            >
              Delete history for {archive.label}
            </button>
          )}
          {archive && clearState !== "idle" && (
            <div>
              <p>
                Delete all command history for {archive.label} ({archive.id}), including commands
                outside these filters?
              </p>
              <button
                type="button"
                className="tm-btn tm-btn-sm"
                disabled={clearState === "deleting"}
                onClick={() => setClearState("idle")}
              >
                Cancel
              </button>
              <button
                type="button"
                className="tm-btn tm-btn-sm"
                disabled={clearState === "deleting"}
                onClick={() => void clearArchive()}
              >
                Confirm delete history
              </button>
            </div>
          )}
        </div>
      )}
      {clearError && <p role="alert">{clearError}</p>}
      <div className="mb-3 flex flex-wrap gap-2">
        <input
          ref={searchRef}
          type="search"
          aria-label="Search commands and output"
          placeholder="Search commands and output"
          value={text}
          onChange={(e) => setText(e.target.value)}
          spellCheck={false}
          className={`${FIELD} min-w-48 flex-1`}
        />
        <input
          aria-label="Project filter"
          placeholder="All projects"
          className={FIELD}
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
          className={FIELD}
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
        <select
          aria-label="Time"
          value={since}
          onChange={(e) => setSince(Number(e.target.value))}
          className={FIELD}
        >
          {SINCE.map((s, n) => (
            <option key={s.label} value={n}>
              {s.label}
            </option>
          ))}
        </select>
        <select
          aria-label="Exit status"
          value={exit}
          onChange={(e) => {
            const chosen = (["any", "success", "failure"] as const).find(
              (v) => v === e.target.value,
            );
            if (chosen) setExit(chosen);
          }}
          className={FIELD}
        >
          <option value="any">Any exit</option>
          <option value="success">Succeeded</option>
          <option value="failure">Failed</option>
        </select>
      </div>
      <div className="min-h-32 flex-1 overflow-auto">
        <Body
          results={results}
          client={client}
          now={now}
          onInsert={onInsert}
          onCopy={onCopy}
          onUnlock={() => onUnlock(retry)}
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
}: {
  results: Results;
  client: HistoryClient;
  now: () => number;
  onInsert: (command: string) => void;
  onCopy: (text: string) => void;
  onUnlock: () => void;
}) {
  switch (results.kind) {
    case "loading":
      return <p className="opacity-70">Searching…</p>;
    case "locked":
      return (
        <div className="py-6 text-center">
          <p className="mb-3 opacity-80">
            The history is encrypted with the vault. Unlock it to search; commands are still
            recorded while it is locked.
          </p>
          <button type="button" onClick={onUnlock} className="tm-btn tm-btn-primary">
            Unlock the vault
          </button>
        </div>
      );
    case "failed":
      return (
        <p role="alert" className="text-error">
          {results.text}
        </p>
      );
    case "ready":
      if (results.hits.length === 0) {
        return <p className="opacity-70">No commands match.</p>;
      }
      return (
        <ul aria-label="Commands" className="divide-y divide-current/10">
          {results.hits.map((hit) => (
            <Hit
              key={hit.id}
              hit={hit}
              client={client}
              now={now}
              onInsert={onInsert}
              onCopy={onCopy}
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
}: {
  hit: HistoryHitSpec;
  client: HistoryClient;
  now: () => number;
  onInsert: (command: string) => void;
  onCopy: (text: string) => void;
}) {
  const [output, setOutput] = useState<string | undefined>();
  const [error, setError] = useState<string | undefined>();
  return (
    <li className="py-2">
      <div className="flex items-start gap-2">
        <code className="min-w-0 flex-1 font-mono text-xs break-all whitespace-pre-wrap">
          {hit.command}
        </code>
        <ExitBadge exit={hit.exit} />
      </div>
      <div className="mt-1 flex flex-wrap items-center gap-x-3 text-xs opacity-70">
        <span>{hit.label}</span>
        <time dateTime={new Date(hit.at * 1000).toISOString()}>{ago(now() - hit.at * 1000)}</time>
      </div>
      {hit.snippet && (
        <p className="mt-1 font-mono text-xs break-all whitespace-pre-wrap opacity-80">
          <Marked text={hit.snippet} />
        </p>
      )}
      <div className="mt-1 flex gap-2 text-xs">
        <button type="button" onClick={() => onInsert(hit.command)} className="tm-btn tm-btn-sm">
          Put on input line
        </button>
        <button type="button" onClick={() => onCopy(hit.command)} className="tm-btn tm-btn-sm">
          Copy
        </button>
        <button
          type="button"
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
          className="tm-btn tm-btn-sm"
        >
          {output === undefined ? "Show output" : "Hide output"}
        </button>
      </div>
      {error && (
        <p role="alert" className="mt-1 text-xs text-error">
          {error}
        </p>
      )}
      {output !== undefined && (
        <pre className="mt-2 max-h-64 overflow-auto rounded bg-current/5 p-2 font-mono text-xs whitespace-pre-wrap">
          {output || "(no output)"}
        </pre>
      )}
    </li>
  );
}

function ExitBadge({ exit }: { exit: number | null }) {
  if (exit === null) return null;
  const ok = exit === 0;
  return (
    <span
      title={`exit ${exit}`}
      className={`shrink-0 rounded px-1.5 text-xs ${
        ok
          ? "bg-green-600/15 text-green-700 dark:text-green-400"
          : "bg-red-600/15 text-red-700 dark:text-red-400"
      }`}
    >
      {ok ? "ok" : `exit ${exit}`}
    </span>
  );
}

/** Text with the backend's match markers (U+0001 … U+0002) shown as marks. */
export function Marked({ text }: { text: string }) {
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
      <mark key={key++} className="rounded bg-yellow-300/50 text-current">
        {marked}
      </mark>,
    );
    rest = end < 0 ? "" : rest.slice(end + 1);
  }
  return <>{parts}</>;
}

/** "3 min ago", "2 h ago", "5 d ago". */
export function ago(ms: number): string {
  const minutes = Math.max(0, Math.round(ms / 60_000));
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 48) return `${hours} h ago`;
  return `${Math.round(hours / 24)} d ago`;
}
