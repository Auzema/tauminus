// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { choose, expectPicked, picker } from "@/design/select-testing.ts";
import { render } from "vitest-browser-react";
import type { ConnectionView, LinkView } from "@/ipc/host-links.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { SettingsHub } from "@/features/settings-dialog/hub.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { SftpPage } from "./SftpPage.tsx";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

it.each([
  ["\\\\?\\C:\\Users\\demo\\.docker", "C:\\Users\\demo\\.docker"],
  ["\\\\?\\UNC\\server\\share\\photos", "\\\\server\\share\\photos"],
  ["\\\\?\\Volume{abc}\\test", "\\\\?\\Volume{abc}\\test"],
])("presents %s in the path editor and preserves the original on refresh", async (path, shown) => {
  const client = fakeFiles();
  const listing = await client.localList("/home/me");
  const list = vi.spyOn(client, "localList").mockResolvedValue({ ...listing, path });
  const settings = new SettingsHub(fakeSettings(), document.documentElement, () => {});
  const view = await render(
    <SftpPage
      client={client}
      shell={{ settings, hostActions: { unlockVaultThen: () => {} } }}
      target="db"
      hosts={[{ id: "db", label: "Build", protocol: "ssh" }]}
      links={new Map()}
      compact={false}
    />,
  );
  const src = view.getByRole("region", { name: "Source", exact: true });
  const input = src.getByLabelText("Source path");
  await expect.element(input).toHaveValue(shown);
  await src.getByRole("button", { name: "Type a path" }).click();
  await expect.element(input).toHaveFocus();
  await input.fill("edited");
  await userEvent.keyboard("{Escape}");
  await expect.element(input).toHaveValue(shown);
  await src.getByRole("button", { name: "Refresh", exact: true }).click();
  expect(list).toHaveBeenCalledWith(path);
});

it("shows interrupted replacements after reopening transfers with both hosts offline", async () => {
  const client = fakeFiles();
  const copy = vi.spyOn(client, "copyFile");
  const open = vi.spyOn(client, "open");
  const cleaning = {
    id: 27,
    session: 1,
    revision: 1,
    direction: "upload" as const,
    name: "result",
    source: "/home/me/result",
    destination: "/srv/result",
    hosts: ["db"],
    status: { kind: "cancelled" as const },
    done: 8,
    total: 16,
    resumedFrom: 0,
    speed: null,
    secondsLeft: null,
    resume: null,
    note: null,
    stopping: false,
    cleaning: true,
    leftover: null,
    publicationPending: false,
  };
  const transfers = vi.spyOn(client, "transfers").mockResolvedValue([cleaning]);
  const remoteRecord = {
    kind: "remote" as const,
    record: "/state/report.copy.swap",
    host: "db",
    destination: "/srv/result",
    original: "/srv/result.tauminus-old-1234567890abcdef",
    published: true,
  };
  const unavailableRecord = {
    kind: "unavailableHost" as const,
    host: "old-host",
    destination: "/srv/before",
    original: "/srv/before.tauminus-old-0000000000000001",
    record: "/state/old.copy.swap",
    published: false,
  };
  const report = vi.spyOn(client, "transferRecovery").mockResolvedValue([
    {
      kind: "local",
      record: "/state/report.local-swap",
      destination: "/home/me/report",
      original: "/home/me/.tauminus-replace-abc/original/report",
      published: false,
    },
    remoteRecord,
    unavailableRecord,
  ]);
  const view = await render(
    <SftpPage
      client={client}
      shell={{ hostActions: { unlockVaultThen: () => {} } }}
      hosts={[{ id: "db", label: "Build", protocol: "ssh" }]}
      target="db"
      links={new Map()}
      compact={false}
      initialQueueOpen
    />,
  );
  const recovery = view.getByRole("region", { name: "Interrupted replacements" });
  await expect.element(recovery).toBeVisible();
  const rows = recovery.getByRole("listitem");
  const local = rows.filter({ hasText: "This computer" });
  await expect.element(local).toBeVisible();
  expect(local.element().textContent).toContain("Publication was not confirmed.");
  await expect.element(local.getByText("/home/me/report", { exact: true })).toBeVisible();
  await expect
    .element(local.getByText("/home/me/.tauminus-replace-abc/original/report", { exact: true }))
    .toBeVisible();
  const remote = rows.filter({ hasText: "Build" });
  await expect.element(remote).toBeVisible();
  expect(remote.element().textContent).toContain("Publication was confirmed.");
  await expect.element(remote.getByText("/srv/result", { exact: true })).toBeVisible();
  await expect
    .element(remote.getByText("/srv/result.tauminus-old-1234567890abcdef", { exact: true }))
    .toBeVisible();
  const unavailable = rows.filter({ hasText: "/state/old.copy.swap" });
  await expect.element(unavailable.getByText("old-host", { exact: true })).toBeVisible();
  await expect
    .element(unavailable.getByText("/srv/before.tauminus-old-0000000000000001", { exact: true }))
    .toBeVisible();
  await expect.element(local.getByText("/state/report.local-swap", { exact: true })).toBeVisible();
  await expect.element(remote.getByText(remoteRecord.record, { exact: true })).toBeVisible();
  expect(rows.elements()).toHaveLength(3);
  const queue = view.getByRole("region", { name: "Transfer queue", exact: true });
  const toggle = queue.getByRole("button", { name: /Transfers/ });
  await toggle.click();
  await expect.element(toggle).toHaveAttribute("aria-expanded", "false");
  // The user moves the saved local original by hand while the queue is closed.
  report.mockResolvedValue([remoteRecord, unavailableRecord]);
  await toggle.click();
  await expect.element(remote).toBeVisible();
  await expect.element(local).not.toBeInTheDocument();
  await expect.element(remote.getByText(remoteRecord.original, { exact: true })).toBeVisible();
  await expect
    .element(unavailable.getByText(unavailableRecord.original, { exact: true }))
    .toBeVisible();
  expect(rows.elements()).toHaveLength(2);
  const cancelled = queue.getByRole("list", { name: "Transfers" }).getByRole("listitem");
  await expect.element(cancelled).toBeVisible();
  expect(cancelled.element().textContent).toContain("Cancelled");

  // Discard settles the journal while the same cancelled row remains in the open queue.
  report.mockResolvedValue([]);
  transfers.mockResolvedValue([{ ...cleaning, revision: 2, cleaning: false }]);
  await expect.element(recovery).not.toBeInTheDocument();
  await expect.element(toggle).toHaveAttribute("aria-expanded", "true");
  await expect.element(cancelled).toBeVisible();
  expect(cancelled.element().textContent).toContain("Cancelled");
  expect(copy).not.toHaveBeenCalled();
  expect(open).not.toHaveBeenCalled();
});

it("lets a reopened SFTP page stop waiting for approval and start a fresh copy", async () => {
  const client = fakeFiles();
  let stop: (() => void) | undefined;
  const changes = new EventTarget();
  client.approvalWait = {
    getSnapshot: () => stop,
    subscribe: (listener) => {
      changes.addEventListener("change", listener);
      return () => changes.removeEventListener("change", listener);
    },
  };
  const authorize = vi
    .fn<NonNullable<typeof client.authorize>>()
    .mockImplementationOnce(async () => 17)
    .mockImplementationOnce(
      () =>
        new Promise<number>((_resolve, reject) => {
          stop = () => {
            stop = undefined;
            changes.dispatchEvent(new Event("change"));
            reject(
              new SessionCommandError({
                code: "cancelled",
                message: "Stopped waiting for transfer approval.",
              }),
            );
          };
          changes.dispatchEvent(new Event("change"));
        }),
    )
    .mockImplementation(async (_id, _paths, _access, plan) => plan ?? 18);
  client.authorize = authorize;
  const copy = vi.spyOn(client, "copyFile");
  const shell = { hostActions: { unlockVaultThen: () => {} } };
  const open = () =>
    render(
      <SftpPage
        client={client}
        shell={shell}
        hosts={[{ id: "db", label: "Build", protocol: "ssh" }]}
        target="db"
        links={new Map()}
        compact={false}
      />,
    );
  const select = async (view: Awaited<ReturnType<typeof open>>) => {
    await view
      .getByRole("region", { name: "Destination", exact: true })
      .getByRole("button", { name: "Connect to browse" })
      .click();
    await view
      .getByRole("region", { name: "Source", exact: true })
      .getByRole("row")
      .filter({ hasText: "notes.txt" })
      .click();
    return view.getByRole("button", { name: "Copy selected to Destination" });
  };
  const first = await open();
  await (await select(first)).click();
  await expect.element(first.getByRole("button", { name: "Stop waiting" })).toBeVisible();
  await first.unmount();
  const reopened = await open();
  const start = await select(reopened);
  await expect.element(start).toBeDisabled();
  await reopened.getByRole("button", { name: "Stop waiting" }).click();
  await expect.element(start).toBeEnabled();
  expect(copy).not.toHaveBeenCalled();
  expect(authorize).toHaveBeenCalledWith(null, [], "read", 17);
  await start.click();
  await expect.poll(() => copy.mock.calls.length).toBe(1);
  await expect
    .element(reopened.getByRole("button", { name: "Stop waiting" }))
    .not.toBeInTheDocument();
});

it("opens the configured local folder and requires confirmation before queuing a replacement", async () => {
  const client = fakeFiles();
  const prefs = fakeSettings();
  const settings = new SettingsHub(prefs, document.documentElement, () => {});
  settings.take(await prefs.set("files.destination", "/home/me/photos"));
  await client.localChange({ kind: "rename", from: "/home/me/notes.txt", to: "/home/me/app.log" });
  const upload = vi.spyOn(client, "copyFile");
  const view = await render(
    <SftpPage
      client={client}
      shell={{ settings, hostActions: { unlockVaultThen: () => {} } }}
      hosts={[
        { id: "db", label: "Build", protocol: "ssh" },
        { id: "ci", label: "Build", protocol: "ssh" },
      ]}
      target="db"
      links={new Map()}
      compact={false}
    />,
  );
  const src = view.getByRole("region", { name: "Source", exact: true });
  const dst = view.getByRole("region", { name: "Destination", exact: true });
  await expect.element(src.getByLabelText("Source path")).toHaveValue("/home/me/photos");
  const names = src.getByRole("columnheader", { name: "Name", exact: true });
  await expect.element(names).toHaveAttribute("aria-sort", "ascending");
  expect(names.element().querySelector('svg[aria-hidden="true"]')).not.toBeNull();
  await names.getByRole("button").click();
  await expect.element(names).toHaveAttribute("aria-sort", "descending");
  await names.getByRole("button").click();
  await dst.getByRole("button", { name: "Connect to browse" }).click();
  await src.getByLabelText("Source path").fill("/home/me");
  await userEvent.keyboard("{Enter}");
  await src.getByRole("row").filter({ hasText: "app.log" }).click();
  await view.getByRole("button", { name: "Copy selected to Destination" }).click();
  const confirm = view.getByRole("dialog", { name: "Resolve name conflicts" });
  await expect.element(confirm).toBeVisible();
  expect(confirm.element().textContent).toContain("Build [db]");
  expect(confirm.element().textContent).toContain("/home/ops");
  expect(upload).not.toHaveBeenCalled();
  await confirm.getByRole("button", { name: "Cancel" }).click();
  expect(upload).not.toHaveBeenCalled();
  settings.take(await prefs.set("files.confirmDuplicate", false));
  const existing = client.existingEntries.bind(client);
  const limited = vi.spyOn(client, "existingEntries").mockImplementation(async (...args) => {
    const entries = await existing(...args);
    for (const entry of entries) entry.canReplace = false;
    return entries;
  });
  await view.getByRole("button", { name: "Copy selected to Destination" }).click();
  const bulk = confirm.getByRole("group", { name: "Apply to all conflicts" });
  await expect.element(bulk.getByRole("button", { name: "Replace all" })).toBeDisabled();
  const replace = confirm.getByRole("radio", { name: "Replace", exact: true });
  await expect.element(replace).toBeDisabled();
  await expect
    .element(replace)
    .toHaveAccessibleDescription("Replace is unavailable at this destination.");
  await expect.element(bulk.getByRole("button", { name: "Keep both all" })).toBeEnabled();
  expect(limited.mock.calls.every((args) => !args[3])).toBe(true);
  await bulk.getByRole("button", { name: "Skip all" }).click();
  await confirm.getByRole("button", { name: "Continue" }).click();
  expect(upload).not.toHaveBeenCalled();
  limited.mockRestore();
  const lookup = vi.spyOn(client, "existingEntries").mockImplementation(async (...args) => {
    const entries = await existing(...args);
    return args[3] ? entries.map((entry) => ({ ...entry, digest: null })) : entries;
  });
  await view.getByRole("button", { name: "Copy selected to Destination" }).click();
  await confirm.getByRole("radio", { name: "Replace", exact: true }).click();
  await expect
    .element(confirm.getByRole("radio", { name: "Replace", exact: true }))
    .toHaveAccessibleDescription("The destination file's contents could not be verified.");
  await expect.element(confirm.getByRole("button", { name: "Continue" })).toBeDisabled();
  expect(upload).not.toHaveBeenCalled();
  await confirm.getByRole("button", { name: "Cancel" }).click();
  lookup.mockRestore();
  await view.getByRole("button", { name: "Copy selected to Destination" }).click();
  await confirm.getByRole("radio", { name: "Replace", exact: true }).click();
  await confirm.getByRole("button", { name: "Continue" }).click();
  await expect.poll(() => upload.mock.calls.length).toBe(1);
  expect(upload.mock.calls[0]?.[0].replace?.digest).toHaveLength(64);
});

const zeroWidthName = "a\u200bb";
const literalName = "a<U+200B>b";

it.each([
  { replace: zeroWidthName, skip: literalName },
  { replace: literalName, skip: zeroWidthName },
])("queues only the chosen raw filename when replacing $replace", async ({ replace, skip }) => {
  const client = fakeFiles({ steps: 1 });
  const session = (await client.open("db", async () => ({ kind: "cancel" }))).id;
  const labels = new Map([
    [zeroWidthName, "a<U+200B>b"],
    [literalName, "a<U+003C>U+200B>b"],
  ]);
  await client.localChange({
    kind: "rename",
    from: "/home/me/notes.txt",
    to: `/home/me/${zeroWidthName}`,
  });
  await client.localChange({
    kind: "rename",
    from: "/home/me/photos/cat.jpg",
    to: `/home/me/${literalName}`,
  });
  await client.change(session, {
    kind: "rename",
    from: "/home/ops/app.log",
    to: `/home/ops/${zeroWidthName}`,
  });
  await client.change(session, {
    kind: "rename",
    from: "/home/ops/deploy/run.sh",
    to: `/home/ops/${literalName}`,
  });
  const copy = vi.spyOn(client, "copyFile");
  const page = await render(
    <SftpPage
      client={client}
      shell={shell}
      hosts={hosts}
      target="db"
      links={new Map()}
      compact={false}
    />,
  );
  await page
    .getByRole("region", { name: "Destination", exact: true })
    .getByRole("button", { name: "Connect to browse" })
    .click();
  const source = page.getByRole("region", { name: "Source", exact: true });
  await source.getByTitle(zeroWidthName, { exact: true }).click();
  await source.getByTitle(literalName, { exact: true }).click({ modifiers: ["Control"] });
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  const dialog = page.getByRole("dialog", { name: "Resolve name conflicts" });
  const decide = async (raw: string, choice: "Replace" | "Skip") => {
    const label = labels.get(raw)!;
    const row = dialog.getByRole("listitem").filter({ hasText: label });
    await expect.element(row.getByText(label, { exact: true })).toBeVisible();
    await row
      .getByRole("radiogroup", { name: `What to do with ${label}`, exact: true })
      .getByRole("radio", { name: choice, exact: true })
      .click();
  };
  await decide(replace, "Replace");
  await decide(skip, "Skip");
  await dialog.getByRole("button", { name: "Continue" }).click();
  await expect
    .poll(() => copy.mock.calls.map(([spec]) => spec))
    .toEqual([
      expect.objectContaining({
        path: `/home/me/${replace}`,
        into: "/home/ops",
        name: replace,
        replace: expect.objectContaining({ digest: expect.any(String) }),
      }),
    ]);
  await expect
    .poll(async () => {
      const { entries } = await client.list(session, "/home/ops");
      return [zeroWidthName, literalName].map(
        (name) => entries.find((entry) => entry.name === name)?.size,
      );
    })
    .toEqual(replace === zeroWidthName ? [1200, 300] : [5_000_000, 48_000]);
});

it("cancels Replace all during verification without reading the next file or copying either", async () => {
  const client = fakeFiles();
  await client.localChange({ kind: "rename", from: "/home/me/notes.txt", to: "/home/me/app.log" });
  await client.localChange({
    kind: "rename",
    from: "/home/me/photos/cat.jpg",
    to: "/home/me/second.log",
  });
  const session = (await client.open("db", async () => ({ kind: "cancel" }))).id;
  await client.change(session, {
    kind: "rename",
    from: "/home/ops/deploy/run.sh",
    to: "/home/ops/second.log",
  });
  const existing = client.existingEntries.bind(client);
  const started = deferred<void>();
  const release = deferred<void>();
  const lookup = vi.spyOn(client, "existingEntries").mockImplementation(async (...args) => {
    if (args[3]) {
      started.resolve();
      await release.promise;
    }
    return existing(...args);
  });
  const copy = vi.spyOn(client, "copyFile");
  const page = await render(
    <SftpPage
      client={client}
      shell={shell}
      hosts={hosts}
      target="db"
      links={new Map()}
      compact={false}
    />,
  );
  await page
    .getByRole("region", { name: "Destination", exact: true })
    .getByRole("button", { name: "Connect to browse" })
    .click();
  const source = page.getByRole("region", { name: "Source", exact: true });
  await source.getByRole("row").filter({ hasText: "app.log" }).click();
  await source
    .getByRole("row")
    .filter({ hasText: "second.log" })
    .click({ modifiers: ["Control"] });
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  const dialog = page.getByRole("dialog", { name: "Resolve name conflicts" });
  await dialog.getByRole("button", { name: "Replace all" }).click();
  await started.promise;
  await expect.element(dialog.getByRole("button", { name: "Continue" })).toBeDisabled();
  await expect.element(dialog.getByRole("status")).toBeVisible();
  expect(copy).not.toHaveBeenCalled();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  release.resolve();
  await expect.element(dialog).not.toBeInTheDocument();
  await expect
    .element(page.getByText("Transfer cancelled. No files were copied."))
    .not.toBeInTheDocument();
  await Promise.all(lookup.mock.results.map((call) => call.value));
  expect(lookup.mock.calls.filter((call) => call[3])).toHaveLength(1);
  expect(copy).not.toHaveBeenCalled();
});

it("shows the destination's original write error at that pane", async () => {
  const client = fakeFiles();
  vi.spyOn(client, "copyFile").mockRejectedValue(new Error("Permission denied by the destination"));
  const page = await render(
    <SftpPage
      shell={{ hostActions: { unlockVaultThen: () => {} } }}
      client={client}
      target="db"
      hosts={[]}
      links={new Map()}
      compact={false}
    />,
  );
  const dest = page.getByRole("region", { name: "Destination", exact: true });
  await expect.element(dest.getByText("No listing is cached for this host.")).toBeVisible();
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await expect.element(dest.getByRole("grid")).toBeVisible();
  await page
    .getByRole("region", { name: "Source", exact: true })
    .getByRole("row")
    .filter({ hasText: "notes.txt" })
    .click();
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  await expect
    .element(dest.getByRole("alert"))
    .toHaveTextContent("Permission denied by the destination");
});

it("keeps navigation and a newer editor when a folder change finishes", async () => {
  const client = fakeFiles();
  const pending = deferred<void>();
  vi.spyOn(client, "change").mockReturnValue(pending.promise);
  const page = await render(
    <SftpPage
      shell={{ hostActions: { unlockVaultThen: () => {} } }}
      client={client}
      target="db"
      hosts={[]}
      links={new Map()}
      compact={false}
    />,
  );
  const pane = page.getByRole("region", { name: "Destination", exact: true });
  await pane.getByRole("button", { name: "Connect to browse" }).click();
  await pane.getByRole("button", { name: "New folder" }).click();
  await pane.getByLabelText("New folder name").fill("first");
  await pane.getByRole("button", { name: "Apply" }).click();
  await pane.getByRole("row").filter({ hasText: "deploy" }).dblClick();
  await expect.element(pane.getByRole("row").filter({ hasText: "run.sh" })).toBeVisible();
  await pane.getByRole("button", { name: "New folder" }).click();
  await pane.getByLabelText("New folder name").fill("second");
  pending.resolve();
  await expect.element(pane.getByLabelText("Destination path")).toHaveValue("/home/ops/deploy");
  await expect.element(pane.getByLabelText("New folder name")).toHaveValue("second");
});

it("keeps the destination on navigation during enqueue and ignores an empty picker", async () => {
  const client = fakeFiles();
  const pending = deferred<number>();
  const upload = vi.spyOn(client, "copyFile").mockReturnValue(pending.promise);
  const pick = vi.spyOn(client, "pick").mockResolvedValue([]);
  const page = await render(
    <SftpPage
      shell={{ hostActions: { unlockVaultThen: () => {} } }}
      client={client}
      target="db"
      hosts={[]}
      links={new Map()}
      compact={false}
    />,
  );
  const dest = page.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await dest.getByRole("button", { name: "Pick files" }).click();
  expect(pick).toHaveBeenCalledOnce();
  expect(upload).not.toHaveBeenCalled();
  await page
    .getByRole("region", { name: "Source", exact: true })
    .getByRole("row")
    .filter({ hasText: "notes.txt" })
    .click();
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  await expect.poll(() => upload.mock.calls.length).toBe(1);
  await dest.getByRole("row").filter({ hasText: "deploy" }).dblClick();
  await expect.element(dest.getByRole("row").filter({ hasText: "run.sh" })).toBeVisible();
  pending.resolve(42);
  await expect.element(dest.getByLabelText("Destination path")).toHaveValue("/home/ops/deploy");
});

const hosts = [
  { id: "db", label: "db", protocol: "ssh" as const },
  { id: "idle", label: "Idle test host", protocol: "ssh" as const },
];
const shell = { hostActions: { unlockVaultThen: () => {} } };

it.each([
  [
    { raw: "/home/ops/a\u0007b", shown: "/home/ops/a^Gb" },
    { raw: "/home/ops/a^Gb", shown: "/home/ops/a<U+005E>Gb" },
  ],
  [
    { raw: "/home/ops/a b", shown: "/home/ops/a b" },
    { raw: "/home/ops/a  b", shown: "/home/ops/a<U+0020><U+0020>b" },
  ],
])(
  "distinguishes completed uploads and reveals each original destination (%j and %j)",
  async (first, second) => {
    const client = fakeFiles({ tickMs: 10 });
    const session = (await client.open("db", async () => ({ kind: "cancel" }))).id;
    const source = "/home/me/report";
    await client.localChange({ kind: "rename", from: "/home/me/notes.txt", to: source });
    const upload = async ({ raw }: typeof first) => {
      await client.change(session, { kind: "mkdir", path: raw });
      await client.upload(session, source, raw, false);
    };
    await Promise.all([upload(first), upload(second)]);
    await expect
      .poll(async () => (await client.transfers()).map((row) => row.status.kind))
      .toEqual(["completed", "completed"]);
    const page = await render(
      <SftpPage
        client={client}
        shell={shell}
        hosts={hosts}
        target="db"
        links={new Map()}
        compact={false}
        initialQueueOpen
      />,
    );
    const queue = page.getByRole("list", { name: "Transfers" });
    const destination = page.getByRole("region", { name: "Destination", exact: true });
    await destination.getByRole("button", { name: "Connect to browse" }).click();
    const checkReveal = async ({ raw, shown }: typeof first) => {
      const route = `${source} → db: ${shown}/report`;
      const label = queue.getByText(route, { exact: true });
      await expect.element(label).toBeVisible();
      await expect.element(label).toHaveAttribute("title", route);
      await queue
        .getByRole("button", { name: `Reveal report in destination, ${route}`, exact: true })
        .click();
      await expect.element(destination.getByLabelText("Destination path")).toHaveValue(raw);
      await expect
        .element(
          destination.getByRole("row", { selected: true }).getByText("report", { exact: true }),
        )
        .toBeVisible();
    };
    await checkReveal(first);
    await checkReveal(second);
  },
);

it("shows how to reselect an agent upload after disconnect and removes its retry action", async () => {
  const client = fakeFiles({ failOnce: ["notes.txt"] });
  const session = await client.open("db", async () => ({ kind: "cancel" }));
  await client.upload(session.id, "/home/me/notes.txt", "/home/ops", false);
  await expect.poll(async () => (await client.transfers())[0]?.status.kind).toBe("failed");
  const [failed] = await client.transfers();
  vi.spyOn(client, "transfers").mockResolvedValue([
    { ...failed!, session: 0, source: "notes.txt", resume: { kind: "chooseFile" } },
  ]);
  const page = await render(
    <SftpPage
      client={client}
      shell={shell}
      hosts={hosts}
      target="db"
      links={new Map()}
      compact={false}
    />,
  );
  await page.getByRole("button", { name: /^Transfers / }).click();
  await expect.element(page.getByText(/^notes\.txt → db:/u)).toBeVisible();
  await expect
    .element(page.getByText(/choose the file again in Upload file for agent/))
    .toBeVisible();
  await expect.element(page.getByRole("button", { name: "Cancel notes.txt" })).toBeVisible();
  await expect
    .element(page.getByRole("button", { name: "Retry notes.txt" }))
    .not.toBeInTheDocument();
});

it("holds a group until every conflict is decided, then replaces and skips the chosen files", async () => {
  const client = fakeFiles({ tickMs: 10 });
  const remote = (await client.open("db", () => Promise.resolve({ kind: "cancel" }))).id;
  const initial = await client.upload(remote, "/home/me/photos/cat.jpg", "/home/ops", false);
  await expect
    .poll(async () => (await client.transfers()).find((row) => row.id === initial)?.status.kind)
    .toBe("completed");
  await client.localChange({ kind: "rename", from: "/home/me/notes.txt", to: "/home/me/app.log" });
  await client.localChange({
    kind: "rename",
    from: "/home/me/photos/cat.jpg",
    to: "/home/me/cat.jpg",
  });
  const enqueue = vi.spyOn(client, "copyFile");
  const page = await render(
    <SftpPage
      client={client}
      shell={shell}
      hosts={hosts}
      target="db"
      links={new Map()}
      compact={false}
    />,
  );
  const destination = page.getByRole("region", { name: "Destination", exact: true });
  await destination.getByRole("button", { name: "Connect to browse" }).click();
  const source = page.getByRole("region", { name: "Source", exact: true });
  await source.getByRole("row").filter({ hasText: "app.log" }).click();
  await userEvent.keyboard("{Control>}");
  await source.getByRole("row").filter({ hasText: "cat.jpg" }).click();
  await userEvent.keyboard("{/Control}");
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  const dialog = page.getByRole("dialog", { name: "Resolve name conflicts" });
  await dialog
    .getByRole("radiogroup", { name: "What to do with app.log" })
    .getByRole("radio", { name: "Replace" })
    .click();
  await expect.element(dialog.getByRole("button", { name: "Continue" })).toBeDisabled();
  expect(enqueue).not.toHaveBeenCalled();
  await dialog
    .getByRole("radiogroup", { name: "What to do with cat.jpg" })
    .getByRole("radio", { name: "Skip" })
    .click();
  await dialog.getByRole("button", { name: "Continue" }).click();
  await expect
    .poll(
      async () =>
        (await client.list(remote, "/home/ops")).entries.find((entry) => entry.name === "app.log")
          ?.size,
    )
    .toBe(1200);
  expect(enqueue.mock.calls).toHaveLength(1);
  expect(
    (await client.list(remote, "/home/ops")).entries.find((entry) => entry.name === "cat.jpg")
      ?.size,
  ).toBe(48_000);
});

it("identifies the destination beside each queued Replace and resolves the selected host's row", async () => {
  const client = fakeFiles();
  const duplicateLabels = [
    ...hosts.map((host) => ({ ...host, label: "Build" })),
    { id: "third", label: "Build [db]", protocol: "ssh" as const },
  ];
  const waiting = [...duplicateLabels, { id: "Build [db]" }].map((host, index) => ({
    id: index + 21,
    revision: index + 4,
    session: index + 1,
    direction: "upload" as const,
    name: "app.log",
    source: "/home/me/app.log",
    destination: "/home/ops/app.log",
    hosts: [host.id],
    status: { kind: "conflict" as const, reason: "File exists", can_replace: true },
    done: 0,
    total: 1200,
    resumedFrom: 0,
    speed: null,
    secondsLeft: null,
    resume: null,
    note: null,
    stopping: false,
    cleaning: false,
    leftover: null,
    publicationPending: false,
  }));
  vi.spyOn(client, "transfers").mockResolvedValue(waiting);
  const resolve = vi.spyOn(client, "resolve").mockResolvedValue();
  const page = await render(
    <SftpPage
      client={client}
      shell={shell}
      hosts={duplicateLabels}
      target="db"
      links={new Map()}
      compact={false}
    />,
  );
  const summary = page.getByRole("button", { name: /^Transfers / });
  await expect.element(summary).toHaveAttribute("aria-expanded", "false");
  await summary.click();
  const rows = page.getByRole("list", { name: "Transfers" }).getByRole("listitem");
  const db = rows.filter({ hasText: "Build [db]: /home/ops/app.log" });
  const idle = rows.filter({ hasText: "Build [idle]: /home/ops/app.log" });
  const third = rows.filter({ hasText: "Build [db] [third]: /home/ops/app.log" });
  const removed = rows.filter({ hasText: "Saved host [Build%20%5Bdb%5D]: /home/ops/app.log" });
  await expect
    .element(removed.getByRole("button", { name: /^Replace app\.log, /u }))
    .toHaveAccessibleDescription(/Saved host \[Build%20%5Bdb%5D\]/);
  await expect
    .element(third.getByRole("button", { name: /^Replace app\.log, /u }))
    .toHaveAccessibleDescription(/Build \[db\] \[third\]: \/home\/ops\/app\.log/);
  await expect.element(db.getByRole("button", { name: /^Replace app\.log, /u })).toBeVisible();
  const replace = idle.getByRole("button", { name: /^Replace app\.log, /u });
  await expect
    .element(replace)
    .toHaveAccessibleDescription(/Build \[idle\]: \/home\/ops\/app\.log/);
  await replace.click();
  expect(resolve).toHaveBeenCalledExactlyOnceWith(22, 5, "replace", expect.any(Function));
});

it("keeps completion and cancellation history until the mounted queue expands at zero retention", async () => {
  const warning = "The partial app.log file could not be removed.";
  const client = fakeFiles({ historyKeep: 0, tickMs: 25, leftoverOnCancel: warning });
  const ack = vi.spyOn(client, "ackTransfers");
  // Drive the backend and pane polling independently of browser interactions.
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "setTimeout", "clearTimeout"] });
  try {
    const page = await render(
      <SftpPage
        client={client}
        shell={shell}
        hosts={hosts}
        target="db"
        links={new Map()}
        compact={false}
      />,
    );
    const source = page.getByRole("region", { name: "Source", exact: true });
    const dest = page.getByRole("region", { name: "Destination", exact: true });
    const summary = page.getByRole("button", { name: /^Transfers / });
    await dest.getByRole("button", { name: "Connect to browse" }).click();
    await source.getByRole("row").filter({ hasText: "notes.txt" }).click();
    await page.getByRole("button", { name: "Copy selected to Destination" }).click();
    await dest.getByRole("row").filter({ hasText: "app.log" }).click();
    await page.getByRole("button", { name: "Copy selected to Source" }).click();
    await vi.advanceTimersByTimeAsync(25);
    const download = (await client.transfers()).find((row) => row.name === "app.log")!;
    expect(download.done).toBeGreaterThan(0);
    await client.cancel(download.id);
    expect((await client.transfers()).find((row) => row.id === download.id)?.cleaning).toBe(true);
    await vi.advanceTimersByTimeAsync(75);
    expect((await client.transfers()).find((row) => row.id === download.id)?.leftover).toBe(
      warning,
    );
    await vi.advanceTimersByTimeAsync(2500);
    await expect.element(summary).toHaveAttribute("aria-expanded", "false");
    expect(ack).not.toHaveBeenCalled();
    await expect.element(dest.getByRole("row").filter({ hasText: "notes.txt" })).toBeVisible();
    const retained = await client.transfers();
    expect(retained.map((row) => [row.name, row.status.kind])).toEqual([
      ["notes.txt", "completed"],
      ["app.log", "cancelled"],
    ]);
    await choose(picker(dest, "Destination host"), "idle");
    await summary.click();
    const list = page.getByRole("list", { name: "Transfers" });
    await expect.element(list.getByText(warning, { exact: false })).toBeVisible();
    expect(ack.mock.calls).toEqual([[retained.map(({ id, revision }) => ({ id, revision }))]]);
    expect(await client.transfers()).toEqual([]);
    await list.getByRole("button", { name: "Reveal notes.txt in destination" }).click();
    await expectPicked(picker(dest, "Destination host"), "db");
    await dest.getByRole("button", { name: "Connect to browse" }).click();
    await expect
      .element(dest.getByRole("row").filter({ hasText: "notes.txt" }))
      .toHaveAttribute("aria-selected", "true");
  } finally {
    vi.useRealTimers();
  }
});

it("reveals a staged folder child only at its published destination", async () => {
  const client = fakeFiles({ tickMs: 20 });
  const sealStarted = deferred<void>();
  const publish = deferred<void>();
  const localChange = client.localChange.bind(client);
  vi.spyOn(client, "localChange").mockImplementation(async (change) => {
    if (change.kind === "sealDirectory") {
      sealStarted.resolve();
      await publish.promise;
    }
    return localChange(change);
  });
  const props = {
    client,
    shell,
    hosts,
    target: "db",
    links: new Map(),
    compact: false,
    initialQueueOpen: true,
  };
  const page = await render(<SftpPage {...props} />);
  const source = page.getByRole("region", { name: "Source", exact: true });
  const dest = page.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await source.getByRole("row").filter({ hasText: "photos" }).click();
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  await sealStarted.promise;
  const row = page.getByRole("listitem").filter({ hasText: "cat.jpg" });
  try {
    await expect.element(row.getByText("Folder not published yet", { exact: true })).toBeVisible();
    await expect
      .element(row.getByRole("button", { name: "Reveal cat.jpg in destination" }))
      .not.toBeInTheDocument();
  } finally {
    publish.resolve();
  }
  await expect.element(row.getByText("Completed", { exact: true })).toBeVisible();
  await row.getByRole("button", { name: "Reveal cat.jpg in destination" }).click();
  await expect.element(dest.getByLabelText("Destination path")).toHaveValue("/home/ops/photos");
  await expect
    .element(dest.getByRole("row").filter({ hasText: "cat.jpg" }))
    .toHaveAttribute("aria-selected", "true");
});

async function startFolderCopy(client = fakeFiles({ tickMs: 15 })) {
  await client.localChange({
    kind: "rename",
    from: "/home/me/notes.txt",
    to: "/home/me/photos/notes.txt",
  });
  const afterFirstChild = deferred<void>();
  const continueQueueing = deferred<void>();
  const originalUpload = client.copyFile.bind(client);
  const upload = vi.spyOn(client, "copyFile").mockImplementationOnce(async (...args) => {
    const id = await originalUpload(...args);
    afterFirstChild.resolve();
    await continueQueueing.promise;
    return id;
  });
  const close = vi.spyOn(client, "close");
  const seal = vi.spyOn(client, "localChange");
  const originalCancel = client.cancelGroup.bind(client);
  const cleanup = vi.spyOn(client, "cancelGroup");
  const page = await render(
    <SftpPage
      client={client}
      shell={shell}
      hosts={hosts}
      target="db"
      links={new Map()}
      compact={false}
    />,
  );
  const dest = page.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await page
    .getByRole("region", { name: "Source", exact: true })
    .getByRole("row")
    .filter({ hasText: "photos" })
    .click();
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  await afterFirstChild.promise;
  const session = upload.mock.calls[0]![0].to!;
  return {
    client,
    dest,
    page,
    session,
    upload,
    close,
    seal,
    cleanup,
    originalCancel,
    continueQueueing,
  };
}

it.each(["switch hosts", "unmount"] as const)(
  "finishes queuing a folder to its original host when panes %s",
  async (action) => {
    const { client, dest, page, session, upload, close, seal, cleanup, continueQueueing } =
      await startFolderCopy();
    if (action === "switch hosts") {
      await choose(picker(dest, "Destination host"), "idle");
      await dest.getByRole("button", { name: "Connect to browse" }).click();
      await dest.getByRole("button", { name: "Refresh" }).click();
    } else {
      await page.unmount();
    }
    expect(close).not.toHaveBeenCalled();
    continueQueueing.resolve();
    await expect.poll(() => close.mock.calls).toEqual([[session]]);
    expect(upload.mock.calls.map(([spec]) => spec.to)).toEqual([session, session]);
    expect(cleanup).not.toHaveBeenCalled();
    await expect
      .poll(async () => (await client.transfers()).map((t) => t.status.kind))
      .toEqual(["completed", "completed", "completed"]);
    const [directory, first, second] = await client.transfers();
    expect(seal).toHaveBeenCalledWith({
      kind: "sealDirectory",
      id: directory!.id,
      children: [first!.id, second!.id],
    });
  },
);

it.each(["cancel", "restart"] as const)(
  "lets a reopened page %s a failed group published after it mounted",
  async (action) => {
    const client = fakeFiles({
      tickMs: 15,
      failOnce: ["notes.txt"],
      failureReason: "Permission denied by db",
    });
    const { page, continueQueueing, cleanup } = await startFolderCopy(client);
    await page.unmount();
    const reopened = await render(
      <SftpPage
        client={client}
        shell={shell}
        hosts={hosts}
        links={new Map()}
        target="db"
        compact={false}
      />,
    );
    const dest = reopened.getByRole("region", { name: "Destination", exact: true });
    await dest.getByRole("button", { name: "Connect to browse" }).click();
    continueQueueing.resolve();
    await reopened.getByRole("button", { name: /^Transfers / }).click();
    const restart = reopened.getByRole("button", { name: "Restart group in a new folder" });
    await expect.element(restart).toBeVisible();
    const cancel = reopened.getByRole("button", { name: "Cancel group" });
    await expect.element(cancel).toBeVisible();
    await expect.element(dest.getByRole("alert")).toHaveTextContent("Permission denied by db");
    await choose(picker(dest, "Destination host"), "idle");
    await dest.getByRole("button", { name: "Connect to browse" }).click();
    await expect.element(dest.getByRole("alert")).not.toBeInTheDocument();
    await choose(picker(dest, "Destination host"), "db");
    await dest.getByRole("button", { name: "Connect to browse" }).click();
    await expect.element(dest.getByRole("alert")).toHaveTextContent("Permission denied by db");
    const original = (await client.transfers()).map((row) => row.id);
    if (action === "restart") {
      await restart.click();
      const form = reopened.getByRole("form", { name: "Restart transfer group" });
      await form.getByLabelText("New folder name").fill("Recovered");
      await form.getByRole("button", { name: "Restart copy" }).click();
    } else {
      await cancel.click();
    }
    await expect.poll(() => cleanup.mock.calls).toContainEqual([original]);
    const copies = (await client.transfers()).filter((row) => !original.includes(row.id));
    expect(copies.map((row) => row.name).slice(1)).toEqual(
      action === "restart" ? ["photos", "cat.jpg", "notes.txt"] : [],
    );
  },
);

it("delivers an enqueue rejection to the reopened destination when there are no queue rows", async () => {
  const client = fakeFiles();
  const pending = deferred<void>();
  const upload = vi.spyOn(client, "copyFile").mockImplementation(async () => {
    await pending.promise;
    throw new Error("Destination rejected the write");
  });
  const props = { client, shell, hosts, links: new Map(), target: "db", compact: false };
  const page = await render(<SftpPage {...props} />);
  const dest = page.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await dest.getByRole("button", { name: "Pick files" }).click();
  await expect.poll(() => upload.mock.calls.length).toBe(1);
  await page.unmount();
  const reopened = await render(<SftpPage {...props} />);
  const current = reopened.getByRole("region", { name: "Destination", exact: true });
  await current.getByRole("button", { name: "Connect to browse" }).click();
  pending.resolve();
  await expect
    .element(current.getByRole("alert"))
    .toHaveTextContent("Destination rejected the write");
  expect(await client.transfers()).toEqual([]);
});

it("releases a detached folder-copy session after a failed child's group is cleaned up", async () => {
  const { client, page, session, close, cleanup, originalCancel, continueQueueing } =
    await startFolderCopy();
  await page.unmount();
  await client.localChange({ kind: "removeFile", path: "/home/me/photos/notes.txt" });
  const cleanupStarted = deferred<void>();
  const finishCleanup = deferred<void>();
  cleanup.mockImplementationOnce(async (ids) => {
    cleanupStarted.resolve();
    await finishCleanup.promise;
    return originalCancel(ids);
  });
  continueQueueing.resolve();
  await cleanupStarted.promise;
  const rows = await client.transfers();
  expect(cleanup).toHaveBeenCalledWith(rows.map((row) => row.id));
  expect(close).not.toHaveBeenCalled();
  finishCleanup.resolve();
  await expect.poll(() => close.mock.calls).toEqual([[session]]);
  expect((await client.transfers())[0]?.status.kind).toBe("cancelled");
});

it("keeps a partial-copy error through refreshes and shows newly created empty folders", async () => {
  const client = fakeFiles();
  const local = client.localList.bind(client);
  vi.spyOn(client, "localList").mockImplementation(async (path) => {
    if (path === "/home/me/empty") return { path, parent: "/home/me", entries: [] };
    const list = await local(path);
    return path === "/home/me"
      ? {
          ...list,
          entries: [
            ...list.entries,
            { name: "empty", kind: "dir", size: null, modified: null, mode: null },
          ],
        }
      : list;
  });
  const original = client.change.bind(client);
  vi.spyOn(client, "change").mockImplementation((id, c) =>
    c.kind === "transferMkdir" && c.name === "photos"
      ? Promise.reject(new Error("Directory creation refused"))
      : original(id, c),
  );
  const page = await render(
    <SftpPage
      shell={shell}
      client={client}
      target="db"
      hosts={hosts}
      links={new Map()}
      compact={false}
    />,
  );
  const source = page.getByRole("region", { name: "Source", exact: true }),
    dest = page.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await source.getByRole("row").filter({ hasText: "notes.txt" }).click();
  await source
    .getByRole("row")
    .filter({ hasText: "photos" })
    .click({ modifiers: ["Control"] });
  // Files sort after folders; include both regular and folder selections with the file first in the picker.
  vi.spyOn(client, "pick").mockResolvedValue(["/home/me/notes.txt", "/home/me/photos"]);
  await dest.getByRole("button", { name: "Pick files" }).click();
  await expect.element(dest.getByRole("alert")).toHaveTextContent("Directory creation refused");
  await dest.getByRole("button", { name: "Refresh" }).click();
  await expect.element(dest.getByRole("alert")).toHaveTextContent("Directory creation refused");
  await page.getByRole("button", { name: /^Transfers / }).click();
  await expect
    .element(page.getByRole("list", { name: "Transfers" }).getByText("notes.txt"))
    .toBeVisible();
  await source.getByRole("row").filter({ hasText: "empty" }).click();
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  await expect.element(dest.getByRole("row").filter({ hasText: "empty" })).toBeVisible();
});
it("keeps the queue and a destination failure visible after selecting a disconnected source", async () => {
  const client = fakeFiles({ failAlways: ["notes.txt"], tickMs: 30 });
  const page = await render(
    <SftpPage
      shell={shell}
      client={client}
      target="db"
      hosts={hosts}
      links={new Map()}
      compact={false}
    />,
  );
  const source = page.getByRole("region", { name: "Source", exact: true }),
    dest = page.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await source.getByRole("row").filter({ hasText: "notes.txt" }).click();
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  await choose(picker(source, "Source host"), "idle");
  await expect.element(source.getByText("No listing is cached for this host.")).toBeVisible();
  await page.getByRole("button", { name: /^Transfers / }).click();
  await expect.element(page.getByRole("button", { name: "Retry notes.txt" })).toBeVisible();
  await expect.element(dest.getByRole("alert")).toBeVisible();
});

it("shows a skipped drop path and a later host write failure on the same destination", async () => {
  const client = fakeFiles({ failAlways: ["notes.txt"], tickMs: 30 });
  const onDrop = vi.spyOn(client, "onDrop");
  const page = await render(
    <SftpPage
      shell={shell}
      client={client}
      target="db"
      hosts={hosts}
      links={new Map()}
      compact={false}
    />,
  );
  const dest = page.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await expect.element(dest.getByRole("grid")).toBeVisible();
  const { x, y } = dest.element().getBoundingClientRect();
  const inspect = vi.spyOn(client, "localEntry");
  const parentListing = vi
    .spyOn(client, "localList")
    .mockRejectedValue(new Error("An unrelated filename cannot be represented"));
  onDrop.mock.lastCall![0]({
    paths: ["/home/me/notes.txt"],
    x: x + 2,
    y: y + 2,
    error: "Skipped a path that cannot be represented",
  });
  await page.getByRole("button", { name: /^Transfers / }).click();
  await expect.element(page.getByRole("button", { name: "Retry notes.txt" })).toBeVisible();
  const failedRow = page.getByRole("list", { name: "Transfers" }).getByRole("listitem");
  expect(failedRow.element().textContent).toContain("Failed: the connection closed");
  expect(inspect).toHaveBeenCalledWith("/home/me/notes.txt");
  expect(parentListing).not.toHaveBeenCalled();
  await expect
    .element(dest.getByRole("alert"))
    .toHaveTextContent("Skipped a path that cannot be represented the connection closed");
});

it("keeps a tab stop after scrolling and resets the virtual list on host change", async () => {
  const client = fakeFiles();
  const items = Array.from({ length: 300 }, (_, i) => ({
    kind: "file" as const,
    name: "item-" + String(i).padStart(3, "0"),
    size: i,
    mode: 0o600,
    modified: 0,
  }));
  vi.spyOn(client, "localList").mockResolvedValue({
    path: "/home/me",
    parent: "/home",
    entries: items,
  });
  const page = await render(
    <SftpPage
      shell={shell}
      client={client}
      target=""
      hosts={hosts}
      links={new Map()}
      compact={false}
    />,
  );
  const source = page.getByRole("region", { name: "Source", exact: true });
  await source.getByRole("row").filter({ hasText: "item-000" }).click();
  const container = source.getByRole("grid").element().parentElement!;
  container.scrollTop = 28 * 200;
  container.dispatchEvent(new Event("scroll"));
  await expect.element(source.getByRole("row").filter({ hasText: "item-200" })).toBeVisible();
  const tab = source.element().querySelector<HTMLElement>("tr[data-row][tabindex='0']");
  expect(tab).not.toBeNull();
  await choose(picker(source, "Source host"), "db");
  await source.getByRole("button", { name: "Connect to browse" }).click();
  await expect.element(source.getByRole("row").filter({ hasText: "app.log" })).toBeVisible();
});

it("allows typing a different folder when the signed-in home cannot be listed", async () => {
  const client = fakeFiles();
  const list = client.list.bind(client);
  vi.spyOn(client, "list").mockImplementation((id, path) =>
    path === "/home/ops" ? Promise.reject(new Error("Home unavailable")) : list(id, path),
  );
  const page = await render(
    <SftpPage
      shell={shell}
      client={client}
      target="db"
      hosts={hosts}
      links={new Map()}
      compact={false}
    />,
  );
  const dest = page.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await expect.element(dest.getByRole("alert")).toHaveTextContent("Home unavailable");
  await dest.getByLabelText("Destination path").fill("/home/ops/deploy");
  await dest.getByLabelText("Destination path").click();
  await userEvent.keyboard("{Enter}");
  await expect.element(dest.getByRole("row").filter({ hasText: "run.sh" })).toBeVisible();
});
it("keeps a long path on one row, open at its end, so both lists line up", async () => {
  const client = fakeFiles();
  const folders = ["workplace", "projects-2026", "kkloudtarus", "tauminus", "screens"].map(
    (_, i, all) => "/home/me/photos/" + all.slice(0, i + 1).join("/"),
  );
  await Promise.all(folders.map((path) => client.localChange({ kind: "mkdir", path })));
  const deep = folders.at(-1) ?? "";
  const page = await render(
    <div style={{ width: 900, height: 640 }}>
      <SftpPage
        shell={shell}
        client={client}
        target="db"
        hosts={hosts}
        links={new Map()}
        compact={false}
      />
    </div>,
  );
  const source = page.getByRole("region", { name: "Source", exact: true });
  const dest = page.getByRole("region", { name: "Destination", exact: true });
  await source.getByLabelText("Source path").fill(deep);
  await source.getByLabelText("Source path").click();
  await userEvent.keyboard("{Enter}");
  const current = source.getByRole("button", { name: "screens", exact: true });
  await expect.element(current).toHaveAttribute("aria-current", "location");
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await expect.element(dest.getByRole("row").filter({ hasText: "app.log" })).toBeVisible();
  const trail = source.getByRole("navigation", { name: "Source breadcrumbs" }).element();
  const other = dest.getByRole("navigation", { name: "Destination breadcrumbs" }).element();
  // Before, a long path wrapped onto a second row and pushed its list down.
  expect(trail.getBoundingClientRect().height).toBe(other.getBoundingClientRect().height);
  const header = (pane: typeof source) =>
    pane.getByRole("columnheader", { name: "Name" }).element().getBoundingClientRect().top;
  expect(header(source)).toBe(header(dest));
  // The path is longer than the row: it scrolls, the current folder shows
  // and the hidden start fades.
  expect(trail.scrollWidth).toBeGreaterThan(trail.clientWidth);
  expect(current.element().getBoundingClientRect().right).toBeLessThanOrEqual(
    trail.getBoundingClientRect().right + 1,
  );
  expect(trail.hasAttribute("data-clipped")).toBe(true);
});
it("keeps the current folder in view when a fitting path's pane narrows, and wheels sideways", async () => {
  const client = fakeFiles();
  const folders = ["workplace", "projects-2026", "screens"].map(
    (_, i, all) => "/home/me/photos/" + all.slice(0, i + 1).join("/"),
  );
  await Promise.all(folders.map((path) => client.localChange({ kind: "mkdir", path })));
  const page = await render(
    <div data-testid="box" style={{ width: 1400, height: 640 }}>
      <SftpPage
        shell={shell}
        client={client}
        target="db"
        hosts={hosts}
        links={new Map()}
        compact={false}
      />
    </div>,
  );
  const source = page.getByRole("region", { name: "Source", exact: true });
  await source.getByLabelText("Source path").fill(folders.at(-1) ?? "");
  await source.getByLabelText("Source path").click();
  await userEvent.keyboard("{Enter}");
  const current = source.getByRole("button", { name: "screens", exact: true });
  await expect.element(current).toHaveAttribute("aria-current", "location");
  const trail = source.getByRole("navigation", { name: "Source breadcrumbs" }).element();
  expect(trail.scrollWidth).toBe(trail.clientWidth);
  // The path fitted, then the window narrowed: before, the current folder was
  // cut off on the right with no fade.
  page.getByTestId("box").element().setAttribute("style", "width: 560px; height: 640px");
  await vi.waitFor(() => {
    expect(trail.scrollWidth).toBeGreaterThan(trail.clientWidth);
    expect(current.element().getBoundingClientRect().right).toBeLessThanOrEqual(
      trail.getBoundingClientRect().right + 1,
    );
    expect(trail.hasAttribute("data-clipped")).toBe(true);
  });
  const end = trail.scrollLeft;
  trail.dispatchEvent(new WheelEvent("wheel", { deltaY: -40, bubbles: true }));
  await vi.waitFor(() => expect(trail.scrollLeft).toBeLessThan(end));
});
it("saves a delayed destination rejection across a same-folder refresh", async () => {
  const client = fakeFiles();
  const reject = deferred<void>();
  vi.spyOn(client, "change").mockImplementation(async () => {
    await reject.promise;
    throw new Error("Write refused here");
  });
  const page = await render(
    <SftpPage
      shell={shell}
      client={client}
      target="db"
      hosts={hosts}
      links={new Map()}
      compact={false}
    />,
  );
  const dest = page.getByRole("region", { name: "Destination", exact: true }),
    source = page.getByRole("region", { name: "Source", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await source.getByRole("row").filter({ hasText: "photos" }).click();
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  await dest.getByRole("button", { name: "Refresh" }).click();
  reject.resolve();
  await expect.element(dest.getByRole("alert")).toHaveTextContent("Write refused here");
});
async function transferForm(compact: boolean) {
  const client = fakeFiles();
  const upload = vi.spyOn(client, "upload");
  const view = await render(
    <SftpPage
      shell={shell}
      client={client}
      target="db"
      hosts={hosts}
      links={new Map()}
      compact={compact}
    />,
  );
  const button = (name: string) => view.getByRole("button", { name, exact: true });
  const selectFile = () =>
    view
      .getByRole("region", { name: "Source", exact: true })
      .getByRole("row")
      .filter({ hasText: "notes.txt" })
      .click();
  const jobs = async () => {
    await expect.poll(async () => (await client.transfers()).length).toBe(1);
    return (await client.transfers()).map(({ name, direction, source, destination }) => ({
      name,
      direction,
      source,
      destination,
    }));
  };
  return { button, selectFile, upload, view, jobs, client };
}

it("keeps the compact review on Cancel and completes it after Skip all", async () => {
  const phone = await transferForm(true);
  const remote = await phone.client.open("db", async () => ({ kind: "cancel" }));
  await phone.client.change(remote.id, {
    kind: "rename",
    from: "/home/ops/app.log",
    to: "/home/ops/notes.txt",
  });
  const copy = vi.spyOn(phone.client, "copyFile");
  await phone.button("Next: destination").click();
  await phone.button("Connect to browse").click();
  await phone.button("Next: files").click();
  await phone.selectFile();
  await phone.button("Next: review").click();
  await phone.button("Start transfer").click();
  const dialog = phone.view.getByRole("dialog", { name: "Resolve name conflicts" });
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect.element(phone.button("Start transfer")).toBeEnabled();
  expect(copy).not.toHaveBeenCalled();
  await phone.button("Start transfer").click();
  await dialog.getByRole("button", { name: "Skip all" }).click();
  await dialog.getByRole("button", { name: "Continue" }).click();
  await expect.element(phone.button("Next: destination")).toBeVisible();
  await expect.element(phone.view.getByText("All selected files were skipped.")).toBeVisible();
  expect(copy).not.toHaveBeenCalled();
});

it("enqueues the same reviewed files and destination through compact steps and desktop panes", async () => {
  const phone = await transferForm(true);
  await choose(picker(phone.view, "Source host"), "idle");
  await expect
    .element(phone.button("Next: destination"))
    .toHaveAccessibleDescription("Connect the source to continue");
  await choose(picker(phone.view, "Source host"), "");
  await phone.button("Next: destination").click();
  await expect
    .element(phone.button("Next: files"))
    .toHaveAccessibleDescription("Connect the destination to continue");
  const destinationHost = picker(phone.view, "Destination host");
  await choose(destinationHost, "");
  await expect
    .element(phone.button("Next: files"))
    .toHaveAccessibleDescription("Choose a destination other than the source folder");
  await choose(destinationHost, "db");
  await phone.button("Connect to browse").click();
  await phone.button("New folder").click();
  const folder = phone.view.getByRole("dialog", { name: "New folder" });
  await folder.getByRole("textbox", { name: "New folder name" }).fill("notes-folder");
  await userEvent.keyboard("{Escape}");
  await folder.getByRole("button", { name: "Keep editing" }).click();
  await expect
    .element(folder.getByRole("textbox", { name: "New folder name" }))
    .toHaveValue("notes-folder");
  await userEvent.keyboard("{Escape}");
  await folder.getByRole("button", { name: "Discard", exact: true }).click();
  await phone.button("Next: files").click();
  await expect
    .element(phone.button("Next: review"))
    .toHaveAccessibleDescription("Select files to transfer");
  await phone.selectFile();
  await phone.button("Next: review").click();
  await expect.element(phone.view.getByText("This computer:/home/me")).toBeVisible();
  await expect.element(phone.view.getByText("db:/home/ops")).toBeVisible();
  await expect.element(phone.view.getByText("notes.txt", { exact: true })).toBeVisible();
  expect(phone.upload).not.toHaveBeenCalled();
  expect(await phone.client.transfers()).toEqual([]);
  await phone.button("Start transfer").click();
  const reviewedJobs = await phone.jobs();
  await phone.view.unmount();
  const desktop = await transferForm(false);
  await desktop.button("Connect to browse").click();
  await desktop.selectFile();
  await desktop.button("Copy selected to Destination").click();
  expect(await desktop.jobs()).toEqual(reviewedJobs);
  expect(desktop.upload.mock.calls).toEqual(phone.upload.mock.calls);
});

it("restarts once after reopening Host tools and retries only the old group's cancellation", async () => {
  const client = fakeFiles({ failOnce: ["notes.txt"], tickMs: 15 });
  const props = { client, shell, hosts, target: "db", links: new Map(), compact: false };
  const first = await render(<SftpPage {...props} />);
  const dest = first.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  const source = first.getByRole("region", { name: "Source", exact: true });
  await source.getByRole("row").filter({ hasText: "notes.txt" }).click();
  await first.getByRole("button", { name: "Copy selected to Destination" }).click();
  await first.getByRole("button", { name: /^Transfers / }).click();
  await expect
    .element(first.getByRole("button", { name: "Restart group in a new folder" }))
    .toBeVisible();
  await first.unmount();
  const reopened = await render(<SftpPage {...props} />);
  await reopened
    .getByRole("region", { name: "Destination", exact: true })
    .getByRole("button", { name: "Connect to browse" })
    .click();
  await reopened.getByRole("button", { name: /^Transfers / }).click();
  await reopened.getByRole("button", { name: "Restart group in a new folder" }).click();
  const form = reopened.getByRole("form", { name: "Restart transfer group" });
  const mkdir = vi.spyOn(client, "change");
  const upload = vi.spyOn(client, "copyFile");
  const previous = (await client.transfers()).map((row) => row.id);
  const cancel = vi.spyOn(client, "cancelGroup");
  const firstReply = deferred<void>();
  cancel.mockImplementationOnce(async () => {
    await firstReply.promise;
    throw new Error("Receiver unavailable");
  });
  await form.getByLabelText("New folder name").fill("Restart");
  await form.getByRole("button", { name: "Restart copy" }).click();
  await expect.poll(() => upload.mock.calls.length).toBe(1);
  expect(upload.mock.calls[0]?.[0].into).toContain(".tauminus-copy-");
  expect(upload.mock.calls[0]?.[0].replace).toBeNull();
  expect(
    mkdir.mock.calls.some(
      ([, change]) => change.kind === "transferMkdir" && change.name === "Restart",
    ),
  ).toBe(true);
  await expect.element(form).not.toBeInTheDocument();
  await reopened.getByRole("button", { name: "Cancel group" }).click();
  firstReply.resolve();
  await expect.element(reopened.getByText(/could not confirm cancellation/i)).toBeVisible();
  expect(cancel).toHaveBeenCalledExactlyOnceWith(previous);
  await reopened.unmount();
  const resumed = await render(<SftpPage {...props} />);
  await resumed.getByRole("button", { name: /^Transfers / }).click();
  await expect
    .element(resumed.getByRole("button", { name: "Restart group in a new folder" }))
    .not.toBeInTheDocument();
  await resumed.getByRole("button", { name: "Cancel group" }).first().click();
  await expect.poll(() => cancel.mock.calls).toEqual([[previous], [previous]]);
  await expect
    .element(resumed.getByText(/could not confirm cancellation/i))
    .not.toBeInTheDocument();
  expect(upload).toHaveBeenCalledOnce();
});

it.each(["retry", "resume"] as const)(
  "authenticates directory %s in the reopened queue and publishes the staged folder",
  async (action) => {
    const client = fakeFiles({ tickMs: 15 });
    const props = { client, shell, hosts, target: "db", links: new Map(), compact: false };
    const first = await render(<SftpPage {...props} />);
    const dest = first.getByRole("region", { name: "Destination", exact: true });
    const open = vi.spyOn(client, "open");
    await dest.getByRole("button", { name: "Connect to browse" }).click();
    const { id: session } = await open.mock.results[0]!.value;
    const directory = await client.change(session, {
      kind: "transferMkdir",
      parent: "/home/ops",
      name: "Copy",
      local_source: true,
      mode: 0o700,
      modified: null,
    });
    if (typeof directory !== "object") throw Error("expected staged directory");
    if (action === "retry") {
      await client.change(session, { kind: "mkdir", path: "/home/ops/Copy" });
    } else {
      await client.pause(directory.id);
    }
    await client.change(session, { kind: "sealDirectory", id: directory.id, children: [] });
    await expect
      .poll(async () => (await client.transfers()).find((r) => r.id === directory.id)?.status.kind)
      .toBe(action === "retry" ? "failed" : "paused");
    if (action === "retry")
      await client.change(session, { kind: "removeDir", path: "/home/ops/Copy" });
    await first.unmount();

    const requeue = client[action].bind(client);
    vi.spyOn(client, action).mockImplementation(async (id, ask) => {
      const answer = await ask({
        kind: "keyboardInteractive",
        endpoint: "db",
        name: "MFA",
        instructions: "",
        fields: [{ text: "One-time code", echo: false }],
      });
      expect(answer).toEqual({ kind: "responses", values: ["123456"] });
      await requeue(id, ask);
    });
    const reopened = await render(<SftpPage {...props} />);
    await reopened.getByRole("button", { name: /^Transfers / }).click();
    await reopened
      .getByRole("button", { name: action === "retry" ? /^Retry / : /^Resume / })
      .click();
    await reopened.getByLabelText("One-time code").fill("123456");
    await reopened.getByRole("button", { name: "Continue" }).click();
    await expect
      .poll(async () =>
        (await client.list(session, "/home/ops")).entries.some((e) => e.name === "Copy"),
      )
      .toBe(true);
  },
);

it("offers confirmed deletion only for an SSH destination", async () => {
  const client = fakeFiles();
  const localChange = vi.spyOn(client, "localChange");
  const remoteChange = vi.spyOn(client, "change");
  const page = await render(
    <SftpPage
      client={client}
      shell={shell}
      hosts={hosts}
      links={new Map()}
      target=""
      compact={false}
    />,
  );
  const dest = page.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("row").filter({ hasText: "notes.txt" }).click();
  await userEvent.keyboard("{Delete}");
  await dest.getByRole("button", { name: "Row actions" }).click();
  await expect.element(dest.getByRole("button", { name: "Rename" })).toBeVisible();
  await expect
    .element(dest.getByRole("button", { name: "Delete", exact: true }))
    .not.toBeInTheDocument();
  await expect
    .element(dest.getByRole("button", { name: "Confirm delete" }))
    .not.toBeInTheDocument();
  expect(localChange).not.toHaveBeenCalled();

  await choose(picker(dest, "Destination host"), "db");
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  const remoteFile = dest.getByRole("row").filter({ hasText: "app.log" });
  await remoteFile.click();
  await dest.getByRole("button", { name: "Row actions" }).click();
  await dest.getByRole("button", { name: "Delete", exact: true }).click();
  await expect.element(dest.getByText("Delete the file /home/ops/app.log on db?")).toBeVisible();
  expect(remoteChange).not.toHaveBeenCalled();
  await dest.getByRole("button", { name: "Confirm delete" }).click();
  await expect.element(remoteFile).not.toBeInTheDocument();
  expect(remoteChange).toHaveBeenCalledExactlyOnceWith(expect.any(Number), {
    kind: "removeFile",
    path: "/home/ops/app.log",
  });
  expect(localChange).not.toHaveBeenCalled();
});

it.each(["Permissions", "Rename", "Delete", "New folder"])(
  "discards a pending %s action when the remote session ends",
  async (action) => {
    const client = fakeFiles();
    const open = client.open.bind(client);
    let disconnected: (() => void) | undefined;
    vi.spyOn(client, "open").mockImplementation((host, ask, closed) => {
      disconnected = closed;
      return open(host, ask, closed);
    });
    const list = client.list.bind(client);
    vi.spyOn(client, "list").mockImplementation(async (session, path) => {
      const listing = await list(session, path);
      const config = {
        name: "config",
        kind: "file" as const,
        mode: path.endsWith("/deploy") ? 0o644 : 0o600,
        size: 8,
        modified: null,
      };
      return { ...listing, entries: [...listing.entries, config] };
    });
    const mutate = vi.spyOn(client, "change");
    const view = await render(
      <SftpPage
        client={client}
        shell={shell}
        target="db"
        hosts={hosts}
        links={new Map()}
        compact={false}
      />,
    );
    const pane = view.getByRole("region", { name: "Destination", exact: true });
    const connect = pane.getByRole("button", { name: "Connect to browse" });
    await connect.click();
    await pane.getByRole("row").filter({ hasText: "deploy" }).dblClick();
    await pane.getByRole("row").filter({ hasText: "config" }).click();
    if (action === "New folder") {
      await pane.getByRole("button", { name: action, exact: true }).click();
      await pane.getByLabelText("New folder name").fill("output");
    } else {
      await pane.getByRole("button", { name: "Row actions" }).click();
      await pane.getByRole("group").getByRole("button", { name: action, exact: true }).click();
    }
    const form = pane.getByRole("form", {
      name: action === "Permissions" ? "Change permissions" : "File action",
    });
    await expect.element(form).toBeVisible();
    const octal = pane.getByLabelText("Octal permissions").query();
    expect(octal instanceof HTMLInputElement ? octal.value : undefined).toBe(
      action === "Permissions" ? "644" : undefined,
    );
    if (!disconnected) throw new Error("missing browse observer");
    disconnected();
    await connect.click();
    await expect.element(pane.getByRole("row").filter({ hasText: "config" })).toBeVisible();
    const submit = form.getByRole("button", {
      name: action === "Delete" ? "Confirm delete" : "Apply",
    });
    if (submit.query()) await submit.click();
    expect(mutate).not.toHaveBeenCalled();
    await expect.element(form).not.toBeInTheDocument();
  },
);

function browseLinks(connection: ConnectionView): Map<string, LinkView> {
  return new Map([
    [
      "db",
      {
        kind: "status",
        connection,
        freshness: { kind: "live", atMs: 1 },
        unconfirmed: null,
      },
    ],
  ]);
}

it("shows the open SFTP session while the host is still connecting", async () => {
  const client = fakeFiles();
  const props = { client, shell, target: "db", hosts, compact: false };
  const view = await render(
    <SftpPage {...props} links={browseLinks({ kind: "connecting", syncing: false })} />,
  );
  const pane = view.getByRole("region", { name: "Destination", exact: true });
  const host = pane.getByRole("button", { name: "Destination host", exact: true });
  await expect.element(host).toHaveTextContent("db (connecting)");
  await pane.getByRole("button", { name: "Connect to browse" }).click();
  await expect.element(pane.getByText("Connected", { exact: true })).toBeVisible();
  await expect.element(host.getByText("db", { exact: true })).toBeVisible();
});

it("opens a pane for a supervised connection and clears the listing after link removal", async () => {
  const client = fakeFiles();
  const props = { client, shell, target: "db", hosts, compact: false };
  const view = await render(<SftpPage {...props} links={browseLinks({ kind: "connected" })} />);
  const pane = view.getByRole("region", { name: "Destination", exact: true });
  await expect.element(pane.getByRole("grid")).toBeVisible();
  await view.rerender(<SftpPage {...props} links={new Map()} />);
  await expect.element(pane.getByText("Not connected", { exact: true })).toBeVisible();
  await expect.element(pane.getByRole("grid")).not.toBeInTheDocument();
});

it("preserves a permission change made in the other pane when applying the original mode", async () => {
  const client = fakeFiles();
  const change = vi.spyOn(client, "change");
  const view = await render(
    <SftpPage
      client={client}
      shell={shell}
      target="db"
      hosts={hosts}
      links={new Map()}
      compact={false}
    />,
  );
  const source = view.getByRole("region", { name: "Source", exact: true });
  const dest = view.getByRole("region", { name: "Destination", exact: true });
  await choose(picker(source, "Source host"), "db");
  const openPermissions = async (pane: typeof source) => {
    await pane.getByRole("button", { name: "Connect to browse" }).click();
    await pane.getByRole("row").filter({ hasText: "app.log" }).click();
    await pane.getByRole("button", { name: "Row actions" }).click();
    await pane.getByRole("group").getByRole("button", { name: "Permissions", exact: true }).click();
  };
  await openPermissions(source);
  await openPermissions(dest);
  await expect.element(source.getByLabelText("Octal permissions")).toHaveValue("644");
  await dest.getByLabelText("Octal permissions").fill("600");
  await dest.getByRole("button", { name: "Apply" }).click();
  await expect
    .element(dest.getByRole("gridcell", { name: "rw-------", exact: true }))
    .toBeVisible();
  await source.getByRole("button", { name: "Apply" }).click();
  await expect.element(source.getByLabelText("Octal permissions")).not.toBeInTheDocument();
  expect(change).toHaveBeenCalledTimes(1);
  await source.getByRole("button", { name: "Refresh" }).click();
  await expect
    .element(source.getByRole("gridcell", { name: "rw-------", exact: true }))
    .toBeVisible();
});

it("invalidates an idle standalone pane on transport closure without a refresh", async () => {
  const client = fakeFiles();
  const original = client.open.bind(client);
  let disconnected: (() => void) | undefined;
  vi.spyOn(client, "open").mockImplementation((host, ask, closed) => {
    disconnected = closed;
    return original(host, ask, closed);
  });
  const page = await render(
    <SftpPage
      client={client}
      shell={shell}
      target="db"
      hosts={hosts}
      links={new Map()}
      compact={false}
    />,
  );
  const pane = page.getByRole("region", { name: "Destination", exact: true });
  await pane.getByRole("button", { name: "Connect to browse" }).click();
  await pane.getByRole("row").filter({ hasText: "app.log" }).click();
  const copy = page.getByRole("button", { name: "Copy selected to Source" });
  await expect.element(copy).toBeEnabled();
  if (!disconnected) throw new Error("missing connection observer");
  const prior = disconnected;
  prior();
  await expect.element(pane.getByText("Not connected", { exact: true })).toBeVisible();
  await expect.element(pane.getByRole("grid")).not.toBeInTheDocument();
  await expect.element(copy).toBeDisabled();
  await pane.getByRole("button", { name: "Connect to browse" }).click();
  await expect.element(pane.getByRole("grid")).toBeVisible();
  prior();
  await expect.element(pane.getByText("Connected", { exact: true })).toBeVisible();
});

it("clears a lost standalone browse session and reconnects from the same pane", async () => {
  const client = fakeFiles(),
    close = vi.spyOn(client, "close"),
    open = vi.spyOn(client, "open");
  const page = await render(
    <SftpPage
      client={client}
      shell={shell}
      target="db"
      hosts={hosts}
      links={new Map()}
      compact={false}
    />,
  );
  const pane = page.getByRole("region", { name: "Destination", exact: true });
  await pane.getByRole("button", { name: "Connect to browse" }).click();
  await expect.element(pane.getByRole("grid")).toBeVisible();
  vi.spyOn(client, "list").mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "The SFTP connection closed" }),
  );
  await pane.getByRole("button", { name: "Refresh" }).click();
  await expect.element(pane.getByRole("alert")).toHaveTextContent("The SFTP connection closed");
  await expect.element(pane.getByRole("grid")).not.toBeInTheDocument();
  await expect.element(pane.getByText("Not connected", { exact: true })).toBeVisible();
  expect(close).toHaveBeenCalledOnce();
  await pane.getByRole("button", { name: "Connect to browse" }).click();
  await expect.element(pane.getByRole("grid")).toBeVisible();
  expect(open).toHaveBeenCalledTimes(2);
});

it.each(["cancel", "withdraw"] as const)(
  "clears the challenge form when the first queued prompt ends by %s",
  async (action) => {
    const client = fakeFiles();
    const abort = new AbortController();
    const answers: unknown[] = [];
    vi.spyOn(client, "open").mockImplementation(async (_host, ask) => {
      const show = (endpoint: string, echo: boolean, signal?: AbortSignal) =>
        ask(
          {
            kind: "keyboardInteractive",
            endpoint,
            name: "MFA",
            instructions: "",
            fields: [{ text: "Code", echo }],
          },
          signal,
        );
      answers.push(
        ...(await Promise.all([show("first", false, abort.signal), show("second", true)])),
      );
      throw Error("End fixture");
    });
    const page = await render(
      <SftpPage
        client={client}
        shell={shell}
        target="db"
        hosts={hosts}
        links={new Map()}
        compact={false}
      />,
    );
    await page.getByRole("button", { name: "Connect to browse" }).click();
    await page.getByLabelText("Code", { exact: true }).fill("first-only");
    if (action === "cancel")
      await page.getByRole("button", { name: "Cancel", exact: true }).click();
    else abort.abort();
    await expect.element(page.getByLabelText("Code", { exact: true })).toHaveValue("");
    await page.getByLabelText("Code", { exact: true }).fill("second-only");
    await page.getByRole("button", { name: "Continue", exact: true }).click();
    await expect
      .poll(() => answers)
      .toEqual([{ kind: "cancel" }, { kind: "responses", values: ["second-only"] }]);
  },
);

it("refreshes the destination when open details read the completion before the panes", async () => {
  const client = fakeFiles({ historyKeep: 0, tickMs: 25 });
  const ack = vi.spyOn(client, "ackTransfers");
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  try {
    const page = await render(
      <SftpPage
        client={client}
        shell={{ hostActions: { unlockVaultThen: () => {} } }}
        hosts={[{ id: "db", label: "db", protocol: "ssh" }]}
        target="db"
        links={new Map()}
        compact={false}
        initialQueueOpen
      />,
    );
    const source = page.getByRole("region", { name: "Source", exact: true });
    const dest = page.getByRole("region", { name: "Destination", exact: true });
    await dest.getByRole("button", { name: "Connect to browse" }).click();
    await vi.advanceTimersByTimeAsync(500);
    await source.getByRole("row").filter({ hasText: "notes.txt" }).click();
    await page.getByRole("button", { name: "Copy selected to Destination" }).click();
    await vi.advanceTimersByTimeAsync(2500);
    expect(ack).toHaveBeenCalledTimes(1);
    expect(await client.transfers()).toEqual([]);
    await expect.element(dest.getByRole("row").filter({ hasText: "notes.txt" })).toBeVisible();
  } finally {
    vi.useRealTimers();
  }
});
