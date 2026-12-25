// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { useUiText } from "@/design/language.ts";
import { type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  FONTS,
  validFont,
  planConfig,
  readTerminalConfig,
  startOptions,
  type TerminalConfig,
} from "@/features/terminal/config.ts";
import { themeFrom } from "@/features/terminal/controller.ts";
import { type SettingsClient, type SettingView, settingFromSpec } from "@/ipc/index.ts";
import type { Entry } from "./catalog.ts";
import "./terminal-settings.css";

export function useTerminalFonts(client: SettingsClient, active: boolean) {
  const [families, setFamilies] = useState<string[]>([]);
  useEffect(() => {
    if (!active || !client.fonts) return undefined;
    let live = true;
    client.fonts().then(
      (names) => {
        if (live) setFamilies(names.filter(validFont));
      },
      () => {
        if (live) setFamilies([]);
      },
    );
    return () => {
      live = false;
    };
  }, [active, client]);
  return (view: SettingView | undefined): SettingView | undefined => {
    if (view?.id !== "terminal.font") return view;
    const options = [...new Set([...FONTS, ...families, String(settingFromSpec(view.value))])];
    return { ...view, kind: { type: "choice", options } };
  };
}

function Preview({ config }: { config: TerminalConfig }) {
  const box = useRef<HTMLDivElement>(null);
  const initial = useRef(config);
  const update = useRef<(next: TerminalConfig) => void>(undefined);
  useLayoutEffect(() => {
    const host = box.current!;
    let current = initial.current;
    const term = new Terminal({
      ...startOptions(current),
      theme: themeFrom(host),
      rows: 5,
      cursorInactiveStyle: current.cursor,
      disableStdin: true,
      scrollback: 0,
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host);
    const resize = () => {
      const cols = fit.proposeDimensions()?.cols;
      if (cols) term.resize(Math.max(cols, 26), 5);
    };
    resize();
    // xterm initializes the inactive cursor on alternate-buffer entry without focus.
    term.write(
      "\x1b[?1049h\x1b[?25h\x1b[36mthanh@dev\x1b[0m \x1b[34m~/project\x1b[0m\r\n❯ git status\r\nOn branch main\r\n\x1b[1;32m✓\x1b[0m Build completed in 1.2s\r\n❯ ",
    );
    const observer = new ResizeObserver(resize);
    observer.observe(host);
    const theme = () => {
      term.options.theme = themeFrom(host);
    };
    const root = new MutationObserver(theme);
    root.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["class", "data-theme"],
    });
    const os = matchMedia("(prefers-color-scheme: dark)");
    os.addEventListener("change", theme);
    let live = true;
    void document.fonts.ready.then(() => {
      if (live) resize();
    });
    update.current = (next) => {
      const plan = planConfig(current, next);
      term.options = { ...plan.options, scrollback: 0, cursorInactiveStyle: next.cursor };
      term.element?.setAttribute("data-ligatures", next.ligatures ? "on" : "off");
      current = next;
      if (plan.refit) resize();
    };
    return () => {
      live = false;
      update.current = undefined;
      observer.disconnect();
      root.disconnect();
      os.removeEventListener("change", theme);
      term.dispose();
    };
  }, []);
  useLayoutEffect(() => {
    update.current?.(config);
  }, [config]);
  return (
    <figure
      className="tm-terminal-sample"
      aria-label="Terminal preview, git status and build output"
    >
      <div ref={box} inert data-blink={config.cursorBlink} />
    </figure>
  );
}

export function TerminalSettings({
  entries,
  row,
  views,
  host,
  children,
  reveal,
}: {
  entries: readonly Entry[];
  row: (entry: Entry) => ReactNode;
  views: readonly SettingView[];
  host: boolean;
  children: (secondary: ReactNode) => ReactNode;
  reveal: (id: string) => boolean;
}) {
  const t = useUiText();
  const primary = (id: string, label: string) => {
    const entry = entries.find((e) => e.id === `terminal.${id}`);
    return entry && row({ ...entry, label: t(label) });
  };
  const fold = (name: string, keys: string[]) => {
    const controls = keys
      .map((key) => entries.find((e) => e.id === `terminal.${key}`))
      .filter((e) => e !== undefined);
    return (
      <details
        className="tm-set-fold tm-terminal-fold"
        ref={(el) => {
          if (el && controls.some((e) => reveal(e.id))) el.open = true;
        }}
      >
        <summary>{t(name)}</summary>
        <div className="tm-set-rows">{controls.map(row)}</div>
      </details>
    );
  };
  const secondary = !host && (
    <>
      {fold("Appearance and behavior", [
        "boldWeight",
        "scrollSpeed",
        "ligatures",
        "scrollback",
        "keptHistoryMiB",
        "bell",
        "historySuggestions",
        "shellIntegration",
      ])}
      {fold("Clipboard", ["copyOnSelect", "paste", "clipboard"])}
    </>
  );
  return (
    <>
      {host ? (
        <div className="tm-set-rows">{entries.map(row)}</div>
      ) : (
        <div className="tm-set-rows">
          <div className="tm-terminal-primary">
            {primary("font", "Font")}
            {primary("size", "Size")}
            {primary("weight", "Font weight")}
            {primary("lineHeight", "Line height")}
            {primary("spacing", "Character spacing")}
            <div className="tm-terminal-cursor">
              {primary("cursor", "Cursor")}
              {primary("cursorBlink", "Blink")}
            </div>
            {primary("scheme", "Colors")}
          </div>
          <Preview config={readTerminalConfig(views)} />
        </div>
      )}
      {children(secondary)}
    </>
  );
}
