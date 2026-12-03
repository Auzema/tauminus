// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState, useSyncExternalStore } from "react";

import { layerOpen } from "@/design/focus.ts";
import type { SettingsClient, SettingView } from "@/ipc/index.ts";

import type { GroupId } from "./catalog.ts";
import { type HostChoice, SettingsDialog } from "./SettingsDialog.tsx";
import type { ShortcutsSetup } from "./ShortcutsPage.tsx";

export interface SettingsRequest {
  group?: GroupId;
  /** A host id opens Host scope, as Host settings in the launcher does. */
  host?: string;
}

/**
 * Holds whether Settings is open. Every entry point (app menu, palette,
 * shortcut, sidebar footer, Host settings) calls `open`, so one dialog
 * exists: a second call while it is open updates where it points.
 */
export class SettingsController {
  #request: SettingsRequest | undefined;
  readonly #listeners = new Set<() => void>();

  open(request: SettingsRequest = {}): void {
    // A new object each time so the dialog reacts to a repeated request.
    this.#request = { ...request };
    this.#emit();
  }

  close(): void {
    this.#request = undefined;
    this.#emit();
  }

  get request(): SettingsRequest | undefined {
    return this.#request;
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  #emit(): void {
    for (const l of this.#listeners) l();
  }
}

/** True for the Settings shortcut: Ctrl+comma, or Command+comma on macOS (ADR 0040, D6). */
export function isSettingsShortcut(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "shiftKey" | "altKey">,
  mac: boolean,
): boolean {
  const mod = mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  return mod && !e.shiftKey && !e.altKey && e.key === ",";
}

const isMac = () => /mac/iu.test(navigator.platform);

export interface SettingsMountProps {
  controller: SettingsController;
  client: SettingsClient;
  hosts: readonly HostChoice[];
  onChange?: (views: readonly SettingView[], host: string | undefined) => void;
  /** Bind Ctrl+comma here. Turn off when the command layer owns the shortcut. */
  shortcut?: boolean;
  /** What the Keyboard shortcuts group needs. */
  shortcuts?: ShortcutsSetup;
}

/** The one place the dialog is mounted. Renders nothing while Settings is closed. */
export function SettingsMount({
  controller,
  client,
  hosts,
  onChange,
  shortcut = true,
  shortcuts,
}: SettingsMountProps) {
  const request = useSyncExternalStore(controller.subscribe, () => controller.request);
  const [mac] = useState(isMac);
  useEffect(() => {
    if (!shortcut) return undefined;
    const onKey = (e: KeyboardEvent) => {
      if (!isSettingsShortcut(e, mac) || layerOpen()) return;
      e.preventDefault();
      controller.open();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [controller, mac, shortcut]);
  if (!request) return null;
  return (
    <SettingsDialog
      client={client}
      hosts={hosts}
      group={request.group}
      host={request.host}
      onClose={() => controller.close()}
      shortcuts={shortcuts}
      {...(onChange ? { onChange } : {})}
    />
  );
}
