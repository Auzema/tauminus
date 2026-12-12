// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Small pieces the Settings pages share, after the reference: a section
// heading with its explanation in a tooltip, status pills, mono chips and a
// list of items with an icon each. Colours come from tokens.css only.

import type { ReactNode } from "react";

import { Info } from "@/design/icons.tsx";

import "./info-tip.css";

/** An explanation kept out of the page: an info icon whose tooltip holds it. */
export function InfoTip({ text, toggle }: { text: string; toggle?: boolean }) {
  return (
    // A button, so the tooltip also shows from the keyboard; its name is the text.
    <button
      type="button"
      className="tm-set-info"
      aria-label={text}
      data-tip={text}
      data-tip-toggle={toggle ? "" : undefined}
    >
      <Info aria-hidden="true" />
    </button>
  );
}

/** A section's heading, its tip, and what acts on the whole section at its right. */
export function SectionHead({
  title,
  tip,
  children,
}: {
  title: ReactNode;
  tip?: string | undefined;
  children?: ReactNode;
}) {
  return (
    <div className="tm-set-subhead tm-set-section-head">
      <h3 className="tm-set-gh">
        {title}
        {tip ? <InfoTip text={tip} /> : null}
      </h3>
      {children ? <span className="tm-set-head-actions">{children}</span> : null}
    </div>
  );
}

export type Tone = "ok" | "off" | "warn" | "bad" | "info";

/** A short status word, tinted by what it means. */
export function Pill({
  tone,
  tip,
  children,
}: {
  tone: Tone;
  tip?: string | undefined;
  children: ReactNode;
}) {
  return (
    <span className="tm-set-pill" data-tone={tone} data-tip={tip}>
      {children}
    </span>
  );
}

/** A version or other short value, in mono. */
export function Chip({ children, tip }: { children: ReactNode; tip?: string | undefined }) {
  return (
    <code className="tm-set-chip" data-tip={tip}>
      {children}
    </code>
  );
}

/** One item of a list: icon, name and chips, then status and actions at the right. */
export function Item({
  icon,
  name,
  chips,
  status,
  actions,
  sub,
  tip,
}: {
  icon: ReactNode;
  name: ReactNode;
  chips?: ReactNode;
  status?: ReactNode;
  actions?: ReactNode;
  /** One dim line under the name, cut to the row; `tip` holds it whole. */
  sub?: ReactNode;
  tip?: string | undefined;
}) {
  return (
    <li className="tm-set-item">
      <span className="tm-set-item-icon" aria-hidden="true">
        {icon}
      </span>
      <span className="tm-set-item-main">
        <span className="tm-set-item-name">
          <strong>{name}</strong>
          {chips}
        </span>
        {sub ? (
          <span className="tm-set-item-sub" data-tip={tip}>
            {sub}
          </span>
        ) : null}
      </span>
      {status}
      {actions ? <span className="tm-set-item-actions">{actions}</span> : null}
    </li>
  );
}

/** A card: icon, title with its tip, a status pill, and actions at the right. */
export function Card({
  icon,
  title,
  tip,
  status,
  children,
}: {
  icon: ReactNode;
  title: string;
  tip?: string | undefined;
  status?: ReactNode;
  children?: ReactNode;
}) {
  return (
    <div className="tm-set-card">
      <span className="tm-set-item-icon" aria-hidden="true">
        {icon}
      </span>
      <span className="tm-set-card-title">
        <h3 className="tm-set-card-h">{title}</h3>
        {tip ? <InfoTip text={tip} toggle /> : null}
        {status}
      </span>
      {children ? <span className="tm-set-card-actions">{children}</span> : null}
    </div>
  );
}
