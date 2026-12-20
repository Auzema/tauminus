// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Pane layout button at the right of the tab strip and its menu: the
// layouts (Single, Side by Side, Stacked, Grid, Main and Side), each with a
// small drawing and the current one checked, then Split Right, Split Down
// and Equalize Sizes. A layout that needs more panes is dimmed with why.

import { type ReactNode, useSyncExternalStore } from "react";

import { IconButton } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";
import { Equalize, PaneLayout, SplitDown, SplitPane } from "@/design/icons.tsx";
import { Menu, type MenuEntry, useMenu } from "@/design/Menu.tsx";
import { displayChord } from "@/features/keymap/keymap.ts";
import { useKeymap } from "@/app/use-keymap.ts";
import type { Workbench } from "@/app/workbench.ts";

import {
  LAYOUT_CHOICES,
  MIN_PANES,
  type LayoutChoice,
  layoutChoiceOf,
  layoutReason,
  paneIds,
} from "./layout.ts";
import { splitReason } from "./workspace.ts";

/** Why Equalize Sizes has nothing to do. */
const ONE_PANE = "Only one pane in this tab";

/** Each layout but Main and Side as rows of named cells. */
const DRAWING: Record<Exclude<LayoutChoice, "main">, readonly (readonly string[])[]> = {
  single: [["a"]],
  cols: [["a", "b"]],
  rows: [["a"], ["b"]],
  grid: [
    ["a", "b"],
    ["c", "d"],
  ],
};

/** A 22×16 drawing of a layout, its cells filled; the current one darker. */
function LayoutPreview({ choice, current }: { choice: LayoutChoice; current: boolean }) {
  const cell = cx(
    "min-h-0 min-w-0 flex-1 rounded-[2px]",
    current ? "bg-foreground/60" : "bg-foreground/25",
  );
  if (choice === "main") {
    return (
      <span aria-hidden data-layout-preview={choice} className="flex h-4 w-[22px] shrink-0 gap-0.5">
        <i className={cx(cell, "flex-[3]")} />
        <span className="flex min-w-0 flex-[2] flex-col gap-0.5">
          <i className={cell} />
          <i className={cell} />
        </span>
      </span>
    );
  }
  return (
    <span
      aria-hidden
      data-layout-preview={choice}
      className="flex h-4 w-[22px] shrink-0 flex-col gap-0.5"
    >
      {DRAWING[choice].map((row) => (
        <span key={row.join("")} className="flex min-h-0 flex-1 gap-0.5">
          {row.map((name) => (
            <i key={name} className={cell} />
          ))}
        </span>
      ))}
    </span>
  );
}

/** The menu's entries for the active tab. Pure but for reading the shell. */
function layoutEntries(shell: Workbench, maximized: boolean): MenuEntry[] {
  const { workspace } = shell;
  const tab = workspace.activeTab;
  const count = tab ? paneIds(tab.root).length : 0;
  const current = tab ? layoutChoiceOf(tab.root, maximized) : undefined;
  // A tab that cannot split (a web preview) has no layouts either.
  const cannot = tab ? splitReason(tab, workspace.focusedSpec()) : "No tab is open";
  const layouts: MenuEntry[] = LAYOUT_CHOICES.map(({ id, label }) => {
    const reason = layoutReason(id, count);
    const checked = current === id;
    const icon = <LayoutPreview choice={id} current={checked} />;
    if (cannot) return { label, icon, checked, reason: cannot };
    return reason
      ? {
          label,
          icon,
          checked,
          reason,
          shortReason: String(MIN_PANES[id]) + "+ panes",
        }
      : { label, icon, checked, run: () => shell.tabs.setLayout(id) };
  });
  const command = (
    id: "pane.splitRight" | "pane.splitDown",
    label: string,
    icon: ReactNode,
  ): MenuEntry => {
    const reason = shell.commands.unavailableReason(id);
    return reason ? { label, icon, reason } : { label, icon, run: () => shell.commands.run(id) };
  };
  return [
    ...layouts,
    "sep",
    command("pane.splitRight", "Split Right", <SplitPane />),
    command("pane.splitDown", "Split Down", <SplitDown />),
    count > 1
      ? { label: "Equalize Sizes", icon: <Equalize />, run: () => shell.tabs.equalize() }
      : { label: "Equalize Sizes", icon: <Equalize />, reason: ONE_PANE, shortReason: "2+ panes" },
  ];
}

/** The Pane layout button and its menu, at the right of the tab strip. */
export function LayoutMenu({ shell }: { shell: Workbench }) {
  const menu = useMenu();
  const keymap = useKeymap(shell);
  const maximized = useSyncExternalStore(shell.subscribe, () => shell.getState().maximized);
  // Re-read while open: a pane can open or close under the menu.
  useSyncExternalStore(shell.workspace.subscribe, () => shell.workspace.getSnapshot());
  const tab = shell.workspace.activeTab;
  // Only terminal and agent tabs have panes to lay out.
  const off = tab ? splitReason(tab, shell.workspace.focusedSpec()) : "No tab is open";
  const chord = keymap.chords("pane.nextLayout")[0];
  return (
    <>
      <IconButton
        size="sm"
        label="Pane layout"
        icon={<PaneLayout />}
        {...(chord ? { kbd: `${displayChord(chord, shell.platform)} for the next layout` } : {})}
        {...(off ? { disabled: true, reason: off } : {})}
        aria-controls={menu.at ? "pane-layout-menu" : undefined}
        {...menu.buttonProps}
      />
      {menu.at && !off && (
        <Menu
          // The menu hangs from the button's right edge, as the reference's does.
          x={menu.at.opener.getBoundingClientRect().right}
          align="end"
          y={menu.at.opener.getBoundingClientRect().bottom + 4}
          id="pane-layout-menu"
          label="Pane layout"
          items={layoutEntries(shell, tab !== undefined && maximized === tab.id)}
          onClose={menu.close}
          opener={menu.at.opener}
        />
      )}
    </>
  );
}
