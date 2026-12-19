// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useMemo, useRef, useState, type ReactNode, type RefObject } from "react";

const CHUNK = 24;

interface Props<T> {
  rows: readonly T[];
  scroller: RefObject<HTMLElement | null>;
  estimatedRowHeight: number;
  activeIndex?: number;
  renderRow: (row: T) => ReactNode;
}

// One observer per list, created only when a windowed chunk mounts.
function watchChunks(scroller: Props<unknown>["scroller"]) {
  const listeners = new Map<Element, (entry: IntersectionObserverEntry) => void>();
  let observer: IntersectionObserver | undefined;
  return (node: Element, listener: (entry: IntersectionObserverEntry) => void) => {
    observer ??= new IntersectionObserver(
      (entries) => {
        for (const entry of entries) listeners.get(entry.target)?.(entry);
      },
      { root: scroller.current, rootMargin: "240px 0px" },
    );
    listeners.set(node, listener);
    observer.observe(node);
    return () => {
      listeners.delete(node);
      observer?.unobserve(node);
      if (!listeners.size) observer = undefined;
    };
  };
}

/** Keep variable-height rows near the viewport, plus the keyboard selection and focused controls. */
export function WindowedRows<T>(props: Props<T>) {
  const observe = useMemo(() => watchChunks(props.scroller), [props.scroller]);
  if (props.rows.length <= 100) return props.rows.map(props.renderRow);
  return Array.from({ length: Math.ceil(props.rows.length / CHUNK) }, (_, i) => (
    <RowChunk key={i} {...props} observe={observe} start={i * CHUNK} />
  ));
}

function RowChunk<T>({
  rows,
  observe,
  estimatedRowHeight,
  activeIndex,
  renderRow,
  start,
}: Props<T> & { start: number; observe: ReturnType<typeof watchChunks> }) {
  const element = useRef<HTMLDivElement>(null);
  const [nearby, setNearby] = useState(start === 0);
  const [focused, setFocused] = useState(false);
  const [rowHeight, setRowHeight] = useState(estimatedRowHeight);
  useEffect(() => {
    const node = element.current!;
    return observe(node, (entry) => {
      if (!entry.isIntersecting && node.childElementCount && entry.boundingClientRect.height > 0) {
        setRowHeight(entry.boundingClientRect.height / node.childElementCount);
      }
      setNearby(entry.isIntersecting);
    });
  }, [observe]);

  const end = Math.min(start + CHUNK, rows.length);
  const show =
    nearby || focused || (activeIndex !== undefined && activeIndex >= start && activeIndex < end);
  return (
    <div
      ref={element}
      style={show ? undefined : { height: rowHeight * (end - start) }}
      onFocus={() => setFocused(true)}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) setFocused(false);
      }}
    >
      {show && rows.slice(start, end).map(renderRow)}
    </div>
  );
}
