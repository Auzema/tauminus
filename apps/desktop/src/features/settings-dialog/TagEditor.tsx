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

/**
 * A host's tag in Connections & hosts, Host scope (spec 7.4): its text and
 * one of six colours, saved on each valid change, and Reset back to the
 * default (`prod` on a production host, none elsewhere). The prod guard
 * follows the host's environment, never this tag.
 */
export function TagEditor({
  hostName,
  prod,
  own,
  onSave,
  onReset,
}: {
  hostName: string;
  /** Whether the host is a production host: its default tag is `prod`. */
  prod: boolean;
  /** The host's own tag settings; `text` unset when it has none. */
  own: OwnTag;
  onSave: (text: string, color: TagColor) => void;
  onReset: () => void;
}) {
  const current = hostTag(prod, own);
  const [text, setText] = useState(current?.label ?? "");
  const error = tagLabelError(text);
  const errorId = useId();
  const colorName = useId();
  const color = current?.color ?? "neutral";
  const blank = text.trim() === "";
  const save = (label: string, next: TagColor) => {
    if (tagLabelError(label) === null) onSave(label.trim(), next);
  };
  return (
    <section className="tm-tag-set" aria-label="Tag">
      <div>
        <h3 className="tm-set-label">Tag</h3>
        <p className="tm-set-desc">
          Shown after {hostName} in the sidebar. The prod guard follows the host&apos;s environment,
          never its tag.
        </p>
      </div>
      <div className="tm-tag-edit">
        <input
          aria-label="Tag text"
          aria-invalid={error !== null}
          aria-describedby={error ? errorId : undefined}
          value={text}
          placeholder="No tag"
          spellCheck={false}
          autoComplete="off"
          onChange={(event) => {
            setText(event.target.value);
            save(event.target.value, color);
          }}
        />
        <span className="tm-tag-swatches" role="radiogroup" aria-label="Tag colour">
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
            <span className="tm-set-desc">No tag</span>
          )}
        </span>
        {(own.text !== undefined || own.color !== undefined) && (
          <Button
            onClick={() => {
              onReset();
              setText(prod ? "prod" : "");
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
