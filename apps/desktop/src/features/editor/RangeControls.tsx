// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import type { EditorStore } from "./editor-store.ts";

const PAGE = 1024 * 1024;
export function RangeControls({
  size,
  source,
  offset,
  displayedFrom,
  displayedTo,
  store,
  projectId,
}: {
  size: number;
  offset: number;
  displayedFrom: number;
  displayedTo: number;
  source: RefObject<HTMLDivElement | null>;
  store: EditorStore;
  projectId: string;
}) {
  const [busy, setBusy] = useState(false);
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<number[]>([]);
  const [searching, setSearching] = useState(false);
  const [searched, setSearched] = useState(false);
  const [error, setError] = useState("");
  const scan = useRef<AbortController | null>(null);
  const moving = useRef(false);
  useEffect(() => () => scan.current?.abort(), []);
  const move = useCallback(
    async (next: number, match?: number) => {
      if (moving.current) return;
      moving.current = true;
      setBusy(true);
      setError("");
      try {
        await store.showRange(
          projectId,
          next,
          match === undefined ? undefined : { from: match, query },
        );
      } catch (e) {
        setError(e instanceof Error ? e.message : "Range could not be read.");
      } finally {
        moving.current = false;
        setBusy(false);
      }
    },
    [store, projectId, query],
  );
  useEffect(() => {
    const container = source.current;
    if (!container) return undefined;
    const onScroll = (event: Event) => {
      const scroll = event.target;
      if (!(scroll instanceof HTMLElement) || !scroll.classList.contains("cm-scroller")) return;
      if (
        scroll.scrollTop > 0 &&
        scroll.scrollTop + scroll.clientHeight >= scroll.scrollHeight - 2 &&
        offset + PAGE < size
      )
        void move(offset + PAGE);
    };
    container.addEventListener("scroll", onScroll, true);
    return () => container.removeEventListener("scroll", onScroll, true);
  }, [source, offset, size, move]);
  function cancelSearch() {
    scan.current?.abort();
    scan.current = null;
    setSearching(false);
  }
  async function search() {
    scan.current?.abort();
    const controller = new AbortController();
    scan.current = controller;
    setSearching(true);
    setSearched(false);
    setHits([]);
    setError("");
    try {
      const matches = await store.searchRanges(projectId, query, controller.signal);
      if (!controller.signal.aborted) {
        setHits(matches);
        setSearched(true);
      }
    } catch (e) {
      if (!controller.signal.aborted) setError(e instanceof Error ? e.message : "Search failed.");
    } finally {
      if (scan.current === controller) setSearching(false);
    }
  }
  return (
    <section className="tm-editor-ranges" aria-label="Read-only file navigation">
      <button disabled={busy || offset === 0} onClick={() => void move(Math.max(0, offset - PAGE))}>
        Previous range
      </button>
      <output>
        Bytes {displayedFrom + 1} to {displayedTo} of {size}
      </output>
      <button disabled={busy || offset + PAGE >= size} onClick={() => void move(offset + PAGE)}>
        Next range
      </button>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (query) void search();
        }}
      >
        <input
          aria-label="Search entire file"
          value={query}
          onChange={(e) => {
            cancelSearch();
            setQuery(e.target.value);
            setHits([]);
            setSearched(false);
          }}
        />
        <button disabled={!query || searching}>Find</button>
        {searching && (
          <button type="button" onClick={cancelSearch}>
            Cancel search
          </button>
        )}
      </form>
      {searched && <output>{hits.length} matches</output>}
      {hits.length > 0 && (
        <select
          aria-label="Search matches"
          value=""
          onChange={(e) => {
            const at = Number(e.target.value);
            void move(at, at);
          }}
        >
          <option value="" disabled>
            Go to match
          </option>
          {hits.map((hit) => (
            <option key={hit} value={hit}>
              Byte {hit + 1}
            </option>
          ))}
        </select>
      )}
      {error && <span role="alert">{error}</span>}
    </section>
  );
}
