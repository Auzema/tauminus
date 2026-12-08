// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** The webview's viewport and primary pointer choose the frame (spec 23). */
const PHONE_QUERY = "(width < 760px), (height < 500px) and (pointer: coarse)";

export function phoneLayout(): boolean {
  return window.matchMedia(PHONE_QUERY).matches;
}

export function watchPhoneLayout(changed: () => void): () => void {
  const media = window.matchMedia(PHONE_QUERY);
  media.addEventListener("change", changed);
  return () => media.removeEventListener("change", changed);
}
