// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { useId, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { connectionOf } from "@/features/hosts/host-status.ts";
import type { FilesClient, HostView, EntryView, ChangeSpec } from "@/ipc/index.ts";
import type { LinkView } from "@/ipc/index.ts";
import type { PaneName, PaneModel } from "./SftpPage.tsx";
import { joinPath, modeText, parseMode } from "./files-store.ts";
import { sizeText } from "./transfer-text.ts";

const columns = ["name", "size", "modified", "mode"] as const;
type Column = (typeof columns)[number];
type FileEdit = {
  kind: "mkdir" | "chmod" | "rename" | "delete";
  entry?: EntryView;
  text: string;
};
const labels = { name: "Name", size: "Size", modified: "Modified", mode: "Permissions" };
export function sortEntries(entries: readonly EntryView[], key: Column, asc: boolean) {
  return entries.toSorted(
    (a, b) =>
      Number(b.kind === "dir") - Number(a.kind === "dir") ||
      (asc ? 1 : -1) *
        (key === "name" ? a.name.localeCompare(b.name) : (a[key] ?? -1) - (b[key] ?? -1)) ||
      a.name.localeCompare(b.name),
  );
}
function crumbs(path: string) {
  const root =
    path.match(
      /^(?:\\\\[?.]\\UNC\\[^\\]+\\[^\\]+\\?|\\\\[?.]\\[A-Za-z]:\\|\\\\[^\\]+\\[^\\]+\\?|[A-Za-z]:[\\/]|\/)/,
    )?.[0] ?? "";
  const result = root ? [{ name: root, path: root }] : [];
  let at = root;
  for (const name of path
    .slice(root.length)
    .split(root.includes("\\") ? /\\/ : /\//)
    .filter(Boolean)) {
    at = joinPath(at, name);
    result.push({ name, path: at });
  }
  return result;
}
export function FilePane({
  name,
  model,
  compact,
  choosingFiles,
  client,
  hosts,
  links,
  setHost,
  onCopy,
  onPick,
  failure,
}: {
  name: PaneName;
  model: PaneModel;
  compact: boolean;
  choosingFiles: boolean;
  client: FilesClient;
  hosts: readonly Pick<HostView, "id" | "label" | "protocol">[];
  links: ReadonlyMap<string, LinkView>;
  setHost: (host: string) => void;
  onCopy: (names: readonly string[]) => void;
  onPick: (folder: boolean) => Promise<void>;
  failure: string | undefined;
}) {
  const { side, which, store } = model;
  const [sort, setSort] = useState<{ key: Column; asc: boolean }>({ key: "name", asc: true });
  const rows = useMemo(() => sortEntries(side.entries, sort.key, sort.asc), [side.entries, sort]);
  const [typed, setTyped] = useState<string>();
  const [edit, setEdit] = useState<FileEdit & { directory: string; originalText: string }>();
  const beginEdit = (action: FileEdit) =>
    setEdit({ ...action, directory: side.path, originalText: action.text });
  if (edit && edit.directory !== side.path) setEdit(undefined);
  const anchor = useRef<string | undefined>(undefined);
  const [active, setActive] = useState<string>();
  const grid = useRef<HTMLDivElement>(null);
  const [top, setTop] = useState(0);
  const drag = useRef<string[]>([]);
  const rowHeight = compact ? 44 : 28;
  const select = (index: number, toggle: boolean, range: boolean) => {
    const item = rows[index];
    if (!item) return;
    if (range) {
      const start = Math.max(
        0,
        rows.findIndex((e) => e.name === anchor.current),
      );
      store.setSelection(
        which,
        new Set(rows.slice(Math.min(start, index), Math.max(start, index) + 1).map((e) => e.name)),
      );
    } else {
      store.select(which, item.name, toggle);
      anchor.current = item.name;
    }
    setActive(item.name);
  };
  const go = (path: string) => {
    setTyped(undefined);
    setEdit(undefined);
    setTop(0);
    setActive(undefined);
    anchor.current = undefined;
    if (grid.current) grid.current.scrollTop = 0;
    void (which === "local" ? store.goLocal(path) : store.goRemote(path));
  };
  const key = (e: KeyboardEvent, index: number) => {
    const row = rows[index];
    if (!row) return;
    if (e.key === "ArrowDown" || e.key === "ArrowUp" || e.key === "Home" || e.key === "End") {
      e.preventDefault();
      const next =
        e.key === "Home"
          ? 0
          : e.key === "End"
            ? rows.length - 1
            : Math.max(0, Math.min(rows.length - 1, index + (e.key === "ArrowDown" ? 1 : -1)));
      select(next, false, e.shiftKey);
      const container = grid.current;
      if (container) {
        if (
          next * rowHeight < container.scrollTop ||
          next * rowHeight > container.scrollTop + container.clientHeight - 2 * rowHeight
        )
          container.scrollTop = Math.max(0, next * rowHeight - 2 * rowHeight);
        requestAnimationFrame(() =>
          container.querySelector<HTMLElement>('[data-row="' + next + '"]')?.focus(),
        );
      }
    } else if (e.key === " ") {
      e.preventDefault();
      select(index, true, false);
    } else if (e.key === "Enter" && row.kind === "dir") {
      e.preventDefault();
      go(joinPath(side.path, row.name));
    } else if (e.key === "Backspace" && side.parent) {
      e.preventDefault();
      go(side.parent);
    }
  };
  const submit = async () => {
    if (
      !edit ||
      store.session !== model.location.session ||
      store.getSnapshot().status !== "open" ||
      store.getSnapshot()[which].path !== edit.directory
    )
      return;
    const current = store.currentFolder(which);
    const item = edit.entry;
    let change: ChangeSpec;
    if (edit.kind === "chmod" && item) {
      const mode = parseMode(edit.text);
      if (mode === undefined) {
        store.setPaneError(which, "Enter permissions in octal (0000–7777).");
        return;
      }
      // Another pane can change this file while the form is open. An
      // unchanged field authorizes no write, even if the listing is stale.
      if (item.mode !== null && mode === (item.mode & 0o7777)) {
        setEdit(undefined);
        if (which === "local") await store.goLocal(side.path);
        else await store.goRemote(side.path);
        return;
      }
      change = { kind: "chmod", path: joinPath(side.path, item.name), mode };
    } else if (edit.kind === "delete") {
      if (which !== "remote" || !item) return;
      change = {
        kind: item.kind === "dir" ? "removeDir" : "removeFile",
        path: joinPath(side.path, item.name),
      };
    } else {
      if (!edit.text || edit.text === "." || edit.text === ".." || /[/\\\0]/.test(edit.text)) {
        store.setPaneError(which, "Enter a single file name.");
        return;
      }
      change =
        edit.kind === "rename" && item
          ? {
              kind: "rename",
              from: joinPath(side.path, item.name),
              to: joinPath(side.path, edit.text),
            }
          : { kind: "mkdir", path: joinPath(side.path, edit.text) };
    }
    try {
      if (model.host && model.location.session !== undefined)
        await client.change(model.location.session, change);
      else if (!model.host) await client.localChange(change);
      else return;
      if (current()) {
        setEdit((before) => (before === edit ? undefined : before));
        if (which === "local") void store.goLocal(side.path);
        else void store.goRemote(side.path);
      }
    } catch (error) {
      if (current()) store.setPaneError(which, messageOf(error));
    }
  };
  const editId = useId();
  const editForm = edit ? (
    <form
      id={editId}
      className="sftp-actions"
      aria-label={edit.kind === "chmod" ? "Change permissions" : "File action"}
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      {edit.kind === "delete" ? (
        <p>
          Delete {edit.entry?.kind === "dir" ? "the empty folder" : "the file"}{" "}
          {joinPath(side.path, edit.entry?.name ?? "")} on {model.host}?
        </p>
      ) : (
        <label>
          {edit.kind === "chmod"
            ? "Octal permissions"
            : edit.kind === "mkdir"
              ? "New folder name"
              : "New name"}
          <input value={edit.text} onChange={(e) => setEdit({ ...edit, text: e.target.value })} />
        </label>
      )}
      {!compact && (
        <>
          <button type="submit" className="tm-btn">
            {edit.kind === "delete" ? "Confirm delete" : "Apply"}
          </button>
          <button type="button" className="tm-btn" onClick={() => setEdit(undefined)}>
            Cancel
          </button>
        </>
      )}
    </form>
  ) : null;
  const one = side.selected.size === 1 ? rows.find((r) => side.selected.has(r.name)) : undefined;
  const start = Math.min(rows.length, Math.max(0, Math.floor(top / rowHeight) - 8));
  const end = Math.min(rows.length, start + 48);
  const tabName = rows.slice(start, end).some((r) => r.name === active)
    ? active
    : rows[start]?.name;
  return (
    // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- pane accepts drops and provides equivalent picker buttons.
    <section
      className="sftp-pane"
      data-compact={compact || undefined}
      data-sftp-pane={name}
      aria-label={name}
      onDragOver={(e) => {
        if (e.dataTransfer.types.includes("application/x-tauminus-sftp")) e.preventDefault();
      }}
      onDrop={(e) => {
        const data = e.dataTransfer.getData("application/x-tauminus-sftp");
        if (compact || !data) return;
        e.preventDefault();
        try {
          const moved: unknown = JSON.parse(data);
          if (
            typeof moved === "object" &&
            moved !== null &&
            "name" in moved &&
            "entries" in moved &&
            moved.name !== name &&
            Array.isArray(moved.entries) &&
            moved.entries.every((n) => typeof n === "string")
          )
            onCopy(moved.entries);
        } catch {
          /* unrelated drag */
        }
      }}
    >
      <div className="sftp-bar">
        <label>
          {name}
          <select
            aria-label={name + " host"}
            value={model.host}
            onChange={(e) => {
              setEdit(undefined);
              setTyped(undefined);
              setHost(e.target.value);
            }}
          >
            <option value="">This computer</option>
            {hosts
              .filter((h) => h.protocol !== "telnet")
              .map((h) => (
                <option key={h.id} value={h.id}>
                  {h.label} ({connectionOf(links.get(h.id))?.kind ?? "not connected"})
                </option>
              ))}
          </select>
        </label>
        <span>{model.connection}</span>
      </div>
      {(!model.host || store.session !== undefined) && (
        <>
          <div className="sftp-crumbs" aria-label={name + " breadcrumbs"}>
            {crumbs(side.path).map((c) => (
              <button type="button" key={c.path} onClick={() => go(c.path)}>
                {c.name}
              </button>
            ))}
          </div>
          <form
            className="sftp-bar"
            onSubmit={(e) => {
              e.preventDefault();
              if (typed) go(typed);
            }}
          >
            <button
              type="button"
              className="tm-btn"
              disabled={!side.parent}
              onClick={() => side.parent && go(side.parent)}
            >
              Up
            </button>
            <input
              aria-label={name + " path"}
              value={typed ?? side.path}
              onChange={(e) => setTyped(e.target.value)}
            />
            <button
              type="button"
              className="tm-btn"
              disabled={!side.path}
              onClick={() => go(side.path)}
            >
              Refresh
            </button>
          </form>
        </>
      )}
      {(side.error || failure || model.snapshot.error) && (
        <p role="alert">{side.error || failure || model.snapshot.error}</p>
      )}
      {!model.ready ? (
        <div>
          {model.host && store.session === undefined && (
            <>
              <p>No listing is cached for this host.</p>
              <button className="tm-btn" type="button" onClick={model.connect}>
                Connect to browse
              </button>
            </>
          )}
        </div>
      ) : (
        <>
          <div
            className="sftp-scroll"
            ref={grid}
            onScroll={(e) => setTop(e.currentTarget.scrollTop)}
          >
            <table
              // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-to-interactive-role -- keyboard-selectable tabular grid.
              role="grid"
              aria-label={name + " files"}
              aria-multiselectable="true"
              aria-rowcount={rows.length + 1}
            >
              <thead>
                <tr>
                  {columns.map((k) => (
                    <th
                      key={k}
                      aria-sort={sort.key === k ? (sort.asc ? "ascending" : "descending") : "none"}
                    >
                      <button
                        type="button"
                        onClick={() => setSort({ key: k, asc: sort.key === k ? !sort.asc : true })}
                      >
                        {labels[k]}
                      </button>
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {start > 0 && <tr aria-hidden="true" style={{ height: start * rowHeight }} />}
                {rows.slice(start, end).map((r, i) => (
                  <tr
                    key={r.name}
                    data-row={start + i}
                    aria-rowindex={start + i + 2}
                    aria-selected={side.selected.has(r.name)}
                    tabIndex={tabName === r.name ? 0 : -1}
                    draggable={!compact && (r.kind === "file" || r.kind === "dir")}
                    onDragStart={(e) => {
                      drag.current = side.selected.has(r.name) ? [...side.selected] : [r.name];
                      e.dataTransfer.setData(
                        "application/x-tauminus-sftp",
                        JSON.stringify({ name, entries: drag.current }),
                      );
                    }}
                    onClick={(e) => {
                      if (compact && !choosingFiles && r.kind === "dir")
                        go(joinPath(side.path, r.name));
                      else select(start + i, choosingFiles || e.ctrlKey || e.metaKey, e.shiftKey);
                    }}
                    onDoubleClick={() => r.kind === "dir" && go(joinPath(side.path, r.name))}
                    onKeyDown={(e) => key(e, start + i)}
                  >
                    <td title={r.name}>
                      {r.kind === "dir" ? "▸ " : ""}
                      {r.name}
                    </td>
                    <td>{r.kind === "file" && r.size !== null ? sizeText(r.size) : "—"}</td>
                    <td>
                      {r.modified === null ? "—" : new Date(r.modified * 1000).toLocaleDateString()}
                    </td>
                    <td>{modeText(r.mode) || "—"}</td>
                  </tr>
                ))}
                {end < rows.length && (
                  <tr aria-hidden="true" style={{ height: (rows.length - end) * rowHeight }} />
                )}
              </tbody>
            </table>
            {!rows.length && <p>Empty folder. Drop files here from the other side.</p>}
          </div>
          <div className="sftp-actions">
            <button
              className="tm-btn"
              type="button"
              onClick={() => beginEdit({ kind: "mkdir", text: "" })}
            >
              New folder
            </button>
            {!compact && (
              <>
                <button className="tm-btn" type="button" onClick={() => void onPick(false)}>
                  Pick files
                </button>
                <button className="tm-btn" type="button" onClick={() => void onPick(true)}>
                  Pick folder
                </button>
              </>
            )}
            {one && (
              <details>
                <summary>Row actions</summary>
                <button
                  type="button"
                  disabled={one.mode === null || one.kind === "link"}
                  onClick={() =>
                    beginEdit({
                      kind: "chmod",
                      entry: one,
                      text: ((one.mode ?? 0) & 0o7777).toString(8),
                    })
                  }
                >
                  Permissions
                </button>
                <button
                  type="button"
                  onClick={() => beginEdit({ kind: "rename", entry: one, text: one.name })}
                >
                  Rename
                </button>
                {which === "remote" && (
                  <button
                    type="button"
                    onClick={() => beginEdit({ kind: "delete", entry: one, text: "" })}
                  >
                    Delete
                  </button>
                )}
              </details>
            )}
          </div>
          {compact && edit ? (
            <Dialog
              title={
                edit.kind === "mkdir"
                  ? "New folder"
                  : edit.kind === "rename"
                    ? "Rename"
                    : edit.kind === "chmod"
                      ? "Change permissions"
                      : "Delete"
              }
              destructive={edit.kind === "delete"}
              dirty={edit.text !== edit.originalText}
              onClose={() => setEdit(undefined)}
              footer={
                <>
                  <Button onClick={() => setEdit(undefined)}>Cancel</Button>
                  <Button
                    type="submit"
                    form={editId}
                    variant={edit.kind === "delete" ? "danger" : "primary"}
                  >
                    {edit.kind === "delete" ? "Delete" : "Apply"}
                  </Button>
                </>
              }
            >
              {editForm}
            </Dialog>
          ) : (
            editForm
          )}
        </>
      )}
    </section>
  );
}
