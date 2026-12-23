// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Add host, steps 3 to 5: Preflight, Choose environment and Ready (#129).

import "@/app/styles.css";

import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Workbench } from "@/app/workbench.ts";
import { FAKE_PASSWORD, fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeLayout } from "@/ipc/fake-layout.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import {
  type HostsClient,
  type InventoryView,
  type PreflightClient,
  SessionCommandError,
} from "@/ipc/index.ts";

import type { Fact, Probe } from "./add-host-environment.ts";
import { AddHostDialog } from "./AddHostDialog.tsx";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

/** The id the fake gives the first host saved. */
const HOST_ID = "id1";
const HOME = "/home/vinh";

const fact = (name: string, version: string | null, extra: Partial<Fact> = {}): Fact => ({
  name,
  path: `/usr/bin/${name}`,
  version,
  signedIn: "unknown",
  login: false,
  args: [],
  observedMs: 1,
  ...extra,
});

const probe = (group: string, status: string, data: Fact[] = [], reason: string | null = null) =>
  ({ group, status, reason, checkedMs: 1, observedMs: 1, data }) satisfies Probe;

const view = (probes: Probe[], defaultShell: string | null = null): InventoryView => ({
  probes,
  defaultShell,
  agents: null,
  products: [],
});

const BASH = fact("bash", "bash 5.2", { path: "/bin/bash", login: true });
const ZSH = fact("zsh", "zsh 5.9", { path: "/usr/bin/zsh" });
const CODEX = fact("codex", "codex 1.0", { signedIn: "signedIn" });

const CLEAN = view([
  probe("os", "found", [fact("Linux", "6.12", { path: "x86_64" })]),
  probe("shells", "found", [BASH, ZSH]),
  probe("codex", "found", [CODEX]),
]);
const FAILED = view([
  probe("shells", "found", [BASH]),
  probe("access", "failed", [], "sudo -n timed out"),
]);

/** Preflight that answers each run with the next view (the last one repeats). */
class ScriptedPreflight implements PreflightClient {
  readonly runs: (string | null)[] = [];
  readonly savedShells: string[] = [];
  /** Refuses this many default-shell saves before taking one. */
  failShellSaves = 0;
  #answers: (InventoryView | Error)[];
  #last: InventoryView = view([]);
  constructor(...answers: (InventoryView | Error)[]) {
    this.#answers = answers;
  }
  get(): Promise<InventoryView> {
    return Promise.resolve(this.#last);
  }
  run(hostId: string | null): Promise<InventoryView> {
    this.runs.push(hostId);
    const next = this.#answers.length > 1 ? this.#answers.shift() : this.#answers[0];
    if (next === undefined || next instanceof Error) {
      return Promise.reject(next ?? new Error("no answer"));
    }
    this.#last = next;
    return Promise.resolve(next);
  }
  setDefaultShell(_hostId: string | null, path: string): Promise<InventoryView> {
    if (this.failShellSaves > 0) {
      this.failShellSaves -= 1;
      return Promise.reject(
        new SessionCommandError({ code: "store_failed", message: "disk full" }),
      );
    }
    this.savedShells.push(path);
    this.#last = { ...this.#last, defaultShell: path };
    return Promise.resolve(this.#last);
  }
}

interface Setup {
  app: Workbench;
  projects: ReturnType<typeof fakeProjects>;
  toasts: string[];
  closed: string[];
}

async function setup(
  preflight: PreflightClient,
  options: {
    projectOnHost?: boolean;
    trustFirst?: boolean;
  } = {},
): Promise<Setup> {
  const hosts = fakeHosts();
  // Every address signs in at once, unless the test walks the first-key flow.
  const client: HostsClient = options.trustFirst
    ? hosts
    : { ...hosts, test: () => Promise.resolve({ kind: "connected" }) };
  let ids: readonly string[] = [];
  const projects = fakeProjects({
    home: "/home/me",
    hosts: () => ids,
    homes: { [HOST_ID]: HOME },
    folders: [
      { host: null, path: "/home/me" },
      { host: HOST_ID, path: HOME },
      { host: HOST_ID, path: "/srv/app" },
    ],
  });
  const app = new Workbench({
    sessions: fakeSessionsOver(projects),
    projects,
    hosts: client,
    layout: fakeLayout(),
    vault: fakeVault(),
    settings: fakeSettings(),
    preflight,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(app);
  app.hosts.subscribe(() => {
    ids = app.hosts.getSnapshot().view.hosts.map((h) => h.id);
  });
  await app.hosts.load();
  await app.projects.load();
  if (options.projectOnHost) {
    await app.hosts.saveHost({ label: "lab", address: "lab.test", settings: {} });
    ids = [HOST_ID];
    await app.projects.add({ host: HOST_ID, path: "/srv/app", name: "app" });
  }
  const toasts: string[] = [];
  app.onToast((message) => toasts.push(message));
  return { app, projects, toasts, closed: [] };
}

function open(made: Setup, saved?: boolean) {
  const existing = saved ? made.app.hosts.getSnapshot().view.hosts[0] : undefined;
  return render(
    <AddHostDialog
      shell={made.app}
      identities={[]}
      {...(existing && { host: existing })}
      onClose={() => made.closed.push("closed")}
    />,
  );
}

const button = (name: string) => page.getByRole("button", { name, exact: true });
const steps = () => page.getByRole("list", { name: "Add host steps" });
/** A fact's value in the preflight rows, matched as a whole. */
const factValue = (text: string) =>
  page
    .getByRole("definition")
    .filter({ hasText: new RegExp(`^${text.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&")}$`, "u") });
const current = (label: string) => steps().getByRole("listitem").filter({ hasText: label }).first();

/** Connects a new host named lab. */
async function connect(address = "vinh@lab.test") {
  await page.getByRole("textbox", { name: "Quick connect", exact: true }).fill(address);
  await button("Connect & check environment").click();
}

describe("Add host steps 3 to 5", () => {
  it("runs preflight once the try signed in, then reaches Ready and opens a Home project", async () => {
    const preflight = new ScriptedPreflight(CLEAN);
    const made = await setup(preflight);
    await open(made);
    await connect();
    await expect.element(current("Choose environment")).toHaveAttribute("aria-current", "step");
    expect(preflight.runs).toEqual([HOST_ID]);
    await expect.element(factValue("bash (login), zsh")).toBeVisible();
    await expect
      .element(page.getByRole("button", { name: "Default shell" }))
      .toHaveAccessibleDescription(
        /Login shell on lab: \/bin\/bash\. New terminals start the shell chosen here; open ones keep theirs\./u,
      );
    expect(
      page
        .getByRole("dialog")
        .getByText(/tmux|herdr/iu)
        .elements(),
    ).toHaveLength(0);
    expect(page.getByRole("radio").elements()).toHaveLength(0);
    await button("Review").click();

    await expect.element(current("Ready")).toHaveAttribute("aria-current", "step");
    await expect.element(page.getByText("lab is ready")).toBeVisible();
    await expect.element(page.getByText("vinh@lab.test:22")).toBeVisible();
    await expect.element(page.getByText("Codex 1.0 (signed in)")).toBeVisible();
    // New terminals start the login shell already, so nothing is saved.
    expect(preflight.savedShells).toEqual([]);

    await button("Open lab").click();
    await expect.poll(() => made.closed).toEqual(["closed"]);
    const projects = made.app.projects.getSnapshot().projects.filter((p) => p.host === HOST_ID);
    expect(projects.map((p) => [p.name, p.path, p.origin.kind])).toEqual([
      ["Home on lab", HOME, "manual"],
    ]);
    const tabs = made.app.workspace.getSnapshot().tabs;
    expect(tabs.some((t) => t.host === HOST_ID && t.project === projects[0]?.id)).toBe(true);
    expect(made.app.workspace.focusedSpec()).toMatchObject({
      kind: "host",
      hostId: HOST_ID,
      project: projects[0]?.id,
    });
    expect(made.toasts).toContain("Added lab. New terminals start bash.");
  });

  it("reaches Ready only after the user trusts the host's first key", async () => {
    const preflight = new ScriptedPreflight(CLEAN);
    const made = await setup(preflight, { trustFirst: true });
    await open(made);
    await connect("vinh@prompt.test");
    await expect.element(button("Trust and continue")).toBeVisible();
    expect(preflight.runs).toEqual([]);
    await button("Trust and continue").click();
    await userEvent.keyboard(`${FAKE_PASSWORD}{Enter}`);
    await expect.element(current("Choose environment")).toHaveAttribute("aria-current", "step");
    expect(preflight.runs).toEqual([HOST_ID]);
  });

  it("stops at Preflight with its failed checks and Retry, then goes on once they pass", async () => {
    const preflight = new ScriptedPreflight(FAILED, CLEAN);
    const made = await setup(preflight);
    await open(made);
    await connect();
    await expect.element(current("Preflight")).toHaveAttribute("aria-current", "step");
    await expect.element(page.getByRole("alert")).toHaveTextContent("1 preflight check failed");
    await expect.element(factValue("Check failed: sudo -n timed out")).toBeVisible();
    expect(page.getByText("lab is ready").elements()).toHaveLength(0);
    await button("Retry preflight").click();
    await expect.element(current("Choose environment")).toHaveAttribute("aria-current", "step");
    expect(preflight.runs).toEqual([HOST_ID, HOST_ID]);
  });

  it("says why each check could not run on the host, beside the failure", async () => {
    const reason = "the host has no POSIX shell";
    const preflight = new ScriptedPreflight(
      view([
        probe("os", "unsupported", [], reason),
        probe("shells", "unsupported", [], reason),
        probe("codex", "unsupported", [], reason),
      ]),
    );
    const made = await setup(preflight);
    await open(made);
    await connect();
    await expect.element(current("Preflight")).toHaveAttribute("aria-current", "step");
    await expect.element(factValue("Check failed: no shell found")).toBeVisible();
    const terms = page
      .getByRole("term")
      .elements()
      .map((term) => term.textContent);
    expect(terms).toEqual(["System", "Shells", "Codex", "Shells"]);
    await expect.element(factValue(`Not supported here: ${reason}`).nth(2)).toBeVisible();
    expect(factValue(`Not supported here: ${reason}`).elements()).toHaveLength(3);
  });

  it("stays on Preflight when it cannot run, and Back keeps every entry on Connection", async () => {
    const preflight = new ScriptedPreflight(
      new SessionCommandError({ code: "unavailable", message: "lab.test is not connected" }),
    );
    const made = await setup(preflight);
    await open(made);
    await connect();
    await expect
      .element(page.getByRole("alert"))
      .toHaveTextContent("Preflight could not run: lab.test is not connected");
    await button("Back").click();
    await expect
      .element(page.getByRole("textbox", { name: "Host name or IP", exact: true }))
      .toHaveValue("lab.test");
    await expect
      .element(page.getByRole("textbox", { name: "User name", exact: true }))
      .toHaveValue("vinh");
    // A second try writes to the host saved by the first, never a copy.
    await button("Connect & check environment").click();
    await expect.poll(() => preflight.runs).toEqual([HOST_ID, HOST_ID]);
    expect(made.app.hosts.getSnapshot().view.hosts.map((h) => h.id)).toEqual([HOST_ID]);
  });

  it("says why the host's home did not open, and opens it on a second try", async () => {
    const made = await setup(new ScriptedPreflight(CLEAN));
    await open(made);
    await connect();
    await button("Review").click();
    made.projects.removeFolder(HOST_ID, HOME);
    await button("Open lab").click();
    await expect
      .element(page.getByRole("alert"))
      .toHaveTextContent("Could not open lab: path: the folder does not exist");
    expect(made.closed).toEqual([]);
    made.projects.setFolder({ host: HOST_ID, path: HOME });
    await button("Open lab").click();
    await expect.poll(() => made.closed).toEqual(["closed"]);
    expect(made.app.workspace.focusedSpec()).toMatchObject({
      kind: "host",
      hostId: HOST_ID,
      project: made.app.workspace.activeTab?.project,
    });
  });

  it("connects before the first Home browse and retries a cancelled login from Ready (#837)", async () => {
    const preflight = new ScriptedPreflight(CLEAN);
    const made = await setup(preflight);
    await open(made);
    await connect();
    await page.getByRole("button", { name: "Default shell" }).click();
    await page.getByRole("option", { name: /zsh/ }).click();
    await button("Save and review").click();

    // The preflight connection has ended. Browsing needs its own live login.
    made.projects.requirePassword(HOST_ID);
    const password = page.getByRole("dialog", { name: `Password for ops@${HOST_ID}` });
    await button("Open lab").click();
    await password.getByRole("button", { name: "Cancel" }).click();
    await expect
      .element(page.getByRole("alert"))
      .toHaveTextContent("Could not open lab: the login was cancelled");
    await expect.element(current("Ready")).toHaveAttribute("aria-current", "step");
    expect(made.app.hosts.getSnapshot().view.hosts.map((h) => h.id)).toEqual([HOST_ID]);

    await button("Open lab").click();
    await expect.element(password).toBeVisible();
    await userEvent.keyboard(`${FAKE_PASSWORD}{Enter}`);
    await expect.poll(() => made.closed).toEqual(["closed"]);
    const projects = made.app.projects.getSnapshot().projects.filter((p) => p.host === HOST_ID);
    expect(projects.map((p) => p.path)).toEqual([HOME]);
    const tabs = made.app.workspace.getSnapshot().tabs.filter((t) => t.host === HOST_ID);
    expect(tabs.map((t) => t.project)).toEqual([projects[0]?.id]);
    expect(made.app.workspace.focusedSpec()).toMatchObject({ kind: "host", hostId: HOST_ID });
    expect(preflight.savedShells).toEqual([ZSH.path]);
  });

  it("shows and announces each of the five steps", async () => {
    const made = await setup(new ScriptedPreflight(CLEAN));
    await open(made);
    await connect();
    await expect.element(steps().getByRole("listitem")).toHaveLength(5);
    const status = page.getByRole("status").filter({ hasText: /^Step \d of 5/ });
    await expect.element(status).toHaveTextContent("Step 4 of 5: Choose environment");
    await button("Review").click();
    await expect.element(status).toHaveTextContent("Step 5 of 5: Ready");
  });

  it("saves the default shell chosen, and only that one", async () => {
    const preflight = new ScriptedPreflight(CLEAN);
    const made = await setup(preflight);
    await open(made);
    await connect();
    await page.getByRole("button", { name: "Default shell" }).click();
    await page.getByRole("option", { name: /zsh/ }).click();
    await button("Save and review").click();
    await expect.element(current("Ready")).toHaveAttribute("aria-current", "step");
    expect(preflight.savedShells).toEqual(["/usr/bin/zsh"]);
  });

  it("opens a terminal in the host's own project, adding none, when it has one", async () => {
    const made = await setup(new ScriptedPreflight(CLEAN), { projectOnHost: true });
    await open(made, true);
    await button("Connect & check environment").click();
    await button("Review").click();
    await button("Open lab").click();
    await expect.poll(() => made.closed).toEqual(["closed"]);
    const projects = made.app.projects.getSnapshot().projects.filter((p) => p.host === HOST_ID);
    expect(projects.map((p) => p.name)).toEqual(["app"]);
    const tabs = made.app.workspace.getSnapshot().tabs;
    expect(tabs.some((t) => t.host === HOST_ID && t.project === projects[0]?.id)).toBe(true);
  });

  it("says the host is saved when the dialog closes before Ready", async () => {
    const made = await setup(new ScriptedPreflight(CLEAN));
    await open(made);
    await connect();
    await expect.element(current("Choose environment")).toHaveAttribute("aria-current", "step");
    await userEvent.keyboard("{Escape}");
    await expect.poll(() => made.closed).toEqual(["closed"]);
    expect(made.toasts).toEqual(["Saved lab. Check its environment from its settings to finish."]);
  });

  it("keeps the selected shell while saving, and opens the confirmed choice", async () => {
    const preflight = new ScriptedPreflight(CLEAN);
    let release!: () => void;
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    const write = preflight.setDefaultShell.bind(preflight);
    vi.spyOn(preflight, "setDefaultShell").mockImplementation(async (id, path) => {
      await pending;
      return write(id, path);
    });
    const made = await setup(preflight);
    await open(made);
    await connect();
    const shell = page.getByRole("button", { name: "Default shell" });
    await shell.click();
    await page.getByRole("option", { name: /zsh/ }).click();
    await button("Save and review").click();
    await expect.element(shell).toHaveAttribute("aria-disabled", "true");
    release();
    await expect.element(page.getByText("/usr/bin/zsh", { exact: true })).toBeVisible();
    await button("Open lab").click();
    await expect.poll(() => made.closed).toEqual(["closed"]);
    expect(made.toasts).toContain("Added lab. New terminals start zsh.");
    expect(made.app.workspace.focusedSpec()).toMatchObject({
      kind: "host",
      hostId: HOST_ID,
    });
  });

  it("reaches Ready once a default shell that failed to save is saved on retry", async () => {
    const preflight = new ScriptedPreflight(CLEAN);
    preflight.failShellSaves = 1;
    const made = await setup(preflight);
    await open(made);
    await connect();
    await page.getByRole("button", { name: "Default shell" }).click();
    await page.getByRole("option", { name: /zsh/ }).click();
    await button("Save and review").click();
    await expect
      .element(page.getByRole("alert"))
      .toHaveTextContent("The default shell was not saved: disk full");
    await button("Save and review").click();
    await expect.element(page.getByText("lab is ready")).toBeVisible();
    await expect.element(button("Open lab")).not.toHaveAttribute("aria-disabled");
    expect(preflight.savedShells).toEqual(["/usr/bin/zsh"]);
  });

  it("goes back to the preflight results and on again without probing the host", async () => {
    const preflight = new ScriptedPreflight(CLEAN);
    const made = await setup(preflight);
    await open(made);
    await connect();
    await expect.element(current("Choose environment")).toHaveAttribute("aria-current", "step");
    await button("Back").click();
    await expect.element(current("Preflight")).toHaveAttribute("aria-current", "step");
    await expect.element(button("Continue")).toHaveFocus();
    await button("Continue").click();
    await expect.element(current("Choose environment")).toHaveAttribute("aria-current", "step");
    expect(preflight.runs).toEqual([HOST_ID]);
  });

  it("focuses the main action of each step as it shows", async () => {
    const made = await setup(new ScriptedPreflight(CLEAN));
    await open(made);
    await connect();
    await expect.element(button("Review")).toHaveFocus();
    await button("Review").click();
    await expect.element(button("Open lab")).toHaveFocus();
  });

  it("says the host is saved, not unfinished, when the dialog closes on Ready", async () => {
    const made = await setup(new ScriptedPreflight(CLEAN));
    await open(made);
    await connect();
    await button("Review").click();
    await expect.element(current("Ready")).toHaveAttribute("aria-current", "step");
    await userEvent.keyboard("{Escape}");
    await expect.poll(() => made.closed).toEqual(["closed"]);
    expect(made.toasts).toEqual(["Saved lab. Its environment is checked."]);
  });
});
