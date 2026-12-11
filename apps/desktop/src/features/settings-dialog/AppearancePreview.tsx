// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useSyncExternalStore } from "react";

type Theme = { applied: "Dark" | "Light"; system: boolean };

/** The theme on screen, read from the root's class and the OS scheme, as the app applies it. */
function readTheme(): Theme {
  const root = document.documentElement.classList;
  const system = !root.contains("dark") && !root.contains("light");
  const dark = system
    ? (window.matchMedia?.("(prefers-color-scheme: dark)").matches ?? false)
    : root.contains("dark");
  return { applied: dark ? "Dark" : "Light", system };
}

let cached: Theme | undefined;
function snapshot(): Theme {
  const next = readTheme();
  if (!cached || cached.applied !== next.applied || cached.system !== next.system) cached = next;
  return cached;
}

function subscribe(changed: () => void): () => void {
  const scheme = window.matchMedia?.("(prefers-color-scheme: dark)");
  scheme?.addEventListener("change", changed);
  const classes = new MutationObserver(changed);
  classes.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
  return () => {
    scheme?.removeEventListener("change", changed);
    classes.disconnect();
  };
}

/**
 * A small sample of the interface and a terminal, as the reference shows under
 * Appearance: font, size, density and theme are seen here as they apply.
 */
export function AppearancePreview() {
  const theme = useSyncExternalStore(subscribe, snapshot);
  return (
    <figure className="tm-set-preview" aria-label="Live preview">
      <div className="tm-set-preview-ui" aria-hidden="true">
        <strong>host</strong>
        <span>project on main</span>
        <span className="tm-btn tm-btn-secondary tm-btn-sm">Connect</span>
      </div>
      <pre className="tm-set-preview-term" aria-hidden="true">
        {"user@host:~/project$ git status\nOn branch main\nnothing to commit, working tree clean\n"}
        <span className="tm-set-cursor" />
      </pre>
      <figcaption className="tm-set-desc">
        Applies live: {theme.applied}
        {theme.system ? " from System" : ""}
      </figcaption>
    </figure>
  );
}
