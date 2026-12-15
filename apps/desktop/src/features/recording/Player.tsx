// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { memo, useEffect, useRef, useState, useSyncExternalStore } from "react";

import { messageOf } from "@/features/hosts/hosts-store.ts";
import { countText } from "@/design/count.ts";
import { Select } from "@/design/Select.tsx";
import type { BookmarkSpec, RecordingView, RecordingsClient } from "@/ipc/index.ts";

import { type AgentMarker, TIMELINE_PAGE } from "./cast.ts";
import type { SearchResult } from "./player-core.ts";
import { PlayerController } from "./player-controller.ts";
import type { PlayerEngine } from "./engine.ts";

const FIELD = "tm-input";
const BUTTON = "tm-btn tm-btn-ghost tm-btn-sm";
const SPEEDS = [0.5, 1, 2, 4, 8, 16] as const;

/** `m:ss`, or `h:mm:ss`. */
export function clock(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const rest = String(s % 60).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${rest}` : `${m}:${rest}`;
}

interface PlayerProps {
  recording: RecordingView;
  client: RecordingsClient;
  /** Opens the vault, then tries again. */
  onUnlock: (retry: () => void) => void;
  onBack: () => void;
  /** For tests: a worker stand-in. */
  engine?: () => PlayerEngine;
}

/** Plays a recording, with seek, speed, search, and bookmarks. */
export function Player({ recording, client, onUnlock, onBack, engine }: PlayerProps) {
  // Ends itself once no view watches it.
  const [controller] = useState(() => new PlayerController(client, recording, engine));
  const state = useSyncExternalStore(controller.subscribe, controller.getState);

  const { status } = state;
  if (status.kind === "loading") {
    return <p className="p-4 text-muted">Opening the recording…</p>;
  }
  if (status.kind === "locked") {
    return (
      <div className="p-4">
        <p className="mb-2">
          Unlock the vault to search, replay, or export this log. Recording can continue while the
          vault is locked once its key has been created.
        </p>
        <button
          type="button"
          className={BUTTON}
          onClick={() => onUnlock(() => void controller.load())}
        >
          Unlock the vault
        </button>
      </div>
    );
  }
  if (status.kind === "failed") {
    return (
      <p role="alert" className="p-4 text-error">
        Could not play the recording: {status.text}
      </p>
    );
  }
  const { duration } = status;
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2" data-testid="player">
      <div className="flex items-center gap-2">
        <button type="button" className={BUTTON} onClick={onBack}>
          ← Session logs
        </button>
        <span className="min-w-0 flex-1 truncate font-medium">{recording.title}</span>
        {state.built < 1 && (
          <span className="text-xs text-faint" data-testid="index-progress">
            Preparing seek {Math.round(state.built * 100)}%
          </span>
        )}
      </div>
      <div className="min-h-0 flex-1 overflow-auto rounded-lg border border-line bg-terminal p-1">
        <div
          ref={(host) => {
            controller.attach(host ?? undefined);
            return () => controller.attach(undefined);
          }}
          data-testid="player-screen"
        />
      </div>
      <div className="flex items-center gap-2">
        <button
          type="button"
          className={BUTTON}
          aria-label={state.playing ? "Pause" : "Play"}
          onClick={() => (state.playing ? controller.pause() : controller.play())}
        >
          {state.playing ? "❚❚" : "▶"}
        </button>
        <span className="w-28 text-xs tabular-nums" data-testid="player-time">
          {clock(state.time)} / {clock(duration)}
        </span>
        <input
          type="range"
          aria-label="Position"
          min={0}
          max={Math.max(duration, 0.001)}
          step="any"
          value={Math.min(state.time, duration)}
          onChange={(e) => void controller.seek(Number(e.target.value))}
          className="flex-1"
          data-last-seek-ms={state.lastSeekMs}
          data-seeks={state.seeks}
        />
        <Select
          aria-label="Speed"
          className="w-20"
          value={String(state.speed)}
          options={SPEEDS.map((s) => ({ value: String(s), label: `${s}×` }))}
          onChange={(value) => controller.setSpeed(Number(value))}
        />
        <label className="flex items-center gap-1 text-xs">
          <input
            type="checkbox"
            checked={state.skipIdle}
            onChange={(e) => controller.setSkipIdle(e.target.checked)}
          />
          Skip idle
        </label>
      </div>
      {status.markerCount > 0 && (
        <AgentTimeline controller={controller} count={status.markerCount} />
      )}
      <div className="grid max-h-56 min-h-0 grid-cols-2 gap-3">
        <Search controller={controller} />
        <Bookmarks recording={recording} client={client} controller={controller} />
      </div>
    </div>
  );
}

const AgentTimeline = memo(function AgentTimeline({
  controller,
  count,
}: {
  controller: PlayerController;
  count: number;
}) {
  const [offset, setOffset] = useState(0);
  const [page, setPage] = useState<{ offset: number; rows: AgentMarker[]; error?: string }>();
  useEffect(() => {
    let current = true;
    void controller.timeline(offset).then(
      (rows) => {
        if (current) setPage({ offset, rows });
      },
      (reason: unknown) => {
        if (current) setPage({ offset, rows: [], error: messageOf(reason) });
      },
    );
    return () => {
      current = false;
    };
  }, [controller, offset]);
  return (
    <section className="max-h-36 overflow-auto">
      <h3 className="text-xs font-medium">Agent timeline</h3>
      {page?.offset === offset && page.error && <p role="alert">{page.error}</p>}
      <ul aria-label="Agent timeline" className="text-xs">
        {page?.offset === offset &&
          page.rows.map((marker) => (
            <li key={marker.event}>
              <button
                type="button"
                className={BUTTON}
                onClick={() => void controller.seek(marker.time)}
              >
                {clock(marker.time)} {marker.label}
              </button>
            </li>
          ))}
      </ul>
      {count > TIMELINE_PAGE && (
        <div className="flex items-center gap-2">
          <button
            type="button"
            className={BUTTON}
            disabled={offset === 0}
            onClick={() => setOffset(offset - TIMELINE_PAGE)}
          >
            Previous events
          </button>
          <span className="text-xs">
            {offset + 1}?{Math.min(count, offset + TIMELINE_PAGE)} of {count}
          </span>
          <button
            type="button"
            className={BUTTON}
            disabled={offset + TIMELINE_PAGE >= count}
            onClick={() => setOffset(offset + TIMELINE_PAGE)}
          >
            Next events
          </button>
        </div>
      )}
    </section>
  );
});

/** Re-rendered by its own input only, not by the clock. */
const Search = memo(function Search({ controller }: { controller: PlayerController }) {
  const [query, setQuery] = useState("");
  const [found, setFound] = useState<{ query: string; result: SearchResult } | undefined>(
    undefined,
  );
  const result = found?.query === query ? found.result : undefined;
  const hits = result?.hits;
  useEffect(() => {
    let current = true;
    const timer = setTimeout(() => {
      controller
        .search(query)
        .then((matches) => {
          if (current) setFound({ query, result: matches });
        })
        .catch(() => {});
    }, 150);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [controller, query]);
  return (
    <div className="flex min-h-0 flex-col gap-1">
      <input
        type="search"
        aria-label="Search log"
        placeholder="Search the output"
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        spellCheck={false}
        className={FIELD}
      />
      {result && (
        <output className="text-xs text-muted">
          {query
            ? `${result.matched} of ${countText(result.total, "line")}`
            : countText(result.total, "line")}
          {result.matched > result.hits.length && `; first ${result.hits.length} shown`}
        </output>
      )}
      <ul className="min-h-0 flex-1 overflow-auto text-xs" aria-label="Search results">
        {query && hits?.length === 0 && <li className="text-faint">Not found</li>}
        {hits?.map((hit) => (
          <li key={hit.line}>
            <button
              type="button"
              className="w-full truncate rounded px-1 text-left hover:bg-surface-2"
              onClick={() => void controller.seek(hit.time)}
            >
              <span className="tabular-nums text-faint">{clock(hit.time)}</span> {hit.preview}
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
});

/**
 * The recording's bookmarks. Each save replaces the whole list, so none is
 * made from a list that did not load, and saves go one after another, each
 * from the list the one before it saved.
 */
const Bookmarks = memo(function Bookmarks({
  recording,
  client,
  controller,
}: {
  recording: RecordingView;
  client: RecordingsClient;
  controller: PlayerController;
}) {
  const [marks, setMarks] = useState<BookmarkSpec[] | undefined>(undefined);
  const [label, setLabel] = useState("");
  const [comment, setComment] = useState("");
  const [error, setError] = useState<string | undefined>(undefined);
  const [adding, setAdding] = useState(false);
  const draftRevision = useRef(0);
  const saving = useRef<Promise<void>>(Promise.resolve());
  const latest = useRef<BookmarkSpec[]>([]);
  useEffect(() => {
    let current = true;
    client
      .bookmarks(recording.id)
      .then((list) => {
        if (!current) return;
        latest.current = list;
        setMarks(list);
      })
      .catch((failure: unknown) => {
        if (current) setError(`Could not read the bookmarks: ${messageOf(failure)}`);
      });
    return () => {
      current = false;
    };
  }, [client, recording.id]);
  const save = (change: (list: BookmarkSpec[]) => BookmarkSpec[], saved?: () => void) => {
    saving.current = saving.current.then(async () => {
      const next = change(latest.current).toSorted((a, b) => (a.atMs ?? 0) - (b.atMs ?? 0));
      try {
        await client.saveBookmarks(recording.id, next);
        latest.current = next;
        setMarks(next);
        setError(undefined);
        saved?.();
      } catch (failure) {
        setError(messageOf(failure));
      }
    });
    return saving.current;
  };
  return (
    <div className="flex min-h-0 flex-col gap-1">
      <form
        aria-label="New bookmark"
        className="flex gap-1"
        onSubmit={(e) => {
          e.preventDefault();
          if (adding || (!label.trim() && !comment.trim()) || !marks) return;
          const mark = { atMs: Math.round(controller.time * 1000), label: label.trim(), comment };
          const revision = draftRevision.current;
          setAdding(true);
          void save(
            (list) => [...list, mark],
            () => {
              if (draftRevision.current === revision) {
                setLabel("");
                setComment("");
              }
            },
          ).finally(() => setAdding(false));
        }}
      >
        <input
          aria-label="Bookmark"
          placeholder="Bookmark this moment"
          value={label}
          onChange={(e) => {
            draftRevision.current++;
            setLabel(e.target.value);
          }}
          className={`${FIELD} min-w-0 flex-1`}
        />
        <button
          type="submit"
          className={BUTTON}
          disabled={adding || (!label.trim() && !comment.trim()) || !marks}
        >
          Add
        </button>
      </form>
      <textarea
        aria-label="Note"
        placeholder="Note at this moment"
        value={comment}
        onChange={(e) => {
          draftRevision.current++;
          setComment(e.target.value);
        }}
        rows={1}
        className={FIELD}
      />
      {error && (
        <p role="alert" className="text-xs text-error">
          {error}
        </p>
      )}
      <ul className="min-h-0 flex-1 overflow-auto text-xs" aria-label="Bookmarks">
        {marks?.map((mark) => (
          <li key={`${mark.atMs}-${mark.label}-${mark.comment}`} className="flex items-start gap-1">
            <button
              type="button"
              className="min-w-0 flex-1 rounded px-1 text-left hover:bg-surface-2"
              onClick={() => void controller.seek((mark.atMs ?? 0) / 1000)}
            >
              <span className="tabular-nums text-faint">{clock((mark.atMs ?? 0) / 1000)}</span>{" "}
              <span className="font-medium">{mark.label}</span>
              {mark.comment && <span className="block text-muted">{mark.comment}</span>}
            </button>
            <button
              type="button"
              className={BUTTON}
              aria-label={
                mark.label
                  ? `Remove bookmark ${mark.label}`
                  : `Remove note at ${clock((mark.atMs ?? 0) / 1000)}`
              }
              onClick={() =>
                void save((list) =>
                  list.filter(
                    (m) =>
                      !(
                        m.atMs === mark.atMs &&
                        m.label === mark.label &&
                        m.comment === mark.comment
                      ),
                  ),
                )
              }
            >
              ×
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
});
