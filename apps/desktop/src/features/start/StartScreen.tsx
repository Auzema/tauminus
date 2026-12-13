// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useEffect, useId, useSyncExternalStore } from "react";

import { useFrame } from "@/app/Frame.tsx";
import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import { layerOpen } from "@/design/focus.ts";
import { FolderOpen, History, Server, TerminalMark } from "@/design/icons.tsx";

import { recentRows } from "./recent.ts";
import { restoreNote, restoreUnavailable } from "./start-store.ts";

/**
 * Start: four ways into work, and the projects used last (spec 3). It shows
 * in place of the sidebar and the work area; the tabs stay open behind it.
 * It counts nothing: no statistics, only the four rows and the recents.
 */
export function StartScreen({ shell }: { shell: Workbench }) {
  const embedded = useFrame().phone;
  const Region = embedded ? "div" : "main";
  const { restore, recents } = useSyncExternalStore(shell.start.subscribe, shell.start.getSnapshot);
  const projects = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const rows =
    recents.kind === "ready" ? recentRows(recents.ids, projects.projects, hosts.view.hosts) : [];
  const unavailable = restoreUnavailable(restore);
  const note = restoreNote(restore);
  // A recent project is named from the project and host lists: one that
  // failed leaves rows out, which is not the same as having none.
  const listProblem =
    projects.status === "failed"
      ? `the projects could not be read: ${projects.error ?? "unknown error"}`
      : hosts.status === "failed"
        ? `the saved hosts could not be read: ${hosts.error ?? "unknown error"}`
        : undefined;
  const listsLoading = projects.status === "loading" || hosts.status === "loading";
  // Escape puts Start away, unless a dialog, menu or the palette over it takes the key.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      if (shell.getState().paletteOpen || layerOpen()) return;
      event.preventDefault();
      shell.savedWorkspaces.closeStart();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [shell]);
  const run = (id: string) => {
    void shell.commands.run(id);
  };
  return (
    <Region
      aria-label={embedded ? undefined : "Start"}
      className="flex min-h-0 flex-1 justify-center overflow-auto bg-background px-3 pt-14 pb-3"
    >
      <div className="w-full max-w-[640px]">
        <h2 className="mb-0.5 text-[14px] font-semibold">Start</h2>
        <p className="mb-3 text-[12px] text-muted">
          Pick up where you left off, or open something new.
        </p>
        <Way
          icon={<TerminalMark />}
          title="Open local terminal"
          text="A shell on This computer in your home folder. No account or SSH needed."
          action={
            <Button
              className={START_ACTION}
              // The first way in takes the keyboard when Start opens.
              // oxlint-disable-next-line jsx-a11y/no-autofocus -- Start is opened on purpose and replaces the work area
              autoFocus
              onClick={() => {
                shell.savedWorkspaces.closeStart(false);
                shell.tabs.openHomeTerminal();
              }}
            >
              Open terminal
            </Button>
          }
        />
        <Way
          icon={<Server />}
          title="Connect host"
          text="Add an SSH host to connect to. Or import hosts from ~/.ssh/config."
          action={
            <Button
              className={START_ACTION}
              onClick={() => {
                shell.savedWorkspaces.closeStart(false);
                run("hosts.add");
              }}
            >
              Add host…
            </Button>
          }
        />
        <Way
          icon={<FolderOpen />}
          title="Open project"
          text="Recent projects across hosts."
          action={
            <Button className={START_ACTION} onClick={() => run("palette.projects")}>
              Browse…
            </Button>
          }
        >
          {recents.kind === "failed" ? (
            <p className="mt-1 text-[12px] text-muted">
              Recent projects could not be read: {recents.message}
            </p>
          ) : rows.length > 0 ? (
            <ul aria-label="Recent projects" className="mt-1">
              {rows.map(({ project, where }) => (
                <li key={project.id}>
                  <button
                    type="button"
                    className="flex w-full items-baseline gap-1.5 rounded-sm px-1 py-1 text-left text-[12px] hover:bg-hover focus-visible:bg-hover"
                    onClick={() => {
                      shell.savedWorkspaces.closeStart(false);
                      shell.tabs.selectProject(project);
                      focusWork(shell);
                    }}
                  >
                    <span className="truncate">{project.name}</span>
                    <span className="truncate text-[11px] text-muted">
                      {project.path} on {where}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          ) : null}
          {recents.kind === "ready" &&
            (listProblem ? (
              <p className="mt-1 text-[12px] text-muted">
                Some recent projects may be missing: {listProblem}
              </p>
            ) : rows.length === 0 && !listsLoading ? (
              <p className="mt-1 text-[12px] text-muted">No recent projects yet.</p>
            ) : null)}
        </Way>
        <Way
          icon={<History />}
          title="Restore session"
          text="Reopen the tabs and panes this device kept when the app last closed."
          action={
            <Button
              className={START_ACTION}
              disabled={unavailable !== undefined}
              {...(unavailable ? { reason: unavailable } : {})}
              onClick={() => void shell.savedWorkspaces.restoreSession()}
            >
              Restore
            </Button>
          }
        >
          {note && <output className="mt-1 block text-[12px] text-muted">{note}.</output>}
        </Way>
        <div className="flex flex-wrap items-center gap-2 border-t border-line pt-2 text-[12px] text-muted">
          <span>
            {shell.settings.launchMode === "restore"
              ? "Launch restores the last workspace."
              : "Launch opens a local terminal."}{" "}
            Change it in Settings, Workspace.
          </span>
          <Button
            size="sm"
            variant="ghost"
            className="ml-auto px-1 text-[12px] font-normal text-muted hover:text-foreground"
            onClick={() => shell.savedWorkspaces.closeStart()}
          >
            Close
          </Button>
        </div>
      </div>
    </Region>
  );
}

/**
 * Hands the keyboard to the work area once it is drawn: the active pane, or
 * the first action of a project with no open tab, so focus never falls to
 * the page.
 */
function focusWork(shell: Workbench): void {
  requestAnimationFrame(() => {
    if (shell.activeController()) shell.focusActivePane();
    else document.querySelector<HTMLElement>("[data-project-empty] button")?.focus();
  });
}

/** A Start action, as the reference draws it: a full-height control in regular weight. */
const START_ACTION = "px-2 text-[12px] font-normal";

/** One way in: an icon, what it does, its action, and what it lists. */
function Way({
  icon,
  title,
  text,
  action,
  children,
}: {
  icon: ReactNode;
  title: string;
  text: string;
  action: ReactNode;
  children?: ReactNode;
}) {
  const heading = useId();
  return (
    <section
      aria-labelledby={heading}
      className="grid grid-cols-[20px_1fr_auto] gap-x-2 gap-y-1 border-t border-line py-2"
    >
      <span className="mt-0.5 text-muted [&_svg]:size-4">{icon}</span>
      <div className="min-w-0">
        <h3 id={heading} className="text-[13px] font-semibold">
          {title}
        </h3>
        <p className="mt-0.5 text-[12px] text-muted">{text}</p>
      </div>
      <div className="self-start">{action}</div>
      {children && <div className="col-start-2 col-end-4 min-w-0">{children}</div>}
    </section>
  );
}
