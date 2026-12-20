// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** Only opt-in builds use the phone breakpoints from spec 23. */
function phoneMedia(): MediaQueryList | undefined {
  return import.meta.env.VITE_TAUMINUS_PHONE_LAYOUT === "1"
    ? window.matchMedia("(width < 760px), (height < 500px) and (pointer: coarse)")
    : undefined;
}

export function phoneLayout(): boolean {
  return phoneMedia()?.matches ?? false;
}

export function watchPhoneLayout(changed: () => void): () => void {
  const media = phoneMedia();
  if (!media) return () => undefined;
  media.addEventListener("change", changed);
  return () => media.removeEventListener("change", changed);
}
