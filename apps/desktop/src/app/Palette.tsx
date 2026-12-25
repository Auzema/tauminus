// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable jsx-a11y/prefer-tag-over-role -- The editable combobox needs grouped options with separate targets and shortcuts. */

import {
  type KeyboardEvent,
  useEffect,
  useId,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { flushSync } from "react-dom";

import { TaskWorktreesDialog } from "@/features/hosts/TaskWorktreesDialog.tsx";
import type { AgentRowView } from "@/ipc/agents.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import { Dialog } from "@/design/Dialog.tsx";
import { WindowedRows } from "@/design/WindowedRows.tsx";
import { IconButton } from "@/design/Button.tsx";
import {
  ArrowLeft,
  Close,
  CommandKey,
  Folder,
  Server,
  Settings,
  SplitDown,
  SplitPane,
  TerminalMark,
  Wrench,
} from "@/design/icons.tsx";
import { composing } from "@/design/focus.ts";
import { useOpenRow } from "@/features/agents/AgentsRegion.tsx";
import { displayChord } from "@/features/keymap/keymap.ts";

import { useKeymap } from "./use-keymap.ts";

import { groupCommands } from "./command-match.ts";
import { type Command, runCommand } from "./commands.ts";
import { paletteCommands } from "./palette-commands.ts";
import type { Workbench } from "@/app/workbench.ts";
import type { PaletteScope } from "@/app/window-state.ts";

const noSubscribe = () => () => {};

export function Palette({ shell }: { shell: Workbench }) {
  const { paletteOpen, paletteScope } = useSyncExternalStore(shell.subscribe, shell.getState);
  const [recent, setRecent] = useState<string[]>([]);
  const [taskProject, setTaskProject] = useState<ProjectView>();
  const open = useOpenRow(shell, () => shell.setPaletteOpen(false));
  return (
    <>
      {paletteOpen && (
        <PaletteDialog
          key={paletteScope}
          shell={shell}
          openAgent={open}
          openTaskWorktrees={setTaskProject}
          scope={paletteScope}
          recent={recent}
          noteRecent={(id) =>
            setRecent((previous) => [id, ...previous.filter((item) => item !== id)].slice(0, 5))
          }
        />
      )}
      {taskProject && (
        <TaskWorktreesDialog
          shell={shell}
          project={taskProject}
          onClose={() => setTaskProject(undefined)}
          revealInTree
        />
      )}
    </>
  );
}

function PaletteDialog({
  shell,
  openAgent,
  openTaskWorktrees,
  scope,
  recent,
  noteRecent,
}: {
  shell: Workbench;
  openAgent: (row: AgentRowView) => void;
  openTaskWorktrees: (project: ProjectView) => void;
  scope: PaletteScope;
  recent: readonly string[];
  noteRecent: (id: string) => void;
}) {
  const { tabs, activeTabId } = useSyncExternalStore(
    shell.workspace.subscribe,
    shell.workspace.getSnapshot,
  );
  const { pickedProject } = useSyncExternalStore(shell.subscribe, shell.getState);
  const { view } = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const snippets = useSyncExternalStore(shell.snippets?.subscribe ?? noSubscribe, () =>
    shell.snippets?.getSnapshot(),
  );
  useSyncExternalStore(shell.forwards?.subscribe ?? noSubscribe, () =>
    shell.forwards?.getSnapshot(),
  );

  const projects = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const names = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  // Passed on, not read inside: a pane can be renamed with no tab name changing.
  const agentNames = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getAgentNames);
  const agentList = useSyncExternalStore(shell.agentSessions?.subscribe ?? noSubscribe, () =>
    shell.agentSessions?.getSnapshot(),
  );
  const projectStatus =
    projects.status === "loading"
      ? "Loading projects…"
      : projects.status === "failed"
        ? "Saved projects could not be loaded."
        : undefined;
  const active = tabs.find((tab) => tab.id === activeTabId);
  const place = active && shell.tabs.tabPlace(active);
  const selectedProject = place
    ? projects.projects.find(
        (project) => project.host === place.host && project.id === place.project,
      )
    : projects.projects.find((project) => project.id === pickedProject);
  const scoped = scope === "projects";
  const commands = paletteCommands(
    shell,
    scope,
    tabs,
    view.hosts,
    projects.projects,
    names,
    snippets?.snippets ?? [],
    openAgent,
    agentList,
    { selectedProject, open: openTaskWorktrees },
    agentNames,
  );
  return <PaletteSearch {...{ shell, scoped, recent, noteRecent, commands, projectStatus }} />;
}

function PaletteSearch({
  shell,
  scoped,
  recent,
  noteRecent,
  commands,
  projectStatus,
}: {
  shell: Workbench;
  scoped: boolean;
  recent: readonly string[];
  noteRecent: (id: string) => void;
  commands: readonly Command[];
  projectStatus: string | undefined;
}) {
  const [query, setQuery] = useState("");
  const [selectedId, setSelectedId] = useState<string>();
  const [rejectedId, setRejectedId] = useState<string>();
  const listId = useId();
  const scroller = useRef<HTMLDivElement>(null);
  const selectedRef = useRef<HTMLButtonElement>(null);
  const keymap = useKeymap(shell);
  const reason = rejectedId
    ? commands.find((command) => command.id === rejectedId)?.available?.()
    : undefined;
  if (rejectedId && !reason) setRejectedId(undefined);
  const status = reason ?? projectStatus;
  const ranked = groupCommands(commands, query, scoped ? [] : recent);
  const groups = ranked.map(({ group, rows }, index) => {
    const offset = ranked
      .slice(0, index)
      .reduce((count, section) => count + section.rows.length, 0);
    return {
      group,
      headingId: `${listId}-group-${index}`,
      rows: rows.map((row, i) => ({
        ...row,
        position: offset + i + 1,
        id: `${listId}-${group === "Recent" ? "recent-" : ""}${encodeURIComponent(row.command.id)}`,
      })),
    };
  });
  const rows = groups.flatMap((section) => section.rows);
  const selected = rows.find((row) => row.id === selectedId) ?? rows[0];

  const activeId = selected?.id;
  useEffect(() => {
    if (activeId) selectedRef.current?.scrollIntoView({ block: "nearest" });
  }, [activeId]);

  const close = () => shell.setPaletteOpen(false);
  const run = (command: Command) => {
    const result = runCommand(command, () => {
      // Close the modal and return focus before the command can open another dialog.
      flushSync(() => {
        noteRecent(command.id);
        close();
      });
      shell.focusShownPane();
    });
    if (result.status === "unavailable") setRejectedId(command.id);
  };
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (composing(event.nativeEvent) || event.altKey || event.ctrlKey || event.metaKey) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (!selected) return;
      const offset = event.key === "ArrowDown" ? 1 : -1;
      const index = rows.indexOf(selected);
      setSelectedId(rows[(index + offset + rows.length) % rows.length]?.id);
      setRejectedId(undefined);
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (selected) run(selected.command);
    }
  };

  return (
    <Dialog
      size="palette"
      anchor="top"
      bare
      label={scoped ? "Find a project or tab" : "Command palette"}

      onClose={close}
      footer={
        <div className="w-full text-[12px] text-muted">
          <output className="block">{status}</output>
          {!status && (
            <div aria-hidden="true" className="flex flex-wrap items-center gap-x-4 gap-y-1">
              <span className="flex items-center gap-1">
                <kbd className="tm-keycap">↑</kbd>
                <kbd className="tm-keycap">↓</kbd> move
              </span>
              <span className="flex items-center gap-1">
                <kbd className="tm-keycap">Enter</kbd> run
              </span>
              <span className="flex items-center gap-1">
                <kbd className="tm-keycap">Esc</kbd> close
              </span>
            </div>
          )}
        </div>
      }
    >
      <div className="tm-field-focus flex shrink-0 items-center gap-2 mx-2.5 mt-2.5 rounded-[var(--tm-field-radius)] bg-[var(--tm-elev)] px-3">
        <IconButton className="tm-palette-back" label="Back" icon={<ArrowLeft />} onClick={close} />
        <input
          data-autofocus
          role="combobox"
          aria-label={scoped ? "Find a project or tab" : "Search commands"}
          aria-autocomplete="list"
          aria-expanded="true"
          aria-controls={listId}
          aria-activedescendant={selected?.id}
          placeholder={scoped ? "Find a project or tab…" : "Type a command, host or project…"}
          className="h-[46px] min-w-0 flex-1 bg-transparent text-[15px] font-medium placeholder:text-muted pointer-coarse:text-[length:var(--tm-touch-field-text)]"
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
            setSelectedId(undefined);
            setRejectedId(undefined);
          }}
          onKeyDown={onKeyDown}
        />
        <IconButton className="tm-palette-close" label="Close" icon={<Close />} onClick={close} />
      </div>
      <div
        ref={scroller}
        id={listId}
        role="listbox"
        aria-label={scoped ? "Projects and tabs" : "Commands"}
        className="min-h-0 flex-1 overflow-y-auto px-2.5 pb-2 [scroll-padding-block:6px]"
      >
        {groups.map(({ group, headingId, rows: items }) => (
          <div key={group} role="group" aria-labelledby={headingId}>
            <div id={headingId} className="px-2.5 pt-2.5 pb-1 text-[12px] font-semibold text-muted">
              {group}
            </div>
            <WindowedRows
              rows={items}
              scroller={scroller}
              estimatedRowHeight={34}
              activeIndex={selected ? items.indexOf(selected) : -1}
              renderRow={({ command, id, position, reason: unavailable }) => {
                const chord = keymap.chords(command.id)[0];
                const active = id === selected?.id;
                return (
                  <button
                    type="button"
                    tabIndex={-1}
                    key={id}
                    id={id}
                    ref={active ? selectedRef : undefined}
                    role="option"
                    aria-setsize={rows.length}
                    aria-posinset={position}
                    aria-selected={active}
                    aria-disabled={unavailable !== undefined ? true : undefined}
                    className="flex min-h-[34px] w-full items-center gap-2.5 rounded-[var(--tm-radius-lg)] px-2.5 py-1.5 text-left leading-[18px] text-[13px] font-medium text-foreground aria-disabled:text-muted aria-selected:bg-select aria-selected:font-semibold aria-selected:text-[color:var(--tm-select-text)] [&>svg]:size-[15px] [&>svg]:shrink-0 [&>svg]:text-muted aria-selected:[&>svg]:text-[color:var(--tm-select-text)] pointer-coarse:min-h-[var(--tm-touch-target)]"
                    onMouseDown={(event) => event.preventDefault()}
                    onPointerMove={() => {
                      if (!active) {
                        setSelectedId(id);
                        setRejectedId(undefined);
                      }
                    }}
                    onClick={() => {
                      setSelectedId(id);
                      run(command);
                    }}
                  >
                    <CommandIcon command={command} />
                    <span className="min-w-0 flex-1">
                      <span className="block [overflow-wrap:anywhere]">{command.label}</span>
                      {unavailable && (
                        <span className="block text-[11px] leading-4 text-muted italic [overflow-wrap:anywhere]">
                          {unavailable}
                        </span>
                      )}
                    </span>
                    {command.target && (
                      <span className="max-w-[40%] text-[11px] text-muted [overflow-wrap:anywhere]">
                        {command.target}
                      </span>
                    )}
                    {chord && (
                      <kbd className="tm-keycap">{displayChord(chord, shell.platform)}</kbd>
                    )}
                  </button>
                );
              }}
            />
          </div>
        ))}
      </div>
      {!rows.length && !projectStatus && (
        <output className="block overflow-y-auto px-3 py-6 [overflow-wrap:anywhere] text-center text-[13px] text-muted">
          {query.trim() ? (
            <>
              No {scoped ? "project or tab" : "command or project"} matches “{query.trim()}”.{" "}
              {scoped ? "Try a project or tab name." : "Try a host name, a project, or “terminal”."}
            </>
          ) : (
            "No projects or tabs are open."
          )}
        </output>
      )}
    </Dialog>
  );
}

function CommandIcon({ command }: { command: Command }) {
  const className = "size-4 shrink-0 text-muted";
  if (command.id === "pane.splitRight") return <SplitPane className={className} />;
  if (command.id === "pane.splitDown") return <SplitDown className={className} />;
  if (command.group === "Settings") return <Settings className={className} />;
  if (command.id.startsWith("nav.host.") || command.id === "hosts.add") {
    return <Server className={className} />;
  }
  const Glyph = {
    Navigate: CommandKey,
    "Terminal & agents": TerminalMark,
    "Project & sessions": Folder,
    "Host tools": Wrench,
  }[command.group];
  return <Glyph className={className} />;
}
