// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useId, useState, type FormEvent } from "react";
import type { SnippetView, SnippetInput } from "@/ipc/index.ts";

const BUTTON = "tm-btn tm-btn-ghost tm-btn-sm";
const FIELD = "tm-input";

export function SnippetEditor({
  snippet,
  folders,
  onSave,
  onCancel,
  onDirty,
}: {
  snippet: SnippetView | undefined;
  folders: readonly string[];
  onSave: (input: SnippetInput) => Promise<void>;
  onDirty: () => void;
  onCancel: () => void;
}) {
  const listId = useId();
  const [name, setName] = useState(snippet?.name ?? "");
  const [folder, setFolder] = useState(snippet?.folder ?? "");
  const [busy, setBusy] = useState(false);
  const [description, setDescription] = useState(snippet?.description ?? "");
  const [body, setBody] = useState(snippet?.body ?? "");
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    void onSave({
      description,
      id: snippet?.id ?? null,
      name,
      folder: folder.trim() || null,
      body,
    }).finally(() => setBusy(false));
  };
  return (
    <form
      aria-label={snippet ? `Edit ${snippet.name}` : "New snippet"}
      onChange={onDirty}
      onSubmit={submit}
      className="mb-4 flex flex-col gap-2 rounded border border-current/15 p-3"
    >
      <fieldset disabled={busy} className="grid gap-2">
        <div className="flex gap-2">
          <label className="flex flex-1 flex-col gap-1">
            Name
            <input
              className={FIELD}
              value={name}
              required
              maxLength={128}
              onChange={(e) => setName(e.target.value)}
            />
          </label>
          <label className="flex flex-1 flex-col gap-1">
            Folder
            <input
              className={FIELD}
              value={folder}
              list={listId}
              maxLength={128}
              placeholder="None"
              onChange={(e) => setFolder(e.target.value)}
            />
            <datalist id={listId}>
              {folders.map((f) => (
                <option key={f} value={f}>
                  {f}
                </option>
              ))}
            </datalist>
          </label>
        </div>
        <label>
          Description
          <input
            className={FIELD}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            maxLength={1024}
          />
        </label>
        <label className="flex flex-col gap-1">
          Command
          <textarea
            className={`${FIELD} font-mono`}
            value={body}
            required
            rows={4}
            spellCheck={false}
            placeholder="tail -n {{lines:100}} {{file}}"
            onChange={(e) => setBody(e.target.value)}
          />
        </label>
        <div className="flex justify-end gap-2">
          <button type="button" className={BUTTON} onClick={onCancel}>
            Cancel
          </button>
          <button type="submit" className={BUTTON}>
            Save
          </button>
        </div>
      </fieldset>
    </form>
  );
}
