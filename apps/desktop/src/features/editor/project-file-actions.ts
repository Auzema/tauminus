// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import { sharedQueue } from "@/features/files/shared-queue.ts";
import type { InspectorClient } from "@/ipc/inspector.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import type { EditorStore, OpenRequest } from "./editor-store.ts";

/** File actions use the same project, folder and verified connection as the read. */
export function projectFileActions(
  shell: Workbench,
  { project, client, context }: { project: ProjectView; client: InspectorClient; context: string },
) {
  const scope = { host: project.host, root: project.path, context };
  const host = project.host
    ? (shell.hosts.getSnapshot().view.hosts.find((h) => h.id === project.host)?.label ??
      "Saved host")
    : "This computer";
  const download = client.download
    ? async (path: string) => {
        const id = await client.download!(project.id, path, scope);
        if (id != null) {
          shell.toast("Download queued.");
          if (shell.files)
            void sharedQueue(shell.files, (retry) =>
              shell.hostActions.unlockVaultThen(retry),
            ).refreshQueue();
        }
      }
    : undefined;
  const pager = () => client.preparePager?.(project.id, scope);
  return {
    host,
    download,
    viewInTerminal: async (path: string) => {
      const reader = await pager();
      shell.terminalTools.openFileInTerminal(project, path, reader ?? null);
    },
    editorRequest: (editor: EditorStore, path: string): OpenRequest => {
      return {
        projectId: project.id,
        projectName: project.name,
        host,
        hostId: project.host,
        scope,
        files: client,
        path,
        openInTerminal: async () => {
          const generation = editor.getSnapshot().docs.get(project.id)?.generation;
          const pane = shell.workspace.activeTab;
          const reader = await pager();
          const current = editor.getSnapshot().docs.get(project.id);
          if (
            !current ||
            current.generation !== generation ||
            shell.workspace.activeTab?.id !== pane?.id ||
            shell.workspace.activeTab?.focused !== pane?.focused
          )
            return;
          const opened = shell.terminalTools.openFileInTerminal(project, path, reader ?? null);
          if (opened.ok) await editor.close(project.id);
        },
        ...(download ? { download: () => download(path) } : {}),
      };
    },
  };
}
