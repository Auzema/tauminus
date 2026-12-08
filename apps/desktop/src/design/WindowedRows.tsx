// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState, type ReactNode, type RefObject } from "react";

const CHUNK = 24;

interface Props<T> {
  rows: readonly T[];
  scroller: RefObject<HTMLElement | null>;
  estimatedRowHeight: number;
  activeIndex?: number;
  renderRow: (row: T) => ReactNode;
}

/** Keep variable-height rows near the viewport, plus the keyboard selection and focused controls. */
export function WindowedRows<T>(props: Props<T>) {
  if (props.rows.length <= 100) return props.rows.map(props.renderRow);
  return Array.from({ length: Math.ceil(props.rows.length / CHUNK) }, (_, i) => (
    <RowChunk key={i} {...props} start={i * CHUNK} />
  ));
}

function RowChunk<T>({
  rows,
  scroller,
  estimatedRowHeight,
  activeIndex,
  renderRow,
  start,
}: Props<T> & { start: number }) {
  const element = useRef<HTMLDivElement>(null);
  const [nearby, setNearby] = useState(start === 0);
  const [focused, setFocused] = useState(false);
  const [rowHeight, setRowHeight] = useState(estimatedRowHeight);
  useEffect(() => {
    const node = element.current!;
    const observer = new IntersectionObserver(
      ([entry]) => {
        if (!entry) return;
        if (
          !entry.isIntersecting &&
          node.childElementCount &&
          entry.boundingClientRect.height > 0
        ) {
          setRowHeight(entry.boundingClientRect.height / node.childElementCount);
        }
        setNearby(entry.isIntersecting);
      },
      { root: scroller.current, rootMargin: "240px 0px" },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [scroller]);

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
