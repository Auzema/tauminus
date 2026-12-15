// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { SftpPage } from "@/features/files/SftpPage.tsx";
import { sharedQueue } from "@/features/files/shared-queue.ts";
import { MAX_SHOWN } from "@/features/terminal/visible-text.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { PhoneTransfers } from "./PhoneTransfers.tsx";

function latch() {
  let release!: () => void;
  const wait = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { wait, release };
}

it("reads the phone's transfer on return without restarting it or leaving the browser", async () => {
  // A suspended webview need not deliver any interval ticks before it becomes visible.
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  const files = fakeFiles();
  const hosts = fakeHosts();
  const host = (await hosts.saveHost({ label: "Build", address: "build.test" })).hosts[0]!.id;
  const sessions = { ...fakeSessions };
  const sessionOpen = vi.spyOn(sessions, "open");
  const shell = new Workbench({
    sessions,
    hosts,
    vault: fakeVault(),
    files,
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  const visibility = vi.spyOn(document, "visibilityState", "get");
  const show = (state: DocumentVisibilityState) => {
    visibility.mockReturnValue(state);
    document.dispatchEvent(new Event("visibilitychange"));
  };
  try {
    await shell.hosts.load();
    const open = vi.spyOn(files, "open");
    const upload = vi.spyOn(files, "upload");
    const resume = vi.spyOn(files, "resume");
    const retry = vi.spyOn(files, "retry");
    const read = vi.spyOn(files, "transfers");
    const { id } = await files.open(host, async () => ({ kind: "cancel" }));
    const job = await files.upload(id, "/home/me/notes.txt", "/home/ops", false);
    const phone = await render(<PhoneTransfers shell={shell} host={host} />);
    await expect.element(phone.getByRole("button", { name: "Pause notes.txt" })).toBeVisible();
    read.mockClear();
    show("hidden");
    await files.pause(job);
    expect(read).not.toHaveBeenCalled();
    show("visible");
    expect(read).toHaveBeenCalledTimes(1);
    await expect.element(phone.getByRole("button", { name: "Resume notes.txt" })).toBeVisible();

    await phone.getByRole("button", { name: "New transfer" }).click();
    const back = phone.getByRole("button", { name: "Back to transfers" });
    await expect.element(back).toHaveFocus();
    await expect.element(phone.getByRole("row").filter({ hasText: "notes.txt" })).toBeVisible();
    read.mockClear();
    show("hidden");
    show("visible");
    expect(read).toHaveBeenCalledTimes(1);
    await expect.element(back).toHaveFocus();
    expect(open).toHaveBeenCalledTimes(1);
    expect(upload).toHaveBeenCalledTimes(1);
    expect(resume).not.toHaveBeenCalled();
    expect(retry).not.toHaveBeenCalled();
    expect(sessionOpen).not.toHaveBeenCalled();
    await phone.unmount();
    read.mockClear();
    show("hidden");
    show("visible");
    expect(read).not.toHaveBeenCalled();
  } finally {
    visibility.mockRestore();
    shell.dispose();
    vi.useRealTimers();
  }
});

it("shows the recorded original on the standalone phone transfer queue while offline", async () => {
  const files = fakeFiles();
  const opens = vi.spyOn(files, "open");
  const hosts = fakeHosts();
  const saved = await hosts.saveHost({ label: "Archive", address: "archive.test" });
  const host = saved.hosts[0]!.id;
  const original = "/srv/report.tauminus-old-0000000000000001";
  const localRow = {
    kind: "local" as const,
    record: "/state/old.local-swap",
    destination: "/saved/report",
    original: "/saved/.tauminus-replace-abc/original/report",
    published: false,
  };
  const remoteRow = {
    kind: "remote" as const,
    record: "/state/remote.copy.swap",
    host,
    destination: "/srv/report",
    original,
    published: false,
  };
  const report = vi.spyOn(files, "transferRecovery").mockResolvedValue([remoteRow, localRow]);
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts,
    vault: fakeVault(),
    files,
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    await shell.hosts.load();
    const phone = await render(<PhoneTransfers shell={shell} host={host} />);
    const recovery = phone.getByRole("region", { name: "Interrupted replacements" });
    await expect.element(recovery.getByText(original, { exact: true })).toBeVisible();
    await expect.element(recovery.getByText("/srv/report", { exact: true })).toBeVisible();
    await expect.element(recovery.getByText(remoteRow.record, { exact: true })).toBeVisible();
    await expect.element(recovery.getByText(localRow.original, { exact: true })).toBeVisible();
    report.mockResolvedValue([remoteRow]);
    await recovery.getByRole("button", { name: "Refresh recovery records" }).click();
    await expect
      .element(recovery.getByText(localRow.original, { exact: true }))
      .not.toBeInTheDocument();
    await expect.element(recovery.getByText(original, { exact: true })).toBeVisible();
    expect(recovery.element().textContent).toContain("Archive");
    expect(recovery.element().textContent).toContain("Publication was not confirmed.");
    await expect.element(phone.getByRole("button", { name: "New transfer" })).toBeVisible();
    expect(opens).not.toHaveBeenCalled();
    await phone.unmount();
  } finally {
    shell.dispose();
  }
});

it("restarts with the phone's chosen name and omits a file skipped while the restart form is open", async () => {
  const files = fakeFiles({ tickMs: 10, steps: 1, failOnce: ["retry.log"] });
  const hosts = fakeHosts();
  const saved = await hosts.saveHost({ label: "Build", address: "one.example" });
  const host = saved.hosts[0]!.id;
  const inventory = await hosts.saveHost({ label: "Build", address: "two.example" });
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts,
    vault: fakeVault(),
    files,
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  const pendingEnqueue = latch();
  const allowEnqueue = latch();
  const allowPoll = latch();
  try {
    await shell.hosts.load();
    const { id: session } = await files.open(host, async () => ({ kind: "cancel" }));
    const path = "/home/ops";
    const namesAndSizes = async (folder: string) =>
      Object.fromEntries(
        (await files.list(session, folder)).entries.map((entry) => [entry.name, entry.size]),
      );
    await files.download(session, path + "/app.log", "/home/me", false);
    await expect
      .poll(async () => (await files.localList("/home/me")).entries.map((e) => e.name))
      .toContain("app.log");
    await files.localChange({ kind: "rename", from: "/home/me/app.log", to: "/home/me/retry.log" });
    await files.localChange({
      kind: "rename",
      from: "/home/me/photos/cat.jpg",
      to: "/home/me/cat.jpg",
    });
    const copyFile = files.copyFile.bind(files);
    vi.spyOn(files, "copyFile").mockImplementation(async (spec) => {
      if (spec.name === "cat.jpg") {
        // Both names arrive after the initial collision check.
        await files.change(session, {
          kind: "rename",
          from: path + "/app.log",
          to: path + "/notes.txt",
        });
        await files.change(session, {
          kind: "rename",
          from: path + "/deploy/run.sh",
          to: path + "/cat.jpg",
        });
      }
      if (spec.name === "retry.log") {
        pendingEnqueue.release();
        await allowEnqueue.wait;
      }
      return copyFile(spec);
    });
    const desktop = () =>
      render(
        <SftpPage
          client={files}
          shell={shell}
          target={host}
          hosts={inventory.hosts}
          links={new Map()}
          compact={false}
          initialQueueOpen
        />,
      );
    const first = await desktop();
    await first
      .getByRole("region", { name: "Destination", exact: true })
      .getByRole("button", { name: "Connect to browse" })
      .click();
    const source = first.getByRole("region", { name: "Source", exact: true });
    await source.getByRole("row").filter({ hasText: "cat.jpg" }).click();
    await source
      .getByRole("row")
      .filter({ hasText: "notes.txt" })
      .click({ modifiers: ["Control"] });
    await source
      .getByRole("row")
      .filter({ hasText: "retry.log" })
      .click({ modifiers: ["Control"] });
    await first.getByRole("button", { name: "Copy selected to Destination" }).click();
    await pendingEnqueue.wait;
    await first.unmount();

    const phone = await render(<PhoneTransfers shell={shell} host={host} />);
    const keep = phone.getByRole("button", { name: "Keep both notes.txt" });
    await expect
      .element(keep)
      .toHaveAccessibleDescription(
        "/home/me/notes.txt → Build [" + host + "]: /home/ops/notes.txt",
      );
    const read = files.transfers.bind(files);
    const pollStarted = latch();
    vi.spyOn(files, "transfers").mockImplementationOnce(async () => {
      const stale = await read();
      pollStarted.release();
      await allowPoll.wait;
      return stale;
    });
    const queue = sharedQueue(files, () => {});
    const poll = queue.refreshQueue();
    await pollStarted.wait;
    await keep.click();
    await expect
      .poll(() => namesAndSizes(path))
      .toMatchObject({ "notes.txt": 5000000, "notes (1).txt": 1200 });
    allowPoll.release();
    await poll;
    await expect
      .poll(() => queue.getSnapshot().transfers.map((row) => row.name))
      .toContain("notes (1).txt");
    allowEnqueue.release();
    await phone.unmount();

    const reopened = await desktop();
    const dest = reopened.getByRole("region", { name: "Destination", exact: true });
    await dest.getByRole("button", { name: "Connect to browse" }).click();
    await reopened.getByRole("button", { name: "Restart group in a new folder" }).click();
    const form = reopened.getByRole("form", { name: "Restart transfer group" });
    await form.getByLabelText("New folder name").fill("Recovered");
    await reopened.getByRole("button", { name: "Skip cat.jpg" }).click();
    await expect
      .poll(() => queue.getSnapshot().transfers.find((row) => row.name === "cat.jpg")?.status.kind)
      .toBe("skipped");
    await form.getByRole("button", { name: "Restart copy" }).click();
    await expect.poll(async () => (await namesAndSizes(path))["Recovered"]).toBe(0);
    expect(await namesAndSizes(path + "/Recovered")).toEqual({
      "notes (1).txt": 1200,
      "retry.log": 5000000,
    });
    expect(await namesAndSizes(path)).toMatchObject({
      "cat.jpg": 300,
      "notes.txt": 5000000,
      "notes (1).txt": 1200,
    });
  } finally {
    allowPoll.release();
    allowEnqueue.release();
    shell.dispose();
  }
}, 30000);

it("escapes and bounds queue error alerts on the standalone phone transfer queue", async () => {
  const files = fakeFiles();
  const hosts = fakeHosts();
  const saved = await hosts.saveHost({ label: "Archive", address: "archive.test" });
  const host = saved.hosts[0]!.id;
  const hostile = `<b>err</b>\u0007\u0085\u202e\u206a\u0600${"q".repeat(MAX_SHOWN + 50)}`;
  vi.spyOn(files, "open").mockRejectedValueOnce(new Error(hostile));
  const queue = sharedQueue(files, () => {});
  await queue.open();
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts,
    vault: fakeVault(),
    files,
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    await shell.hosts.load();
    const phone = await render(<PhoneTransfers shell={shell} host={host} />);
    const alert = phone.getByRole("alert");
    await expect.element(alert).toBeVisible();
    const text = alert.element().textContent ?? "";
    expect(text).toContain("<b>err</b>^G<U+0085><U+202E><U+206A><U+0600>");
    expect(text).toMatch(/… \d+ more characters$/u);
    expect(text.length).toBeLessThan(MAX_SHOWN + 100);
    expect(alert.element().querySelectorAll("b, img, script")).toHaveLength(0);
    await phone.unmount();
  } finally {
    shell.dispose();
  }
});
