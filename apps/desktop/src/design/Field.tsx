// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ComponentPropsWithRef, type ReactNode, useId } from "react";

import { cx } from "./cx.ts";

/** What a Field hands to its control so the label, hint and error are wired by id. */
interface FieldControlProps {
  id: string;
  "aria-describedby": string | undefined;
  "aria-invalid": true | undefined;
}

interface FieldProps {
  label: string;
  hint?: ReactNode;
  /** Shows under the control, announced as an alert, and marks the control invalid. */
  error?: ReactNode;
  children: (control: FieldControlProps) => ReactNode;
  className?: string;
}

/** A label, a control, a hint and an error, tied together by id. */
export function Field({ label, hint, error, children, className }: FieldProps) {
  const id = useId();
  const hintId = `${id}-hint`;
  const errorId = `${id}-error`;
  const describedBy = [hint ? hintId : "", error ? errorId : ""].filter(Boolean).join(" ");
  return (
    <div className={cx("tm-field", className)}>
      <label htmlFor={id} className="tm-field-label">
        {label}
      </label>
      {children({
        id,
        "aria-describedby": describedBy || undefined,
        "aria-invalid": error ? true : undefined,
      })}
      {hint ? (
        <p id={hintId} className="tm-field-hint">
          {hint}
        </p>
      ) : null}
      {error ? (
        <p id={errorId} className="tm-field-error" role="alert">
          {error}
        </p>
      ) : null}
    </div>
  );
}

/** A decorative leading mark for an input or a Select. Keep the label on the control. */
export function FieldControl({ icon, children }: { icon: ReactNode; children: ReactNode }) {
  return (
    <div className="tm-field-control">
      <span aria-hidden="true">{icon}</span>
      {children}
    </div>
  );
}

export function TextInput({ className, type = "text", ...rest }: ComponentPropsWithRef<"input">) {
  return <input {...rest} type={type} className={cx("tm-input", className)} />;
}

export function Textarea({ className, rows = 3, ...rest }: ComponentPropsWithRef<"textarea">) {
  return <textarea {...rest} rows={rows} className={cx("tm-input tm-textarea", className)} />;
}
