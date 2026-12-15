// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type KeyboardEvent,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useSyncExternalStore,
} from "react";

import { composing } from "@/design/focus.ts";
import { ArrowDown, ArrowUp, Close, TerminalMark } from "@/design/icons.tsx";

import type { TerminalController } from "./controller.ts";
import { countLabel } from "./find.ts";
import { NOT_A_PATTERN, TOO_SLOW, UNAVAILABLE } from "./find-session.ts";
import "./find.css";

/** Buttons keep the focus in the field, so typing goes on after a click. */
function keep(event: { preventDefault(): void }): void {
  event.preventDefault();
}

// Translation leaves offsetTop at the resting position even after a
// move. Measure from there so repeated F3 doesn't alternate the sites.
function restingTop(item: HTMLElement) {
  return (item.parentElement?.getBoundingClientRect().top ?? 0) + item.offsetTop;
}

function lowerEdge(item: HTMLElement) {
  return restingTop(item) + item.getBoundingClientRect().height;
}

/**
 * Find in a pane's terminal: a small bar at its top right while open. Enter
 * and F3 go to the next match, with Shift to the previous; Escape closes it
 * and gives the terminal the focus again. "In this command" searches only
 * the block of the command chosen or at the top of the view.
 */
export function FindBar({ controller }: { controller: TerminalController }) {
  const { find } = controller;
  const state = useSyncExternalStore(find.subscribe, find.getState);
  const bar = useRef<HTMLElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const countId = useId();

  // Each open, and each Find again while open, selects the term to type
  // over; a bar shown again with its tab does not take the focus.
  useEffect(() => {
    if (!state.open || !find.takeFocus(state.focusRequest)) return;
    input.current?.focus();
    input.current?.select();
  }, [find, state.open, state.focusRequest]);

  // Several steps can run before React paints the first one. Use the insets
  // and current height to measure both positions, even while the bar moves.
  useLayoutEffect(() => {
    const element = bar.current;
    const pane = element?.parentElement;
    const host = pane?.querySelector(".terminal-host");
    if (!state.open || !element || !pane || !host) return undefined;
    const feedback = pane.querySelector("[data-block-feedback]");
    const section = pane.closest("[data-pane-id]");
    let corner: HTMLElement[] = [];
    const shifts = new Map<HTMLElement, number>();
    const layout = () => {
      const items = [
        ...(section?.querySelectorAll<HTMLElement>(":scope > [data-block-obstacle]") ?? []),
        ...pane.querySelectorAll<HTMLElement>(
          ":scope > [data-recording], :scope > [data-connecting]",
        ),
      ];
      for (const item of corner) {
        if (items.includes(item)) continue;
        sizes.unobserve(item);
        item.style.removeProperty("--tm-find-shift");
      }
      for (const item of items) if (!corner.includes(item)) sizes.observe(item);
      corner = items;
      // The terminal ends above the exit, retry and transfer strips. Copy
      // feedback floats over it and can wrap in a narrow pane.
      const edge = host.getBoundingClientRect().bottom;
      const bottom = feedback?.classList.contains("tm-block-feedback")
        ? Math.min(edge, feedback.getBoundingClientRect().top)
        : edge;
      const root = pane.getBoundingClientRect();
      const live = corner.find((item) => item.classList.contains("broadcast-live"));
      const controls = corner.find(
        (item) => item.hasAttribute("data-pane-controls") && item.offsetHeight,
      );
      const narrowSplit = !!controls && root.width < 192;
      const padding = Number.parseFloat(getComputedStyle(host).paddingLeft);
      const cell = controller.cellSize().height;
      const grid = host.querySelector(".xterm-screen")?.getBoundingClientRect().top;
      const row = Math.max(controls?.offsetHeight ?? 0, input.current?.offsetHeight ?? 0);
      // Start from the badge's normal site on every resize. Only trade it
      // for the stripe when the measured rank and a field no longer fit.
      element.removeAttribute("data-stripe");
      const badgeEdge =
        live && getComputedStyle(live).getPropertyValue("--tm-broadcast-edge").trim();
      let compact = badgeEdge ? live : undefined;
      let side = badgeEdge === "left" ? live : undefined;
      let right = corner.filter((item) => item !== compact && item.offsetHeight);
      const recording = right.find((item) => item.hasAttribute("data-recording"));
      const fit = () => {
        element.toggleAttribute("data-compact", !!compact || narrowSplit);
        element.toggleAttribute(
          "data-stack-rec",
          !!controls &&
            !!recording &&
            (!!compact || narrowSplit) &&
            grid !== undefined &&
            bottom - (root.top + 36 + recording.offsetHeight) >= grid + cell - restingTop(controls),
        );
        const left = Math.max(
          padding,
          side ? side.getBoundingClientRect().right - root.left + 2 : 0,
        );
        const gutter = Math.max(
          0,
          ...right.map((item) => root.right - item.getBoundingClientRect().left + 6),
        );
        const narrow = !!controls && root.width - gutter - left < 128;
        element.toggleAttribute("data-narrow", narrow);
        element.style.setProperty("--tm-find-left", left + "px");
        element.style.setProperty(
          "--tm-find-corner",
          Math.max(0, gutter - (narrow ? 4 : 0)) + "px",
        );
      };
      fit();
      if (live && controls && badgeEdge !== "top") {
        const measure = element.querySelector(".tm-find-measure");
        const rank = measure?.getBoundingClientRect().width ?? 0;
        // Reserve one control width for typing, the gap, and the count padding.
        if (element.clientWidth < row + 2 + Math.ceil(rank) + 2) {
          element.setAttribute("data-stripe", "");
          compact = live;
          side = undefined;
          right = right.filter((item) => item !== live);
          fit();
        }
      }
      const top = Number.parseFloat(getComputedStyle(element).getPropertyValue("--tm-find-top"));
      const start = root.top + top;
      let end = bottom - 6;
      const available = end - start;
      // In a short split, divide the two sites at a grid line. Otherwise a
      // single row can lie under both sites when the second badge appears.
      let height = Math.min(available, Math.max(36, (available - 2 * cell) / 2));
      if (cell > 0 && grid !== undefined && available < 72 + cell) {
        // Each site needs a full control row. When rounding to a grid
        // line costs a few pixels, use the bottom margin before letting
        // the same cell overlap both sites.
        const middle = Math.round(((start + end) / 2 - grid) / cell);
        const split = grid + Math.max(middle, Math.ceil((start + row - grid) / cell)) * cell;
        end = Math.min(bottom, Math.max(end, split + row));
        height = Math.min(height, Math.max(row, Math.min(split - start, end - split)));
      }
      element.style.paddingBlock = height < 32 ? "0" : "";
      element.style.setProperty("--tm-find-height", Math.max(0, height) + "px");
      element.style.setProperty("--tm-find-bottom", root.bottom - end + "px");
      const shift = right.length ? Math.max(0, end - Math.max(...right.map(lowerEdge))) : 0;
      shifts.clear();
      for (const item of corner) {
        const move =
          item === side ? Math.max(0, end - lowerEdge(item)) : item === compact ? 0 : shift;
        shifts.set(item, move);
        item.style.setProperty("--tm-find-shift", move + "px");
      }
      find.reposition();
    };
    find.setCover(() => {
      const screen = controller.terminal.element?.querySelector(".xterm-screen");
      if (!screen) return undefined;
      const cell = controller.cellSize();
      if (cell.width <= 0 || cell.height <= 0) return undefined;
      const box = element.getBoundingClientRect();
      const area = screen.getBoundingClientRect();
      const root = pane.getBoundingClientRect();
      const style = getComputedStyle(element);
      const top = root.top + Number.parseFloat(style.getPropertyValue("--tm-find-top")) - area.top;
      const bottom =
        root.bottom - Number.parseFloat(style.getPropertyValue("--tm-find-bottom")) - area.top;
      const sites = (rect: DOMRect, start: number, lower = bottom - rect.height) => ({
        fromRow: start / cell.height,
        rows: (start + rect.height) / cell.height,
        bottomRow: lower / cell.height,
        bottomEnd: (lower + rect.height) / cell.height,
        fromCol: (rect.left - area.left) / cell.width,
        toCol: (rect.right - area.left) / cell.width,
      });
      return {
        corner: corner.flatMap((item) => {
          const rect = item.getBoundingClientRect();
          if (!rect.width || !rect.height) return [];
          const start = restingTop(item) - area.top;
          return [sites(rect, start, start + (shifts.get(item) ?? 0))];
        }),
        ...sites(box, top),
      };
    });
    // A resize can switch the observed Broadcast badge between icon and
    // stripe. Apply that change outside the resize notification itself.
    let frame = 0;
    const sizes = new ResizeObserver(() => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(layout);
    });
    layout();
    sizes.observe(pane);
    sizes.observe(host);
    sizes.observe(element);
    if (feedback) sizes.observe(feedback);
    // A recording or broadcast badge can change the top inset without
    // changing the dimensions of the bar or the grid.
    const badges = new MutationObserver(layout);
    badges.observe(element.querySelector(".tm-find-count")!, {
      childList: true,
      subtree: true,
      attributeFilter: ["data-label"],
    });
    badges.observe(pane, { childList: true });
    if (section)
      badges.observe(section, {
        childList: true,
        attributes: true,
        attributeFilter: ["data-broadcast", "data-share-preview"],
      });
    return () => {
      cancelAnimationFrame(frame);
      sizes.disconnect();
      badges.disconnect();
      for (const item of corner) item.style.removeProperty("--tm-find-shift");
      find.setCover(undefined);
    };
  }, [find, controller, state.open]);

  if (!state.open) return null;

  const step = (direction: 1 | -1) => {
    find.step(direction);
    // Pointer navigation keeps focus in the field even if the button was
    // scrolled into view. Show the query and its new count together again.
    if (bar.current && document.activeElement === input.current) bar.current.scrollTop = 0;
  };

  // Escape and F3 work from each of the bar's controls; Enter steps from the field only.
  const keyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (composing(event.nativeEvent)) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      controller.closeFind();
    } else if (event.key === "F3" || (event.key === "Enter" && event.target === input.current)) {
      event.preventDefault();
      step(event.shiftKey ? -1 : 1);
    }
  };
  const problem =
    state.error !== undefined
      ? NOT_A_PATTERN
      : state.unavailable
        ? UNAVAILABLE
        : state.slow
          ? TOO_SLOW
          : undefined;
  const shown = problem ?? (state.term === "" ? "" : countLabel(state.index, state.count));
  const none = state.count === 0;
  return (
    <search
      ref={bar}
      // Said for WebKitGTK before 2.42, which does not know the element.
      // oxlint-disable-next-line jsx-a11y/no-redundant-roles -- older WebKitGTK
      role="search"
      className="tm-find"
      data-block-obstacle
      data-dodge={state.dodge}
      data-dodge-controls={state.dodgeControls}
      aria-label="Find in terminal"
      // The press is the bar's, not a click on the pane that focuses the terminal.
      onPointerDown={(event) => event.stopPropagation()}
    >
      <input
        ref={input}
        className="tm-input tm-find-input"
        type="text"
        spellCheck={false}
        autoComplete="off"
        placeholder="Find"
        aria-label="Find"
        aria-invalid={state.error !== undefined}
        {...(problem === undefined ? {} : { "aria-describedby": countId })}
        {...(state.error === undefined ? {} : { "data-tip": state.error })}
        value={state.term}
        onChange={(event) => find.setQuery({ term: event.target.value })}
        onKeyDown={keyDown}
      />
      <span id={countId} className="tm-find-count" data-problem={problem !== undefined}>
        {shown && <span>{shown}</span>}
        {!none && !problem && (
          <span
            aria-hidden="true"
            className="tm-find-measure"
            data-label={countLabel(state.count - 1, state.count)}
          />
        )}
      </span>
      {/* Said when the user changes the query or steps, not as output changes the count. */}
      <output className="sr-only">{state.spoken}</output>
      <button
        type="button"
        className="tm-icon-btn tm-icon-btn-sm tm-find-toggle"
        aria-label="Match case"
        data-tip="Match case"
        aria-pressed={state.matchCase}
        onMouseDown={keep}
        onKeyDown={keyDown}
        onClick={() => find.setQuery({ matchCase: !state.matchCase })}
      >
        <span aria-hidden>Aa</span>
      </button>
      <button
        type="button"
        className="tm-icon-btn tm-icon-btn-sm tm-find-toggle"
        aria-label="Regular expression"
        data-tip="Regular expression"
        aria-pressed={state.regex}
        onMouseDown={keep}
        onKeyDown={keyDown}
        onClick={() => find.setQuery({ regex: !state.regex })}
      >
        <span aria-hidden>.*</span>
      </button>
      <button
        type="button"
        className="tm-icon-btn tm-icon-btn-sm"
        aria-label="In this command"
        data-tip={state.canScope ? "In this command" : "No finished command here"}
        aria-pressed={state.scoped}
        aria-disabled={!state.canScope}
        onMouseDown={keep}
        onKeyDown={keyDown}
        onClick={() => {
          if (state.canScope) find.setScoped(!state.scoped);
        }}
      >
        <TerminalMark aria-hidden />
      </button>
      <button
        type="button"
        className="tm-icon-btn tm-icon-btn-sm"
        aria-label="Previous match"
        data-tip="Previous match (Shift+Enter)"
        aria-disabled={none}
        onMouseDown={keep}
        onKeyDown={keyDown}
        onClick={() => {
          if (!none) step(-1);
        }}
      >
        <ArrowUp aria-hidden />
      </button>
      <button
        type="button"
        className="tm-icon-btn tm-icon-btn-sm"
        aria-label="Next match"
        data-tip="Next match (Enter)"
        aria-disabled={none}
        onMouseDown={keep}
        onKeyDown={keyDown}
        onClick={() => {
          if (!none) step(1);
        }}
      >
        <ArrowDown aria-hidden />
      </button>
      <button
        type="button"
        className="tm-icon-btn tm-icon-btn-sm"
        aria-label="Close find"
        data-tip="Close (Escape)"
        onMouseDown={keep}
        onKeyDown={keyDown}
        onClick={() => controller.closeFind()}
      >
        <Close aria-hidden />
      </button>
    </search>
  );
}
