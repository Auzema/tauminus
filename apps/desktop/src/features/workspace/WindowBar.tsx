// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState, useSyncExternalStore } from "react";

import type { RuntimeBar } from "@/app/runtime-tabs.ts";
import type { Workbench } from "@/app/workbench.ts";
import { cx } from "@/design/cx.ts";

/**
 * The window switcher of a tmux session with more windows than fit as panes:
 * it picks the window the tab shows. Output per window is kept by tmux, so a
 * window that is shown again draws what it showed before.
 */
export function WindowBar({ shell, tabId }: { shell: Workbench; tabId: string }) {
  const bars = useSyncExternalStore(shell.runtimeTabs.subscribe, shell.runtimeTabs.getBars);
  const bar = bars.get(tabId);
  if (!bar) return null;
  // Keyed by the tab and the control client it drives: another tab, or a new
  // client for the same one, starts the switcher afresh, with its list closed,
  // its search empty and no page of the old one.
  return <Switcher key={`${tabId}\u0000${bar.client}`} shell={shell} tabId={tabId} bar={bar} />;
}

function Switcher({ shell, tabId, bar }: { shell: Workbench; tabId: string; bar: RuntimeBar }) {
  const [listing, setListing] = useState(false);
  return (
    <>
      <div
        role="tablist"
        aria-label={`tmux windows in ${bar.label}`}
        data-testid="window-bar"
        className="mb-1 flex min-w-0 shrink-0 items-center gap-1 overflow-x-auto rounded-[var(--tm-radius)] border border-line bg-surface-1 px-2 py-1 text-xs"
      >
        <span className="shrink-0 pr-1 text-muted">{bar.windows.length} windows</span>
        {bar.windows.map((w) => (
          <button
            key={w.window}
            type="button"
            role="tab"
            aria-selected={bar.active === w.window}
            data-window={w.window}
            className={cx(
              "shrink-0 rounded px-2 py-0.5 outline-none focus-visible:ring-2 focus-visible:ring-focus-border",
              bar.active === w.window
                ? "bg-terminal text-foreground"
                : "text-muted hover:bg-hover hover:text-foreground",
            )}
            onClick={() => {
              // The host is asked for the window's pane first: the entry's own
              // pane id is a copy, never used to attach.
              shell.runtimeTabs.switchWindow(tabId, w.window).catch((error: unknown) => {
                console.warn("could not show the window", error);
              });
              shell.focusActivePane();
            }}
          >
            <span className="font-mono">{w.window}</span> {w.name}
          </button>
        ))}
        {bar.more > 0 && (
          <button
            type="button"
            data-testid="window-overflow"
            aria-expanded={listing}
            className="shrink-0 rounded border border-line px-2 py-0.5 text-muted outline-none hover:bg-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-focus-border"
            onClick={() => setListing((open) => !open)}
          >
            {bar.more} more {bar.more === 1 ? "window" : "windows"}
          </button>
        )}
      </div>
      {listing && bar.more > 0 && (
        <WindowList
          shell={shell}
          tabId={tabId}
          client={bar.client}
          onClose={() => setListing(false)}
        />
      )}
    </>
  );
}

/** Windows asked for at a time. */
const PAGE = 50;

/**
 * The windows the bar does not list: a search over the session's windows by
 * name or number, read from the host a page at a time, and a way to show any
 * of them.
 */
function WindowList({
  shell,
  tabId,
  client,
  onClose,
}: {
  shell: Workbench;
  tabId: string;
  /** The control client the list was opened under: every ask and action carries it. */
  client: string;
  onClose: () => void;
}) {
  const [query, setQuery] = useState("");
  // What the input holds now, for a reply that comes back later: it refreshes
  // this, not the search that was there when the click was made.
  const current = useRef(query);
  const [found, setFound] = useState<{
    windows: readonly { window: number; pane: number; name: string }[];
    matched: number;
    asked: number;
  }>({ windows: [], matched: 0, asked: 0 });
  const [problem, setProblem] = useState<string | undefined>();
  const [loading, setLoading] = useState(false);

  // A page that comes back after the list closed, or after a newer search
  // began, is dropped: it belongs to a client or a query that is gone.
  const alive = useRef(true);
  const latest = useRef(0);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  const ask = (text: string, offset: number, replace: boolean) => {
    setLoading(true);
    latest.current += 1;
    const mine = latest.current;
    shell.runtimeTabs
      .windowsPage(tabId, text, offset, PAGE, client)
      .then((page) => {
        if (!alive.current || mine !== latest.current) return;
        if (!page) {
          setProblem("This session is not attached.");
          return;
        }
        setProblem(undefined);
        setFound((before) => ({
          windows: replace ? page.windows : [...before.windows, ...page.windows],
          matched: page.matched,
          asked: offset + PAGE,
        }));
      })
      .catch((error: unknown) => {
        if (alive.current && mine === latest.current) {
          setProblem(error instanceof Error ? error.message : String(error));
        }
      })
      .finally(() => {
        if (alive.current && mine === latest.current) setLoading(false);
      });
  };

  // Shows a window of the list. The host finds it again first, so what the
  // list offered works however many pages were read since; one that closed
  // meanwhile leaves the list, and the page is read again.
  const choose = (w: { window: number; pane: number; name: string }) => {
    shell.runtimeTabs
      .showWindow(tabId, w, client)
      .then((result) => {
        if (!alive.current) return;
        if (result === "shown") {
          onClose();
          shell.focusActivePane();
        } else if (result === "superseded") {
          // A newer choice took over: it closes the list and moves the focus.
          return;
        } else if (result === "gone") {
          setFound((before) => ({
            ...before,
            windows: before.windows.filter((x) => x.window !== w.window),
          }));
          ask(current.current, 0, true);
        } else {
          setProblem("This session is not attached.");
        }
      })
      .catch((error: unknown) =>
        setProblem(error instanceof Error ? error.message : String(error)),
      );
  };

  // A search starts over from its first page, after a short pause in typing.
  useEffect(() => {
    const timer = setTimeout(() => ask(query, 0, true), query === "" ? 0 : 150);
    return () => clearTimeout(timer);
    // oxlint-disable-next-line react-hooks-js/exhaustive-deps, react/exhaustive-effect-dependencies -- `ask` only reads props that do not change
  }, [query]);

  return (
    <div
      data-testid="window-list"
      className="mb-1 flex max-h-64 min-w-0 shrink-0 flex-col gap-1 overflow-hidden rounded-[var(--tm-radius)] border border-line bg-surface-1 p-2 text-xs"
    >
      <input
        // oxlint-disable-next-line jsx-a11y/no-autofocus -- the list opens on the user's request
        autoFocus
        aria-label="Search windows"
        placeholder="Search windows by name or number"
        value={query}
        onChange={(event) => {
          current.current = event.target.value;
          setQuery(event.target.value);
        }}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (event.key === "Escape") onClose();
        }}
        className="h-6 min-w-0 rounded border border-line bg-surface-1 px-1.5 text-foreground outline-none focus-visible:border-focus-border"
      />
      {problem ? (
        <p role="alert" className="text-muted">
          {problem}
        </p>
      ) : (
        <p className="text-muted" aria-live="polite">
          {found.matched} {found.matched === 1 ? "window" : "windows"}
          {query === "" ? "" : ` match ${query}`}
        </p>
      )}
      <ul className="flex min-h-0 flex-col gap-0.5 overflow-y-auto">
        {found.windows.map((w) => (
          <li key={w.window}>
            <button
              type="button"
              data-window={w.window}
              className="w-full rounded px-2 py-0.5 text-left text-muted outline-none hover:bg-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-focus-border"
              onClick={() => choose(w)}
            >
              <span className="font-mono">{w.window}</span> {w.name}
            </button>
          </li>
        ))}
      </ul>
      {found.asked < found.matched && (
        <button
          type="button"
          disabled={loading}
          className="self-start rounded border border-line px-2 py-0.5 text-muted outline-none hover:bg-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-focus-border"
          onClick={() => ask(query, found.asked, false)}
        >
          Show more
        </button>
      )}
    </div>
  );
}

/**
 * The notice of a window another client split, on the tab whether or not it
 * has a window bar (ADR 0044): the pane the tab shows stays, and the person
 * opens tmux's own view to see the others.
 */
export function SplitBanner({ shell, tabId }: { shell: Workbench; tabId: string }) {
  const splits = useSyncExternalStore(shell.runtimeTabs.subscribe, shell.runtimeTabs.getSplits);
  const windows = splits.get(tabId);
  if (windows === undefined) return null;
  return (
    <output
      data-testid="window-split-notice"
      className="mb-1 flex shrink-0 items-center gap-2 rounded-[var(--tm-radius)] border border-line bg-surface-1 px-2 py-1 text-xs text-muted"
    >
      <span>
        {windows.length === 1
          ? `Window ${windows[0]} now has several panes. Still showing the pane you were in.`
          : `${windows.length} windows were split (${windows.join(", ")}). Still showing the panes you were in.`}
      </span>
      <button
        type="button"
        data-testid="open-full-tmux-view"
        className="rounded border border-line px-2 py-0.5 text-foreground outline-none hover:bg-hover focus-visible:ring-2 focus-visible:ring-focus-border"
        onClick={() => {
          shell.runtimeTabs.openFullView(tabId).catch((error: unknown) => {
            console.warn("could not open the full tmux view", error);
          });
        }}
      >
        Open full tmux view
      </button>
      <button
        type="button"
        className="rounded px-2 py-0.5 outline-none hover:bg-hover focus-visible:ring-2 focus-visible:ring-focus-border"
        onClick={() => shell.runtimeTabs.dismissSplit(tabId)}
      >
        Dismiss
      </button>
    </output>
  );
}
