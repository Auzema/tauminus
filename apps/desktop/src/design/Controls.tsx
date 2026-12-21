// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ComponentPropsWithRef,
  type MouseEvent,
  type ReactNode,
  useEffect,
  useId,
  useRef,
} from "react";

import { cx } from "./cx.ts";
import { describedBy, Reason } from "./reason.tsx";

interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  /** Visible text beside the switch. Without it, pass aria-label. */
  label?: ReactNode;
  "aria-describedby"?: string;
  "aria-label"?: string;
  disabled?: boolean;
  /** Why the switch cannot change. It stays focusable and shows this in its tooltip. */
  reason?: string;
  id?: string;
  className?: string;
}

/** An on/off setting that applies at once. A button with role="switch"; Space and Enter toggle. */
export function Switch({
  checked,
  onChange,
  label,
  "aria-describedby": description,
  "aria-label": ariaLabel,
  disabled = false,
  reason,
  id,
  className,
}: SwitchProps) {
  const labelId = useId();
  const reasonId = useId();
  const control = (
    <button
      id={id}
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      aria-labelledby={label && !ariaLabel ? labelId : undefined}
      aria-describedby={describedBy(description, disabled && reason ? reasonId : undefined)}
      aria-disabled={disabled || undefined}
      data-reason={disabled ? reason : undefined}
      className={cx("tm-switch", checked && "tm-on", !label && className)}
      onClick={() => {
        if (!disabled) onChange(!checked);
      }}
    >
      <span />
    </button>
  );
  const note = disabled && reason ? <Reason id={reasonId}>{reason}</Reason> : null;
  if (!label) {
    return (
      <>
        {control}
        {note}
      </>
    );
  }
  return (
    <>
      <label className={cx("tm-switch-row", className)}>
        {control}
        <span id={labelId} className="tm-switch-label">
          {label}
        </span>
      </label>
      {note}
    </>
  );
}

interface ChoiceProps extends Omit<ComponentPropsWithRef<"input">, "type" | "disabled"> {
  label: ReactNode;
  /** Unavailable. The input stays focusable (aria-disabled) so `reason` can show; it cannot change. */
  disabled?: boolean;
  reason?: string;
}

function Choice({
  kind,
  label,
  disabled = false,
  reason,
  className,
  onClick,
  onChange,
  ...rest
}: ChoiceProps & { kind: "checkbox" | "radio" }) {
  const reasonId = useId();
  const labelId = useId();
  const block = (e: MouseEvent<HTMLInputElement>) => {
    if (disabled) e.preventDefault();
    else onClick?.(e);
  };
  return (
    <>
      <label className={cx("tm-choice", className)}>
        <input
          {...rest}
          type={kind}
          className={kind === "radio" ? "tm-radio" : "tm-checkbox"}
          aria-labelledby={labelId}
          aria-disabled={disabled || undefined}
          aria-describedby={describedBy(
            rest["aria-describedby"],
            disabled && reason ? reasonId : undefined,
          )}
          data-reason={disabled ? reason : undefined}
          onClick={block}
          onChange={disabled ? (event) => event.stopPropagation() : onChange}
        />
        <span id={labelId}>{label}</span>
      </label>
      {disabled && reason ? <Reason id={reasonId}>{reason}</Reason> : null}
    </>
  );
}

interface CheckboxProps extends Omit<ChoiceProps, "ref"> {
  /** Neither checked nor unchecked: a parent of mixed children. */
  indeterminate?: boolean;
}

export function Checkbox({ indeterminate = false, ...rest }: CheckboxProps) {
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (input.current) input.current.indeterminate = indeterminate;
  }, [indeterminate]);
  return <Choice {...rest} ref={input} kind="checkbox" />;
}

type RadioProps = ChoiceProps;

export function Radio(props: RadioProps) {
  return <Choice {...props} kind="radio" />;
}

/** Radios that share a name form one group the arrow keys move through. */
export function RadioGroup({
  label,
  children,
  className,
}: {
  label: string;
  children: ReactNode;
  className?: string;
}) {
  return (
    <div role="radiogroup" aria-label={label} className={cx("tm-radio-group", className)}>
      {children}
    </div>
  );
}
