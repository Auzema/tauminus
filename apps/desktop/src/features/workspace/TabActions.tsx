// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactElement, useRef, useState } from "react";

import { Button } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";
import { Dialog } from "@/design/Dialog.tsx";
import {
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  CapturesMark,
  Close,
  CloseAll,
  CloseLeft,
  CloseOthers,
  CloseRight,
  Copy,
  Info,
  Maximize,
  Pencil,
  RecordMark,
  Restore,
  Share,
  SplitDown,
  SplitPane,
  Upload,
} from "@/design/icons.tsx";
import type { MenuEntry } from "@/design/Menu.tsx";
import { type Action, type Keymap, displayChord } from "@/features/keymap/keymap.ts";
import type { Workbench } from "@/app/workbench.ts";

import { isRelocatedAgentPane, paneAgent } from "@/features/agents/pane-agent.ts";
import { cancelAgentAction, cancelReason } from "@/features/agents/cancel-action.tsx";
import {
  HOME_PROJECT,
  MAX_TAB_NAME_BYTES,
  mergeReason,
  splitReason,
  type Tab,
} from "./workspace.ts";

/** Why Share session is unavailable (D23). */
export const NO_RELAY = "Sharing needs a relay, which this build does not have";
const ONE_PANE = "Only one pane in this tab";
const ONE_PANE_CLOSE = "Only one pane; close the tab instead";

const withHint = (hint: string | undefined) => (hint ? { hint } : {});
const unpinned = (list: readonly Tab[]) => list.filter((t) => !t.pinned).map((t) => t.id);

export function tabCancelReason(
  shell: Workbench,
  tab: Tab,
  agent = paneAgent(shell, tab.focused, "last-known"),
) {
  return agent && !paneAgent(shell, tab.focused)
    ? "The agent's terminal is no longer attached"
    : cancelReason(shell, agent);
}

/** What the menu needs beyond the tab: the Copy Path/Reference level and Rename Pane…. */
interface TabMenuExtras {
  /** The menu shows the Copy Path/Reference items instead of its own. */
  copyOpen?: boolean;
  /** Opens or leaves the Copy Path/Reference level. */
  onCopy?: (open: boolean) => void;
  /** Opens Rename Pane… for the tab's focused pane. */
  onRenamePane?: () => void;
}

/** "user@host:path" for a pane on a saved SSH host; the path alone on This computer. */
function hostPathRef(shell: Workbench, hostId: string | null, path: string): string {
  if (hostId === null) return path;
  const host = shell.hosts.getSnapshot().view.hosts.find((h) => h.id === hostId);
  if (!host) return path;
  const user = host.target?.destination.user;
  return `${user ? `${user}@` : ""}${host.address || host.label}:${path}`;
}

/** The Copy Path/Reference level of the menu: Back, then what can be copied. */
function copyEntries(shell: Workbench, tab: Tab, onBack: () => void): MenuEntry[] {
  const terminal = shell.workspace.terminal(tab.focused);
  const project = shell.projects.getSnapshot().projects.find((p) => p.id === tab.project);
  const cwd = terminal?.folder ?? tab.folder ?? project?.path ?? "";
  const ref = hostPathRef(shell, tab.host, cwd);
  const spec = terminal?.spec;
  const session = spec?.kind === "runtime" ? spec.label : undefined;
  const name = shell.tabNames.nameOf(tab.id) || "Terminal";
  const copy = (text: string) => () => shell.terminalTools.copyText(text);
  const item = (label: string, value: string): MenuEntry => ({
    label,
    icon: <Copy />,
    hint: value,
    ...(value ? { run: copy(value) } : { reason: "Not known yet" }),
  });
  return [
    { label: "Back", icon: <ArrowLeft />, expanded: true, run: onBack },
    "sep",
    item("Copy working directory", cwd),
    item("Copy host and path", ref),
    session
      ? item("Copy session name", session)
      : { label: "Copy session name", icon: <Copy />, reason: "Not a tmux or Herdr session" },
    item("Copy tab name", name),
  ];
}

export function tabActions(
  shell: Workbench,
  keymap: Keymap,
  tab: Tab,
  maximized: boolean,
  onRename: () => void,
  agent = paneAgent(shell, tab.focused, "last-known"),
  unavailable = tabCancelReason(shell, tab, agent),
  extras: TabMenuExtras = {},
): MenuEntry[] {
  if (extras.copyOpen && extras.onCopy) {
    const back = extras.onCopy;
    return copyEntries(shell, tab, () => back(false));
  }
  const currentAgent = () => {
    const current = shell.workspace.getSnapshot().tabs.find((item) => item.id === tab.id);
    return current && paneAgent(shell, current.focused);
  };
  const split = tab.root.kind === "split";
  const uploadProject = isRelocatedAgentPane(
    shell.workspace.terminal(tab.focused),
    agent,
    tab.project,
  )
    ? (agent.projectId ?? HOME_PROJECT)
    : tab.project;
  const session = tab.kind !== "preview" && !tab.diff;
  const uploadTarget = shell.diffNotes
    .targets(uploadProject)
    .find((target) => target.paneId === tab.focused);
  const chord = (action: Action) => {
    const first = keymap.chords(action)[0];
    return first ? displayChord(first, shell.platform) : undefined;
  };
  const showFirst = (then: () => void) => () => {
    shell.workspace.activateTab(tab.id);
    then();
  };
  // The strip this tab sits in: the tabs of its host and project, in order.
  const group = shell.workspace.groupKey(tab);
  const strip = shell.workspace
    .getSnapshot()
    .tabs.filter((t) => shell.workspace.groupKey(t) === group);
  const at = strip.findIndex((t) => t.id === tab.id);
  // Bulk closes leave pinned tabs; their reason says when only pinned ones are left.
  const bulk = (
    label: string,
    icon: ReactElement,
    list: readonly Tab[],
    none: string,
    onlyPinned: string,
  ): MenuEntry => {
    const ids = unpinned(list);
    return ids.length
      ? { label, icon, run: () => shell.tabs.requestCloseTabs(ids) }
      : { label, icon, reason: list.length ? onlyPinned : none };
  };
  const others = strip.filter((t) => t.id !== tab.id);
  const left = strip.slice(0, Math.max(0, at));
  const right = strip.slice(at + 1);
  // A split acts on the active tab, so this tab is shown first; its reason is read for this tab.
  const splitEntry = (id: "pane.splitRight" | "pane.splitDown") => {
    const why = splitReason(tab, shell.workspace.specOf(tab.focused));
    if (why) return { reason: why };
    return {
      run: showFirst(() => {
        const result = shell.commands.run(id);
        if (result.status === "unavailable") shell.toast(result.reason);
      }),
    };
  };
  // Split and Move: this tab's panes join the active tab of its strip.
  const active = shell.workspace.activeTab;
  const target = active && shell.workspace.groupKey(active) === group ? active : undefined;
  const moveEntry = (label: string, icon: ReactElement, direction: "row" | "column") => {
    const why = mergeReason(tab, target, (t) => shell.workspace.specOf(t.focused));
    return why || !target
      ? { label, icon, reason: why ?? "No active tab in this project" }
      : {
          label,
          icon,
          run: () => {
            const done = shell.workspace.mergeTab(tab.id, target.id, direction);
            if (!done.ok) shell.toast(done.reason);
            else
              shell.toast(
                `Moved ${shell.tabNames.nameOf(tab.id) || "Terminal"} into ${shell.tabNames.nameOf(target.id) || "Terminal"}`,
              );
          },
        };
  };
  const recording = shell.workspace.terminal(tab.focused)?.getRecording();
  return [
    ...(session
      ? ([
          {
            label: maximized ? "Restore Panes" : "Maximize Pane",
            icon: maximized ? <Restore /> : <Maximize />,
            ...withHint(chord("pane.maximize")),
            ...(split
              ? { run: showFirst(() => shell.commands.run("pane.maximize")) }
              : { reason: ONE_PANE }),
          },
          {
            label: "Close Pane",
            icon: <Close />,
            ...withHint(chord("pane.close")),
            ...(split
              ? { run: showFirst(() => shell.commands.run("pane.close")) }
              : { reason: ONE_PANE_CLOSE }),
          },
          {
            label: "Share Session Preview…",
            icon: <Share />,
            run: showFirst(() => shell.tabs.showShare(tab.id)),
          },
          { label: "Session Info", icon: <Info />, run: () => shell.tabs.showSessionInfo(tab.id) },
          ...(agent || shell.workspace.terminal(tab.focused)?.spec.kind === "plain-agent"
            ? [
                cancelAgentAction(
                  shell,
                  agent,
                  "Cancel Agent Task",
                  shell.tabNames.nameOf(tab.id) || "agent",
                  unavailable,
                  currentAgent,
                ),
              ]
            : []),
          // Kept from before the reference: recording, captured lines and uploads.
          ...(shell.recordings
            ? [
                {
                  label: recording ? "Stop Recording" : "Start Recording",
                  icon: <RecordMark />,
                  ...(shell.workspace.terminal(tab.focused)?.getStatus().kind === "running"
                    ? { run: () => void shell.terminalTools.toggleRecording(tab.focused) }
                    : { reason: "Only a running session can be recorded" }),
                },
              ]
            : []),
          {
            label: "Captured Lines",
            icon: <CapturesMark />,
            run: showFirst(() => shell.terminalTools.openCaptures()),
          },
          ...(uploadTarget
            ? [
                {
                  label: "Upload File for Agent",
                  icon: <Upload />,
                  ...(shell.files?.uploadForAgent
                    ? { run: () => shell.agentContext.showAgentUpload(uploadProject, uploadTarget) }
                    : { reason: "The native file picker is unavailable" }),
                },
              ]
            : []),
          "sep",
        ] satisfies MenuEntry[])
      : []),
    {
      // It asks first when that ends what runs in the tab.
      label: "Close",
      icon: <Close />,
      ...withHint(chord("tab.close")),
      run: () => shell.tabs.requestCloseTab(tab.id),
    },
    bulk("Close Other Tabs", <CloseOthers />, others, "No other tabs", "No other unpinned tabs"),
    bulk("Close All Tabs", <CloseAll />, strip, "No tabs", "All tabs are pinned"),
    bulk(
      "Close Tabs to the Left",
      <CloseLeft />,
      left,
      "No tabs to the left",
      "Only pinned tabs to the left",
    ),
    bulk(
      "Close Tabs to the Right",
      <CloseRight />,
      right,
      "No tabs to the right",
      "Only pinned tabs to the right",
    ),
    ...(extras.onCopy
      ? ([
          "sep",
          {
            label: "Copy Path/Reference…",
            icon: <Copy />,
            expanded: false,
            run: () => extras.onCopy?.(true),
          },
        ] satisfies MenuEntry[])
      : []),
    "sep",
    {
      label: "Split Right",
      icon: <SplitPane />,
      ...withHint(chord("pane.splitRight")),
      ...splitEntry("pane.splitRight"),
    },
    moveEntry("Split and Move Right", <ArrowRight />, "row"),
    {
      label: "Split Down",
      icon: <SplitDown />,
      ...withHint(chord("pane.splitDown")),
      ...splitEntry("pane.splitDown"),
    },
    moveEntry("Split and Move Down", <ArrowDown />, "column"),
    "sep",
    {
      label: tab.pinned ? "Unpin Tab" : "Pin Tab",
      run: () => shell.workspace.togglePin(tab.id),
    },
    "sep",
    { label: "Rename Tab…", icon: <Pencil />, hint: "F2", run: onRename },
    ...(extras.onRenamePane
      ? [
          session
            ? { label: "Rename Pane…", icon: <Pencil />, run: extras.onRenamePane }
            : {
                label: "Rename Pane…",
                icon: <Pencil />,
                reason: "Only terminal and agent tabs have panes",
              },
        ]
      : []),
  ];
}

/**
 * Rename Pane…: one field, trimmed and capped; Enter saves, Escape cancels.
 * A blank name gives the pane back its terminal's title.
 */
export function PaneRenameDialog({
  initial,
  where,
  onSave,
  onClose,
}: {
  initial: string;
  where: string;
  onSave: (name: string) => void;
  onClose: () => void;
}) {
  // The shell may change its title while the dialog is open. Editing and
  // returning to the opening title must leave the pane following the shell.
  const [opened] = useState(initial);
  const [value, setValue] = useState(initial);
  const save = () => {
    if (value.trim() !== opened.trim()) onSave(value);
    onClose();
  };
  return (
    <Dialog
      size="sm"
      title="Rename pane"
      description={where}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" onClick={save}>
            Rename
          </Button>
        </>
      }
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          save();
        }}
      >
        <label className="flex flex-col gap-1">
          Pane name
          <input
            // oxlint-disable-next-line jsx-a11y/no-autofocus -- the dialog opens to type a name
            autoFocus
            className="tm-input"
            value={value}
            maxLength={MAX_TAB_NAME_BYTES}
            spellCheck={false}
            onFocus={(event) => event.currentTarget.select()}
            onChange={(event) => setValue(event.target.value)}
          />
        </label>
      </form>
    </Dialog>
  );
}

/**
 * The tab's name as a field: Enter or leaving keeps it, Escape drops it.
 * `onDone` also says whether the name is the one the field opened with.
 */
export function TabRenameField({
  initial,
  className,
  onDone,
}: {
  initial: string;
  className: string;
  onDone: (name: string | undefined, unchanged: boolean) => void;
}) {
  const done = useRef(false);
  // The name as it opened: a later title does not count as typed.
  const [opened] = useState(initial);
  const finish = (name: string | undefined) => {
    if (done.current) return;
    done.current = true;
    onDone(name, name !== undefined && name.trim() === opened.trim());
  };
  return (
    <input
      // oxlint-disable-next-line jsx-a11y/no-autofocus -- the field opens on the user's request
      autoFocus
      aria-label="Tab name"
      defaultValue={opened}
      maxLength={MAX_TAB_NAME_BYTES}
      className={cx(
        "h-6 min-w-0 rounded border border-focus-border bg-surface-1 px-1.5 text-[13px] text-foreground outline-none",
        className,
      )}
      onClick={(event) => event.stopPropagation()}
      onFocus={(event) => event.currentTarget.select()}
      onKeyDown={(event) => {
        event.stopPropagation();
        if (event.nativeEvent.isComposing) return;
        if (event.key === "Enter") {
          event.preventDefault();
          finish(event.currentTarget.value);
        } else if (event.key === "Escape") {
          event.preventDefault();
          finish(undefined);
        }
      }}
      onBlur={(event) => finish(event.currentTarget.value)}
    />
  );
}
