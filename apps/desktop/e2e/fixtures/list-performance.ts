// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable no-await-in-loop -- Each sample needs the preceding UI update to finish. */

import { FrameCounter, summarize } from "../../src/bench/stats.ts";
import { fakeAgents } from "../../src/ipc/fake-agents.ts";
import { FakeProjectFilesClient } from "../../src/ipc/fake-project-files.ts";
import { sharedFakeGit } from "../../src/ipc/fake-git.ts";
import { fakeSeededProjects } from "../../src/ipc/fake-seed.ts";

function element(selector: string, parent: ParentNode = document): HTMLElement {
  const found = parent.querySelector<HTMLElement>(selector);
  if (!found) throw new Error("Missing " + selector);
  return found;
}

/** Observe React's commit without rounding a sub-frame duration up to the next animation frame. */
function until(ready: () => boolean, description: string): Promise<void> {
  if (ready()) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const observer = new MutationObserver(() => {
      if (ready()) {
        observer.disconnect();
        clearTimeout(timeout);
        resolve();
      }
    });
    const timeout = setTimeout(() => {
      observer.disconnect();
      reject(new Error("Timed out waiting for " + description));
    }, 8000);
    observer.observe(document.body, {
      subtree: true,
      childList: true,
      attributes: true,
      characterData: true,
    });
  });
}

function input(field: HTMLElement, value: string) {
  if (!(field instanceof HTMLInputElement)) throw new Error("Expected a search input");
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, value);
  field.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText" }));
}

const frame = () => new Promise<number>((resolve) => requestAnimationFrame(resolve));
const metric = (key: string, name: string, value: number, under: number, samples = [value]) => ({
  key,
  name,
  value,
  under,
  samples,
});

export async function hosts() {
  const projects = await (await fakeSeededProjects()).list();
  if (projects.filter((p) => !p.home).length !== 2000) throw new Error("Expected 2,000 projects");
  const tree = element('[aria-label="Hosts and projects"][role=tree]');
  // The spec opens the search from the Hosts menu, as a person does.
  const field = element('input[type=search][aria-label="Search hosts"]');
  const samples: number[] = [];
  for (let i = 0; i < 24; i++) {
    const label = "host-" + String(9999 - i * 397).padStart(5, "0");
    const start = performance.now();
    input(field, label);
    const selector = '[role=treeitem][aria-label="' + label + '"]';
    await until(() => tree.querySelector(selector) !== null, label);
    element(selector, tree).getBoundingClientRect();
    samples.push(performance.now() - start);
  }
  input(field, "");
  await until(() => tree.dataset["virtual"] === "true", "full host tree");
  const scroller = tree.parentElement!;
  const lastMounted = () => tree.querySelector("[data-key]:last-child")?.getAttribute("data-key");
  const initialLast = lastMounted();
  const frames = new FrameCounter();
  const timestamps: number[] = [];
  await frame();
  for (let i = 0; i < 181; i++) {
    const at = await frame();
    frames.tick(at);
    timestamps.push(at);
    scroller.scrollTop += 84;
  }
  if (scroller.scrollTop === 0 || initialLast === lastMounted())
    throw new Error("Host rows did not scroll");
  scroller.scrollTop = scroller.scrollHeight;
  await until(() => !!tree.querySelector('[aria-label="host-09999"]'), "last host");
  return [
    metric("hostP95", "host search p95 (ms)", summarize(samples).p95, 60, samples),
    metric(
      "scrollDrop",
      "tree scroll dropped frames (%)",
      100 * frames.droppedShare,
      5,
      timestamps,
    ),
  ];
}

export async function palette() {
  const list = element("[aria-label=Commands][role=listbox]");
  const field = element('[role=combobox][aria-label="Search commands"]');
  const optionCount = () => {
    const size = list.querySelector("[role=option]")?.getAttribute("aria-setsize");
    return size === null || size === undefined
      ? list.querySelectorAll("[role=option]").length
      : Number(size);
  };
  if (optionCount() !== 2000) throw new Error("Expected 2,000 commands, received " + optionCount());
  const samples: number[] = [];
  // One keystroke alternates between the whole matching host group and a narrower prefix.
  input(field, "host-00");
  await until(() => optionCount() < 2000 && optionCount() > 1000, "broad host results");
  const broad = optionCount();
  for (let i = 0; i < 24; i++) {
    const narrow = i % 2 === 0;
    const query = narrow ? "host-00" + String((i / 2) % 9) : "host-00";
    const start = performance.now();
    input(field, query);
    await until(
      () => (narrow ? optionCount() < broad && optionCount() > 0 : optionCount() === broad),
      query,
    );
    const active = document.getElementById(field.getAttribute("aria-activedescendant") ?? "");
    if (!active || !list.contains(active) || active.getBoundingClientRect().height === 0)
      throw new Error("The ranked result is missing");
    samples.push(performance.now() - start);
  }
  return [metric("paletteP95", "palette keystroke p95 (ms)", summarize(samples).p95, 16, samples)];
}

export async function agents() {
  const region = element("section[aria-label=Agents]");
  const keys = Array.from({ length: 500 }, (_, i) => ({
    hostId: null,
    instance: "bench",
    runtimeId: "bench-" + String(i).padStart(3, "0"),
  }));
  for (const key of keys) {
    fakeAgents.now += 1;
    fakeAgents.restore(key, "codex");
  }
  const labels = () =>
    Array.from(region.querySelectorAll("[data-flyout-row]"), (row) =>
      row.getAttribute("aria-label"),
    );
  await until(() => region.querySelectorAll("[data-flyout-row]").length === 500, "500 sessions");
  const initial = labels();
  if (new Set(initial).size !== 500) throw new Error("Agent fixture has duplicate labels");
  const sent: number[] = [];
  const samples: number[] = [];
  const order = new Map(keys.map((key, i) => [key.runtimeId, i]));
  let unstable = false;
  const groupedRows = () => {
    const groups = new Map<string, Element[]>();
    let current: Element[] = [];
    for (const item of region.querySelectorAll('h3[id^="agents-group-"], [data-flyout-row]')) {
      if (item.matches("h3")) {
        current = [];
        groups.set(item.id, current);
      } else current.push(item);
    }
    return groups;
  };
  const observer = new MutationObserver(() => {
    const groups = groupedRows();
    const count = groups.get("agents-group-progress")?.length ?? 0;
    const now = performance.now();
    while (samples.length < count) {
      const started = sent.at(samples.length);
      if (started === undefined) {
        unstable = true;
        return;
      }
      samples.push(now - started);
    }
    const seen = new Set<number>();
    for (const [group, rows] of groups) {
      let previous = -1;
      for (const row of rows) {
        const id = row.getAttribute("aria-label")?.split(". ")[0] ?? "";
        const index = order.get(id) ?? -1;
        if (index <= previous || seen.has(index)) unstable = true;
        if (group === "agents-group-progress" && index >= count) unstable = true;
        seen.add(index);
        previous = index;
      }
    }
    if (seen.size !== keys.length) unstable = true;
  });
  observer.observe(region, { childList: true, subtree: true, characterData: true });
  try {
    // Schedule arrivals independently of commits. A slow update must not reduce the offered rate.
    for (const [i, key] of keys.slice(0, 50).entries()) {
      setTimeout(() => {
        sent.push(performance.now());
        fakeAgents.report(key, { activity: "working" });
      }, i * 20);
    }
    await until(() => unstable || samples.length === 50, "50 rendered status changes");
    if (unstable)
      throw new Error("Regrouping lost, duplicated or reordered sessions during the burst");
  } finally {
    observer.disconnect();
  }
  // Keep the common measurement when this probe runs on pre-toggle main.
  // lists.perf.ts writes the raw result and fails the missing sample count.
  const regroup = metric(
    "regroupP95",
    "agent regroup p95 (ms)",
    summarize(samples).p95,
    16,
    samples,
  );
  if (!region.querySelector('button[aria-label="Group agents by host"]')) return [regroup];
  const orderedLabels = () =>
    labels().toSorted((a, b) => (a === b ? 0 : (a ?? "") < (b ?? "") ? -1 : 1));
  const expected = orderedLabels();
  const membership = () =>
    Array.from(groupedRows(), ([id, rows]) => {
      const heading = element("#" + id, region);
      const count = "(" + String(rows.length) + ")";
      if (
        !heading.textContent?.endsWith(count) ||
        !heading.getAttribute("aria-label")?.endsWith(count)
      )
        throw new Error("Incorrect agent group count for " + id);
      return [id, rows.map((row) => row.getAttribute("aria-label"))] as const;
    });
  const byStatus = JSON.stringify(membership());
  const toggles: number[] = [];
  for (let i = 0; i < 50; i++) {
    const byHost = i % 2 === 0;
    const button = element(
      `button[aria-label="Group agents by ${byHost ? "host" : "status"}"]`,
      region,
    );
    const start = performance.now();
    button.click();
    await until(
      () => !!region.querySelector(byHost ? "#agents-group-local" : "#agents-group-progress"),
      "regrouped headings",
    );
    element("[data-flyout-row]", region).getBoundingClientRect();
    toggles.push(performance.now() - start);
    const groups = membership();
    if (
      byHost
        ? groups.length !== 1 ||
          groups[0]?.[0] !== "agents-group-local" ||
          groups[0][1].length !== keys.length
        : JSON.stringify(groups) !== byStatus
    )
      throw new Error("Changing grouping changed group membership or status order");
    const actual = orderedLabels();
    if (
      actual.length !== expected.length ||
      actual.some((label, index) => label !== expected[index])
    )
      throw new Error("Changing grouping lost a session or changed its status");
  }
  return [
    regroup,
    metric("toggleP95", "agent status/host toggle p95 (ms)", summarize(toggles).p95, 16, toggles),
  ];
}

export async function files() {
  // oxlint-disable-next-line typescript/unbound-method -- Call with the live client and restore its original method.
  const original = FakeProjectFilesClient.prototype.list;
  let received = Number.NaN;
  FakeProjectFilesClient.prototype.list = async function (project, path) {
    const listing = await original.call(this, project, path);
    if (listing.entries.length === 5000) received = performance.now();
    return listing;
  };
  try {
    element('[role=treeitem][aria-label="Bench project"]').click();
    const first = '[data-file-path="file-0000.txt"]';
    await until(() => !!document.querySelector(first), "first file");
    element(first).getBoundingClientRect();
    const opened = performance.now() - received;
    const tree = element('[role=tree][aria-label="Files in Bench project"]');
    tree.scrollTop = tree.scrollHeight;
    await until(() => !!tree.querySelector('[data-file-path="file-4999.txt"]'), "last file");
    return [metric("files", "5,000-entry folder open (ms)", opened, 100)];
  } finally {
    FakeProjectFilesClient.prototype.list = original;
  }
}

const changeRow = (path: string) => '[role=treeitem][aria-label="' + path + ', Modified"]';

export async function changes() {
  const git = sharedFakeGit();
  const original = git.status.bind(git);
  const status = await git.status("project-1", "manual", true);
  status.entries = Array.from({ length: 5000 }, (_, i) => ({
    path: "file-" + String(i).padStart(4, "0") + ".txt",
    state: "modified",
    staged: false,
    origPath: null,
    exactPath: true,
    stats: { additions: 1, deletions: 0, binary: false },
  }));
  let received = Number.NaN;
  git.status = async (_project, trigger, withCounts) => {
    if (trigger === "openChanges" && withCounts) received = performance.now();
    return status;
  };
  try {
    const tab = Array.from(
      document.querySelectorAll<HTMLElement>("[role=tablist][aria-label=Inspector] [role=tab]"),
    ).find((el) => el.textContent === "Changes");
    if (!tab) throw new Error("Missing Changes tab");
    tab.click();
    await until(() => !!document.querySelector(changeRow("file-0000.txt")), "first change");
    element(changeRow("file-0000.txt")).getBoundingClientRect();
    const opened = performance.now() - received;
    const panel = element('[aria-label="Git changes"]');
    if (!panel.textContent?.includes("5000 changed files"))
      throw new Error("Incomplete Changes status");
    const tree = element("[role=tree][aria-label=Changes]", panel);
    const scroller = tree.parentElement!;
    scroller.scrollTop = scroller.scrollHeight;
    await until(() => !!tree.querySelector(changeRow("file-4999.txt")), "last change");
    return [metric("changes", "5,000-file Changes open (ms)", opened, 100)];
  } finally {
    git.status = original;
  }
}
