// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * The tag a host row shows after the name (spec 7.4): text and one of six
 * colours, kept as the host's own `connections.tag` and `connections.tagColor`
 * settings. Without an own text, a production host shows `prod` in the
 * neutral colour and other hosts none; an empty own text removes the tag.
 * A production host is one whose saved tags include `prod`; this display tag
 * never changes that.
 */

export const TAG_COLORS = ["neutral", "red", "amber", "green", "blue", "purple"] as const;
export type TagColor = (typeof TAG_COLORS)[number];
export const TAG_COLOR_NAME: Record<TagColor, string> = {
  neutral: "Neutral",
  red: "Red",
  amber: "Amber",
  green: "Green",
  blue: "Blue",
  purple: "Purple",
};
const TAG_MAX = 12;
export const TAG_SETTING = "connections.tag";
export const TAG_COLOR_SETTING = "connections.tagColor";

export interface HostTag {
  label: string;
  color: TagColor;
}

/** What a host holds of its own tag settings; `undefined` text means none of its own. */
export interface OwnTag {
  text?: string | undefined;
  color?: string | undefined;
}

const isTagColor = (value: unknown): value is TagColor =>
  typeof value === "string" && (TAG_COLORS as readonly string[]).includes(value);

/** The tag a host row shows, or `null` for none. O(1). */
export function hostTag(prod: boolean, own: OwnTag | undefined): HostTag | null {
  const color = isTagColor(own?.color) ? own.color : "neutral";
  if (own?.text !== undefined) {
    const label = own.text.trim();
    return label ? { label, color } : null;
  }
  return prod ? { label: "prod", color } : null;
}

/** Why `raw` cannot be a tag, or `null`. Empty is allowed: it removes the tag. O(n). */
export function tagLabelError(raw: string): string | null {
  const value = raw.trim();
  if (!value) return null;
  if (Array.from(value).length > TAG_MAX) return `Use ${TAG_MAX} characters or fewer`;
  if (!/^[\p{L}\p{N}._-]+$/u.test(value)) return "Use letters, digits, dots, dashes or underscores";
  return null;
}
