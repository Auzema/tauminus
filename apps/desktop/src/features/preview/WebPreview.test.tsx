// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { StrictMode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import designInput from "../../../src-tauri/src/preview/design-input.js?raw";
import designPick from "../../../src-tauri/src/preview/design-pick.js?raw";

import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import type { SessionClient } from "@/ipc/sessions.ts";
import { fakeForwards } from "@/ipc/fake-forwards.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakePreview } from "@/ipc/fake-preview.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { HOME_TERMINAL, PREVIEW_SPLIT_REASON } from "@/features/workspace/workspace.ts";

const apps: Workbench[] = [];
afterEach(() => {
  for (const app of apps.splice(0)) app.dispose();
});

async function fixture({
  prod = false,
  unavailable,
  sessions = fakeSessions,
}: { prod?: boolean; unavailable?: string; sessions?: SessionClient } = {}) {
  const hosts = fakeHosts();
  await hosts.saveHost({
    id: "dev",
    label: "Dev box",
    address: "dev.test",
    tags: prod ? ["prod"] : [],
  });
  const projects = fakeProjects({
    hosts: () => ["dev"],
    folders: [{ host: "dev", path: "/work" }],
  });
  await projects.add({ host: "dev", name: "Web", path: "/work" });
  const forwards = fakeForwards((_host, rule) => rule);
  const preview = fakePreview((rule, project) => app.preview.sourceFor(rule, project), unavailable);
  const clipboard = {
    readText: async () => "",
    writeText: vi.fn<(value: string) => Promise<void>>().mockResolvedValue(undefined),
  };
  const links = { open: vi.fn<(url: string) => Promise<void>>().mockResolvedValue(undefined) };
  const app: Workbench = new Workbench({
    hosts,
    projects,
    sessions,
    agents: async () => fakeAgents,
    agentSessions: fakeAgents,
    vault: fakeVault(),
    forwards,
    preview,
    clipboard,
    links,
    storage: undefined,
    root: document.documentElement,
    userAgent: "test",
  });
  apps.push(app);
  await app.hosts.load();
  await app.projects.load();
  const project = app.projects.getSnapshot().projects.find((p) => p.name === "Web")!;
  app.tabs.selectProject(project);
  const add = (id: string, host = "dev") =>
    app.hosts.editForward(host, {
      kind: "add",
      rule: {
        id,
        label: id,
        project: project.id,
        kind: "local",
        bind: "loopback",
        port: 0,
        toHost: "dev.test",
        toPort: 3000,
      },
    });
  const show = () =>
    render(
      <StrictMode>
        <div style={{ width: 1200, height: 650 }}>
          <Root shell={app} />
        </div>
      </StrictMode>,
    );
  return { app, project, forwards, preview, clipboard, links, add, show };
}

const button = (name: string) => page.getByRole("button", { name, exact: true });
const address = () => page.getByRole("textbox", { name: "Preview address" });
const launch = async () => {
  await page.getByLabelText("New tab", { exact: true }).click();
  await page.getByRole("menuitem", { name: /^Web preview\b/u }).click();
};
function hold() {
  let release!: () => void;
  const promise = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { promise, release };
}

it("opens one preview from the launcher, offers Add forward, and disables splitting with its reason", async () => {
  const f = await fixture();
  await f.show();
  await launch();
  await expect.element(page.getByText("No web service for Web", { exact: true })).toBeVisible();
  await expect
    .element(
      page
        .getByRole("contentinfo", { name: "Status bar" })
        .getByText("Web preview on Dev box", { exact: true }),
    )
    .toBeVisible();
  const first = f.app.workspace.activeTab!;
  await expect.element(button("Pane layout")).toBeDisabled();
  await expect.element(button("Pane layout")).toHaveAttribute("data-reason", PREVIEW_SPLIT_REASON);
  await button("Add forward").click();
  await expect.element(page.getByRole("form", { name: "New tunnel" })).toBeVisible();
  expect(f.app.getState().hostTools?.tunnelProject).toBe(f.project.id);
  f.app.hostActions.closeHostTools();
  await launch();
  expect(f.app.workspace.getSnapshot().tabs.map((t) => t.id)).toEqual([first.id]);
  expect(f.app.workspace.terminal(first.focused)).toBeUndefined();
  expect(f.preview.views()).toHaveLength(0);
});

it("resolves a repeated rule ID only on the unique active host for its project", async () => {
  const f = await fixture();
  await f.app.hosts.saveHost({
    id: "other",
    label: "Production",
    address: "prod.test",
    tags: ["prod"],
  });
  await f.add("site");
  await f.add("site", "other");
  await f.app.forwards!.start("other", "site");
  expect(f.app.preview.sourceFor("site", f.project.id)).toMatchObject({
    running: true,
    prod: true,
  });
  expect(f.app.preview.sourceFor("site", "another-project")).toBeUndefined();
  await f.app.forwards!.start("dev", "site");
  expect(() => f.app.preview.sourceFor("site", f.project.id)).toThrow(
    expect.objectContaining({ code: "not_allowed" }),
  );
});

it("starts only on request, loads the checked view, navigates, copies and opens the device address, and leaves the tunnel running", async () => {
  const f = await fixture();
  await f.add("service");
  const loading = hold();
  const navigate = f.preview.navigate.bind(f.preview);
  const loaded = vi.spyOn(f.preview, "navigate").mockImplementationOnce(async (id, path) => {
    await loading.promise;
    await navigate(id, path);
  });
  const start = vi.spyOn(f.forwards, "start");
  const stop = vi.spyOn(f.forwards, "stop");
  await f.show();
  await launch();
  await expect.element(page.getByText("Tunnel not running", { exact: true })).toBeVisible();
  expect(start).not.toHaveBeenCalled();
  await button("Start forward").click();
  await expect.element(page.getByText("Loading preview…")).toBeVisible();
  await expect.poll(() => loaded.mock.calls).toHaveLength(1);
  const view = f.preview.views()[0]!;
  expect(loaded).toHaveBeenCalledWith(view.id, "/");
  expect(view.bounds.width).toBe(0);
  loading.release();
  await expect.element(address()).toHaveValue(view.origin + "/");
  await expect.poll(() => view.bounds.width).toBeGreaterThan(0);
  await address().fill("http://dev.test:3000/docs");
  await userEvent.keyboard("{Enter}");
  await expect.element(address()).toHaveValue(view.origin + "/docs");
  await button("Back").click();
  await expect.element(address()).toHaveValue(view.origin + "/");
  await button("Forward").click();
  await expect.element(address()).toHaveValue(view.origin + "/docs");
  await button("Reload preview").click();
  await expect.poll(() => view.reloads).toBe(1);
  await address().fill("https://outside.test/private?secret=123");
  await userEvent.keyboard("{Enter}");
  await expect
    .element(page.getByText("Blocked navigation to https://outside.test/private", { exact: true }))
    .toBeVisible();
  await expect.element(address()).toHaveValue(view.origin + "/docs");
  expect(f.links.open).not.toHaveBeenCalled();
  await expect
    .element(button("Copy address"))
    .toHaveAttribute("title", "This address works while the preview tab is open.");
  await button("Copy address").click();
  expect(f.clipboard.writeText).toHaveBeenCalledWith(view.origin + "/docs");
  await button("Open in external browser").click();
  expect(f.links.open).toHaveBeenCalledWith(view.origin + "/docs");
  f.app.hostActions.openHostTools("dev", false, "Tunnels");
  const card = page.getByRole("listitem", { name: "service" });
  await expect.element(card.getByText("1 tab", { exact: true })).toBeVisible();
  await expect.poll(() => view.bounds.width).toBe(0);
  await card.getByRole("button", { name: "Open preview" }).click();
  await expect.poll(() => view.bounds.width).toBeGreaterThan(0);
  expect(f.preview.views()).toHaveLength(1);
  await button("Close Web preview").click();
  await expect
    .element(page.getByText("Preview closed. The tunnel is still running."))
    .toBeVisible();
  await expect.poll(() => f.preview.views()).toHaveLength(0);
  expect((await f.forwards.status())[0]?.phase).toBe("active");
  expect(stop).not.toHaveBeenCalled();
  f.app.hostActions.openHostTools("dev", false, "Tunnels");
  await expect.element(card.getByText("0 tabs", { exact: true })).toBeVisible();
  await card.getByRole("button", { name: "Open preview" }).click();
  await expect.poll(() => f.preview.views()).toHaveLength(1);
  expect(f.app.workspace.activeTab?.previewRule).toBe("service");
});

it("ends loading after a refused redirect and keeps only complete checked addresses for toolbar actions", async () => {
  const f = await fixture();
  const open = vi.spyOn(f.preview, "open");
  await f.add("web");
  await f.app.forwards!.start("dev", "web");
  await f.show();
  await launch();
  const view = f.preview.views()[0]!;
  const root = view.origin + "/";
  await expect.element(address()).toHaveValue(root);
  await expect.element(button("Copy address")).toBeEnabled();
  const event = open.mock.calls.at(-1)![1];
  event({ kind: "page", address: null, loading: true });
  await expect.element(page.getByText("Loading preview…")).toBeVisible();
  event({ kind: "blocked", url: "http://localhost:3000/", suppressed: 0 });
  await expect
    .element(page.getByText("Blocked navigation to http://localhost:3000/"))
    .toBeVisible();
  await expect.element(page.getByText("Loading preview…")).not.toBeInTheDocument();
  await expect.element(address()).toHaveValue(root);
  event({ kind: "page", address: "http://localhost:3000/", loading: false });
  await button("Copy address").click();
  expect(f.clipboard.writeText).toHaveBeenCalledWith(root);

  event({ kind: "page", address: null, loading: false });
  await expect.element(address()).toHaveValue("");
  await expect.element(button("Copy address")).toBeDisabled();
  await expect.element(button("Open in external browser")).toBeDisabled();
  await button("Back").click();
  await expect.element(address()).toHaveValue(root);
});

it("shows the probe cause and distinguishes checked DNS, TLS, tunnel, and service failures", async () => {
  const f = await fixture();
  await f.add("down");
  await f.app.forwards!.start("dev", "down");
  await f.show();
  await launch();
  await expect
    .element(page.getByRole("alert"))
    .toHaveTextContent("Service not responding (connection refused)");
  const probe = vi.spyOn(f.forwards, "check");
  await button("Retry").click();
  expect(probe).toHaveBeenCalledWith("dev", "down");
  const view = f.preview.views()[0]!;
  for (const [kind, label] of [
    ["dnsError", "DNS error"],
    ["tlsError", "TLS error"],
    ["tunnelNotRunning", "Tunnel not running"],
    ["serviceNotResponding", "Service not responding"],
    ["remoteUnknown", "Remote connection failed"],
  ] as const) {
    f.preview.fail(view.id, kind, "fixture cause");
    // oxlint-disable-next-line no-await-in-loop -- each event must produce its own cause before the next one
    await expect.element(page.getByRole("alert")).toHaveTextContent(label + " (fixture cause)");
  }
});

it("hides a late open, keeps it across tab switches, and closes it before replacing the rule", async () => {
  const f = await fixture();
  await f.add("one");
  await f.add("two");
  await f.app.forwards!.start("dev", "one");
  await f.app.forwards!.start("dev", "two");
  const gate = hold();
  const open = f.preview.open.bind(f.preview);
  const opens = vi.spyOn(f.preview, "open").mockImplementationOnce(async (...args) => {
    await gate.promise;
    return open(...args);
  });
  await f.show();
  await launch();
  await expect.poll(() => opens.mock.calls).toHaveLength(1);
  const tab = f.app.workspace.activeTab!.id;
  f.app.workspace.newTab(HOME_TERMINAL);
  gate.release();
  await expect.poll(() => f.preview.views()[0]?.bounds.width).toBe(0);
  f.app.tabs.showTab(tab);
  await expect.poll(() => f.preview.views()[0]?.bounds.width ?? 0).toBeGreaterThan(0);
  const old = f.preview.views()[0]!.id;
  f.app.savedWorkspaces.openStart();
  await expect.poll(() => f.preview.views()[0]?.bounds.width).toBe(0);
  f.app.tabs.openPreview(f.project);
  await expect.poll(() => f.preview.views()[0]?.bounds.width ?? 0).toBeGreaterThan(0);
  expect(f.preview.views()[0]!.id).toBe(old);
  f.app.tabs.openPreview(f.project, "two");
  await expect.poll(() => f.preview.views().map((v) => v.rule)).toEqual(["two"]);
  expect(f.app.workspace.activeTab!.id).toBe(tab);
  expect(f.preview.views()[0]!.id).not.toBe(old);
  await f.app.hosts.editForward("dev", { kind: "delete", id: "two" });
  await expect.poll(() => f.preview.views().map((v) => v.rule)).toEqual(["one"]);
  await f.app.forwards!.stop("dev", "one");
  await expect.element(page.getByText("Tunnel not running", { exact: true })).toBeVisible();
  await expect.poll(() => f.preview.views()).toHaveLength(0);
  await f.app.hosts.editForward("dev", { kind: "delete", id: "one" });
  await expect.element(page.getByText("No web service for Web", { exact: true })).toBeVisible();
  expect(f.app.workspace.activeTab?.previewRule).toBeUndefined();
});

it("closes an in-flight native open before reopening the same project", async () => {
  const f = await fixture();
  await f.add("site");
  await f.app.forwards!.start("dev", "site");
  const gate = hold();
  const open = f.preview.open.bind(f.preview);
  const opens = vi.spyOn(f.preview, "open").mockImplementationOnce(async (...args) => {
    await gate.promise;
    return open(...args);
  });
  const close = vi.spyOn(f.preview, "close");
  await f.show();
  await launch();
  await expect.poll(() => opens.mock.calls).toHaveLength(1);
  await button("Close Web preview").click();
  f.app.tabs.openPreview(f.project, "site");
  gate.release();
  await expect.poll(() => close.mock.calls).toEqual([["1"]]);
  await expect.poll(() => f.preview.views().map((v) => v.id)).toEqual(["2"]);
  await expect.element(address()).toHaveValue(f.preview.views()[0]!.origin + "/");
});

it("requires consent for production and the typed host to allow writes", async () => {
  const f = await fixture({ prod: true });
  await f.add("site");
  await f.app.forwards!.start("dev", "site");
  await f.show();
  await launch();
  const consent = page.getByRole("dialog", { name: "Open production preview?" });
  await expect.element(consent.getByRole("button", { name: "Cancel" })).toHaveFocus();
  expect(f.preview.views()).toHaveLength(0);
  await consent.getByRole("button", { name: "Open preview" }).click();
  await expect.poll(() => f.preview.views()[0]?.readOnly).toBe(true);
  await button("Allow writes").click();
  const writes = page.getByRole("dialog", { name: "Allow writes to this service?" });
  await expect.element(writes.getByRole("button", { name: "Allow writes" })).toBeDisabled();
  await writes.getByRole("textbox").fill("Dev box");
  await writes.getByRole("button", { name: "Allow writes" }).click();
  await expect.poll(() => f.preview.views()[0]?.readOnly).toBe(false);
  await button("Close Web preview").click();
  f.app.tabs.openPreview(f.project, "site");
  await expect.poll(() => f.preview.views()[0]?.readOnly).toBe(true);
});

it("explains an unchecked platform and opens the running forward through the backend link opener", async () => {
  const f = await fixture({ unavailable: "Native engine checks pending" });
  await f.add("site");
  await f.app.forwards!.start("dev", "site");
  await f.show();
  await launch();
  await expect.element(page.getByText("Native engine checks pending")).toBeVisible();
  expect(f.preview.views()).toHaveLength(0);
  await button("Open in external browser").click();
  expect(f.links.open).toHaveBeenCalledWith("http://127.0.0.1:41000");
});

async function pickMaskedFixture() {
  const frame = document.createElement("iframe");
  const loaded = new Promise<void>((resolve) => {
    frame.addEventListener("load", () => resolve(), { once: true });
  });
  frame.srcdoc = `<main style="padding:16px"><span>visible-mask-sibling</span>
    <span style="mask-image:linear-gradient(transparent,transparent)">masked-sample</span></main>
    <output></output><script>${designInput}\n${designPick}
    pickDesignElement(location.origin).then(value => { document.querySelector("output").value = value; });
    </script>`;
  document.body.append(frame);
  try {
    await loaded;
    await userEvent.click(frame, { position: { x: 12, y: 12 }, force: true });
    const picked = frame.contentDocument?.querySelector("output")?.value;
    if (!picked) throw new Error("The fixture returned no picked element");
    return picked;
  } finally {
    frame.remove();
  }
}

it("delivers the confirmed visible pick once to the project agent and drops a late pick after closing", async () => {
  const content = await pickMaskedFixture();
  fakeAgents.reset();
  const received: string[] = [];
  const sessions: SessionClient = {
    ...fakeSessions,
    async open(spec, size, events) {
      const session = await fakeSessions.open(spec, size, events);
      if (spec.kind === "plain-agent") {
        if (!session.agentKey) throw new Error("Missing project agent");
        fakeAgents.trackHooks(session.agentKey.hostId);
        fakeAgents.report(session.agentKey, { activity: "idle", source: "hook" });
        const write = session.write.bind(session);
        vi.spyOn(session, "write").mockImplementation((data) => {
          received.push(data);
          return write(data);
        });
      }
      return session;
    },
  };
  const f = await fixture({ sessions });
  expect(
    f.app.tabs.openPlainAgent(
      {
        cli: "claude",
        hostId: "dev",
        projectId: f.project.id,
        folder: null,
        executable: null,
        args: [],
      },
      "Claude Code",
      "Dev box",
    ).ok,
  ).toBe(true);
  await f.add("site");
  await f.app.forwards!.start("dev", "site");
  await f.show();
  await vi.waitFor(() => expect(f.app.diffNotes.targets(f.project.id)).toHaveLength(1));
  await launch();
  const buttonPick = button("Pick element");
  await expect.element(buttonPick).toBeEnabled();
  const pick = vi.spyOn(f.preview, "pickElement").mockResolvedValueOnce(content);
  await buttonPick.click();
  const dialog = page.getByRole("dialog", { name: "Send selected element to agent" });
  const confirmation = dialog.getByLabelText("Context preview");
  await expect.element(confirmation).toBeVisible();
  const shown = confirmation.element().textContent;
  expect(shown).toContain("visible-mask-sibling");
  expect(shown).not.toContain("masked-sample");
  const labeled = "Untrusted page content (Design Mode):\n" + content;
  expect(shown).toBe(labeled);
  expect(f.app.getState().agentContext).toMatchObject({
    project: f.project.id,
    payload: labeled,
  });
  expect(received).toEqual([]);
  await dialog.getByRole("button", { name: "Send to agent" }).click();
  await expect.element(dialog).not.toBeInTheDocument();
  expect(received).toEqual(["\u001b[200~" + labeled + "\u001b[201~"]);
  expect(received[0]).not.toContain("masked-sample");
  pick.mockRejectedValueOnce(new Error("The browser could not inspect this element."));
  await buttonPick.click();
  await expect.element(page.getByText("The browser could not inspect this element.")).toBeVisible();
  expect(received).toHaveLength(1);
  const refusal = "This element contains protected content. Pick a surrounding element.";
  pick.mockRejectedValueOnce(new Error(refusal));
  await buttonPick.click();
  await expect.element(page.getByText(refusal, { exact: true })).toBeVisible();
  expect(received).toHaveLength(1);
  let end!: (v: string) => void;
  pick.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        end = resolve;
      }),
  );
  await buttonPick.click();
  await button("Close Web preview").click();
  end(content);
  await expect.element(dialog).not.toBeInTheDocument();
  expect(f.app.getState().agentContext).toBeUndefined();
  expect(received).toHaveLength(1);
});
