// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useId, useRef, useState } from "react";
import { Button } from "@/design/Button.tsx";
import { Radio, RadioGroup } from "@/design/Controls.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { MAX_SHOWN, visibleRouteText, visibleText } from "@/features/terminal/visible-text.ts";
import type { ConflictChoice, CopyConflict, Picked } from "./sftp-copy.ts";
import { sizeText } from "./transfer-text.ts";

const choices = [
  ["replace", "Replace"],
  ["skip", "Skip"],
  ["keepBoth", "Keep both"],
] as const;

function details(entry: Picked, newer: boolean) {
  return [
    entry.kind === "dir"
      ? "Folder"
      : entry.size == null
        ? "Size unavailable"
        : sizeText(entry.size),
    entry.modified == null ? "Date unavailable" : new Date(entry.modified * 1000).toLocaleString(),
    newer ? "newer" : undefined,
  ]
    .filter(Boolean)
    .join(", ");
}

export function TransferConflicts({
  conflicts,
  host,
  path,
  verify,
  finish,
}: {
  conflicts: readonly CopyConflict[];
  host: string;
  path: string;
  verify: (index: number) => Promise<boolean>;
  finish: (choices?: ReadonlyMap<number, ConflictChoice>) => void;
}) {
  const group = useId();
  const [selected, setSelected] = useState<ReadonlyMap<number, ConflictChoice>>(new Map());
  const [checking, setChecking] = useState(false);
  const [unavailable, setUnavailable] = useState<ReadonlySet<number>>(new Set());
  const open = useRef(true);
  useEffect(() => {
    open.current = true;
    return () => {
      open.current = false;
    };
  }, []);
  const choose = async (indices: number[], choice: ConflictChoice) => {
    if (checking) return;
    const updated = new Map(selected);
    if (choice === "replace") {
      setChecking(true);
      const failed = new Set(unavailable);
      for (const index of indices) {
        // oxlint-disable-next-line no-await-in-loop -- fingerprint one chosen destination at a time.
        const valid = await verify(index).catch(() => false);
        if (!open.current) return;
        if (valid) updated.set(index, choice);
        else {
          updated.delete(index);
          failed.add(index);
        }
      }
      setUnavailable(failed);
      setChecking(false);
    } else {
      for (const index of indices) updated.set(index, choice);
    }
    setSelected(updated);
  };
  return (
    <Dialog
      title="Resolve name conflicts"
      description={`Destination: ${visibleText(host)}, ${visibleText(path)}`}
      size="lg"
      destructive
      onClose={() => finish()}
      footer={
        <>
          <Button data-autofocus onClick={() => finish()}>
            Cancel
          </Button>
          <Button
            variant="primary"
            disabled={checking || selected.size !== conflicts.length}
            onClick={() => finish(selected)}
          >
            Continue
          </Button>
        </>
      }
    >
      <fieldset className="sftp-actions" aria-label="Apply to all conflicts">
        {choices.map(([choice, label]) => (
          <Button
            key={choice}
            disabled={
              checking ||
              (choice === "replace" &&
                (unavailable.size > 0 || conflicts.some((conflict) => !conflict.canReplace)))
            }
            onClick={() =>
              void choose(
                conflicts.map(({ index }) => index),
                choice,
              )
            }
          >
            {label} all
          </Button>
        ))}
      </fieldset>
      {checking && <output>Verifying the selected destination files…</output>}
      <ul aria-label="Name conflicts" className="grid gap-3">
        {conflicts.map(({ index, incoming, existing, canReplace }) => {
          const incomingName = visibleRouteText(incoming.name, MAX_SHOWN);
          const incomingTime = incoming.modified;
          const existingTime = existing.modified;
          const dates = incomingTime != null && existingTime != null;
          return (
            <li key={index} className="border-t border-current/10 py-2">
              <p className="break-all font-medium">{incomingName}</p>
              <p>Incoming: {details(incoming, dates && incomingTime > existingTime)}</p>
              <p>Existing: {details(existing, dates && existingTime > incomingTime)}</p>
              <RadioGroup label={`What to do with ${incomingName}`}>
                {choices.map(([choice, label]) => (
                  <Radio
                    key={choice}
                    name={`${group}-${index}`}
                    value={choice}
                    label={label}
                    checked={selected.get(index) === choice}
                    disabled={
                      checking || (choice === "replace" && (!canReplace || unavailable.has(index)))
                    }
                    {...(choice === "replace" && (!canReplace || unavailable.has(index))
                      ? {
                          reason:
                            existing.kind !== "file" || incoming.kind !== "file"
                              ? "Replace requires two regular files."
                              : unavailable.has(index) || existing.size == null
                                ? "The destination file's contents could not be verified."
                                : existing.canReplace !== true
                                  ? "Replace is unavailable at this destination."
                                  : "Another selected file already uses this destination.",
                        }
                      : {})}
                    onChange={() => void choose([index], choice)}
                  />
                ))}
              </RadioGroup>
            </li>
          );
        })}
      </ul>
    </Dialog>
  );
}
