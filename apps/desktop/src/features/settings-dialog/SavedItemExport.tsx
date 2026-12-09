// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Fragment, useEffect, useMemo, useState, type ReactNode } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/index.ts";
import type {
  LoadedWorkspaceView,
  PaneTreeSpec,
  SnippetView,
  WorkspacesClient,
} from "@/ipc/index.ts";
import { snippetTitle } from "@/features/snippets/snippets-store.ts";
import { downloadJson } from "./download-json.ts";

type Named = { id: string; name: string };

/** Each selection owns its preview and opt-ins, including when choosing the same item again. */
function ItemPicker<T extends Named>({
  label,
  load,
  title,
  children,
}: {
  label: string;
  load: () => Promise<T[]>;
  title: (item: T) => string;
  children: (item: T) => ReactNode;
}) {
  const [list, setList] = useState<T[]>();
  const [failed, setFailed] = useState(false);
  const [id, setId] = useState("");
  useEffect(() => {
    let live = true;
    load().then(
      (items) => {
        if (live) setList(items);
      },
      () => {
        if (live) setFailed(true);
      },
    );
    return () => {
      live = false;
    };
  }, [load]);
  if (failed)
    return <p role="alert">Could not read the saved list. Reopen the export to try again.</p>;
  if (!list) return <output>Loading saved items…</output>;
  if (!list.length) return <p>No saved items to export.</p>;
  const selected = list.find((item) => item.id === id);
  return (
    <>
      <label>
        {label}
        <select value={id} onChange={(event) => setId(event.currentTarget.value)}>
          <option value="">Choose an item</option>
          {list.map((item) => (
            <option key={item.id} value={item.id}>
              {title(item)}
            </option>
          ))}
        </select>
      </label>
      {selected && <Fragment key={selected.id}>{children(selected)}</Fragment>}
    </>
  );
}

function SnippetExport({ snippet }: { snippet: SnippetView }) {
  const [includeCommand, setIncludeCommand] = useState(false);
  return (
    <>
      <p>
        The file includes the selected name and folder. The saved command and its placeholder
        defaults can contain private text.
      </p>
      <label>
        <input
          type="checkbox"
          checked={includeCommand}
          onChange={(event) => setIncludeCommand(event.currentTarget.checked)}
        />{" "}
        Include command text and defaults
      </label>
      {includeCommand && (
        <pre
          className="max-h-48 max-w-full overflow-auto whitespace-pre-wrap break-all"
          aria-label="Command to export"
        >
          {snippet.body}
        </pre>
      )}
      <Button
        size="sm"
        onClick={() =>
          downloadJson("tauminus-snippet.json", {
            version: 1,
            snippet: {
              name: snippet.name,
              folder: snippet.folder,
              ...(includeCommand && { body: snippet.body }),
            },
          })
        }
      >
        Download snippet
      </Button>
    </>
  );
}

type LayoutNode =
  | { kind: "pane"; launch: string; hostId?: string }
  | {
      kind: "split";
      direction: "row" | "column";
      sizes: (number | null)[];
      children: LayoutNode[];
    };

function exportTree(tree: PaneTreeSpec, includeTargets: boolean): LayoutNode {
  if (tree.kind === "pane") {
    const { launch } = tree;
    return {
      kind: "pane",
      launch: launch.kind,
      ...(includeTargets && launch.hostId && { hostId: launch.hostId }),
    };
  }
  return {
    kind: "split",
    direction: tree.direction,
    sizes: tree.sizes,
    children: tree.children.map((child) => exportTree(child, includeTargets)),
  };
}

function WorkspaceExport({ item, client }: { item: Named; client: WorkspacesClient }) {
  const [loaded, setLoaded] = useState<LoadedWorkspaceView>();
  const [failed, setFailed] = useState(false);
  const [includeTargets, setIncludeTargets] = useState(false);
  useEffect(() => {
    let live = true;
    client.loadNamed(item.id).then(
      (view) => {
        if (live) setLoaded(view);
      },
      () => {
        if (live) setFailed(true);
      },
    );
    return () => {
      live = false;
    };
  }, [client, item.id]);
  if (failed || loaded?.unreadableTabs.length || loaded?.failedTabs.length)
    return (
      <p role="alert">
        Could not read the complete saved layout. Choose the workspace again to retry.
      </p>
    );
  if (!loaded) return <output>Loading workspace…</output>;
  const { workspace } = loaded;
  return (
    <>
      <p>
        The file includes the workspace name, tab and pane types, and split layout. Paths, tab
        titles, session details and conversations are omitted.
      </p>
      <label>
        <input
          type="checkbox"
          checked={includeTargets}
          onChange={(event) => setIncludeTargets(event.currentTarget.checked)}
        />{" "}
        Include saved host and project IDs
      </label>
      <Button
        size="sm"
        onClick={() => {
          const active = workspace.tabs.findIndex((tab) => tab.id === workspace.activeTab);
          downloadJson("tauminus-workspace.json", {
            version: 1,
            workspace: {
              name: item.name,
              activeTabIndex: active < 0 ? null : active,
              tabs: workspace.tabs.map((tab) => {
                const layout = { kind: tab.kind, tree: exportTree(tab.tree, includeTargets) };
                if (includeTargets)
                  Object.assign(layout, { hostId: tab.hostId, projectId: tab.projectId });
                return layout;
              }),
            },
          });
        }}
      >
        Download workspace
      </Button>
    </>
  );
}

export function SavedItemExport({ shell }: { shell: Workbench }) {
  const [category, setCategory] = useState("");
  const snippets = shell.snippets?.client;
  const workspaces = shell.savedWorkspaces.namedWorkspaces;
  const listSnippets = useMemo(() => snippets?.list.bind(snippets), [snippets]);
  const listWorkspaces = useMemo(() => workspaces?.listNamed.bind(workspaces), [workspaces]);
  return (
    <section aria-label="Export saved items" className="grid min-w-0 justify-items-start gap-2">
      <h3>Export saved items</h3>
      <label>
        Export category
        <select value={category} onChange={(event) => setCategory(event.currentTarget.value)}>
          <option value="">Choose a category</option>
          <option value="snippet" disabled={!snippets}>
            Snippet
          </option>
          <option value="workspace" disabled={!workspaces}>
            Named workspace
          </option>
        </select>
      </label>
      {category === "snippet" && listSnippets && (
        <ItemPicker label="Saved snippet" load={listSnippets} title={snippetTitle}>
          {(item) => <SnippetExport snippet={item} />}
        </ItemPicker>
      )}
      {category === "workspace" && workspaces && listWorkspaces && (
        <ItemPicker label="Saved workspace" load={listWorkspaces} title={(item) => item.name}>
          {(item) => <WorkspaceExport item={item} client={workspaces} />}
        </ItemPicker>
      )}
    </section>
  );
}
