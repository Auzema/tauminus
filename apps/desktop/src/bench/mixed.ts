// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import type { FilesClient } from "@/ipc/files.ts";
import type { SettingsClient } from "@/ipc/settings.ts";
import { tauriSessions, type TerminalSession } from "@/ipc/sessions.ts";
import { paneIds } from "@/features/workspace/layout.ts";

const now = () => Math.round(performance.timeOrigin + performance.now());
const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

async function scratchHome(files: Pick<FilesClient, "localHome">) {
  const home = await files.localHome();
  if (!/\/tauminus-mixed-[\w-]+\/home$/.test(home))
    throw new Error("Mixed load requires the runner's private HOME");
  return home;
}

/** Set the device-scoped preference before the shell reads it and schedules its update check. */
export async function prepareMixedProfile(
  files: Pick<FilesClient, "localHome">,
  settings: SettingsClient,
) {
  await scratchHome(files);
  await settings.set("updates.auto", false);
}

/** The Python runner supplies the only host and an inert OSC-reporting child in a scratch HOME. */
export async function mixedLoad<T>(
  shell: Workbench,
  panes: TerminalController[],
  flood: () => Promise<T>,
  flooding: () => boolean,
) {
  const files = shell.files;
  if (!files) throw new Error("Mixed load needs the native Files service");
  const home = await scratchHome(files);
  await shell.hosts.load();
  const hosts = shell.hosts.getSnapshot().view.hosts;
  const [host] = hosts;
  if (
    hosts.length !== 1 ||
    host?.id !== "mixed-sftp" ||
    host.address !== "127.0.0.1" ||
    !host.target
  )
    throw new Error("The fixture's saved loopback host is missing or invalid");
  if (shell.updates?.getSnapshot().auto !== false)
    throw new Error("The fixture's offline update setting did not load");
  const original = panes.map((p) => p.sessionId);
  const elements = panes.map((p) => p.terminal.element);
  const originalTab = shell.workspace.activeTab?.id;
  const verifyPanes = () => {
    const tab = shell.workspace.activeTab;
    if (
      !tab ||
      tab.id !== originalTab ||
      original.includes(undefined) ||
      new Set(original).size !== 4 ||
      paneIds(tab.root).length !== 4 ||
      paneIds(tab.root).some((id, i) => shell.workspace.terminal(id)?.sessionId !== original[i]) ||
      panes.some((p, i) => {
        const element = elements[i];
        if (p.status.kind !== "running" || !element?.isConnected || p.terminal.element !== element)
          return true;
        const rect = element.getBoundingClientRect();
        return (
          rect.width <= 0 ||
          rect.height <= 0 ||
          !element.checkVisibility({ opacityProperty: true, visibilityProperty: true })
        );
      })
    )
      throw new Error("A mixed-load terminal was lost or replaced");
  };
  verifyPanes();
  const baselineStart = now();
  await sleep(6500);
  const baseline = [baselineStart, now()];

  let outputBytes = 0;
  let exited = false;
  let session: TerminalSession | undefined;
  let sftp: number | undefined;
  let transfer: number | undefined;
  try {
    session = await tauriSessions.open(
      {
        kind: "plain-agent",
        label: "Mixed load",
        hostId: null,
        hostLabel: "This computer",
        takeRequest: () => ({
          cli: "custom",
          hostId: null,
          projectId: null,
          folder: home,
          executable: `${home}/mixed-agent`,
          args: [],
        }),
      },
      { cols: 80, rows: 24 },
      {
        onOutput(data) {
          outputBytes += data.byteLength;
        },
        onExit() {
          exited = true;
        },
      },
    );
    if (!session.agentKey) throw new Error("Mixed-load agent opened without a key");
    const agent = agentKeyId(session.agentKey);
    const working = () => {
      const row = shell.agentSessions?.getSnapshot().rows.find((r) => agentKeyId(r.key) === agent);
      return (
        !exited &&
        row?.attached &&
        !row.stale &&
        row.activity === "working" &&
        row.source === "osc7501"
      );
    };
    const readyBy = now() + 20_000;
    while (!working() && now() < readyBy) {
      if (exited) break;
      // oxlint-disable-next-line no-await-in-loop -- wait for native list evidence from this process
      await sleep(100);
    }
    if (!working()) throw new Error("The fixture agent did not report Working through its PTY");
    sftp = (await files.open(host.id, async () => ({ kind: "cancel" }))).id;
    transfer = await files.copyFile({
      from: sftp,
      path: `${home}/source/payload.bin`,
      to: null,
      into: `${home}/received`,
      name: "payload.bin",
      replace: null,
    });
    const status = async () =>
      (await files.transfers()).find((r) => r.id === transfer && r.session === sftp);
    const startBy = now() + 15_000;
    let row = await status();
    while (now() < startBy && (!row?.done || row.status.kind === "queued")) {
      // oxlint-disable-next-line no-await-in-loop -- the first actual bytes must arrive before dispatch
      await sleep(100);
      // oxlint-disable-next-line no-await-in-loop -- identity and state come from the transfer queue
      row = await status();
    }
    if (!row?.done || row.status.kind !== "transferring")
      throw new Error(`Transfer did not start: ${JSON.stringify(row?.status)}`);
    const overlap: number[][] = [];
    const writes = [0, 0, 0];
    const renders = [0, 0, 0];
    const observers = panes.slice(0, 3).flatMap((pane, i) => [
      pane.terminal.onWriteParsed(() => {
        writes[i] = writes[i]! + 1;
      }),
      pane.terminal.onRender(() => {
        renders[i] = renders[i]! + 1;
      }),
    ]);
    const sample = async () => {
      const current = await status();
      verifyPanes();
      if (!working() || current?.status.kind !== "transferring" || current.done == null)
        throw new Error(
          `Lost Working agent or active transfer: ${JSON.stringify(current?.status)}`,
        );
      overlap.push([now(), outputBytes, current.done, Number(flooding()), ...writes, ...renders]);
    };
    // Keep sampling owned by this workload, including when a flood or an observation fails.
    const observation = new AbortController();
    let observationError: unknown;
    const observing = (async () => {
      try {
        while (!observation.signal.aborted) {
          // oxlint-disable-next-line no-await-in-loop -- one native transfer read at a time
          await sample();
          // oxlint-disable-next-line no-await-in-loop -- do not poll on every animation frame
          await sleep(2000);
        }
      } catch (error) {
        observationError = error;
      }
    })();
    let scenario: T;
    try {
      scenario = await flood();
      await sample();
    } finally {
      observation.abort();
      await observing;
      for (const observer of observers) observer.dispose();
    }
    if (observationError) throw observationError;
    // Allow the same transfer to finish. The runner also verifies the received file's digest.
    const finishBy = now() + 120_000;
    do {
      // oxlint-disable-next-line no-await-in-loop -- wait for publication, not just the final byte
      row = await status();
      if (row?.status.kind !== "transferring") break;
      // oxlint-disable-next-line no-await-in-loop -- sample completion at low frequency
      await sleep(500);
    } while (now() < finishBy);
    if (row?.status.kind !== "completed")
      throw new Error(`Download failed: ${JSON.stringify(row?.status)}`);
    return { panes: original, baseline, agent, transfer, scenario, overlap };
  } finally {
    try {
      if (transfer !== undefined) await files.cancel(transfer);
    } finally {
      try {
        if (sftp !== undefined) await files.close(sftp);
      } finally {
        await session?.close();
      }
    }
  }
}
