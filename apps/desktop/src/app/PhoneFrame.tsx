// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useUiText } from "@/design/language.ts";
import { type ReactNode, useLayoutEffect, useRef, useState } from "react";
import { AgentMark, More, Server, TerminalMark } from "@/design/icons.tsx";

const destinations = [
  { name: "Terminal", icon: TerminalMark },
  { name: "Agents", icon: AgentMark },
  { name: "Hosts", icon: Server },
  { name: "More", icon: More },
] as const;

export type PhoneTab = (typeof destinations)[number]["name"];

interface PhoneFrameProps {
  active: PhoneTab;
  /** A cover such as Start can change while its parent tab stays selected. */
  screen?: string;
  header: ReactNode;
  status?: ReactNode;
  children: ReactNode;
  /** Unknown while the agent list is opening or unavailable. */
  needsInput: number | undefined;
  onNavigate: (tab: PhoneTab) => void;
}

function PhoneContent({
  screen,
  header,
  children,
}: {
  screen: string;
  header: ReactNode;
  children: ReactNode;
}) {
  const t = useUiText();
  const bar = useRef<HTMLElement>(null);
  const [reserve, setReserve] = useState<number | null>(null);
  const list = screen === "Hosts" || screen === "Agents" || screen === "More";
  return (
    <>
      <header ref={bar} className="tm-phone-header" data-collapsed={reserve !== null}>
        {header}
      </header>
      <main
        className={screen === "Terminal" ? "tm-phone-main tm-phone-terminal" : "tm-phone-main"}
        aria-label={t(screen)}
        style={reserve ? { paddingTop: reserve } : undefined}
        onScroll={
          list
            ? (event) => {
                if (event.currentTarget.scrollTop <= 40) {
                  if (reserve !== null) setReserve(null);
                } else if (reserve === null && bar.current) {
                  // Give the list the space released by the compact bar. Its scroll range
                  // stays stable even when it only just reaches the collapse threshold.
                  const content = bar.current.firstElementChild;
                  if (content) setReserve(Math.max(0, content.getBoundingClientRect().height - 52));
                }
              }
            : undefined
        }
      >
        {children}
      </main>
    </>
  );
}

export function PhoneFrame({
  active,
  screen = active,
  header,
  status,
  children,
  needsInput,
  onNavigate,
}: PhoneFrameProps) {
  const t = useUiText();
  const frame = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const viewport = window.visualViewport;
    if (!viewport) return undefined;
    const fit = () => {
      if (viewport.scale === 1)
        frame.current?.style.setProperty("--tm-visible-height", viewport.height + "px");
      else frame.current?.style.removeProperty("--tm-visible-height");
    };
    fit();
    viewport.addEventListener("resize", fit);
    return () => viewport.removeEventListener("resize", fit);
  }, []);
  const footer = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    const statusBar = footer.current;
    if (!statusBar) return undefined;
    // The toast stack is rendered outside the frame. Reserve each row of status actions.
    const root = statusBar.ownerDocument.documentElement;
    const measure = () => {
      root.style.setProperty(
        "--tm-phone-status-height",
        `${statusBar.getBoundingClientRect().height}px`,
      );
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(statusBar);
    return () => {
      observer.disconnect();
      root.style.removeProperty("--tm-phone-status-height");
    };
  }, []);
  return (
    <div className="tm-phone-frame" ref={frame}>
      <PhoneContent key={screen} screen={screen} header={header}>
        {children}
      </PhoneContent>
      <footer ref={footer} className="tm-phone-status" aria-label="Status bar">
        {status}
      </footer>
      <nav aria-label={t("Workspace views")} className="tm-phone-nav">
        {destinations.map(({ name, icon: Icon }) => {
          const count = name === "Agents" ? needsInput : undefined;
          return (
            <button
              key={name}
              type="button"
              aria-label={
                count
                  ? `${t("Agents")}, ${count} ${t(count === 1 ? "needs input" : "need input")}`
                  : t(name)
              }
              aria-current={active === name ? "page" : undefined}
              onClick={() => onNavigate(name)}
            >
              <span className="tm-phone-nav-mark" aria-hidden>
                <Icon size={24} weight={active === name ? "bold" : "regular"} />
                {count !== undefined && count > 0 && (
                  <span className="tm-phone-count">{count}</span>
                )}
              </span>
              {t(name)}
            </button>
          );
        })}
      </nav>
    </div>
  );
}
