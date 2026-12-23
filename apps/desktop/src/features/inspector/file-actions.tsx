// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState, type DragEvent } from "react";
import { File, FolderPlus, Paste } from "@/design/icons.tsx";
import type { MenuEntry } from "@/design/Menu.tsx";
import type { ProjectTree } from "./inspector-store.ts";
import { join, parentOf, type Row } from "./tree.ts";

type NameKind = "New file" | "New folder" | "Rename";
type Transfer = { row: Row; kind: "copy" | "rename"; current: () => boolean };
const dragType = "application/x-tauminus-inspector";
const collision = (e: unknown) => e instanceof Error && "code" in e && e.code === "already_exists";
const message = (e: unknown) => (e instanceof Error ? e.message : "File action failed.");

export function useFileActions(tree: ProjectTree, host: string, report: (s: string) => void) {
  const [edit, setEdit] = useState<{
    kind: NameKind;
    folder: string;
    row?: Row;
    current: () => boolean;
  }>();
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (edit) {
      input.current?.focus();
      input.current?.select();
    }
  }, [edit]);
  const [value, setValue] = useState("");
  const [nameError, setNameError] = useState("");
  const [transferError, setTransferError] = useState("");
  const [clipboard, setClipboard] = useState<Transfer>();
  const [transfer, setTransfer] = useState<{
    source: Transfer;
    folder: string;
    conflict: boolean;
    candidate?: { path: string; number: number };
  }>();
  const drag = useRef<{ token: string; source: Transfer } | undefined>(undefined);
  const busy = useRef(false);
  const [pending, setPending] = useState(false);
  const fullPath = (path: string) => {
    const root = tree.project.path;
    const windows = root.includes("\\");
    const separator = windows ? "\\" : "/";
    return (
      root.replace(/[\\/]$/u, "") + separator + (windows ? path.replaceAll("/", separator) : path)
    );
  };
  const scope = { host: tree.project.host, root: tree.project.path, context: tree.context };
  const unresolved = Boolean((edit && nameError) || (transfer && transferError));
  const name = (kind: NameKind, folder: string, row?: Row) => {
    if (busy.current || unresolved) return;
    setTransfer(undefined);
    setEdit({ kind, folder, ...(row ? { row } : {}), current: tree.captureIntent() });
    setValue(row?.entry.rawName ?? "");
    setNameError("");
  };
  const entries = (folder: string) => tree.getSnapshot().folders.get(folder)?.entries ?? [];
  const commit = async () => {
    if (!edit?.current() || busy.current) return;
    if (!value.trim()) return setNameError("A name is required.");
    if (
      value === "." ||
      value === ".." ||
      /[\\/<>:"|?*\p{Cc}\u2028\u2029\u202a-\u202e\u2066-\u2069]/u.test(value)
    )
      return setNameError("The name contains forbidden characters.");
    if (value === edit.row?.entry.rawName) return setEdit(undefined);
    if (entries(edit.folder).some((e) => e.rawName === value))
      return setNameError("That name already exists.");
    const path = join(edit.folder, value);
    busy.current = true;
    setPending(true);
    try {
      await tree.client.mutate(
        tree.project.id,
        scope,
        edit.row
          ? { kind: "rename", from: edit.row.path, to: path, replace: false }
          : { kind: "create", path, entry: edit.kind === "New file" ? "file" : "dir" },
      );
      if (edit.current()) setEdit(undefined);
    } catch (e) {
      if (edit.current()) setNameError(collision(e) ? "That name already exists." : message(e));
    } finally {
      if (edit.current()) await tree.relist(edit.folder);
      busy.current = false;
      setPending(false);
    }
  };
  const begin = (source: Transfer, folder: string) => {
    if (busy.current || unresolved || !source.current()) return;
    setEdit(undefined);
    setTransfer({
      source,
      folder,
      conflict: entries(folder).some((e) => e.rawName === source.row.entry.rawName),
    });
    setTransferError("");
  };
  const nextCandidate = (source: Transfer, folder: string, start: number) => {
    const raw = source.row.entry.rawName;
    const dot = source.row.entry.kind === "dir" ? -1 : raw.lastIndexOf(".");
    const base = dot > 0 ? raw.slice(0, dot) : raw;
    const ext = dot > 0 ? raw.slice(dot) : "";
    const occupied = new Set(entries(folder).map((entry) => entry.rawName));
    let number = start;
    while (occupied.has(base + " (" + number + ")" + ext)) number++;
    return { number, path: join(folder, base + " (" + number + ")" + ext) };
  };
  const destination =
    transfer &&
    (transfer.candidate?.path ?? join(transfer.folder, transfer.source.row.entry.rawName));
  const keepBoth = () => {
    if (!transfer || busy.current || !transfer.source.current()) return;
    setTransferError("");
    setTransfer({
      ...transfer,
      conflict: false,
      candidate: nextCandidate(transfer.source, transfer.folder, 1),
    });
  };
  const apply = async (choice: "default" | "replace") => {
    if (!transfer || !destination || busy.current) return;
    const { source, folder } = transfer;
    if (!source.current()) return setTransfer(undefined);
    busy.current = true;
    setPending(true);
    try {
      if (destination === source.row.path) throw new Error("Source and destination are the same.");
      const count = await tree.client.mutate(tree.project.id, scope, {
        kind: source.kind,
        from: source.row.path,
        to: destination,
        replace: choice === "replace",
      });
      if (source.current()) {
        report(
          source.kind === "copy"
            ? "Copied " + count + (count === 1 ? " file." : " files.")
            : "Moved " + source.row.entry.name + ".",
        );
        setTransfer(undefined);
        if (source.kind === "rename") setClipboard(undefined);
      }
    } catch (e) {
      if (source.current()) {
        if (collision(e) && transfer.candidate) {
          setTransferError(
            fullPath(destination) + " already exists. Confirm the new destination to continue.",
          );
          setTransfer({
            ...transfer,
            candidate: nextCandidate(source, folder, transfer.candidate.number + 1),
          });
        } else if (collision(e) && choice === "default") {
          setTransfer({ ...transfer, conflict: true });
        } else setTransferError(message(e));
      }
    } finally {
      const sourceFolder = parentOf(source.row.path);
      if (source.current()) await tree.relist(folder);
      if (sourceFolder !== folder && source.current()) await tree.relist(sourceFolder);
      busy.current = false;
      setPending(false);
    }
  };
  const actions = (folder: string, row?: Row): MenuEntry[] => {
    const items: MenuEntry[] = [
      { label: "New file", icon: <File />, run: () => name("New file", folder) },
      { label: "New folder", icon: <FolderPlus />, run: () => name("New folder", folder) },
      ...(row
        ? [
            { label: "Rename", run: () => name("Rename", parentOf(row.path), row) },
            {
              label: "Copy",
              run: () => setClipboard({ kind: "copy", row, current: tree.captureIntent() }),
            },
            {
              label: "Move",
              run: () => setClipboard({ kind: "rename", row, current: tree.captureIntent() }),
            },
          ]
        : []),
      {
        icon: <Paste />,
        label: clipboard?.kind === "rename" ? "Move here" : "Paste",
        ...(clipboard && (!row || row.entry.kind === "dir")
          ? { run: () => begin(clipboard, folder) }
          : { reason: clipboard ? "Choose a folder" : "Copy or move an item first" }),
      },
    ];
    return pending || unresolved
      ? items.map((item) =>
          typeof item === "object" && "label" in item
            ? {
                label: item.label,
                reason: pending
                  ? "A file action is in progress."
                  : "Resolve or cancel the current file action.",
              }
            : item,
        )
      : items;
  };
  const drop = (event: DragEvent, folder: string) => {
    event.preventDefault();
    event.stopPropagation();
    const local = drag.current;
    drag.current = undefined;
    if (
      local &&
      event.dataTransfer.getData(dragType) === local.token &&
      !event.dataTransfer.files.length
    )
      begin(local.source, folder);
  };
  const dragOver = (event: DragEvent) => {
    if (drag.current && event.dataTransfer.types.includes(dragType)) event.preventDefault();
  };
  const dragStart = (event: DragEvent, row: Row) => {
    if (busy.current || unresolved) {
      event.preventDefault();
      return;
    }
    const token = crypto.randomUUID();
    drag.current = { token, source: { kind: "rename", row, current: tree.captureIntent() } };
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData(dragType, token);
  };
  const destinationKind =
    transfer &&
    entries(transfer.folder).find((entry) => entry.rawName === transfer.source.row.entry.rawName)
      ?.kind;
  const directoryConflict = transfer?.source.row.entry.kind === "dir" || destinationKind === "dir";
  const editor = edit && (
    <form
      className="inspector-name-edit"
      onSubmit={(e) => {
        e.preventDefault();
        void commit();
      }}
    >
      <label>
        <span className="inspector-name-edit-label">
          {edit.kind} {edit.row ? fullPath(edit.row.path) : fullPath(edit.folder)}
        </span>
        <input
          ref={input}
          onClick={(event) => event.stopPropagation()}
          aria-label={edit.kind}
          // In a row the label is hidden: this says what the empty input is for.
          placeholder={edit.kind}
          value={value}
          disabled={pending}
          aria-invalid={!!nameError}
          onChange={(e) => {
            setValue(e.target.value);
            setNameError("");
          }}
          onKeyDown={(e) => {
            e.stopPropagation();
            if (e.key === "Escape") {
              e.preventDefault();
              e.stopPropagation();
              setEdit(undefined);
            }
          }}
          onBlur={() => {
            if (!value.trim()) setEdit(undefined);
          }}
        />
      </label>
      {nameError && <span role="alert">{nameError}</span>}
    </form>
  );
  const confirmation = transfer && (
    <section aria-label="Confirm file transfer" className="inspector-note">
      <strong>
        {transfer.source.kind === "copy" ? "Copy" : "Move"} on {host}
      </strong>
      <p>From {fullPath(transfer.source.row.path)}</p>
      <p>To {fullPath(destination ?? "")}</p>
      {transferError && <p role="alert">{transferError}</p>}
      {transfer.conflict ? (
        <>
          <p>The destination already exists.</p>
          <button
            disabled={pending || directoryConflict}
            title={
              directoryConflict
                ? "Directories cannot replace or merge with existing entries."
                : undefined
            }
            onClick={() => void apply("replace")}
          >
            Replace
          </button>
          <button disabled={pending} onClick={() => setTransfer(undefined)}>
            Skip
          </button>
          <button disabled={pending} onClick={keepBoth}>
            Keep both
          </button>
        </>
      ) : (
        <>
          <button disabled={pending} onClick={() => void apply("default")}>
            Confirm
          </button>
          <button disabled={pending} onClick={() => setTransfer(undefined)}>
            Cancel
          </button>
        </>
      )}
    </section>
  );
  return {
    actions,
    name,
    editor,
    editAnchor: edit?.row?.path ?? edit?.folder,
    confirmation,
    drop,
    dragOver,
    dragStart,
    dragEnd: () => {
      drag.current = undefined;
    },
  };
}
