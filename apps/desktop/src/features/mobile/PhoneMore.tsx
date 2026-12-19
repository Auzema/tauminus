// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useUiText } from "@/design/language.ts";
import { type ReactNode, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { PhoneFrame, type PhoneTab } from "@/app/PhoneFrame.tsx";
import { FrameContext } from "@/app/Frame.tsx";
import {
  ChevronRight,
  Download,
  Folder,
  Layers,
  SerialMark,
  Server,
  Settings,
  Share,
  StartScreen,
  WebPage,
} from "@/design/icons.tsx";
import type { EditorStore } from "@/features/editor/editor-store.ts";
import { EditorPane, editorFileName } from "@/features/editor/EditorPane.tsx";
import { Inspector, type InspectorPanel } from "@/features/inspector/Inspector.tsx";
import type { InspectorStore } from "@/features/inspector/inspector-store.ts";
import { WebPreview } from "@/features/preview/WebPreview.tsx";
import { NO_RELAY } from "@/features/workspace/TabActions.tsx";
import type { ProjectView } from "@/ipc/projects.ts";
import { PhoneHeader } from "./PhoneHeader.tsx";
import { PhoneTransfers } from "./PhoneTransfers.tsx";
import "./phone-more.css";

export interface PhoneMoreContext {
  project: ProjectView | undefined;
  store: InspectorStore | undefined;
  editor: EditorStore | undefined;
}
const projectRows = [
  ["Files", Folder, "files"],
  ["Changes", Layers, "changes"],
  ["Ports", SerialMark, "ports"],
  ["Transfers", Download],
  ["Preview", WebPage],
] as const;
const appRows = [
  ["Host tools", Server, "host-tools"],
  ["Settings", Settings, "settings"],
  ["Session sharing", Share],
  ["Start", StartScreen, "start"],
] as const;
type Row = (typeof projectRows | typeof appRows)[number][0];
type Screen = (typeof projectRows)[number][0];
const panels = { Files: "files", Changes: "changes", Ports: "ports" } as const satisfies Record<
  "Files" | "Changes" | "Ports",
  InspectorPanel
>;
const idle = () => () => {};

function Rows({
  name,
  rows,
  open,
}: {
  name: string;
  rows: typeof projectRows | typeof appRows;
  open: (row: Row) => void;
}) {
  const t = useUiText();
  return (
    <section className="phone-more-group" aria-label={name}>
      <h2>{name}</h2>
      <ul>
        {rows.map(([label, Icon, tone]) => (
          <li key={label}>
            <button
              type="button"
              id={label === "Start" ? "phone-more-start" : undefined}
              aria-disabled={label === "Session sharing" || undefined}
              aria-describedby={label === "Session sharing" ? "phone-sharing-reason" : undefined}
              data-screen={label}
              onClick={() => open(label)}
            >
              <span
                className="phone-more-icon"
                style={
                  tone
                    ? { backgroundColor: `var(--tm-more-${tone})`, color: "var(--tm-on-primary)" }
                    : undefined
                }
              >
                <Icon />
              </span>
              <span>{t(label)}</span>
              {label !== "Session sharing" && <ChevronRight />}
            </button>
            {label === "Session sharing" && <p id="phone-sharing-reason">{NO_RELAY}</p>}
          </li>
        ))}
      </ul>
    </section>
  );
}

export function PhoneMore({
  shell,
  project,
  store,
  editor,
  onTerminal,
  banner,
  status,
  needsInput,
  onNavigate,
}: PhoneMoreContext & {
  shell: Workbench;
  onTerminal: () => void;
  banner: ReactNode;
  status: ReactNode;
  needsInput: number | undefined;
  onNavigate: (tab: PhoneTab) => void;
}) {
  const [screen, setScreen] = useState<Screen>();
  const [openingFile, setOpeningFile] = useState<string>();
  const { view } = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const { pickedHost } = useSyncExternalStore(shell.subscribe, shell.getState);
  const { tabs } = useSyncExternalStore(shell.workspace.subscribe, shell.workspace.getSnapshot);
  const doc = useSyncExternalStore(
    editor?.subscribe ?? idle,
    () => project && editor?.getSnapshot().docs.get(project.id),
  );
  const selectedHost = project ? project.host : pickedHost?.id;
  const host =
    view.hosts.find((item) => item.id === selectedHost)?.label ??
    (selectedHost ? "Saved host" : "This computer");
  const editing = !!doc && screen === "Files" && openingFile === project?.id;
  const heading = useRef<HTMLDivElement>(null);
  const previous = useRef<Screen | undefined>(undefined);
  const list = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (screen && !editing) heading.current?.querySelector<HTMLElement>("h1")?.focus();
    else if (!screen && previous.current) {
      const button = Array.from(list.current?.querySelectorAll("button") ?? []).find(
        (item) => item.dataset["screen"] === previous.current,
      );
      button?.focus();
    }
    previous.current = screen;
  }, [screen, editing]);
  const open = (row: Row) => {
    if (row === "Session sharing") return;
    if (row === "Host tools") return shell.hostActions.openHostTools(selectedHost ?? null);
    if (row === "Settings") {
      shell.commands.run("app.settings");
      return;
    }
    if (row === "Start") {
      shell.commands.run("app.startScreen");
      return;
    }
    if (row === "Preview" && project) shell.tabs.openPreview(project);
    setOpeningFile(row === "Files" ? doc?.projectId : undefined);
    setScreen(row);
  };
  const frame = { active: "More" as const, status, needsInput, onNavigate };
  if (!screen)
    return (
      <PhoneFrame {...frame} header={<PhoneHeader screen="More" />}>
        {banner}
        <div className="phone-more" ref={list}>
          <Rows
            name={`${project?.name ?? "No project"} on ${host}`}
            rows={projectRows}
            open={open}
          />
          <Rows name="App" rows={appRows} open={open} />
          <p className="phone-more-foot">
            The phone resumes sessions that run on your computer or your hosts. It has no shell of
            its own.
          </p>
        </div>
      </PhoneFrame>
    );
  const back = () => {
    if (editing && project && editor) {
      void editor.close(project.id).then((closed) => {
        if (closed) setOpeningFile(undefined);
      });
    } else {
      setOpeningFile(undefined);
      setScreen(undefined);
    }
  };
  const previewTab = tabs.find(
    (tab) => tab.kind === "preview" && tab.project === project?.id && tab.host === project.host,
  );
  return (
    <PhoneFrame
      {...frame}
      screen={screen}
      header={
        <div ref={heading}>
          <PhoneHeader
            screen={screen}
            onBack={back}
            {...(editing ? { title: editorFileName(doc.path), backLabel: "Files" } : {})}
          />
        </div>
      }
    >
      <div className="phone-more-screen">
        {banner}
        {screen === "Transfers" ? (
          <PhoneTransfers shell={shell} host={selectedHost ?? ""} />
        ) : screen === "Preview" ? (
          previewTab ? (
            <WebPreview shell={shell} tab={previewTab} visible />
          ) : (
            <p>Select a project to open its web preview.</p>
          )
        ) : (
          <>
            <div className="phone-inspector" hidden={editing}>
              {store ? (
                <FrameContext
                  value={{
                    mode: "narrow",
                    phone: true,
                    inspectorVisible: !editing,
                    dismiss: onTerminal,
                  }}
                >
                  <Inspector
                    store={store}
                    shell={shell}
                    project={project}
                    visible={!editing}
                    {...(editor ? { editor } : {})}
                    phone={{
                      panel: panels[screen],
                      showFiles: () => {
                        setOpeningFile(undefined);
                        setScreen("Files");
                      },
                      showDiff: onTerminal,
                    }}
                    onOpenFile={() => {
                      setScreen("Files");
                      setOpeningFile(project?.id);
                    }}
                  />
                </FrameContext>
              ) : (
                <p>Project Inspector unavailable.</p>
              )}
            </div>
            {editing && editor && (
              <EditorPane store={editor} projectId={project?.id} shell={shell} phoneFiles />
            )}
          </>
        )}
      </div>
    </PhoneFrame>
  );
}
