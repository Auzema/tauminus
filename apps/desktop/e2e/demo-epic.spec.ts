// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import type { Seed } from "../src/ipc/fake-seed.ts";
import { expectCleanBrowserStorage } from "./fixtures/browser-storage.ts";
import { demoRepository } from "./fixtures/demo-repository.ts";
import { frame, settings } from "./pages/index.ts";

test.use({ hasTouch: true, serviceWorkers: "block" });

test("the project keeps its tmux session through a guard review, commit, transfer, preview and postponed update", async ({
  page,
  baseURL,
}, info) => {
  test.setTimeout(120_000);
  if (!baseURL) throw new Error("The fixture server needs a base URL");
  const origin = new URL(baseURL).origin;
  const external: string[] = [];
  await page.context().route(
    (url) => /^https?:$/u.test(url.protocol) && url.origin !== origin,
    async (route) => {
      external.push(new URL(route.request().url()).origin);
      return route.abort();
    },
  );
  await page.context().routeWebSocket(
    (url) => url.origin.replace(/^ws/u, "http") !== origin,
    async (socket) => {
      external.push(new URL(socket.url()).origin);
      await socket.close();
    },
  );

  const host = "dev-box";
  const commandMarker = "fixture-228-private-review";
  const readme = "# Demo\n";
  const repository = await demoRepository(page, info.outputPath("repository"), readme);
  repository.finishSave();
  const seed: Seed = {
    groups: [],
    hosts: [{ id: host, label: host, address: "reconnect.test" }],
    projects: [{ host, name: "demo", path: "/srv/demo" }],
    files: [
      { project: "project-1", name: "README.md", bytes: [...new TextEncoder().encode(readme)] },
    ],
    runtimes: {
      [host]: {
        instance: "tmux:4242:1700000000",
        sessions: [
          {
            id: "$0",
            witness: 1700000020,
            name: "build",
            windows: [{ index: 0, name: "editor", panes: 1, startDir: "/srv/demo" }],
            placement: { kind: "project", projectId: "project-1", confirmed: false },
          },
        ],
      },
    },
  };
  await page.addInitScript((fixture) => {
    window.tauminusSeed = fixture;
    localStorage.setItem("e2e.tauminus.update", "1");
  }, seed);
  await page.goto("/", { waitUntil: "domcontentloaded" });
  const ui = frame(page);
  const projectPlace = `demo on ${host}`;
  const expectWorkspace = async (statusHost = host) => {
    await expect(ui.statusBar.getByText(statusHost, { exact: true })).toBeVisible();
    await expect(ui.statusBar.getByText("demo", { exact: true })).toBeVisible();
  };
  await ui.connectHost(host);
  await expect(ui.focusedScreen).toContainText("Welcome to reconnect.test");
  await expect(ui.statusBar.getByText(host, { exact: true })).toBeVisible();
  await ui.project("demo").getByRole("button", { name: "Show tabs in demo" }).click();
  await ui.hostAction(host, "Rescan sessions");
  await ui.hostTree.getByRole("button", { name: "Attach tmux session build" }).click();
  await expect(ui.focusedScreen).toContainText("window 0: editor");

  const attached = () =>
    page.evaluate(
      (id) =>
        window.tauminusFakeRuntime
          ?.inventory(id)
          .sessions.filter((session) => session.attached > 0)
          .map(({ instance, id: runtimeId, witness }) => ({ instance, runtimeId, witness })),
      host,
    );
  const expected = [{ instance: "tmux:4242:1700000000", runtimeId: "$0", witness: 1700000020 }];
  await expect.poll(attached).toEqual(expected);
  await expectWorkspace();
  const attachedPane = await ui.focusedPane.getAttribute("data-pane-id");
  if (!attachedPane) throw new Error("The attached tmux pane has no ID");
  const terminalTab = ui.tabs.filter({
    has: page.getByRole("img", { name: "tmux session on dev-box" }),
  });
  await test.step("Review and deny a held tool call from the attached project", async () => {
    const command = `pwd # ${commandMarker}`;
    const call = await page.evaluate(
      ({ hostId, line }) => {
        const guard = window.tauminusFakeGuard;
        const inventory = window.tauminusFakeRuntime?.inventory(hostId);
        const session = inventory?.sessions.find((row) => row.attached > 0);
        const cwd = session?.windows[0]?.startDir;
        if (!guard || !session || !cwd) throw new Error("Missing attached project fixture");
        guard.setHost(hostId, { installed: true });
        guard.startBroker(hostId);
        return guard.hold(hostId, {
          agent: "project-agent",
          cwd,
          command: line,
          session: session.name,
        });
      },
      { hostId: host, line: command },
    );
    const held = page.getByRole("button", { name: "1 held tool call", exact: true });
    await held.click();
    await page
      .getByRole("dialog", { name: "Needs input" })
      .getByRole("button", { name: /project-agent.*Permission/u })
      .click();
    const review = page.getByRole("dialog", { name: "Review held tool call" });
    await expect(review.getByText(host, { exact: true })).toBeVisible();
    await expect(review.getByText("Working directory /srv/demo", { exact: true })).toBeVisible();
    await expect(review.getByText(command, { exact: true })).toBeVisible();
    expect(await page.evaluate(() => window.tauminusFakeGuard?.answers)).toEqual([]);
    await review.getByRole("button", { name: "Deny", exact: true }).click();
    await expect(review).toBeHidden();
    await expect(held).toBeHidden();
    await expectWorkspace();
    expect(await page.evaluate(() => window.tauminusFakeGuard?.answers)).toEqual([
      {
        hostId: host,
        run: call.run,
        id: call.id,
        revision: call.revision,
        decision: "deny",
        confirmName: null,
      },
    ]);
    await expect(terminalTab).toHaveAttribute("aria-selected", "true");
    await expect(ui.focusedScreen).toContainText("window 0: editor");
    await expect.poll(attached).toEqual(expected);
  });

  await test.step("Save and commit from the attached project", async () => {
    const inspector = page.getByRole("region", { name: "Project Inspector" });
    await inspector.getByRole("tab", { name: "Files" }).click();
    await inspector.locator('[data-file-path="README.md"]').click();
    const editor = page.getByRole("textbox", { name: "Edit README.md" });
    await expect(editor).toHaveText("# Demo");
    await expectWorkspace();
    await editor.press("ControlOrMeta+End");
    const line = "Checked the project session.";
    await page.keyboard.insertText(line + "\n");
    await expect.poll(repository.contents).toBe(readme + line + "\n");
    await inspector.getByRole("tab", { name: "Changes" }).click();
    // With nothing staged, every tracked change starts included in the commit.
    await expect(
      inspector.getByRole("checkbox", { name: "Include README.md in the commit", exact: true }),
    ).toBeChecked();
    await inspector
      .getByRole("textbox", { name: "Commit message for main" })
      .fill("Record session check");
    await inspector.getByRole("button", { name: "Commit", exact: true }).click();
    await expect(inspector.getByText("Working tree clean")).toBeVisible();
    expect(await repository.git("show", "HEAD:README.md")).toBe(readme + line + "\n");
    expect(await repository.git("log", "-1", "--format=%s")).toBe("Record session check\n");
    await expectWorkspace();
    await expect.poll(attached).toEqual(expected);
  });

  await test.step("Transfer a file and read it in the destination", async () => {
    await ui.hostAction(host, "Files");
    const tools = page.getByRole("dialog", { name: "Host tools" });
    const source = tools.getByRole("region", { name: "Source", exact: true });
    const destination = tools.getByRole("region", { name: "Destination", exact: true });
    const sourceHost = source.getByRole("button", { name: "Source host", exact: true });
    const destinationHost = destination.getByRole("button", {
      name: "Destination host",
      exact: true,
    });
    await expect(sourceHost).toBeVisible();
    await expect(sourceHost).toHaveText("This computer");
    await expect(destinationHost).toBeVisible();
    await expect(destinationHost).toHaveText(host);
    const connect = destination.getByRole("button", { name: "Connect to browse" });
    if (await connect.isVisible()) await connect.click();
    await expect(destination.getByText("app.log", { exact: true })).toBeVisible();
    await expect(destination.getByRole("row").filter({ hasText: "notes.txt" })).toHaveCount(0);
    await source.getByRole("row").filter({ hasText: "notes.txt" }).click();
    await tools.getByRole("button", { name: "Copy selected to Destination" }).click();
    await expect(destination.getByRole("row").filter({ hasText: "notes.txt" })).toBeVisible();
    await tools.getByRole("button", { name: "Close", exact: true }).click();
    await expectWorkspace();
    await expect.poll(attached).toEqual(expected);
  });

  await test.step("Follow a project tunnel into its preview", async () => {
    await ui.project("demo").press("Shift+F10");
    await page.getByRole("menuitem", { name: /^New tab/u }).click();
    await page.getByRole("menuitem", { name: /^Web preview/u }).click();
    const preview = page.getByRole("region", { name: "Web preview for demo" });
    await preview.getByRole("button", { name: "Add forward" }).click();
    const tools = page.getByRole("dialog", { name: "Host tools" });
    const form = tools.getByRole("form", { name: "New tunnel" });
    await form.getByLabel(/^Name/).fill("Demo service");
    await form.getByLabel(/^Listen port/).fill("4310");
    await form.getByLabel(/^Target/).fill("localhost:3000");
    await form.getByRole("button", { name: "Save", exact: true }).click();
    await tools
      .getByRole("listitem", { name: "Demo service" })
      .getByRole("button", { name: "Open preview" })
      .click();
    await preview.getByRole("button", { name: "Start forward" }).click();
    await expect(preview.getByRole("textbox", { name: "Preview address" })).toHaveValue(
      /^http:\/\/127\.0\.0\.1:\d+\/$/u,
    );
    await expectWorkspace(`Web preview on ${host}`);
    await terminalTab.click();
    await expectWorkspace();
    await expect(ui.focusedScreen).toContainText("window 0: editor");
    await expect.poll(attached).toEqual(expected);
  });

  const prefs = settings(page);
  await prefs.openFromAppMenu();
  await expect(prefs.dialog).toBeVisible();
  await prefs.group("About & diagnostics");
  await prefs.dialog.getByRole("button", { name: "View diagnostics" }).click();
  const diagnostics = prefs.dialog.getByLabel("Diagnostics", { exact: true });
  await expect(diagnostics).toContainText("Hosts: 1 (1 SSH)");
  const report = await diagnostics.innerText();
  for (const privateText of [commandMarker, "reconnect.test", "/srv/demo"]) {
    expect(report).not.toContain(privateText);
  }
  await expect.poll(attached).toEqual(expected);
  await page.keyboard.press("Escape");
  await expect(prefs.dialog).toHaveCount(0);
  await expectWorkspace();
  await expect(ui.focusedScreen).toContainText("window 0: editor");
  await expect.poll(attached).toEqual(expected);
  await test.step("Postpone the fixture update with the project still open", async () => {
    await page.getByTestId("update-status-mark").click();
    const update = prefs.dialog.getByRole("region", { name: "Application update" });
    await update.getByRole("button", { name: "Download 9.9.9" }).click();
    await expect(update).toContainText("Ready to restart.");
    await update.getByRole("button", { name: "Later", exact: true }).click();
    await expect(update).toContainText("Ready to restart, postponed.");
    const receipt = await page.evaluate(() => ({
      postponed: localStorage.getItem("e2e.tauminus.postponed"),
      restarted: localStorage.getItem("e2e.tauminus.restarted"),
    }));
    expect(receipt).toEqual({ postponed: "9.9.9", restarted: null });
    await expect.poll(attached).toEqual(expected);
  });
  await test.step("Edit and commit from the phone and return to the attached terminal", async () => {
    await page.keyboard.press("Escape");
    await expect(prefs.dialog).toHaveCount(0);
    await expectWorkspace();
    await page.setViewportSize({ width: 390, height: 844 });
    const nav = page.getByRole("navigation", { name: "Workspace views" });
    await nav.getByRole("button", { name: "More", exact: true }).tap();
    await expect(nav.getByRole("button", { name: "More", exact: true })).toHaveAttribute(
      "aria-current",
      "page",
    );
    await expect(ui.header.getByRole("heading", { name: "More", exact: true })).toBeVisible();
    const projectTools = page.getByRole("region", { name: projectPlace, exact: true });
    const desktopCommit = await repository.git("rev-parse", "HEAD");
    const desktopText = await repository.contents();
    const phoneText = desktopText + "Reviewed from the phone.\n";
    await projectTools.getByRole("button", { name: "Files", exact: true }).tap();
    const location = page.getByRole("navigation", { name: "File location" });
    await expect(location.getByText(host, { exact: true })).toBeVisible();
    await expect(location.getByText("demo", { exact: true })).toBeVisible();
    const editor = page.getByRole("textbox", { name: "Edit README.md" });
    await expect(editor).toContainText("Checked the project session.");
    await editor.press("ControlOrMeta+End");
    await page.keyboard.insertText("Reviewed from the phone.\n");
    await expect.poll(repository.contents).toBe(phoneText);
    await page.getByRole("button", { name: "Back to Files", exact: true }).tap();
    await page.getByRole("button", { name: "Back to More", exact: true }).tap();
    await projectTools.getByRole("button", { name: "Changes", exact: true }).tap();
    const inspector = page.getByRole("region", { name: "Project Inspector" });
    await expect(
      inspector.getByRole("checkbox", { name: "Include README.md in the commit", exact: true }),
    ).toBeChecked();
    const message = "Record phone review";
    await inspector.getByRole("textbox", { name: "Commit message for main" }).fill(message);
    await inspector.getByRole("button", { name: "Commit", exact: true }).tap();
    await expect(inspector.getByText("Working tree clean")).toBeVisible();
    expect(await repository.git("rev-parse", "HEAD^")).toBe(desktopCommit);
    expect(await repository.git("log", "-1", "--format=%s")).toBe(message + "\n");
    expect(await repository.git("show", "HEAD:README.md")).toBe(phoneText);
    await expect.poll(attached).toEqual(expected);
    await page.getByRole("button", { name: "Back to More", exact: true }).tap();
    await expect(projectTools).toBeVisible();
    await nav.getByRole("button", { name: "Terminal", exact: true }).tap();
    await expect(
      page.getByRole("banner").getByText(`demo on ${host}`, { exact: true }),
    ).toBeVisible();
    await expect(ui.statusBar.getByText(host, { exact: true })).toBeVisible();
    await expect(ui.statusBar.getByText("demo", { exact: true })).toBeVisible();
    await expect(ui.focusedPane).toHaveAttribute("data-pane-id", attachedPane);
    await expect(ui.focusedPane).toBeInViewport();
    await expect(ui.focusedScreen).toBeVisible();
    await expect(ui.focusedScreen).toContainText("window 0: editor");
    await expect.poll(attached).toEqual(expected);
  });
  await test.step("Download the host log from the phone and reopen the local destination", async () => {
    const nav = page.getByRole("navigation", { name: "Workspace views" });
    await nav.getByRole("button", { name: "More", exact: true }).tap();
    const projectTools = page.getByRole("region", { name: projectPlace, exact: true });
    await projectTools.getByRole("button", { name: "Transfers", exact: true }).tap();
    const transfers = page.getByRole("main", { name: "Transfers" });
    await transfers.getByRole("button", { name: "New transfer" }).tap();
    const source = transfers.getByRole("region", { name: "Source", exact: true });
    await source.getByRole("button", { name: "Source host", exact: true }).tap();
    await page.getByRole("option", { name: host, exact: true }).tap();
    await expect(source.getByRole("textbox", { name: "Source path" })).toHaveValue("/home/ops");
    const log = source.getByRole("row").filter({ hasText: "app.log" });
    await expect(log.getByRole("gridcell", { name: "5.0 MB" })).toBeVisible();
    const sourceBytes = await page.evaluate(() =>
      window.tauminusFileSize?.("remote", "/home/ops/app.log"),
    );
    expect(sourceBytes).toBe(5_000_000);
    await transfers.getByRole("button", { name: "Next: destination" }).tap();
    const dest = transfers.getByRole("region", { name: "Destination", exact: true });
    const destHost = dest.getByRole("button", { name: "Destination host", exact: true });
    await destHost.tap();
    await page.getByRole("option", { name: "This computer", exact: true }).tap();
    const destPath = dest.getByRole("textbox", { name: "Destination path" });
    const received = dest.getByRole("row").filter({ hasText: "app.log" });
    await expect(destPath).toHaveValue("/home/me");
    await expect(dest.getByText("notes.txt", { exact: true })).toBeVisible();
    await expect(received).toHaveCount(0);
    await transfers.getByRole("button", { name: "Next: files" }).tap();
    await log.tap();
    await transfers.getByRole("button", { name: "Next: review" }).tap();
    await expect(transfers.getByRole("definition")).toHaveText([
      host + ":/home/ops",
      "This computer:/home/me",
      "app.log",
    ]);
    await transfers.getByRole("button", { name: "Start transfer" }).tap();
    await transfers.getByRole("button", { name: "Back to transfers" }).tap();
    const row = transfers.getByRole("listitem").filter({ hasText: "app.log" });
    await expect(row.getByText("Completed", { exact: true })).toBeVisible();
    await row.getByRole("button", { name: "Reveal app.log in destination" }).tap();
    await expect(destHost).toHaveAttribute("data-value", "");
    await expect(destHost).toContainText("This computer");
    await expect(destPath).toHaveValue("/home/me");
    await expect(received).toHaveAttribute("aria-selected", "true");
    await expect(received.getByRole("gridcell", { name: "5.0 MB" })).toBeVisible();
    expect(await page.evaluate(() => window.tauminusFileSize?.("local", "/home/me/app.log"))).toBe(
      sourceBytes,
    );
    await nav.getByRole("button", { name: "Terminal", exact: true }).tap();
    await expectWorkspace();
    await expect(ui.focusedPane).toHaveAttribute("data-pane-id", attachedPane);
    await expect(ui.focusedScreen).toContainText("window 0: editor");
    await expect.poll(attached).toEqual(expected);
  });
  await test.step("Restart the project forward and visit its service from the phone", async () => {
    const nav = page.getByRole("navigation", { name: "Workspace views" });
    const tabsButton = ui.header.getByRole("button", { name: /^Show \d+ tabs$/u });
    const tabs = page.getByRole("dialog", { name: "Tabs in demo" });
    await tabsButton.tap();
    const originalTab = await tabs.locator('button[aria-current="page"]').innerText();
    await tabs.getByRole("button", { name: originalTab, exact: true }).tap();

    await ui.statusBar.getByRole("button", { name: "1 tunnel", exact: true }).tap();
    const tools = page.getByRole("dialog", { name: "Host tools" });
    const service = tools.getByRole("listitem", { name: "Demo service", exact: true });
    await expect(service.getByText("Running", { exact: true })).toBeVisible();
    await expect(service.locator("code")).toHaveText("localhost:4310 → dev-box:3000");
    await expect(service.getByText("Project · demo", { exact: true })).toBeVisible();
    await service.getByRole("button", { name: "Stop", exact: true }).tap();
    await expect(service.getByRole("button", { name: "Start", exact: true })).toBeVisible();
    await service.getByRole("button", { name: "Open preview", exact: true }).tap();
    await expect(tools).toBeHidden();
    await nav.getByRole("button", { name: "More", exact: true }).tap();
    const projectTools = page.getByRole("region", { name: projectPlace, exact: true });
    await projectTools.getByRole("button", { name: "Preview", exact: true }).tap();
    const preview = page.getByRole("region", { name: "Web preview for demo" });
    await expect(preview.getByText("Tunnel not running", { exact: true })).toBeVisible();
    await expect(preview).toContainText("localhost:3000");
    await expect(preview).toContainText(host);
    await preview.getByRole("button", { name: "Start forward", exact: true }).tap();
    const address = preview.getByRole("textbox", { name: "Preview address" });
    await expect(address).toHaveValue(/^http:\/\/127\.0\.0\.1:\d+\/$/u);
    const previewOrigin = new URL(await address.inputValue()).origin;
    await address.fill("http://localhost:3000/phone-check");
    await address.press("Enter");
    await expect(address).toHaveValue(previewOrigin + "/phone-check");
    await expect(preview.getByLabel("Isolated preview view")).toBeInViewport();
    await expect
      .poll(() =>
        page.evaluate((childOrigin) => {
          const child = window
            .tauminusPreviewViews?.()
            .find((view) => view.project === "project-1" && view.origin === childOrigin);
          if (!child) return null;
          const { x, y, width, height } = child.bounds;
          return {
            path: child.path,
            inViewport:
              x !== null &&
              y !== null &&
              width !== null &&
              height !== null &&
              Math.min(innerWidth, x + width) > Math.max(0, x) &&
              Math.min(innerHeight, y + height) > Math.max(0, y),
          };
        }, previewOrigin),
      )
      .toEqual({ path: "/phone-check", inViewport: true });
    await preview.getByRole("button", { name: "Open in external browser" }).tap();
    await expect
      .poll(() => page.evaluate(() => window.tauminusOpenedLinks))
      .toEqual([previewOrigin + "/phone-check"]);
    await nav.getByRole("button", { name: "Terminal", exact: true }).tap();
    await tabsButton.tap();
    await tabs.getByRole("button", { name: originalTab, exact: true }).tap();
    await expectWorkspace();
    await expect(ui.focusedPane).toHaveAttribute("data-pane-id", attachedPane);
    await expect(ui.focusedScreen).toContainText("window 0: editor");
    await expect.poll(attached).toEqual(expected);
  });
  await test.step("Review, cancel and confirm the staged update from phone Settings", async () => {
    const nav = page.getByRole("navigation", { name: "Workspace views" });
    const update = prefs.dialog.getByRole("region", { name: "Application update" });
    const impact = update.getByRole("group", { name: "Restart impact" });
    const restartReceipt = () =>
      page.evaluate(() => localStorage.getItem("e2e.tauminus.restarted"));
    const reviewRestart = async () => {
      await nav.getByRole("button", { name: "More", exact: true }).tap();
      await expect(page.getByRole("region", { name: projectPlace, exact: true })).toBeVisible();
      await page
        .getByRole("main", { name: "More" })
        .getByRole("button", { name: "Settings" })
        .tap();
      await prefs.dialog.getByRole("button", { name: /Updates & dependencies/u }).tap();
      await expect(update).toContainText("Ready to restart, postponed.");
      await update.getByRole("button", { name: "Restart…", exact: true }).tap();
      await expect(impact).toContainText("1 active port forward stop until restart");
      // This SSH link has no fresh runtime report. The inventory scan supplies the last-seen time.
      await expect(
        impact.getByRole("listitem").filter({ hasText: host + ": last seen " }),
      ).toHaveText(/last seen \d{2}:\d{2}, state unknown until reconnect$/u);
      expect(await restartReceipt()).toBeNull();
    };
    await reviewRestart();
    await impact.getByRole("button", { name: "Cancel", exact: true }).tap();
    await expect(impact).toBeHidden();
    await expect(update).toContainText("Ready to restart, postponed.");
    await prefs.dialog.getByRole("button", { name: "Back", exact: true }).tap();
    await prefs.dialog.getByRole("button", { name: "Back to More", exact: true }).tap();
    await nav.getByRole("button", { name: "Terminal", exact: true }).tap();
    await expectWorkspace();
    await expect(ui.focusedPane).toHaveAttribute("data-pane-id", attachedPane);
    await expect(ui.focusedScreen).toContainText("window 0: editor");
    await expect.poll(attached).toEqual(expected);
    await reviewRestart();
    await impact.getByRole("button", { name: "Restart now", exact: true }).tap();
    await expect.poll(restartReceipt).toBe("9.9.9");
  });
  expect(
    await page.evaluate(() =>
      window.tauminusFakeRuntime?.commands().filter((cmd) => cmd.startsWith("attach ")),
    ),
  ).toEqual(["attach $0"]);
  await expectCleanBrowserStorage(page, commandMarker);
  expect(external).toEqual([]);
});
