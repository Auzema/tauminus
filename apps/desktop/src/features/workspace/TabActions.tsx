// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useRef, useState } from "react";

import { cx } from "@/design/cx.ts";
import { Close, Info, Maximize, Pencil, Restore, Share } from "@/design/icons.tsx";
import type { MenuEntry } from "@/design/Menu.tsx";
import { type Action, type Keymap, displayChord } from "@/features/keymap/keymap.ts";
import type { Workbench } from "@/app/workbench.ts";

import { paneAgent } from "@/features/agents/pane-agent.ts";
import { cancelAgentAction, cancelReason } from "@/features/agents/cancel-action.tsx";
import { MAX_TAB_NAME_BYTES, type Tab } from "./workspace.ts";

/** Why Share session is unavailable (D23). */
export const NO_RELAY = "Sharing needs a relay, which this build does not have";
const ONE_PANE = "Only one pane in this tab";
const ONE_PANE_CLOSE = "Only one pane; close the tab instead";

const withHint = (hint: string | undefined) => (hint ? { hint } : {});

export function tabCancelReason(
  shell: Workbench,
  tab: Tab,
  agent = paneAgent(shell, tab.focused, "last-known"),
) {
  return agent && !paneAgent(shell, tab.focused)
    ? "The agent's terminal is no longer attached"
    : cancelReason(shell, agent);
}

export function tabActions(
  shell: Workbench,
  keymap: Keymap,
  tab: Tab,
  maximized: boolean,
  onRename: () => void,
  agent = paneAgent(shell, tab.focused, "last-known"),
  unavailable = tabCancelReason(shell, tab, agent),
): MenuEntry[] {
  const currentAgent = () => {
    const current = shell.workspace.getSnapshot().tabs.find((item) => item.id === tab.id);
    return current && paneAgent(shell, current.focused);
  };
  const split = tab.root.kind === "split";
  const uploadTarget = shell.diffNotes
    .targets(tab.project)
    .find((target) => target.paneId === tab.focused);
  const chord = (action: Action) => {
    const first = keymap.chords(action)[0];
    return first ? displayChord(first, shell.platform) : undefined;
  };
  const showFirst = (then: () => void) => () => {
    shell.workspace.activateTab(tab.id);
    then();
  };
  return [
    {
      label: maximized ? "Restore panes" : "Maximise pane",
      icon: maximized ? <Restore /> : <Maximize />,
      ...withHint(chord("pane.maximize")),
      ...(split
        ? { run: showFirst(() => shell.commands.run("pane.maximize")) }
        : { reason: ONE_PANE }),
    },
    {
      label: "Close pane",
      icon: <Close />,
      ...withHint(chord("pane.close")),
      ...(split
        ? { run: showFirst(() => shell.commands.run("pane.close")) }
        : { reason: ONE_PANE_CLOSE }),
    },
    { label: "Share session…", icon: <Share />, reason: NO_RELAY },
    ...(shell.recordings && tab.kind !== "diff" && tab.kind !== "preview"
      ? [
          {
            label: shell.workspace.terminal(tab.focused)?.getRecording()
              ? "Stop recording"
              : "Start recording",
            ...(shell.workspace.terminal(tab.focused)?.getStatus().kind === "running"
              ? { run: () => void shell.terminalTools.toggleRecording(tab.focused) }
              : { reason: "Only a running session can be recorded" }),
          },
        ]
      : []),
    ...(tab.kind !== "diff" && tab.kind !== "preview"
      ? [{ label: "Captured lines", run: showFirst(() => shell.terminalTools.openCaptures()) }]
      : []),
    { label: "Session info", icon: <Info />, run: () => shell.tabs.showSessionInfo(tab.id) },
    ...(uploadTarget
      ? [
          {
            label: "Upload file for agent",
            ...(shell.files?.uploadForAgent
              ? { run: () => shell.agentContext.showAgentUpload(tab.project, uploadTarget) }
              : { reason: "The native file picker is unavailable" }),
          },
        ]
      : []),
    ...(agent || shell.workspace.terminal(tab.focused)?.spec.kind === "plain-agent"
      ? [
          cancelAgentAction(
            shell,
            agent,
            "Cancel agent task",
            shell.tabNames.nameOf(tab.id) || "agent",
            unavailable,
            currentAgent,
          ),
        ]
      : []),
    { label: "Rename tab", icon: <Pencil />, hint: "F2", run: onRename },
    "sep",
    {
      // It asks first when that ends what runs in the tab.
      label: "Close tab…",
      icon: <Close />,
      ...withHint(chord("tab.close")),
      run: () => shell.tabs.requestCloseTab(tab.id),
    },
  ];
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
