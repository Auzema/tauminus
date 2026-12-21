// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useId, useState } from "react";

import { Button } from "@/design/Button.tsx";
import {
  type OwnTag,
  TAG_COLORS,
  TAG_COLOR_NAME,
  type TagColor,
  hostTag,
  tagLabelError,
} from "@/features/hosts/host-tag.ts";
import "@/features/hosts/host-tag.css";

export function TagEditor({
  hostName,
  prod,
  own,
  onSave,
  onReset,
}: {
  hostName: string;
  prod: boolean;
  /** The host's own tag settings; `text` unset when it has none. */
  own: OwnTag;
  onSave: (text: string, color: TagColor) => void;
  onReset: () => void;
}) {
  const current = hostTag(own);
  const [draft, setText] = useState<string>();
  const text = draft ?? current?.label ?? "";
  const error = tagLabelError(text);
  const errorId = useId();
  const colorName = useId();
  const color = current?.color ?? "neutral";
  const blank = text.trim() === "";
  const save = (label: string, next: TagColor) => {
    if (tagLabelError(label) === null) onSave(label.trim(), next);
  };
  return (
    <section className="tm-tag-set" aria-label="Display label">
      <div>
        <h3 className="tm-set-label">Display label</h3>
        <p className="tm-set-desc">
          Shown after {hostName} in the sidebar.{" "}
          {prod
            ? "The production marker stays visible."
            : "This does not change production status."}
        </p>
      </div>
      <div className="tm-tag-edit">
        <input
          aria-label="Display label"
          aria-invalid={error !== null}
          aria-describedby={error ? errorId : undefined}
          value={text}
          placeholder="No label"
          spellCheck={false}
          autoComplete="off"
          onBlur={() => {
            if (!error) setText(undefined);
          }}
          onChange={(event) => {
            setText(event.target.value);
            save(event.target.value, color);
          }}
        />
        <span className="tm-tag-swatches" role="radiogroup" aria-label="Display label colour">
          {TAG_COLORS.map((c) => (
            <input
              key={c}
              type="radio"
              name={colorName}
              value={c}
              checked={color === c}
              aria-label={TAG_COLOR_NAME[c]}
              data-tip={TAG_COLOR_NAME[c]}
              data-color={c}
              className="tm-tag-swatch"
              disabled={blank || error !== null}
              onChange={() => save(text, c)}
            />
          ))}
        </span>
        <span className="tm-tag-preview" aria-hidden="true">
          {current ? (
            <span className="tm-host-tag" data-color={current.color}>
              {current.label}
            </span>
          ) : (
            <span className="tm-set-desc">No label</span>
          )}
        </span>
        {(own.text !== undefined || own.color !== undefined) && (
          <Button
            onClick={() => {
              onReset();
              setText(undefined);
            }}
          >
            Reset
          </Button>
        )}
      </div>
      {error && (
        <p id={errorId} className="tm-set-error" role="alert">
          {error}
        </p>
      )}
    </section>
  );
}
