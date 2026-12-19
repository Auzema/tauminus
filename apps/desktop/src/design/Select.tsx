// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type KeyboardEvent,
  type ReactNode,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";

import { cx, uniqueKeys } from "./cx.ts";
import { composing, LAYER_ATTR } from "./focus.ts";
import { describedBy } from "./reason.tsx";
import { Check, ChevronDown } from "./icons.tsx";
import { placeConstrained } from "./position.ts";
import { EMPTY, typeaheadMatch, typeaheadPush } from "./typeahead.ts";

function optionIcon(icon: ReactNode) {
  return icon == null ? null : (
    <span aria-hidden="true" className="tm-select-icon">
      {icon}
    </span>
  );
}

export interface SelectOption {
  value: string;
  label: string;
  /** Decorative mark shown with the text in both the trigger and the list. */
  icon?: ReactNode;
  /** Text matched when typing in the list. Defaults to the visible label. */
  searchLabel?: string;
  disabled?: boolean;
  /** Why the option is unavailable, shown beside its label. */
  reason?: string;
}

interface SelectProps {
  value: string | undefined;
  onChange: (value: string) => void;
  options: readonly SelectOption[];
  /** Announce the current choice alongside a separate field label. */
  describeValue?: boolean;
  /** Unavailable. The trigger stays focusable (aria-disabled) so `reason` can show. */
  disabled?: boolean;
  reason?: string;
  id?: string;
  className?: string;
  "aria-label"?: string;
  "aria-labelledby"?: string;
  /** From a Field: the hint and error text of the control. */
  "aria-describedby"?: string | undefined;
  /** From a Field: sets aria-invalid on the trigger, and data-invalid for the red border. */
  "aria-invalid"?: boolean | undefined;
  /** Shown when no option matches `value`. */
  placeholder?: string;
}

/** Tallest the list grows before it scrolls, in px. */
const LIST_MAX = 280;

/**
 * A dropdown drawn by the app, never the OS menu. The trigger is a button;
 * the list is a listbox in a portal with aria-activedescendant. Up and Down
 * move (wrapping), Home and End jump, Enter or Space picks, Escape closes
 * without a change, letters jump to a match. Disabled options are skipped.
 */
export function Select({
  value,
  onChange,
  options,
  describeValue,
  disabled = false,
  reason,
  id,
  className,
  placeholder = "",
  "aria-label": ariaLabel,
  "aria-labelledby": ariaLabelledBy,
  "aria-describedby": ariaDescribedBy,
  "aria-invalid": ariaInvalid,
}: SelectProps) {
  const current = options.findIndex((o) => o.value === value);
  const [open, setOpen] = useState(false);
  const [hi, setHi] = useState(0);
  const button = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const typed = useRef(EMPTY);
  const reasonId = useId();
  const fallbackId = useId();
  const triggerId = id ?? fallbackId;
  const valueId = describeValue ? `${triggerId}-value` : undefined;
  const listId = useId();
  const keys = uniqueKeys(options.map((o) => o.value));
  const enabled = options.flatMap((o, i) => (o.disabled ? [] : [i]));

  // Position once per open: constant work, below the button or above it when
  // the window has no room, and 8 px inside the window.
  useLayoutEffect(() => {
    const trigger = button.current;
    const box = list.current;
    if (!open || !trigger || !box) return;
    const r = trigger.getBoundingClientRect();
    const view = { w: window.innerWidth, h: window.innerHeight };
    // Measure the real list, not an assumed row height: rows are 40 px on a
    // coarse pointer. Natural height is capped at LIST_MAX, then at the room.
    box.style.maxHeight = `${Math.min(LIST_MAX, view.h - 16)}px`;
    const at = placeConstrained(
      r,
      { w: Math.max(r.width, box.offsetWidth), h: box.offsetHeight },
      view,
    );
    box.style.maxHeight = `${at.maxHeight}px`;
    box.style.left = `${at.left}px`;
    box.style.top = `${at.top}px`;
    box.style.minWidth = `${Math.min(r.width, view.w - 16)}px`;
  }, [open]);

  useEffect(() => {
    if (!open) return undefined;
    list.current?.focus();
    const away = (e: PointerEvent) => {
      const n = e.target;
      if (n instanceof Node && !list.current?.contains(n) && !button.current?.contains(n)) {
        setOpen(false);
      }
    };
    const close = () => setOpen(false);
    document.addEventListener("pointerdown", away);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("pointerdown", away);
      window.removeEventListener("resize", close);
    };
  }, [open]);

  useEffect(() => {
    if (open)
      list.current?.querySelector(`[data-i="${hi}"]`)?.scrollIntoView?.({ block: "nearest" });
  }, [hi, open]);

  const show = () => {
    if (disabled || options.length === 0) return;
    const at = options[current]?.disabled ? -1 : current;
    setHi(at >= 0 ? at : (enabled[0] ?? 0));
    typed.current = EMPTY;
    setOpen(true);
  };
  const close = () => {
    setOpen(false);
    button.current?.focus();
  };
  const pick = (i: number) => {
    const o = options[i];
    if (!o || o.disabled) return;
    close();
    if (o.value !== value) onChange(o.value);
  };
  const step = (d: number) => {
    const k = enabled.indexOf(hi);
    const n = enabled[(k + d + enabled.length) % enabled.length];
    if (n !== undefined) setHi(n);
  };

  const onListKey = (e: KeyboardEvent<HTMLUListElement>) => {
    if (composing(e.nativeEvent)) return;
    if (e.key === "ArrowDown") {
      e.preventDefault();
      step(1);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      step(-1);
    } else if (e.key === "Home") {
      e.preventDefault();
      setHi(enabled[0] ?? 0);
    } else if (e.key === "End") {
      e.preventDefault();
      setHi(enabled[enabled.length - 1] ?? 0);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      pick(hi);
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
    } else if (e.key === "Tab") {
      // Focus goes back to the trigger first, so Tab moves on from it.
      close();
    } else if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
      typed.current = typeaheadPush(typed.current, e.key, e.timeStamp);
      const n = typeaheadMatch(
        options.map((o) => o.searchLabel ?? o.label),
        options.map((o) => o.disabled === true),
        hi,
        typed.current.text,
      );
      if (n >= 0) setHi(n);
    }
  };

  return (
    <>
      <button
        ref={button}
        id={triggerId}
        type="button"
        data-field
        className={cx("tm-select", className)}
        aria-disabled={disabled || undefined}
        data-reason={disabled ? reason : undefined}
        aria-describedby={describedBy(
          valueId,
          ariaDescribedBy,
          disabled && reason ? reasonId : undefined,
        )}
        // WAI-ARIA 1.2 lists aria-invalid for the button role as inherited and
        // deprecated, which is what this lint rule reports. It stays because a
        // Field passes its invalid state to the control it wraps and assistive
        // technology still announces it on a button. If the role changes to
        // combobox (the select-only pattern), aria-invalid is a supported
        // state there and this suppression goes away; data-invalid keeps the
        // styling either way.
        // oxlint-disable-next-line jsx-a11y/role-supports-aria-props -- deprecated inherited aria-invalid, kept on purpose (see above)
        aria-invalid={ariaInvalid || undefined}
        data-invalid={ariaInvalid || undefined}
        // The picked value, for tests and styling; the label is what is read out.
        data-value={value}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listId : undefined}
        aria-label={ariaLabel}
        aria-labelledby={ariaLabelledBy}
        onClick={() => (open ? close() : show())}
        onKeyDown={(e) => {
          if (!open && !disabled && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
            e.preventDefault();
            show();
          }
        }}
      >
        {optionIcon(options[current]?.icon)}
        <span id={valueId} className="tm-select-value">
          {options[current]?.label ?? placeholder}
        </span>
        <ChevronDown className="tm-select-chev" />
      </button>
      {disabled && reason ? (
        <span id={reasonId} className="tm-sr">
          {reason}
        </span>
      ) : null}
      {open
        ? createPortal(
            <ul
              ref={list}
              id={listId}
              className="tm-select-list"
              role="listbox"
              tabIndex={-1}
              aria-label={ariaLabel}
              // Without its own label the list is named like the trigger: by the Field's label.
              aria-labelledby={ariaLabelledBy ?? (ariaLabel ? undefined : triggerId)}
              aria-activedescendant={enabled.includes(hi) ? `${listId}-${hi}` : undefined}
              {...{ [LAYER_ATTR]: "" }}
              onKeyDown={onListKey}
            >
              {options.map((o, i) => (
                <li
                  key={keys[i]}
                  id={`${listId}-${i}`}
                  data-i={i}
                  data-value={o.value}
                  role="option"
                  aria-selected={i === current}
                  aria-disabled={o.disabled || undefined}
                  data-reason={o.disabled ? o.reason : undefined}
                  className={cx("tm-select-opt", i === hi && "tm-hi")}
                  onMouseEnter={() => {
                    if (!o.disabled) setHi(i);
                  }}
                  onClick={() => pick(i)}
                >
                  {optionIcon(o.icon)}
                  <span className="tm-trunc">{o.label}</span>
                  {o.disabled && o.reason ? <small>{o.reason}</small> : null}
                  {i === current ? <Check className="tm-select-check" /> : null}
                </li>
              ))}
            </ul>,
            document.body,
          )
        : null}
    </>
  );
}
