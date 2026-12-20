// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useSyncExternalStore } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { Button, IconButton } from "@/design/Button.tsx";
import { Close } from "@/design/icons.tsx";
import { paneIds } from "@/features/workspace/layout.ts";

/**
 * The first-launch hint over a local terminal (spec 3, 3-R9): connect an
 * SSH host, import hosts from ~/.ssh/config, or open a project. It shows
 * on the launch that found nothing saved and no host, while the shown tab
 * is a local shell, until it is dismissed. That launch marks it shown on
 * the device, so no later launch shows it, whether or not it was
 * dismissed. Each button only opens something; none connects by itself.
 */
export function FirstLaunchHint({ shell, phone }: { shell: Workbench; phone: boolean }) {
  const { firstLaunch, hintHidden } = useSyncExternalStore(
    shell.start.subscribe,
    shell.start.getSnapshot,
  );
  // Changing focus inside a mixed tab must not move its controls mid-click.
  const local = useSyncExternalStore(shell.workspace.subscribe, () => {
    const tab = shell.workspace.activeTab;
    return !!tab && paneIds(tab.root).every((id) => shell.workspace.specOf(id)?.kind === "local");
  });
  const { configAliases } = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  if (!firstLaunch || hintHidden || !local) return null;
  const run = (id: string) => {
    void shell.commands.run(id);
  };
  return (
    <section
      aria-label="Getting started"
      className={
        phone
          ? "tm-first-launch-hint mx-2 mt-2 flex flex-wrap items-center gap-2.5 rounded-md border border-line bg-surface-1 px-2.5 py-[7px] text-[11px] text-muted [&_.tm-btn]:rounded-sm [&_.tm-btn]:font-normal [&_.tm-btn]:text-foreground"
          : "tm-notice tm-first-launch-hint"
      }
    >
      <div className={phone ? "contents" : "tm-notice-content"}>
        <span>Local shell ready. Optional:</span>
        <div className={phone ? "contents" : "tm-notice-actions"}>
          <Button size="sm" onClick={() => run("hosts.add")}>
            Connect SSH host
          </Button>
          {/* Only when the config names hosts: an import that finds none would offer nothing. */}
          {configAliases > 0 && (
            <Button
              size="sm"
              title="Each host is read with ssh -G, as ssh itself would: Match exec lines in your config run too."
              onClick={() => run("hosts.import")}
            >
              Import from ~/.ssh/config
            </Button>
          )}
          <Button size="sm" onClick={() => run("palette.projects")}>
            Open a project
          </Button>
        </div>
      </div>
      <IconButton
        size="sm"
        className="ml-auto"
        label="Dismiss hint"
        icon={<Close />}
        onClick={() => {
          void shell.savedWorkspaces.dismissHint();
          shell.focusActivePane();
        }}
      />
    </section>
  );
}
