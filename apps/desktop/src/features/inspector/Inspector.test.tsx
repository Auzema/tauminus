// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { Root } from "@/app/Root.tsx";
import { Frame, FrameContext } from "@/app/Frame.tsx";
import { SessionCommandError, type SessionClient, type SessionEvents } from "@/ipc/sessions.ts";
import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { page, userEvent } from "vitest/browser";
import { Activity, act, type ReactNode } from "react";
import { Workbench } from "@/app/workbench.ts";
import { HostToolsDialog } from "@/features/hosts/HostToolsDialog.tsx";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeForwards } from "@/ipc/fake-forwards.ts";
import { FakeGitClient } from "@/ipc/fake-git.ts";
import { FakeProjectFilesClient } from "@/ipc/fake-project-files.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import type { InspectorClient, BranchSnapshot, ListeningService } from "@/ipc/inspector.ts";
import type { AnswerSpec, PromptKind } from "@/ipc/index.ts";
import type { ConnectionView, HostLinkClient, LinkView } from "@/ipc/host-links.ts";
import { readOnlyFolder } from "@/ipc/inspector.ts";
import { EditorPane } from "@/features/editor/EditorPane.tsx";
import { EditorStore } from "@/features/editor/editor-store.ts";
import { InspectorStore } from "./inspector-store.ts";
import { GitDiffTab } from "./GitDiffTab.tsx";
import { Inspector } from "./Inspector.tsx";
import { PaneTree } from "@/features/workspace/PaneTree.tsx";
import { FIRST_REPLY } from "@/features/terminal/test-support.ts";

const branches = (paths: readonly string[] = []): BranchSnapshot => ({
  paths: [...paths],
  maxCount: 512,
  maxPathBytes: 4096,
  maxPathsBytes: 16000,
});

const project: ProjectView = {
  id: "p",
  host: null,
  hostKnown: true,
  path: "/work",
  name: "Work",
  origin: { kind: "manual" },
  order: 0,
  home: false,
};
const shells: Workbench[] = [];
afterEach(() => {
  for (const shell of shells.splice(0)) shell.dispose();
});
async function fixture({ sessions = fakeSessions }: { sessions?: SessionClient } = {}) {
  const files = new FakeProjectFilesClient();
  await files.create("p", "src", "dir");
  await files.create("p", "src/a.txt", "file");
  await files.write("p", "src/a.txt", "hello read-only preview\n");
  await files.create("p", ".hidden", "file");
  await files.create("p", "README", "file");
  const client: InspectorClient = {
    context: async () => "test",
    list: vi.fn<InspectorClient["list"]>((p, path) => files.list(p, path)),
    read: vi.fn<InspectorClient["read"]>((p, path) => files.read(p, path)),
    mutate: (p, scope, action) => files.mutate(p, scope, action),
    readRange: (p, path, offset, length) => files.readRange(p, path, offset, length),
    write: vi.fn<InspectorClient["write"]>((p, _scope, path, text, options) =>
      files.save(p, path, text, options.expected),
    ),
    status: vi.fn<InspectorClient["status"]>(async () => ({
      branch: "main",
      skipped: 0,
      changes: [
        { path: "src/a.txt", status: " M" },
        { path: "src/b", status: "??" },
        { path: "src/c", status: "??" },
      ],
    })),
    diff: vi.fn<InspectorClient["diff"]>(async () => new TextEncoder().encode("-before\n+after\n")),
    branches: vi.fn<InspectorClient["branches"]>(async () => branches()),
    saveBranches: vi.fn<InspectorClient["saveBranches"]>(async () => {}),
    linkTarget: async (_project, path) => ({ path, directory: false }),
    reveal: vi.fn<InspectorClient["reveal"]>(async () => {}),
  };
  const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);
  const shell = new Workbench({
    sessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    forwards: fakeForwards((_host, rule) => rule),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: { readText: async () => "", writeText },
  });
  shells.push(shell);
  const git = new FakeGitClient();
  const rawStatus = vi.mocked(client.status).getMockImplementation()!;
  const gitStatus = vi.spyOn(git, "status").mockImplementation(async () => {
    const raw = await rawStatus("p");
    return {
      reviewId: JSON.stringify(raw.changes),
      repoRoot: "/work",
      branch: { name: raw.branch, oid: null, upstream: null, ahead: 0, behind: 0, detached: false },
      stale: false,
      truncated: false,
      entries: raw.changes.map((c) => ({
        path: c.path,
        origPath: null,
        staged: false,
        exactPath: true,
        state: c.status === "??" ? "untracked" : "modified",
      })),
    };
  });
  const store = new InspectorStore(client, git);
  return { files, client, git, gitStatus, shell, store, writeText };
}
const listed = (rawName: string, kind: "dir" | "file") => ({
  rawName,
  name: rawName,
  kind,
  size: 0,
  modified: null,
  mode: null,
  uid: null,
  gid: null,
  owner: null,
  group: null,
  sizeClass: null,
});
/** The shown tree's elements: a project tree kept behind an outside folder is hidden. */
const onScreen = (selector: string) =>
  [...document.querySelectorAll<HTMLElement>(selector)].find(
    (el) => !el.closest(".inspector-shelf[hidden]"),
  );
const row = (path: string) => (onScreen(`[data-file-path="${CSS.escape(path)}"]`) ?? null)!;

it("does not list after a delayed branch response arrives while hidden", async () => {
  const f = await fixture();
  let resolve!: (snapshot: BranchSnapshot) => void;
  vi.mocked(f.client.branches).mockReturnValue(
    new Promise((r) => {
      resolve = r;
    }),
  );
  const view = await render(<Inspector {...f} project={project} visible />);
  await view.rerender(<Inspector {...f} project={project} visible={false} />);
  resolve(branches(["src"]));
  await new Promise((r) => setTimeout(r, 20));
  expect(f.client.list).not.toHaveBeenCalled();
});

const rootName = () => onScreen(".inspector-root-name")?.textContent;
const rootPath = () => onScreen(".inspector-root-path")?.textContent;
const note = () => document.body.textContent ?? "";

it("starts the tree at the folder the focused shell moved to, keeping focus where it was", async () => {
  const f = await fixture();
  await f.files.create("p", "src/deep", "dir");
  await f.files.create("p", "src/deep/inner.txt", "file");
  const outside = document.createElement("button");
  document.body.append(outside);
  outside.focus();
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown());
  await expect.poll(() => row("src")).toBeTruthy();

  await view.rerender(shown("/work/src/deep"));
  await expect.poll(rootName).toBe("deep");
  expect(rootPath()).toBe("/work/src/deep");
  // Rows keep their project paths, so opening and Git work as before.
  await expect.poll(() => row("src/deep/inner.txt")?.getAttribute("aria-level")).toBe("2");
  expect(row("src")).toBeNull();
  expect(row("README")).toBeNull();
  expect(document.activeElement).toBe(outside);

  // Project root shows the whole project until the shell moves again.
  await view.getByRole("button", { name: "Project root" }).click();
  await expect.poll(rootName).toBe("Work");
  await expect.poll(() => row("README")).toBeTruthy();
  await view.rerender(shown("/work/src"));
  await expect.poll(rootName).toBe("src");

  // While the next folder is listed the tree stays on the one it shows, so a
  // cd never flashes an empty tree.
  await f.files.create("p", "src/slow", "dir");
  await f.files.create("p", "src/slow/late.txt", "file");
  const slowList = deferred<void>();
  const list = f.client.list;
  vi.mocked(list).mockImplementation(async (p, path) => {
    if (path === "src/slow") await slowList.promise;
    return f.files.list(p, path);
  });
  await view.rerender(shown("/work/src/slow"));
  await new Promise((done) => setTimeout(done, 50));
  expect(rootName()).toBe("src");
  expect(row("src/deep")).toBeTruthy();
  slowList.resolve();
  await expect.poll(rootName).toBe("slow");
  await expect.poll(() => row("src/slow/late.txt")).toBeTruthy();
  vi.mocked(list).mockImplementation((p, path) => f.files.list(p, path));

  // A folder outside the project, or the project itself, shows the project.
  await view.rerender(shown("/workshop"));
  await expect.poll(rootName).toBe("Work");
  await view.rerender(shown("/work"));
  expect(rootName()).toBe("Work");
  expect(view.getByRole("button", { name: "Project root" }).elements()).toHaveLength(0);
  outside.remove();
});

it("shows the files of a shell folder however the shell reached it", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} editor={editor} />
    </div>
  );
  const view = await render(shown());
  await expect.poll(() => row("README")).toBeTruthy();

  // `mkdir -p a/b && cd a/b`: no listing names `a` yet.
  await f.files.create("p", "a", "dir");
  await f.files.create("p", "a/b", "dir");
  await f.files.create("p", "a/b/made.txt", "file");
  await view.rerender(shown("/work/a/b"));
  await expect.poll(rootName).toBe("b");
  await expect.poll(() => row("a/b/made.txt")).toBeTruthy();

  // A folder reached through a link inside the project.
  await f.files.create("p", "alias", "dir");
  await f.files.create("p", "alias/linked.txt", "file");
  const list = vi.mocked(f.client.list).getMockImplementation()!;
  vi.mocked(f.client.list).mockImplementation(async (id, path) => {
    const listing = await list(id, path);
    if (path) return listing;
    const entries = structuredClone(listing.entries);
    const alias = entries.find((entry) => entry.rawName === "alias");
    if (alias) Object.assign(alias, { kind: "link" });
    return { ...listing, entries };
  });
  await view.getByRole("button", { name: "Refresh" }).click();
  await view.rerender(shown("/work/alias"));
  await expect.poll(rootName).toBe("alias");
  await expect.poll(() => row("alias/linked.txt")).toBeTruthy();

  // Collapse all, then Refresh, still lists the folder shown.
  await view.rerender(shown("/work/src"));
  await expect.poll(() => row("src/a.txt")).toBeTruthy();
  await f.files.create("p", "src/later.txt", "file");
  await view.getByRole("button", { name: "Collapse all folders" }).click();
  await view.getByRole("button", { name: "Refresh" }).click();
  await expect.poll(() => row("src/later.txt")).toBeTruthy();

  // The folder menu acts on the folder shown: New file lands in it, and
  // Copy absolute path copies it.
  const copied = vi.spyOn(f.shell.terminalTools, "writeClipboardText").mockResolvedValue();
  await view.getByRole("button", { name: "Project folder actions" }).click();
  await page.getByRole("menuitem", { name: "Copy absolute path" }).click();
  expect(copied).toHaveBeenCalledWith("/work/src");
  await view.getByRole("button", { name: "Project folder actions" }).click();
  await page.getByRole("menuitem", { name: "New file" }).click();
  await userEvent.keyboard("fresh.txt{Enter}");
  await expect.poll(() => row("src/fresh.txt")).toBeTruthy();
  expect(row("fresh.txt")).toBeNull();

  // Reveal in tree for a file outside the folder shows it from the project root.
  editor.getSnapshot().navigators.get("p")?.reveal("a/b/made.txt");
  await expect.poll(rootName).toBe("Work");
  await expect.poll(() => row("a/b/made.txt")).toBeTruthy();

  // Filtering inside a dot folder finds its files with hidden files off.
  await f.files.create("p", ".github", "dir");
  await f.files.create("p", ".github/ci.yml", "file");
  await view.getByRole("button", { name: "Refresh" }).click();
  await view.rerender(shown("/work/.github"));
  await expect.poll(rootName).toBe(".github");
  await expect.poll(() => row(".github/ci.yml")).toBeTruthy();
  await view.getByRole("button", { name: "Filter files" }).click();
  await userEvent.keyboard("ci");
  await expect.poll(() => row(".github/ci.yml")).toBeTruthy();
});

it("moves focus to the root row when Project root is pressed", async () => {
  const f = await fixture();
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/work/src"));
  await expect.poll(rootName).toBe("src");
  await view.getByRole("button", { name: "Project root" }).click();
  await expect.poll(rootName).toBe("Work");
  await expect.poll(() => document.activeElement?.classList.contains("inspector-root")).toBe(true);
});

it("keeps the project's tree behind a folder outside it, and returns for its tools", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  f.client.folder = () =>
    readOnlyFolder(f.client, {
      list: (p, path) => elsewhere.list(p, path),
      read: (p, path) => elsewhere.read(p, path),
      readRange: (p, path, offset, length) => elsewhere.readRange(p, path, offset, length),
      linkTarget: async (_p, path) => ({ path, directory: false }),
    });
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} editor={editor} />
    </div>
  );
  const view = await render(shown("/work"));
  await expect.poll(() => row("README")).toBeTruthy();
  const rootLists = () => vi.mocked(f.client.list).mock.calls.filter(([, p]) => p === "").length;
  const before = rootLists();

  // Out and back: the project is not listed again.
  await view.rerender(shown("/tmp/out"));
  await expect.poll(rootName).toBe("out");
  await expect.poll(() => row("notes.md")).toBeTruthy();
  await view.rerender(shown("/work"));
  await expect.poll(rootName).toBe("Work");
  expect(row("README")).toBeTruthy();
  expect(rootLists()).toBe(before);

  // The editor's Reveal in tree shows the project again.
  await view.rerender(shown("/tmp/out"));
  await expect.poll(rootName).toBe("out");
  editor.getSnapshot().navigators.get("p")?.reveal("src/a.txt");
  await expect.poll(rootName).toBe("Work");
  await expect.poll(() => row("src/a.txt")).toBeTruthy();

  // So does a Changes request from the project menu.
  await view.rerender(shown("/tmp/other"));
  await expect.poll(rootName).toBe("other");
  f.shell.inspectorRequests.show("p", "changes");
  await expect
    .element(view.getByRole("tab", { name: "Changes" }))
    .toHaveAttribute("aria-selected", "true");
  expect(row("notes.md")).toBeNull();
});

it("scans the project's ports and takes Changes requests while a folder outside it is shown", async () => {
  const f = await fixture();
  const scan = vi.fn<NonNullable<InspectorClient["scanPorts"]>>().mockResolvedValue([]);
  f.client.scanPorts = scan;
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  f.client.folder = () =>
    readOnlyFolder(f.client, {
      list: (p, path) => elsewhere.list(p, path),
      read: (p, path) => elsewhere.read(p, path),
      readRange: (p, path, offset, length) => elsewhere.readRange(p, path, offset, length),
      linkTarget: async (_p, path) => ({ path, directory: false }),
    });
  const other: ProjectView = { ...project, id: "q", path: "/other", name: "Other" };
  const shown = (shownProject: ProjectView, followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={shownProject} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown(project, "/tmp/out"));
  await expect.poll(rootName).toBe("out");

  // Ports scans the project, not the folder shown.
  await view.getByRole("tab", { name: "Ports", exact: true }).click();
  await view.getByRole("button", { name: "Scan ports" }).click();
  await expect.poll(() => scan.mock.calls.length).toBe(1);
  await expect.element(view.getByText("No listening ports found.")).toBeVisible();

  // Project root focuses the project's root row once the folder's pane is gone.
  await view.getByRole("tab", { name: "Files", exact: true }).click();
  await view.getByRole("button", { name: "Project root" }).click();
  await expect.poll(rootName).toBe("Work");
  await expect.poll(() => document.activeElement?.classList.contains("inspector-root")).toBe(true);
  expect(document.activeElement?.closest(".inspector-shelf")).not.toBeNull();

  // Changes from this project's menu, chosen while another project is shown.
  await view.rerender(shown(other));
  await expect.poll(rootName).toBe("Other");
  f.shell.inspectorRequests.show("p", "changes");
  await view.rerender(shown(project, "/tmp/elsewhere"));
  await expect
    .element(view.getByRole("tab", { name: "Changes" }))
    .toHaveAttribute("aria-selected", "true");
  // The project's pane shows it, not the folder's.
  expect(document.querySelector<HTMLElement>(".inspector-shelf")?.hidden).toBe(false);
});

it("shows a folder outside the project read-only while the shell is in it", async () => {
  const f = await fixture();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  await elsewhere.create("p", "lib", "dir");
  await elsewhere.create("p", "lib/inner.txt", "file");
  await elsewhere.write("p", "notes.md", "outside notes\n");
  const roots: string[] = [];
  const linkTarget = vi.fn<InspectorClient["linkTarget"]>(async (_p, path) =>
    path === "to-lib" ? { path: "lib", directory: true } : { path: "notes.md", directory: false },
  );
  const read = vi.fn<InspectorClient["read"]>((p, path) =>
    elsewhere.read(p, path === "to-notes" ? "notes.md" : path),
  );
  f.client.folder = (scope) => {
    roots.push(scope.root);
    expect(scope).toEqual({ host: null, root: scope.root, context: "test" });
    return readOnlyFolder(f.client, {
      list: async (p, path) => {
        const listing = await elsewhere.list(p, path);
        if (path) return listing;
        const links = ["to-lib", "to-notes"].map((name) =>
          Object.assign(listed(name, "file"), { kind: "link" as const }),
        );
        return { ...listing, entries: [...listing.entries, ...links] };
      },
      read,
      readRange: (p, path, offset, length) => elsewhere.readRange(p, path, offset, length),
      linkTarget,
    });
  };
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown());
  await expect.poll(() => row("README")).toBeTruthy();

  await view.rerender(shown("/Volumes/Workspace/elsewhere"));
  await expect.poll(rootName).toBe("elsewhere");
  expect(rootPath()).toBe("/Volumes/Workspace/elsewhere");
  await expect.poll(() => row("notes.md")).toBeTruthy();
  expect(row("README")).toBeNull();
  expect(roots).toEqual(["/Volumes/Workspace/elsewhere"]);
  // It says why the actions are gone.
  await expect
    .element(
      view.getByRole("status").filter({ hasText: "outside the project, so it is read-only" }),
    )
    .toBeVisible();
  // Nothing in it may change: no file actions, no rename, no dragging.
  expect(row("notes.md").getAttribute("draggable")).toBe("false");
  row("notes.md").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }));
  const menu = page.getByRole("menu");
  await expect.element(menu).toBeVisible();
  expect(menu.getByRole("menuitem", { name: "Rename" }).elements()).toHaveLength(0);
  expect(menu.getByRole("menuitem", { name: "New file" }).elements()).toHaveLength(0);
  await userEvent.keyboard("{Escape}");

  // Links open through the folder: a folder in the tree, a file in the preview.
  await userEvent.click(row("to-lib"));
  await vi.waitFor(() => expect(row("lib/inner.txt")).toBeTruthy());
  expect(linkTarget).toHaveBeenCalledWith("p", "to-lib");
  await userEvent.click(row("to-notes"));
  await vi.waitFor(() =>
    expect(
      document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Read-only file contents"]')
        ?.value,
    ).toContain("outside notes"),
  );
  expect(read).toHaveBeenCalledWith("p", "to-notes", expect.anything());
  await view.getByRole("button", { name: "Close preview" }).click();

  await view.getByRole("button", { name: "Project root" }).click();
  await expect.poll(rootName).toBe("Work");
  await expect.poll(() => row("README")).toBeTruthy();
  // The next cd follows again.
  await view.rerender(shown("/Volumes/Workspace/other"));
  await expect.poll(rootName).toBe("other");
});

it("keeps a project added through a link writable at its physical path", async () => {
  const f = await fixture();
  await f.files.create("p", "src/deep", "dir");
  const folder = vi.fn<NonNullable<InspectorClient["folder"]>>();
  f.client.folder = folder;
  // `/work` links to `/data/work`; a shell in it reports the physical path.
  f.client.projectRoot = vi.fn<NonNullable<InspectorClient["projectRoot"]>>(
    async () => "/data/work",
  );
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/data/work"));
  await expect.poll(() => row("README")).toBeTruthy();
  expect(rootName()).toBe("Work");
  await expect.element(view.getByRole("tab", { name: "Changes" })).toBeEnabled();

  // A physical subfolder maps to its project path and keeps file actions.
  await view.rerender(shown("/data/work/src/deep"));
  await expect.poll(rootName).toBe("deep");
  expect(rootPath()).toBe("/work/src/deep");
  await view.rerender(shown("/data/work/src"));
  await expect.poll(() => row("src/a.txt")).toBeTruthy();
  row("src/a.txt").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }));
  const menu = page.getByRole("menu");
  await expect.element(menu).toBeVisible();
  expect(menu.getByRole("menuitem", { name: "Rename" }).elements()).toHaveLength(1);
  await userEvent.keyboard("{Escape}");
  expect(folder).not.toHaveBeenCalled();
  expect(f.client.projectRoot).toHaveBeenCalledOnce();

  // A folder that is really outside still opens read-only.
  await view.rerender(shown("/data/other"));
  await vi.waitFor(() => expect(folder).toHaveBeenCalled());
  expect(folder.mock.calls[0]![0].root).toBe("/data/other");
});

/** Host links whose status the test sets, and the views it sends. */
/** `replay` tells a new subscriber the last status, as the app's client does. */
function hostLinks({ replay = false } = {}) {
  const listeners = new Set<(status: LinkView) => void>();
  let last: LinkView | undefined;
  const client: HostLinkClient = {
    subscribe: (_id, status) => {
      listeners.add(status);
      if (replay && last) status(last);
      return () => {
        listeners.delete(status);
      };
    },
    reconnect: async () => {},
    cancel: async () => {},
    disable: async () => {},
  };
  const send = (connection: ConnectionView) =>
    act(() => {
      last = {
        kind: "status",
        connection,
        freshness: { kind: "neverRead" },
        unconfirmed: null,
      };
      for (const listener of listeners) listener(last);
    });
  return { client, send };
}

it("asks for a linked root again once the host is connected, keeping the writable tree", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  const links = hostLinks();
  Object.assign(f.shell, { hostLinks: links.client });
  const folder = vi.fn<NonNullable<InspectorClient["folder"]>>();
  f.client.folder = folder;
  // Before the host is connected the root cannot be resolved.
  f.client.projectRoot = vi
    .fn<NonNullable<InspectorClient["projectRoot"]>>()
    .mockRejectedValueOnce(new Error("Reconnect before opening the preview."))
    .mockResolvedValue("/data/work");
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible followFolder="/data/work/src" />
    </div>,
  );
  await vi.waitFor(() => expect(f.client.projectRoot).toHaveBeenCalledOnce());
  // Not yet known to be the project: shown read-only for now.
  await vi.waitFor(() => expect(folder).toHaveBeenCalled());
  links.send({ kind: "connecting", syncing: false });
  expect(f.client.projectRoot).toHaveBeenCalledOnce();
  links.send({ kind: "connected" });
  await vi.waitFor(() => expect(f.client.projectRoot).toHaveBeenCalledTimes(2));
  await expect.poll(rootName).toBe("src");
  expect(rootPath()).toBe("/work/src");
  await expect.poll(() => row("src/a.txt")).toBeTruthy();
  row("src/a.txt").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }));
  const menu = page.getByRole("menu");
  await expect.element(menu).toBeVisible();
  expect(menu.getByRole("menuitem", { name: "Rename" }).elements()).toHaveLength(1);
  await userEvent.keyboard("{Escape}");
  await expect.element(view.getByRole("tab", { name: "Changes" })).toBeEnabled();
  // The answer is kept: the host coming back again asks nothing more.
  links.send({
    kind: "reconnecting",
    attempt: 1,
    retryAtMs: null,
    reason: "",
    class: "networkOrDns",
  });
  links.send({ kind: "connected" });
  expect(f.client.projectRoot).toHaveBeenCalledTimes(2);
});

it("keeps the writable tree for the project's folder spelled another way", async () => {
  const f = await fixture();
  await f.files.create("p", "src/deep", "dir");
  const folder = vi.fn<NonNullable<InspectorClient["folder"]>>();
  f.client.folder = folder;
  f.client.projectRoot = vi.fn<NonNullable<InspectorClient["projectRoot"]>>(
    async () => "/data/work",
  );
  // `/home/me/second` is another link to `/data/work`; `/Users/me/WORK` is
  // `/work` in another letter case on a disk that ignores it.
  const real: Record<string, string> = {
    "/home/me/second": "/data/work",
    "/Users/me/WORK/src/deep": "/data/work/src/deep",
    "/data/other": "/data/other",
  };
  const resolveFolder = vi.fn<NonNullable<InspectorClient["resolveFolder"]>>(
    async (_project, scope) => {
      const answer = real[scope.root];
      if (answer === undefined) throw new Error("not found");
      return answer;
    },
  );
  f.client.resolveFolder = resolveFolder;
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/home/me/second"));
  await expect.poll(() => row("README")).toBeTruthy();
  expect(rootName()).toBe("Work");
  expect(resolveFolder.mock.calls[0]![1]).toEqual({
    host: null,
    root: "/home/me/second",
    context: "test",
  });
  await view.rerender(shown("/Users/me/WORK/src/deep"));
  await expect.poll(rootName).toBe("deep");
  expect(rootPath()).toBe("/work/src/deep");
  await expect.element(view.getByRole("tab", { name: "Changes" })).toBeEnabled();
  expect(folder).not.toHaveBeenCalled();
  // A folder inside as text is never asked about; one asked about is asked
  // again on each cd into it, since a link there may have moved.
  await view.rerender(shown("/work/src"));
  await expect.poll(rootName).toBe("src");
  await view.rerender(shown("/Users/me/WORK/src/deep"));
  await expect.poll(rootName).toBe("deep");
  expect(resolveFolder).toHaveBeenCalledTimes(3);

  // A folder really outside, or one the host cannot resolve, stays read-only.
  await view.rerender(shown("/data/other"));
  await vi.waitFor(() => expect(folder).toHaveBeenCalled());
  expect(folder.mock.calls.at(-1)![0].root).toBe("/data/other");
  await view.rerender(shown("/gone"));
  await vi.waitFor(() => expect(folder.mock.calls.at(-1)![0].root).toBe("/gone"));
  // A failure is not remembered: the folder is asked about again next time.
  await view.rerender(shown("/work"));
  await view.rerender(shown("/gone"));
  await vi.waitFor(() =>
    expect(resolveFolder.mock.calls.filter(([, scope]) => scope.root === "/gone")).toHaveLength(2),
  );
});

/** A read-only folder client over `files`, recording the roots it is opened at. */
function outsideFolders(f: Awaited<ReturnType<typeof fixture>>, files: FakeProjectFilesClient) {
  const opened: string[] = [];
  const list = vi.fn<InspectorClient["list"]>((p, path) => files.list(p, path));
  f.client.folder = (scope) => {
    opened.push(scope.root);
    return readOnlyFolder(f.client, {
      list,
      read: (p, path) => files.read(p, path),
      readRange: (p, path, offset, length) => files.readRange(p, path, offset, length),
      linkTarget: async (_p, path) => ({ path, directory: false }),
    });
  };
  return { opened, list };
}

/** A `resolveFolder` that answers each folder when the test says so. */
function lateResolve() {
  const waiting = new Map<string, (real: string) => void>();
  const resolveFolder = vi.fn<NonNullable<InspectorClient["resolveFolder"]>>(
    (_project, scope) => new Promise((answer) => waiting.set(scope.root, answer)),
  );
  /** Waits until `root` is asked about, then answers `real`. */
  const answer = async (root: string, real = root) => {
    await vi.waitFor(() => expect(waiting.has(root)).toBe(true));
    act(() => {
      waiting.get(root)?.(real);
      waiting.delete(root);
    });
  };
  return { resolveFolder, answer, waiting };
}

it("never opens another project's folder while the shell's folder is looked up", async () => {
  const f = await fixture();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  const { opened } = outsideFolders(f, elsewhere);
  const late = lateResolve();
  f.client.resolveFolder = late.resolveFolder;
  const other: ProjectView = { ...project, id: "q", path: "/other", name: "Other" };
  const shown = (shownProject: ProjectView, followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={shownProject} visible followFolder={followFolder} />
    </div>
  );
  // B is shown with its shell in `/b`, outside it.
  const view = await render(shown(other, "/b"));
  await late.answer("/b");
  await expect.poll(rootName).toBe("b");
  // A, whose shell is in an outside folder not looked up before.
  const before = opened.length;
  await view.rerender(shown(project, "/out-a"));
  await vi.waitFor(() => expect(late.waiting.has("/out-a")).toBe(true));
  await expect.poll(rootName).toBe("Work");
  expect(opened.slice(before)).not.toContain("/b");
  await late.answer("/out-a");
  await expect.poll(rootName).toBe("out-a");
  expect(opened.slice(before)).not.toContain("/b");
});

it.each([
  { bFolder: undefined, bName: "Other" },
  { bFolder: "/b", bName: "b" },
])(
  "keeps a Changes request until the shell's folder is looked up, from $bFolder",
  async ({ bFolder, bName }) => {
    const f = await fixture();
    const elsewhere = new FakeProjectFilesClient();
    await elsewhere.create("p", "notes.md", "file");
    const { opened } = outsideFolders(f, elsewhere);
    const late = lateResolve();
    f.client.resolveFolder = late.resolveFolder;
    const other: ProjectView = { ...project, id: "q", path: "/other", name: "Other" };
    const shown = (shownProject: ProjectView, followFolder?: string) => (
      <div style={{ height: 500, width: 340 }}>
        <Inspector {...f} project={shownProject} visible followFolder={followFolder} />
      </div>
    );
    const view = await render(shown(other, bFolder));
    if (bFolder) await late.answer(bFolder);
    await expect.poll(rootName).toBe(bName);
    // Changes from A's menu, chosen while B is shown and A's shell is outside A.
    f.shell.inspectorRequests.show("p", "changes");
    await view.rerender(shown(project, "/out-a"));
    // The project's Changes tab shows until the answer, so wait for it to land.
    await late.answer("/out-a");
    await vi.waitFor(() => expect(opened).toContain("/out-a"));
    await new Promise((done) => setTimeout(done, 100));
    expect(document.querySelector<HTMLElement>(".inspector-shelf")?.hidden).toBe(false);
    await expect
      .element(view.getByRole("tab", { name: "Changes" }))
      .toHaveAttribute("aria-selected", "true");
    expect(row("notes.md")).toBeNull();
  },
);

it("asks for a failed shell folder again once the host is connected", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  const links = hostLinks();
  Object.assign(f.shell, { hostLinks: links.client });
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  // `/home/me/linked` links to `/work`; it cannot be resolved before the host connects.
  const resolveFolder = vi
    .fn<NonNullable<InspectorClient["resolveFolder"]>>()
    .mockRejectedValueOnce(new Error("Reconnect before opening the preview."))
    .mockResolvedValue("/work");
  f.client.resolveFolder = resolveFolder;
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible followFolder="/home/me/linked" />
    </div>,
  );
  await expect.poll(rootName).toBe("linked");
  expect(resolveFolder).toHaveBeenCalledOnce();
  links.send({ kind: "connected" });
  await vi.waitFor(() => expect(resolveFolder).toHaveBeenCalledTimes(2));
  await expect.poll(rootName).toBe("Work");
  await expect.poll(() => row("README")).toBeTruthy();
  await expect.element(view.getByRole("tab", { name: "Changes" })).toBeEnabled();
});

it.each(["projectRoot", "resolveFolder"] as const)(
  "asks a failed %s again after Reconnect in a folder outside the project",
  async (failing) => {
    const f = await fixture();
    await f.files.create("p", "src/deep", "dir");
    const remote = { ...project, host: "saved" };
    vi.spyOn(f.shell.projects, "connect").mockResolvedValue(undefined);
    const elsewhere = new FakeProjectFilesClient();
    await elsewhere.create("p", "notes.md", "file");
    const { list } = outsideFolders(f, elsewhere);
    // The folder's first listing needs the connection.
    list.mockRejectedValueOnce(
      new SessionCommandError({
        code: "connect_failed",
        message: "File listing needs a connection.",
      }),
    );
    // `/work` links to `/data/work`; `/home/me/src` is `/work/src` through a link.
    let followFolder: string;
    let asked: () => number;
    if (failing === "projectRoot") {
      const projectRoot = vi
        .fn<NonNullable<InspectorClient["projectRoot"]>>()
        .mockRejectedValueOnce(new Error("not connected"))
        .mockResolvedValue("/data/work");
      f.client.projectRoot = projectRoot;
      followFolder = "/data/work/src";
      asked = () => projectRoot.mock.calls.length;
    } else {
      const resolveFolder = vi
        .fn<NonNullable<InspectorClient["resolveFolder"]>>()
        .mockRejectedValueOnce(new Error("not connected"))
        .mockResolvedValue("/work/src");
      f.client.resolveFolder = resolveFolder;
      followFolder = "/home/me/src";
      asked = () => resolveFolder.mock.calls.length;
    }
    const view = await render(
      <div style={{ height: 500, width: 340 }}>
        <Inspector {...f} project={remote} visible followFolder={followFolder} />
      </div>,
    );
    await expect.element(view.getByRole("button", { name: "Reconnect" })).toBeVisible();
    expect(rootName()).toBe("src");
    expect(rootPath()).toBe(followFolder);
    expect(asked()).toBe(1);
    await view.getByRole("button", { name: "Reconnect" }).click();
    await vi.waitFor(() => expect(asked()).toBe(2));
    await expect.poll(rootPath).toBe("/work/src");
    await expect.poll(() => row("src/a.txt")).toBeTruthy();
    row("src/a.txt").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }));
    const menu = page.getByRole("menu");
    await expect.element(menu).toBeVisible();
    expect(menu.getByRole("menuitem", { name: "Rename" }).elements()).toHaveLength(1);
    await userEvent.keyboard("{Escape}");
  },
);

it("drops a late root answer for a project no longer shown", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  const links = hostLinks();
  Object.assign(f.shell, { hostLinks: links.client });
  let lateRoot: ((root: string) => void) | undefined;
  let asks = 0;
  f.client.projectRoot = vi.fn<NonNullable<InspectorClient["projectRoot"]>>((id) => {
    if (id === "p" && asks++ > 0)
      return new Promise((answer) => {
        lateRoot = answer;
      });
    return Promise.reject(new Error("not connected"));
  });
  const other: ProjectView = { ...project, id: "q", path: "/other", name: "Other" };
  const shown = (shownProject: ProjectView) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={shownProject} visible />
    </div>
  );
  const view = await render(shown(remote));
  await expect.poll(rootName).toBe("Work");
  // The host comes back: A's root is asked again, and answers late.
  links.send({ kind: "connected" });
  await vi.waitFor(() => expect(lateRoot).toBeDefined());
  await view.rerender(shown(other));
  await expect.poll(rootName).toBe("Other");
  act(() => lateRoot?.("/data/work"));
  await new Promise((done) => setTimeout(done, 50));
  expect(rootName()).toBe("Other");
  expect(note()).not.toContain("Verifying connection context");
});

it("shows a sign-in prompt from the project's tree while a folder outside it is in front", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({
      code: "connect_failed",
      message: "File listing needs a connection.",
    }),
  );
  let ask: ((question: PromptKind) => Promise<AnswerSpec>) | undefined;
  let connected: (() => void) | undefined;
  vi.spyOn(f.shell.projects, "connect").mockImplementation((_host, prompt) => {
    ask = prompt;
    return new Promise((done) => {
      connected = done;
    });
  });
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown());
  await view.getByRole("button", { name: "Reconnect" }).click();
  await vi.waitFor(() => expect(ask).toBeDefined());
  // A pane outside the project takes focus before the prompt arrives.
  await view.rerender(shown("/tmp/out"));
  await expect.poll(rootName).toBe("out");
  let answered: Promise<AnswerSpec> | undefined;
  act(() => {
    answered = ask?.({ kind: "password", endpoint: "me@saved" });
  });
  const dialog = page.getByRole("dialog");
  await expect.element(dialog).toBeVisible();
  expect(dialog.element().closest("[hidden]")).toBeNull();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(answered).resolves.toEqual({ kind: "cancel" });
  // Answered, the folder outside the project is in front again.
  await expect.element(dialog).not.toBeInTheDocument();
  await expect.poll(rootName).toBe("out");
  connected?.();
});

it("starts the tree at a shell folder that is large, unreadable or listed late", async () => {
  const f = await fixture();
  await f.files.create("p", "big", "dir");
  await Promise.all(
    Array.from({ length: 5_100 }, (_, i) => f.files.create("p", `big/f${i}.txt`, "file")),
  );
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown());
  await expect.poll(() => row("README")).toBeTruthy();

  // A folder past the listing limit still shows its first entries.
  await view.rerender(shown("/work/big"));
  await expect.poll(rootName).toBe("big");
  await expect.poll(() => row("big/f0.txt")).toBeTruthy();
  expect(note()).toContain("Only the first 5,000 entries");

  // A folder made after its parent was listed (mkdir && cd) shows too, and the
  // limit notice belongs to the big folder only.
  await f.files.create("p", "src/late", "dir");
  await f.files.create("p", "src/late/new.txt", "file");
  await view.rerender(shown("/work/src/late"));
  await expect.poll(rootName).toBe("late");
  await expect.poll(() => row("src/late/new.txt")).toBeTruthy();
  expect(note()).not.toContain("Only the first 5,000 entries");

  // A folder that cannot be listed says so instead of showing nothing.
  const list = f.client.list;
  vi.mocked(list).mockImplementation(async (p, path) => {
    if (path === "locked") throw new Error("Permission denied");
    return f.files.list(p, path);
  });
  await f.files.create("p", "locked", "dir");
  await view.rerender(shown("/work/locked"));
  await expect.poll(rootName).toBe("locked");
  await expect.poll(note).toContain("Permission denied");
});

it("follows a cd without saving the folder as opened, at the saved limit and below an unlistable parent", async () => {
  const f = await fixture();
  // Saved open folders at the limit: following must not need another one.
  const full = Array.from({ length: 512 }, (_, i) => `saved${i}`);
  vi.mocked(f.client.branches).mockResolvedValue(branches(full));
  await f.files.create("p", "locked", "dir");
  await f.files.create("p", "locked/inner", "dir");
  await f.files.create("p", "locked/inner/in.txt", "file");
  vi.mocked(f.client.list).mockImplementation(async (p, path) => {
    if (path === "locked") throw new Error("Permission denied");
    return f.files.list(p, path);
  });
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown());
  await expect.poll(() => row("README")).toBeTruthy();
  await view.rerender(shown("/work/src"));
  await expect.poll(rootName).toBe("src");
  await expect.poll(() => row("src/a.txt")).toBeTruthy();
  // A folder that can be entered below one that cannot be listed.
  await view.rerender(shown("/work/locked/inner"));
  await expect.poll(rootName).toBe("inner");
  await expect.poll(() => row("locked/inner/in.txt")).toBeTruthy();
  expect(f.client.saveBranches).not.toHaveBeenCalled();
});

it("shows the target of a folder link that leads outside the followed folder", async () => {
  const f = await fixture();
  await f.files.create("p", "lib", "dir");
  await f.files.create("p", "lib/l.txt", "file");
  await f.files.create("p", "src/tolib", "file");
  await f.files.create("p", "src/toroot", "file");
  const list = vi.mocked(f.client.list).getMockImplementation()!;
  vi.mocked(f.client.list).mockImplementation(async (id, path) => {
    const listing = await list(id, path);
    const entries = structuredClone(listing.entries);
    for (const item of entries)
      if (item.rawName === "tolib" || item.rawName === "toroot")
        Object.assign(item, { kind: "link" });
    return { ...listing, entries };
  });
  vi.spyOn(f.client, "linkTarget").mockImplementation(async (_project, path) => ({
    path: path === "src/tolib" ? "lib" : "",
    directory: true,
  }));
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/work/src"));
  await expect.poll(rootName).toBe("src");
  await expect.poll(() => row("src/tolib")).toBeTruthy();
  // `../lib`: the tree shows it from the project root.
  await userEvent.click(row("src/tolib"));
  await expect.poll(rootName).toBe("Work");
  await expect.poll(() => row("lib/l.txt")).toBeTruthy();
  // The next cd follows again; a link to the project root shows it.
  await view.rerender(shown("/work"));
  await view.rerender(shown("/work/src"));
  await expect.poll(rootName).toBe("src");
  await expect.poll(() => row("src/toroot")).toBeTruthy();
  await userEvent.click(row("src/toroot"));
  await expect.poll(rootName).toBe("Work");
  await expect.poll(() => row("README")).toBeTruthy();
});

it.each(["/work/./src", "/work//src", "/work/src/."])(
  "shows the project root for a reported folder %s",
  async (folder) => {
    const f = await fixture();
    await render(
      <div style={{ height: 500, width: 340 }}>
        <Inspector {...f} project={project} visible followFolder={folder} />
      </div>,
    );
    await expect.poll(() => row("README")).toBeTruthy();
    expect(rootName()).toBe("Work");
  },
);

it("keeps the followed folder and the Project root choice while a pane without a shell is focused", async () => {
  let events: SessionEvents | undefined;
  const sessions: SessionClient = {
    ...fakeSessions,
    open: (spec, size, opened) => {
      events = opened;
      return fakeSessions.open(spec, size, opened);
    },
  };
  const f = await fixture({ sessions });
  const editor = new EditorStore();
  vi.spyOn(f.shell.projects, "getSnapshot").mockReturnValue({
    status: "ready",
    projects: [project],
  });
  f.shell.workspace.newTab({ host: null, project: project.id, kind: "terminal" });
  const terminal = f.shell.workspace.activeTab!.id;
  const view = await render(
    <div style={{ width: 1500, height: 800 }}>
      <Root shell={f.shell} inspector={f.store} editor={editor} />
    </div>,
  );
  await vi.waitFor(() => {
    expect(f.shell.activeController()?.getStatus().kind).toBe("running");
    expect(events).toBeDefined();
  }, FIRST_REPLY);
  const cd = (folder: string) =>
    events!.onOutput(
      new TextEncoder().encode(
        `\r\n\u001b]133;A\u0007\u001b]7;file://localhost${folder}\u0007$ \u001b]133;B\u0007`,
      ),
    );
  cd("/work/src");
  await expect.poll(rootName).toBe("src");
  // A diff tab has no shell: the tree stays on the folder it follows.
  const diff = f.shell.workspace.openDiff(project, "src/a.txt", "head", "src/a.txt");
  expect(diff).toBeDefined();
  await expect.poll(() => f.shell.workspace.activeTab?.id).toBe(diff);
  await new Promise((done) => setTimeout(done, 50));
  expect(rootName()).toBe("src");
  // Project root holds across the diff tab and back, until the next cd.
  await view.getByRole("button", { name: "Project root" }).click();
  await expect.poll(rootName).toBe("Work");
  f.shell.workspace.activateTab(terminal);
  await expect.poll(() => f.shell.workspace.activeTab?.id).toBe(terminal);
  f.shell.workspace.activateTab(diff!);
  await expect.poll(() => f.shell.workspace.activeTab?.id).toBe(diff);
  f.shell.workspace.activateTab(terminal);
  await new Promise((done) => setTimeout(done, 50));
  expect(rootName()).toBe("Work");
  // The next cd follows again.
  await f.files.create("p", "src/deep", "dir");
  cd("/work/src/deep");
  await expect.poll(rootName).toBe("deep");
});

it("keeps each project's Project root choice through a switch to another project", async () => {
  const f = await fixture();
  const other: ProjectView = { ...project, id: "q", name: "Other" };
  await f.files.create("q", "src", "dir");
  await f.files.create("q", "src/q.txt", "file");
  const shown = (p: ProjectView, followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={p} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown(project, "/work/src"));
  await expect.poll(rootName).toBe("src");
  await view.getByRole("button", { name: "Project root" }).click();
  await expect.poll(rootName).toBe("Work");
  // Another project with a shell in the same folder path still follows it.
  await view.rerender(shown(other, "/work/src"));
  await expect.poll(rootName).toBe("src");
  await expect.poll(() => row("src/q.txt")).toBeTruthy();
  // And another project without a shell folder says nothing about A.
  await view.rerender(shown(other));
  await expect.poll(rootName).toBe("Other");
  await view.rerender(shown(project, "/work/src"));
  await expect.poll(rootName).toBe("Work");
  await new Promise((done) => setTimeout(done, 50));
  expect(rootName()).toBe("Work");
  // The next cd in A follows again.
  await view.rerender(shown(project, "/work"));
  await view.rerender(shown(project, "/work/src"));
  await expect.poll(rootName).toBe("src");
});

it("stays on the folder it shows until a folder that Refresh left stale is listed again", async () => {
  const f = await fixture();
  await f.files.create("p", "src/deep", "dir");
  await f.files.create("p", "src/deep/inner.txt", "file");
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/work/src/deep"));
  await expect.poll(() => row("src/deep/inner.txt")).toBeTruthy();
  await view.rerender(shown("/work/src"));
  await expect.poll(rootName).toBe("src");
  // Refresh leaves the folder followed before stale.
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await new Promise((done) => setTimeout(done, 100));
  const slow = deferred<void>();
  vi.mocked(f.client.list).mockImplementation(async (p, path) => {
    if (path === "src/deep") await slow.promise;
    return f.files.list(p, path);
  });
  await view.rerender(shown("/work/src/deep"));
  await new Promise((done) => setTimeout(done, 50));
  expect(rootName()).toBe("src");
  expect(row("src/deep")).toBeTruthy();
  slow.resolve();
  await expect.poll(rootName).toBe("deep");
  await expect.poll(() => row("src/deep/inner.txt")).toBeTruthy();
});

it("moves to the shell's folder after a Refresh that lands while it is listed", async () => {
  const f = await fixture();
  await f.files.create("p", "src/deep", "dir");
  await f.files.create("p", "src/deep/inner.txt", "file");
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/work/src"));
  await expect.poll(rootName).toBe("src");
  const slow = deferred<void>();
  let held = true;
  vi.mocked(f.client.list).mockImplementation(async (p, path) => {
    if (path === "src/deep" && held) {
      held = false;
      await slow.promise;
    }
    return f.files.list(p, path);
  });
  await view.rerender(shown("/work/src/deep"));
  await new Promise((done) => setTimeout(done, 50));
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await new Promise((done) => setTimeout(done, 50));
  slow.resolve();
  await expect.poll(rootName).toBe("deep");
  await expect.poll(() => row("src/deep/inner.txt")).toBeTruthy();
});

it("shows one Reconnect card when a folder below the followed one loses the connection", async () => {
  const f = await fixture();
  await f.files.create("p", "src/deep", "dir");
  const remote = { ...project, host: "saved" };
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={remote} visible followFolder="/work/src" />
    </div>,
  );
  await expect.poll(() => row("src/deep")).toBeTruthy();
  vi.mocked(f.client.list).mockImplementation(async (p, path) => {
    if (path === "src/deep")
      throw new SessionCommandError({ code: "connect_failed", message: "Connection reset." });
    return f.files.list(p, path);
  });
  await userEvent.click(row("src/deep"));
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  await new Promise((done) => setTimeout(done, 50));
  expect(view.getByRole("button", { name: "Reconnect", exact: true }).elements()).toHaveLength(1);
});

it("offers Reconnect for a followed folder when the host drops, even if the project root stays unlistable", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  vi.spyOn(f.shell.projects, "connect").mockResolvedValue(undefined);
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={remote} visible followFolder="/work/src" />
    </div>,
  );
  await expect.poll(rootName).toBe("src");
  await expect.poll(() => row("src/a.txt")).toBeTruthy();
  const list = vi.mocked(f.client.list);
  list.mockImplementation(async (p, path) => {
    if (path === "")
      throw new SessionCommandError({ code: "connect_failed", message: "Connection reset." });
    return f.files.list(p, path);
  });
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  // The card for the folder shown says why, with the root's error, and offers Reconnect.
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  await expect.element(view.getByText("Connection reset.")).toBeVisible();
  // The host is back, but the project root itself cannot be listed.
  list.mockImplementation(async (p, path) => {
    if (path === "") throw new Error("Permission denied");
    return f.files.list(p, path);
  });
  await f.files.create("p", "src/new.txt", "file");
  await view.getByRole("button", { name: "Reconnect", exact: true }).click();
  await expect.poll(() => row("src/new.txt")).toBeTruthy();
  await expect
    .element(view.getByRole("button", { name: "Reconnect", exact: true }))
    .not.toBeInTheDocument();
  expect(note()).not.toContain("Offline; showing the last listing.");
});

/** The host dropped: listing `path` fails as `connect_failed`. */
const dropped = (message = "Connection reset.") =>
  new SessionCommandError({ code: "connect_failed", message });
const savedHost = { ...project, host: "saved" };
const remoteView = (
  f: Awaited<ReturnType<typeof fixture>>,
  followFolder?: string,
  p: ProjectView = savedHost,
) => (
  <div style={{ height: 600, width: 340 }}>
    <Inspector {...f} project={p} visible followFolder={followFolder} />
  </div>
);
const cards = (name: "Reconnect" | "Retry") =>
  page.getByRole("button", { name, exact: true }).elements().length;
/** Waits for the tree to settle, then counts each kind of card. */
async function settledCards() {
  await new Promise((done) => setTimeout(done, 100));
  return { reconnect: cards("Reconnect"), retry: cards("Retry") };
}
async function switchTabs(view: Awaited<ReturnType<typeof render>>) {
  await view.getByRole("tab", { name: "Ports", exact: true }).click();
  await view.getByRole("tab", { name: "Files", exact: true }).click();
}

it("keeps Reconnect through Refreshes for a followed folder never listed before the host dropped", async () => {
  const f = await fixture();
  vi.mocked(f.client.list).mockImplementation(async () => {
    throw dropped();
  });
  const view = await render(remoteView(f, "/work/src"));
  await expect.poll(rootName).toBe("src");
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  expect(await settledCards()).toEqual({ reconnect: 1, retry: 0 });
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  expect(await settledCards()).toEqual({ reconnect: 1, retry: 0 });
  await expect.element(view.getByText("Connection reset.")).toBeVisible();
});

it.each(["refresh", "tabs"] as const)(
  "swaps a followed folder's Retry for Reconnect once the host drops (%s)",
  async (after) => {
    const f = await fixture();
    const list = vi.mocked(f.client.list);
    list.mockImplementation(async (p, path) => {
      if (path === "src") throw new Error("Permission denied");
      return f.files.list(p, path);
    });
    const view = await render(remoteView(f, "/work/src"));
    await expect.element(view.getByText("Permission denied")).toBeVisible();
    expect(await settledCards()).toEqual({ reconnect: 0, retry: 1 });
    list.mockImplementation(async () => {
      throw dropped();
    });
    await (after === "refresh"
      ? view.getByRole("button", { name: "Refresh", exact: true }).click()
      : switchTabs(view));
    await expect
      .element(view.getByRole("button", { name: "Reconnect", exact: true }))
      .toBeVisible();
    expect(await settledCards()).toEqual({ reconnect: 1, retry: 0 });
  },
);

/** `src` followed and `docs`, outside it, saved open. */
async function docsSaved() {
  const f = await fixture();
  await f.files.create("p", "docs", "dir");
  await f.files.create("p", "docs/d.txt", "file");
  vi.mocked(f.client.branches).mockResolvedValue(branches(["docs"]));
  const failDocs = () =>
    vi.mocked(f.client.list).mockImplementation(async (p, path) => {
      if (path === "docs") throw dropped("Docs connection reset.");
      return f.files.list(p, path);
    });
  return { f, failDocs };
}
async function expectDocsCause() {
  await expect.element(page.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  await expect.element(page.getByText("Docs connection reset.")).toBeVisible();
  expect(await settledCards()).toEqual({ reconnect: 1, retry: 0 });
  // The card is the one visible notice.
  const notes = [...document.querySelectorAll(".inspector-note")].map((el) => el.textContent);
  expect(notes).not.toContain("Offline; showing the last listing.");
}

it.each([
  { shown: "the project root", followFolder: undefined, opened: "docs", kept: "src" },
  { shown: "a followed folder", followFolder: "/work/src", opened: "src/deep", kept: "src/a.txt" },
])(
  "keeps the rows of $shown and Reconnect when a folder lists after an outage",
  async ({ followFolder, opened, kept }) => {
    const f = await fixture();
    await f.files.create("p", opened, "dir");
    await f.files.create("p", `${opened}/d.txt`, "file");
    vi.spyOn(f.shell.projects, "connect").mockResolvedValue(undefined);
    const view = await render(remoteView(f, followFolder));
    await expect.poll(() => row(opened)).toBeTruthy();
    vi.mocked(f.client.list).mockRejectedValueOnce(dropped());
    await view.getByRole("button", { name: "Refresh", exact: true }).click();
    const reconnect = view.getByRole("button", { name: "Reconnect", exact: true });
    await expect.element(reconnect).toBeVisible();
    // The host is back, and only the folder opened now is listed.
    await userEvent.click(row(opened));
    await expect.poll(() => row(`${opened}/d.txt`)).toBeTruthy();
    expect(row(kept)).toBeTruthy();
    expect(await settledCards()).toEqual({ reconnect: 1, retry: 0 });
    const reads = f.gitStatus.mock.calls.length;
    await reconnect.click();
    await expect.element(reconnect).not.toBeInTheDocument();
    expect(await settledCards()).toEqual({ reconnect: 0, retry: 0 });
    expect(row(`${opened}/d.txt`)).toBeTruthy();
    expect(row(kept)).toBeTruthy();
    await expect.poll(() => f.gitStatus.mock.calls.length).toBeGreaterThan(reads);
    await view.getByRole("button", { name: "Project folder actions", exact: true }).click();
    await expect.element(view.getByRole("menuitem", { name: "Expand all" })).toBeEnabled();
  },
);

it("offers Reconnect with the cause when only a saved folder outside the followed one drops on Refresh", async () => {
  const { f, failDocs } = await docsSaved();
  const view = await render(remoteView(f, "/work/src"));
  await expect.poll(() => row("src/a.txt")).toBeTruthy();
  expect(await settledCards()).toEqual({ reconnect: 0, retry: 0 });
  failDocs();
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await expectDocsCause();
});

it("offers Reconnect with the cause when only a saved folder outside the followed one drops on restore", async () => {
  const { f, failDocs } = await docsSaved();
  failDocs();
  await render(remoteView(f, "/work/src"));
  await expect.poll(() => row("src/a.txt")).toBeTruthy();
  await expectDocsCause();
});

/** The tree starts at the project root, with `name` saved open. */
async function rootWithSaved(name: string) {
  const f = await fixture();
  await f.files.create("p", name, "dir");
  await f.files.create("p", `${name}/d.txt`, "file");
  vi.mocked(f.client.branches).mockResolvedValue(branches([name]));
  const view = await render(remoteView(f));
  await expect.poll(() => row("README")).toBeTruthy();
  const drop = async () => {
    vi.mocked(f.client.list).mockImplementation(async (p, path) => {
      if (path === name) throw dropped();
      return f.files.list(p, path);
    });
    await view.getByRole("button", { name: "Refresh", exact: true }).click();
    await expect
      .element(view.getByRole("button", { name: "Reconnect", exact: true }))
      .toBeVisible();
    expect(await settledCards()).toEqual({ reconnect: 1, retry: 0 });
  };
  return { view, drop };
}

it("offers Reconnect when the folder that dropped is a hidden file's folder", async () => {
  const { drop } = await rootWithSaved(".cache");
  expect(row(".cache")).toBeNull();
  await drop();
});

it("offers Reconnect when the folder that dropped is filtered out of the tree", async () => {
  const { view, drop } = await rootWithSaved("docs");
  await expect.poll(() => row("docs/d.txt")).toBeTruthy();
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  await view.getByRole("textbox", { name: /^Filter files in / }).fill("README");
  await expect.poll(() => row("docs")).toBeNull();
  await drop();
});

it("shows one Reconnect card when an open folder below the followed one drops on Refresh", async () => {
  const f = await fixture();
  await f.files.create("p", "src/deep", "dir");
  await f.files.create("p", "src/deep/d.txt", "file");
  vi.mocked(f.client.branches).mockResolvedValue(branches(["src", "src/deep"]));
  const view = await render(remoteView(f, "/work/src"));
  await expect.poll(() => row("src/deep/d.txt")).toBeTruthy();
  vi.mocked(f.client.list).mockImplementation(async (p, path) => {
    if (path === "src/deep") throw dropped();
    return f.files.list(p, path);
  });
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  expect(await settledCards()).toEqual({ reconnect: 1, retry: 0 });
  expect(document.querySelectorAll(".inspector-error")).toHaveLength(1);
});

it("lists a never-listed followed folder on Reconnect while the project root stays unlistable", async () => {
  const f = await fixture();
  vi.spyOn(f.shell.projects, "connect").mockResolvedValue(undefined);
  const list = vi.mocked(f.client.list);
  list.mockImplementation(async () => {
    throw dropped();
  });
  const view = await render(remoteView(f, "/work/src"));
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  list.mockImplementation(async (p, path) => {
    if (path === "") throw new Error("Permission denied");
    return f.files.list(p, path);
  });
  await view.getByRole("button", { name: "Reconnect", exact: true }).click();
  await expect.poll(() => row("src/a.txt")).toBeTruthy();
  expect(await settledCards()).toEqual({ reconnect: 0, retry: 0 });
});

it("offers no Reconnect while the folder shown is listed, or for Permission denied", async () => {
  const f = await fixture();
  await f.files.create("p", "lib", "dir");
  await f.files.create("p", "b", "dir");
  const list = vi.mocked(f.client.list);
  list.mockImplementation(async (p, path) => {
    if (path === "lib") throw dropped();
    if (path === "b") throw new Error("Permission denied");
    return f.files.list(p, path);
  });
  const view = await render(remoteView(f, "/work/lib"));
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  // The host is back: the shell moves to a folder that lists.
  await view.rerender(remoteView(f, "/work/src"));
  await expect.poll(() => row("src/a.txt")).toBeTruthy();
  expect(await settledCards()).toEqual({ reconnect: 0, retry: 0 });
  // A folder that cannot be read is not a host that is down, even after an
  // older connection failure: Retry, with its own cause.
  await view.rerender(remoteView(f, "/work/b"));
  await expect.poll(rootName).toBe("b");
  await expect.element(view.getByText("Permission denied")).toBeVisible();
  expect(await settledCards()).toEqual({ reconnect: 0, retry: 1 });
});

it("drops the card of a followed folder that failed once the tree starts elsewhere", async () => {
  const f = await fixture();
  await f.files.create("p", "lib", "dir");
  await f.files.create("p", "lib/l.txt", "file");
  const list = vi.mocked(f.client.list);
  list.mockImplementation(async (p, path) => {
    if (path === "src") throw new Error("Permission denied");
    return f.files.list(p, path);
  });
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/work/src"));
  await expect.element(view.getByText("Permission denied")).toBeVisible();
  await view.rerender(shown("/work/lib"));
  await expect.poll(rootName).toBe("lib");
  await view.getByRole("button", { name: "Project root" }).click();
  await expect.poll(rootName).toBe("Work");
  await expect.poll(() => row("src")).toBeTruthy();
  expect(await settledCards()).toEqual({ reconnect: 0, retry: 0 });
  expect(note()).not.toContain("Permission denied");
  // Opening it lists it again, and its card comes back.
  await userEvent.click(row("src"));
  await expect.element(view.getByText("Permission denied")).toBeVisible();
});

it("keeps branches for unrelated metadata edits and invalidates a changed inherited account", async () => {
  const f = await fixture();
  await f.shell.hosts.load();
  await f.shell.hosts.saveGroup({ id: "A", name: "A", settings: { identity: "identity-a" } });
  await f.shell.hosts.saveGroup({ id: "B", name: "B", settings: { identity: "identity-b" } });
  await f.shell.hosts.saveHost({ id: "saved", label: "saved", address: "same.test", group: "A" });
  const account = () => f.shell.hosts.getSnapshot().view.hosts.find((h) => h.id === "saved")?.group;
  Object.assign(f.client, { context: async () => account() });
  const remote = { ...project, host: "saved" };
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src").getAttribute("aria-expanded")).toBe("true"));
  await f.shell.hosts.saveGroup({
    id: "unrelated",
    name: "Unrelated",
    settings: { identity: "unrelated-id" },
  });
  await vi.waitFor(() => expect(row("src").getAttribute("aria-expanded")).toBe("true"));
  const before = vi.mocked(f.client.list).mock.calls.length;
  await f.shell.hosts.saveHost({ id: "saved", label: "saved", address: "same.test", group: "B" });
  await vi.waitFor(() =>
    expect(vi.mocked(f.client.list).mock.calls.length).toBeGreaterThan(before),
  );
  expect(row("src").getAttribute("aria-expanded")).toBe("false");
  await view.unmount();
});

it("keeps keyboard re-entry after filtering the last row out of a scrolled virtual tree", async () => {
  const f = await fixture();
  await Promise.all(
    Array.from({ length: 620 }, (_, i) =>
      f.files.create("p", `f${String(i).padStart(4, "0")}`, "file"),
    ),
  );
  const view = await render(
    <div style={{ height: 400, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  row("src").focus();
  await userEvent.keyboard("{End}");
  await vi.waitFor(() => expect(document.activeElement).toBe(row("README")));
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.click();
  await userEvent.keyboard("{ArrowDown}");
  expect(document.activeElement).toBe(row("README"));
  await filter.fill("f");
  expect(document.querySelectorAll('[role="treeitem"][tabindex="0"]').length).toBe(1);
  await userEvent.keyboard("{ArrowDown}");
  expect(document.activeElement?.getAttribute("role")).toBe("treeitem");
  // Tab from the last toolbar action re-enters at the sole visible tab stop.
  view.getByRole("button", { name: "Project folder actions" }).element().focus();
  await userEvent.keyboard("{Tab}");
  expect(document.querySelector('[role="tree"]')?.contains(document.activeElement)).toBe(true);
  const before = document.activeElement?.getAttribute("data-file-path");
  await userEvent.keyboard("{ArrowDown}");
  expect(document.activeElement?.getAttribute("role")).toBe("treeitem");
  expect(document.activeElement?.getAttribute("data-file-path")).not.toBe(before);
});

it("focuses and opens a nested filter match after its folder was collapsed", async () => {
  const f = await fixture();
  const view = await render(<Inspector {...f} project={project} visible />);
  const folder = view.getByRole("treeitem", { name: /src/ });
  const file = view.getByRole("treeitem", { name: /a\.txt/ });
  await folder.click();
  await expect.element(file).toBeVisible();
  await folder.click();
  await expect.element(folder).toHaveAttribute("aria-expanded", "false");

  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("missing");
  await userEvent.keyboard("{ArrowDown}");
  await expect.element(filter).toHaveFocus();
  await filter.fill("A.TXT");
  await expect.element(file).toBeVisible();
  await userEvent.keyboard("{ArrowDown}");
  expect(document.activeElement).toBe(row("src/a.txt"));
  await userEvent.keyboard("{Enter}");
  await expect
    .element(view.getByRole("textbox", { name: "Read-only file contents" }))
    .toHaveValue("hello read-only preview\n");
});

it("does no hidden Inspector I/O and uses keyboard, filter Escape, menus and real read-only preview", async () => {
  const f = await fixture();
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible={false} />
    </div>,
  );
  expect(f.client.list).not.toHaveBeenCalled();
  expect(f.client.status).not.toHaveBeenCalled();
  await view.rerender(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  expect(row(".hidden")).toBeNull();
  await expect.element(view.getByRole("tab", { name: "Changes" })).toBeEnabled();
  row("src").focus();
  await userEvent.keyboard("{ArrowRight}");
  await vi.waitFor(() => expect(row("src").getAttribute("aria-expanded")).toBe("true"));
  await userEvent.keyboard("{ArrowRight}");
  expect(document.activeElement).toBe(row("src/a.txt"));
  await userEvent.keyboard("{ArrowUp}{ArrowDown}");
  expect(document.activeElement).toBe(row("src/a.txt"));
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() =>
    expect(
      document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Read-only file contents"]')
        ?.value,
    ).toContain("hello read-only preview"),
  );
  await view.getByRole("button", { name: "Close preview" }).click();
  row("src/a.txt").focus();
  await userEvent.keyboard("{ArrowLeft}");
  expect(document.activeElement).toBe(row("src"));
  await userEvent.keyboard("{ArrowLeft}");
  expect(row("src").getAttribute("aria-expanded")).toBe("false");
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("a.txt");
  await expect.element(view.getByRole("treeitem", { name: /a.txt/ })).toBeVisible();
  expect(f.client.list).toHaveBeenCalledTimes(2);
  await userEvent.keyboard("{Escape}");
  await expect.element(filter).toHaveValue("");
  row("src").focus();
  await userEvent.keyboard("{ArrowRight}");
  await vi.waitFor(() => expect(row("src/a.txt")).not.toBeNull());
  row("src/a.txt").focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await expect.element(view.getByRole("menu", { name: "Actions for a.txt" })).toBeVisible();
  expect(document.querySelector('[role="menu"]')?.textContent).not.toContain("Delete");
  await view.getByRole("menuitem", { name: "Send path to agent" }).click();
  expect(f.shell.getState().agentContext?.payload).toBe("src/a.txt");
  f.shell.agentContext.closeAgentContext();
  row("src/a.txt").focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await view.getByRole("menuitem", { name: "Open", exact: true }).click();
  await vi.waitFor(() =>
    expect(
      document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Read-only file contents"]')
        ?.value,
    ).toContain("hello read-only preview"),
  );
  expect(f.client.read).toHaveBeenCalledWith("p", "src/a.txt", {
    host: null,
    root: "/work",
    context: "test",
  });
  expect(f.client.status).not.toHaveBeenCalled();
  await view.getByRole("button", { name: "Close preview" }).click();
  row("README").focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await view.getByRole("menuitem", { name: "Reveal in file manager", exact: true }).click();
  await vi.waitFor(() => expect(f.client.reveal).toHaveBeenCalledWith("p", "README"));
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await vi.waitFor(() => expect(row("src").textContent).toContain("src"));
  // Collapse all folds the tree to its root row, as the reference does, and
  // the folder menu offers Expand all.
  await view.getByRole("button", { name: "Collapse all folders" }).click();
  await view.getByRole("button", { name: "Project folder actions" }).click();
  await expect.element(view.getByRole("menuitem", { name: "Expand all" })).toBeVisible();
  await userEvent.keyboard("{Escape}");
  expect(row("src")?.checkVisibility()).toBe(false);
  // The root alone opens with its folders closed, and a closed one counts its changes.
  document.querySelector<HTMLElement>(".inspector-root")?.click();
  // A folder takes the colour of the changes below it and names them.
  await expect.element(view.getByLabelText("src, 3 changes inside")).toBeVisible();
  // Expand all opens the root and its top folders again.
  await view.getByRole("button", { name: "Collapse all folders" }).click();
  await view.getByRole("button", { name: "Project folder actions" }).click();
  await view.getByRole("menuitem", { name: "Expand all" }).click();
  await vi.waitFor(() => expect(row("src")?.getAttribute("aria-expanded")).toBe("true"));
  await expect.element(view.getByRole("button", { name: "Collapse all folders" })).toBeVisible();
});

it("shows a continuation while more than 200 directories await expansion", async () => {
  const f = await fixture();
  await Promise.all(
    Array.from({ length: 200 }, (_, i) => f.files.create("p", "dir" + String(i), "dir")),
  );
  await f.files.create("p", "src/nested", "dir");
  const view = await render(<Inspector {...f} project={project} visible />);
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await view.getByRole("button", { name: "Project folder actions" }).click();
  await view.getByRole("menuitem", { name: "Expand all" }).click();
  const more = view.getByRole("button", { name: "Continue expanding" });
  await expect.element(more).toBeVisible();
  await more.click();
  await expect.element(more).not.toBeInTheDocument();
  await vi.waitFor(() => expect(row("src/nested")?.getAttribute("aria-expanded")).toBe("true"));
});

it.each([false, true])("keeps virtual file rows reachable with phone layout %s", async (phone) => {
  const f = await fixture();
  await Promise.all(
    Array.from({ length: 620 }, (_, i) =>
      f.files.create("p", `f${String(i).padStart(4, "0")}`, "file"),
    ),
  );
  const view = await render(
    <div style={{ height: 400, width: 340 }}>
      <FrameContext value={{ mode: phone ? "narrow" : "wide", phone, dismiss: () => {} }}>
        <Inspector {...f} project={project} visible />
      </FrameContext>
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  expect(document.querySelectorAll('[role="treeitem"]').length).toBeLessThan(100);
  const tree = view.getByRole("tree", { name: "Files in Work" });
  const root = tree.getByRole("treeitem", { name: /^Work/u });
  expect(row("src").getBoundingClientRect().height).toBe(phone ? 40 : 22);
  root.element().focus();
  await userEvent.keyboard("{End}");
  await vi.waitFor(() => expect(document.activeElement).toBe(row("README")));
  expect(document.querySelectorAll('[role="treeitem"]').length).toBeLessThan(100);
  await userEvent.keyboard("{Home}");
  await expect.element(root).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}");
  await expect.poll(() => document.activeElement).toBe(row("src"));
  await view.unmount();
});

it("offers Download, Open in terminal and Open in SFTP on a host's files", async () => {
  const f = await fixture();
  const download = vi.fn<NonNullable<InspectorClient["download"]>>(async () => 7);
  f.client.download = download;
  const toast = vi.spyOn(f.shell, "toast");
  const remote = { ...project, host: "saved" };
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={remote} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("README")).not.toBeNull());
  row("README").focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  const menu = view.getByRole("menu", { name: "Actions for README" });
  // Each item's text starts with its label; a disabled one adds its reason.
  const labels = menu
    .getByRole("menuitem")
    .elements()
    .map((item) => item.textContent ?? "");
  for (const label of ["Download", "Open in terminal", "Open in SFTP"]) {
    expect(labels.some((text) => text.startsWith(label))).toBe(true);
  }
  await menu.getByRole("menuitem", { name: "Download", exact: true }).click();
  await vi.waitFor(() =>
    expect(download).toHaveBeenCalledWith(
      "p",
      "README",
      expect.objectContaining({ host: "saved" }),
    ),
  );
  await vi.waitFor(() => expect(toast).toHaveBeenCalledWith("Download queued."));
  // A folder downloads from SFTP, and a project on This computer has none of these.
  row("src").focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await expect
    .element(view.getByRole("menuitem", { name: "Download", exact: true }))
    .toHaveAttribute("aria-disabled", "true");
  await userEvent.keyboard("{Escape}");
  await view.rerender(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  row("README").focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await expect.element(view.getByRole("menu", { name: "Actions for README" })).toBeVisible();
  expect(view.getByRole("menuitem", { name: "Download", exact: true }).elements()).toHaveLength(0);
  await view.unmount();
});

it("disables remote OS Reveal and starts a new project with Files, not previous Changes", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={remote} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("README")).not.toBeNull());
  row("README").focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await expect
    .element(view.getByRole("menuitem", { name: /Reveal in file manager/ }))
    .toHaveAttribute("aria-disabled", "true");
  expect(document.querySelector('[role="menu"]')?.textContent).toContain(
    "Reveal works on This computer only",
  );
  await userEvent.keyboard("{Escape}");
  await view.getByRole("button", { name: "Project folder actions" }).click();
  await expect
    .element(view.getByRole("menuitem", { name: "Open in VS Code" }))
    .toHaveAccessibleDescription("Remote launch unavailable");
  const editorAction = view.getByRole("menuitem", { name: "Open in VS Code" }).element();
  expect(editorAction.getAttribute("aria-disabled")).toBe("true");
  const mark = editorAction.querySelector<HTMLImageElement>('img[data-mark="Visual Studio Code"]')!;
  await expect.poll(() => mark.naturalWidth).toBeGreaterThan(0);
  await userEvent.keyboard("{Escape}");
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await vi.waitFor(() => expect(f.client.status).toHaveBeenCalledOnce());
  await view.getByRole("tab", { name: "Changes" }).click();
  await view.rerender(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={{ ...project, id: "other" }} visible />
    </div>,
  );
  await expect
    .element(view.getByRole("tab", { name: "Files", exact: true }))
    .toHaveAttribute("aria-selected", "true");
});

it("reads Git again once Reconnect brings the host back", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({
      code: "connect_failed",
      message: "File listing needs a connection.",
    }),
  );
  f.gitStatus.mockRejectedValueOnce(new Error("not connected"));
  vi.spyOn(f.shell.projects, "connect").mockResolvedValue(undefined);
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={remote} visible />
    </div>,
  );
  await expect.element(view.getByRole("button", { name: "Reconnect" })).toBeVisible();
  await vi.waitFor(() => expect(f.gitStatus).toHaveBeenCalledOnce());
  await view.getByRole("button", { name: "Reconnect" }).click();
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  // Without a second read the note kept saying "not connected" beside a live listing.
  await vi.waitFor(() => expect(f.gitStatus).toHaveBeenCalledTimes(2));
  await expect.element(view.getByText("not connected")).not.toBeInTheDocument();
  expect(view.getByRole("button", { name: "Retry Git status" }).query()).toBeNull();
});

it("marks a host without Git in the toolbar instead of above the files", async () => {
  const f = await fixture();
  const working = f.gitStatus.getMockImplementation()!;
  f.gitStatus.mockRejectedValue(
    new SessionCommandError({
      code: "unavailable",
      message: "Git isn't installed on this host. Install it, then retry",
    }),
  );
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  const mark = view.getByRole("button", { name: "Git isn't installed on this host. Check again" });
  await expect.element(mark).toBeVisible();
  // No banner pushes the tree down, and no Retry button stands above it.
  expect(view.getByRole("alert").query()).toBeNull();
  expect(view.getByRole("button", { name: "Retry Git status" }).query()).toBeNull();
  // Once Git is installed, the mark checks again and goes.
  f.gitStatus.mockImplementation(working);
  await mark.click();
  await expect.element(mark).not.toBeInTheDocument();
});

it("says why a host is offline once, as sentences", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({
      code: "connect_failed",
      message:
        "the host is not connected: host requires interactive sign-in; connect to the host first",
    }),
  );
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={remote} visible />
    </div>,
  );
  await expect.element(view.getByRole("button", { name: "Reconnect" })).toBeVisible();
  await expect
    .element(view.getByText("Host requires interactive sign-in. Connect to the host first."))
    .toBeVisible();
  // The card's own line already says the host is not connected.
  expect(view.getByText(/is not connected/iu).query()).toBeNull();
  // Nothing was ever listed, so no files are shown from a last listing.
  await expect.element(view.getByText("Not connected.", { exact: true })).toBeVisible();
  expect(view.getByText(/from the last listing/u).query()).toBeNull();
});

it("shows denied Retry closed and reconnects an offline listing only on explicit action", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({
      code: "connect_failed",
      message: "File listing needs a connection.",
    }),
  );
  const connect = vi.spyOn(f.shell.projects, "connect").mockResolvedValue(undefined);
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={remote} visible />
    </div>,
  );
  await expect.element(view.getByRole("button", { name: "Reconnect" })).toBeVisible();
  expect(connect).not.toHaveBeenCalled();
  await view.getByRole("button", { name: "Reconnect" }).click();
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  expect(connect).toHaveBeenCalledWith("saved", expect.any(Function));
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "not_allowed", message: "saved: permission denied" }),
  );
  await userEvent.click(row("src"));
  await expect.element(view.getByRole("button", { name: "Retry" })).toBeVisible();
  expect(row("src").getAttribute("aria-expanded")).toBe("false");
  await view.getByRole("button", { name: "Retry" }).click();
  await vi.waitFor(() => expect(row("src").getAttribute("aria-expanded")).toBe("true"));
  expect(f.client.status).not.toHaveBeenCalled();
});

function Framed({
  f,
  height = 600,
  selectedProject = project,
}: {
  f: Awaited<ReturnType<typeof fixture>>;
  height?: number;
  selectedProject?: ProjectView;
}) {
  return (
    <div style={{ width: 800, height }}>
      <Frame
        sidebar={<div>Hosts</div>}
        rail={<div>Hosts</div>}
        inspector={<Inspector {...f} project={selectedProject} visible />}
        status={{ kind: "local" }}
        sidebarLayout={{ form: "tree", width: 256 }}
        onSidebarLayoutChange={() => {}}
        menu={[]}
        onSearch={() => {}}
        navSheet={false}
        onNavSheetChange={() => {}}
      >
        Terminal remains mounted
      </Frame>
    </div>
  );
}

it("keeps medium Inspector sheet open for filter Escape and closes it only once filter is empty", async () => {
  const f = await fixture();
  const view = await render(<Framed f={f} />);
  await vi.waitFor(() =>
    expect(document.querySelector("[data-frame-mode]")?.getAttribute("data-frame-mode")).toBe(
      "medium",
    ),
  );
  expect(f.client.list).not.toHaveBeenCalled();
  await view.getByRole("button", { name: "Show Inspector" }).click();
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("README");
  await userEvent.keyboard("{Escape}");
  await expect.element(filter).toHaveValue("");
  await expect.element(view.getByRole("dialog", { name: "Inspector", exact: true })).toBeVisible();
  await userEvent.keyboard("{Escape}");
  await expect.element(view.getByRole("button", { name: "Filter files" })).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  await expect
    .element(view.getByRole("dialog", { name: "Inspector", exact: true }))
    .not.toBeInTheDocument();
});

it("opens verified directory-link targets without alias recursion and shows inaccessible entries", async () => {
  const f = await fixture();
  const original = vi.mocked(f.client.list).getMockImplementation();
  if (!original) throw new Error("missing fixture listing");
  vi.mocked(f.client.list).mockImplementation(async (p, path) => {
    const listing = await original(p, path);
    return path
      ? listing
      : {
          ...listing,
          entries: [
            ...listing.entries,
            { ...listing.entries[0]!, rawName: "alias", name: "alias", kind: "link" },
            { ...listing.entries[0]!, rawName: "denied", name: "denied", kind: "noAccess" },
          ],
        };
  });
  f.client.linkTarget = async () => ({ path: "src", directory: true });
  const view = await render(
    <div style={{ width: 340, height: 600 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("alias")).not.toBeNull());
  expect(row("alias").hasAttribute("aria-expanded")).toBe(false);
  await userEvent.click(row("alias"));
  await vi.waitFor(() => expect(row("src").getAttribute("aria-expanded")).toBe("true"));
  expect(row("src/a.txt")).not.toBeNull();
  expect(row("denied").querySelector('[aria-label="Permission denied"]')).not.toBeNull();
  expect(vi.mocked(f.client.list).mock.calls.filter(([, p]) => p === "alias")).toHaveLength(0);
  await view.unmount();
});

async function delayedFileLinkFixture() {
  const f = await fixture();
  const editor = new EditorStore();
  const alias = "link.txt";
  const target = { path: "src/a.txt", directory: false };
  await f.files.create(project.id, "next.txt", "file");
  const list = vi.mocked(f.client.list).getMockImplementation()!;
  vi.mocked(f.client.list).mockImplementation(async (id, path) => {
    const listing = await list(id, path);
    return path
      ? listing
      : { ...listing, entries: [...listing.entries, { ...listed(alias, "file"), kind: "link" }] };
  });
  vi.mocked(f.client.read).mockImplementation((id, path) =>
    f.files.read(id, path === alias ? target.path : path),
  );
  const pending: Array<(result: typeof target) => void> = [];
  const lookup = vi
    .spyOn(f.client, "linkTarget")
    .mockImplementation(() => new Promise((resolve) => pending.push(resolve)));
  vi.spyOn(f.shell.projects, "getSnapshot").mockReturnValue({
    status: "ready",
    projects: [project],
  });
  f.shell.workspace.newTab({ host: null, project: project.id, kind: "terminal" });
  const view = await render(
    <div style={{ width: 1500, height: 800 }}>
      <Root shell={f.shell} inspector={f.store} editor={editor} />
    </div>,
  );
  const resolveLatest = () => pending.pop()!(target);
  const finishLookups = async () => {
    pending.forEach((resolve) => resolve(target));
    await Promise.all(lookup.mock.results.map((result) => result.value));
  };
  return { view, editor, alias, lookup, resolveLatest, finishLookups };
}

async function openDelayedFileLink() {
  const { view, editor, alias, lookup, resolveLatest, finishLookups } =
    await delayedFileLinkFixture();
  await view.getByRole("treeitem", { name: /^README/ }).click();
  const draft = view.getByRole("textbox", { name: "Edit README" });
  await draft.fill("unsaved draft");
  await view.getByRole("treeitem", { name: alias }).dblClick();
  const prompt = view.getByRole("dialog", { name: "Unsaved changes in README" });
  await expect.element(prompt).not.toBeInTheDocument();
  // A duplicate lookup returning late used to overwrite the keep request or reopen the prompt.
  resolveLatest();
  await expect.element(prompt).toBeVisible();
  return { view, editor, prompt, draft, lookup, finishOlderLookups: finishLookups };
}

async function fileLinkPreview() {
  const { view, alias, resolveLatest, finishLookups } = await delayedFileLinkFixture();
  await view.getByRole("treeitem", { name: /^README/ }).dblClick();
  const readme = view.getByRole("tab", { name: "README, file", exact: true });
  await expect.element(readme).toHaveAttribute("aria-selected", "true");
  const link = view.getByRole("treeitem", { name: alias });
  await link.click();
  resolveLatest();
  const preview = view.getByRole("tab", { name: "link.txt, file, preview" });
  await expect.element(preview).toHaveAttribute("aria-selected", "true");
  return { view, readme, link, preview, finishLookups };
}

it.each([
  ["selected", "double-click"],
  ["selected", "Enter"],
  ["background", "double-click"],
  ["background", "Enter"],
])(
  "keeps a %s symlink preview on %s before another lookup finishes",
  async (selection, gesture) => {
    const { view, readme, link, finishLookups } = await fileLinkPreview();
    if (selection === "background") await readme.click();
    const selected =
      selection === "background"
        ? readme
        : view.getByRole("tab", { name: "link.txt, file, preview" });
    await expect.element(selected).toHaveAttribute("aria-selected", "true");
    if (gesture === "double-click") await link.dblClick();
    else {
      await link.click();
      await userEvent.keyboard("{Enter}");
    }
    await view.getByRole("treeitem", { name: "next.txt", exact: true }).click();
    const next = view.getByRole("tab", { name: "next.txt, file, preview" });
    await expect.element(next).toHaveAttribute("aria-selected", "true");
    await finishLookups();
    await expect
      .element(view.getByRole("tab", { name: "link.txt, file", exact: true }))
      .toBeVisible();
    await expect.element(next).toHaveAttribute("aria-selected", "true");
    await expect.element(view.getByRole("textbox", { name: "Edit next.txt" })).toHaveFocus();
  },
);

it("asks before opening a background symlink preview over unsaved edits", async () => {
  const { view, readme, link, preview, finishLookups } = await fileLinkPreview();
  await readme.click();
  const draft = view.getByRole("textbox", { name: "Edit README" });
  await draft.fill("unsaved draft");
  const prompt = view.getByRole("dialog", { name: "Unsaved changes in README" });
  await link.dblClick();
  await finishLookups();
  await prompt.getByRole("button", { name: "Keep editing" }).click();
  await expect.element(draft).toHaveTextContent("unsaved draft");
  await expect.element(preview).toHaveAttribute("aria-selected", "false");

  await link.dblClick();
  await finishLookups();
  await prompt.getByRole("button", { name: "Discard" }).click();
  await expect
    .element(view.getByRole("tab", { name: "link.txt, file", exact: true }))
    .toHaveAttribute("aria-selected", "true");
  await expect.element(view.getByRole("textbox", { name: "Edit link.txt" })).toHaveFocus();
});

it("dismisses a double-clicked file symlink once when the user keeps editing", async () => {
  const { view, editor, prompt, draft, lookup, finishOlderLookups } = await openDelayedFileLink();
  await prompt.getByRole("button", { name: "Keep editing" }).click();
  await expect.element(prompt).not.toBeInTheDocument();
  await finishOlderLookups();
  expect(editor.getSnapshot().asking).toBeUndefined();
  await expect.element(draft).toHaveTextContent("unsaved draft");
  await expect.element(view.getByRole("tab", { name: /^link\.txt, file/ })).not.toBeInTheDocument();
  expect(lookup).toHaveBeenCalledTimes(1);
});

it("keeps a double-clicked file symlink after discard and another preview", async () => {
  const { view, prompt, lookup, finishOlderLookups } = await openDelayedFileLink();
  await finishOlderLookups();
  await prompt.getByRole("button", { name: "Discard" }).click();
  const reopened = view.getByRole("textbox", { name: "Edit link.txt" });
  await expect.element(reopened).toBeVisible();
  await view.getByRole("treeitem", { name: "next.txt", exact: true }).click();
  await expect.element(view.getByRole("tab", { name: "next.txt, file, preview" })).toBeVisible();
  await view.getByRole("tab", { name: "link.txt, file", exact: true }).click();
  await expect.element(reopened).toHaveFocus();
  expect(lookup).toHaveBeenCalledTimes(1);
});

it("shows the saved editor file in Changes after its contents change on disk", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const path = "src/a.txt";
  const baseline = await f.git.status(project.id, "manual");
  const entry = baseline.entries.find((file) => file.path === path)!;
  f.gitStatus.mockImplementation(async () => {
    const file = await f.files.read(project.id, path);
    const changed =
      file.kind === "text" && new TextDecoder().decode(file.bytes).includes("saved edit");
    return { ...baseline, entries: changed ? [entry] : [] };
  });
  const view = await render(
    <>
      <div style={{ position: "relative", width: 640, height: 300 }}>
        <EditorPane store={editor} projectId={project.id} shell={f.shell} />
      </div>
      <Inspector {...f} project={project} visible editor={editor} />
    </>,
  );
  editor.open({
    projectId: project.id,
    projectName: project.name,
    host: "This computer",
    hostId: null,
    scope: { host: null, root: project.path, context: "test" },
    files: f.client,
    path,
  });
  const content = view.getByRole("textbox", { name: "Edit " + path });
  await expect.element(content).toBeVisible();
  await view.getByRole("tab", { name: "Changes", exact: true }).click();
  await expect.element(view.getByText("Working tree clean")).toBeVisible();
  await content.click();
  await userEvent.keyboard("saved edit");
  await vi.waitFor(() => expect(editor.getSnapshot().docs.get(project.id)?.dirty).toBe(true));
  expect(await editor.save(project.id)).toBe(true);
  await expect.element(view.getByTitle(path, { exact: true })).toBeVisible();
});

it("refreshes only the owning project's Changes list when a pane command ends", async () => {
  const f = await fixture();
  f.gitStatus.mockRestore();
  const { workspace } = f.shell;
  const openPane = (id: string) => {
    workspace.newTab({ host: null, project: id, kind: "terminal" }, { kind: "local", project: id });
    return workspace.activeTab!;
  };
  const first = openPane(project.id);
  const second = openPane("other");
  const owner = workspace.terminal(first.focused)!;
  const other = workspace.terminal(second.focused)!;
  const view = await render(
    <>
      {[first, second].map((tab) => (
        <section key={tab.id} aria-label={tab.project}>
          <PaneTree workspace={workspace} tab={tab} broadcast={f.shell.terminalInput.broadcast} />
          <Inspector {...f} project={{ ...project, id: tab.project }} visible />
        </section>
      ))}
    </>,
  );
  await vi.waitFor(() => {
    expect(owner.getStatus().kind).toBe("running");
    expect(other.getStatus().kind).toBe("running");
  });
  const left = view.getByRole("region", { name: project.id, exact: true });
  const right = view.getByRole("region", { name: "other", exact: true });
  // Unversioned Files starts closed; a staged new file moves into Changes, included.
  const notes = { name: "Include new notes.txt in the commit", exact: true };
  await left.getByRole("tab", { name: "Changes", exact: true }).click();
  await right.getByRole("tab", { name: "Changes", exact: true }).click();
  await expect.element(left.getByRole("treeitem", { name: /^Unversioned Files,/u })).toBeVisible();
  await expect.element(right.getByRole("treeitem", { name: /^Unversioned Files,/u })).toBeVisible();
  expect(left.getByRole("checkbox", notes).elements()).toHaveLength(0);
  await f.git.stage(project.id, ["new notes.txt"]);
  await f.git.stage("other", ["new notes.txt"]);
  // FakeShell's fail command emits the shell integration completion marker.
  other.type("fail other\r");
  await expect.element(right.getByRole("checkbox", notes)).toBeChecked();
  expect(left.getByRole("checkbox", notes).elements()).toHaveLength(0);
  owner.type("fail owner\r");
  await expect.element(left.getByRole("checkbox", notes)).toBeChecked();
});

it("opens Changes without a Files refresh and supports explicit refresh and Reveal in tree", async () => {
  const f = await fixture();
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  // A reveal opens the project folder's row when it was closed.
  await view.getByRole("treeitem", { name: /^Work/u }).click();
  await view.getByRole("tab", { name: "Changes" }).click();
  await view.getByRole("button", { name: "Refresh" }).click();
  await vi.waitFor(() => expect(f.gitStatus).toHaveBeenCalledTimes(3));
  // Reveal in tree is in a change row's menu.
  await view
    .getByRole("treeitem", { name: /^a\.txt,/u })
    .first()
    .click({ button: "right" });
  await view.getByRole("menuitem", { name: "Reveal in tree" }).click();
  await expect
    .element(view.getByRole("treeitem", { name: /^Work/u }))
    .toHaveAttribute("aria-expanded", "true");
  await vi.waitFor(() => expect(f.client.list).toHaveBeenCalledWith("p", "src"));
  await expect
    .element(view.getByRole("tab", { name: "Files", exact: true }))
    .toHaveAttribute("aria-selected", "true");
  await vi.waitFor(() => expect(row("src/a.txt")).not.toBeNull());
});

it("skips unverified Changes in the tab order and shows a retry in Files", async () => {
  const f = await fixture();
  const reason = "No Git repository could be verified for this folder. Files are still available.";
  vi.mocked(f.client.status).mockRejectedValue(new Error(reason));
  f.gitStatus.mockRejectedValue(new Error(reason));
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await expect
    .element(view.getByRole("tab", { name: "Files", exact: true }))
    .toHaveAttribute("aria-selected", "true");
  const changes = view.getByRole("tab", { name: "Changes" });
  expect(changes.query()).toBeNull();
  await expect.element(view.getByRole("alert")).toHaveTextContent(reason);
  view.getByRole("tab", { name: "Files", exact: true }).element().focus();
  await userEvent.keyboard("{ArrowRight}");
  await expect.element(view.getByRole("tab", { name: "Ports" })).toHaveFocus();
  await expect
    .element(view.getByRole("tab", { name: "Ports", exact: true }))
    .toHaveAttribute("aria-selected", "true");
});

it("keeps the filter and the tree tools on one row in the default 248 px dock", async () => {
  const f = await fixture();
  const view = await render(
    <div style={{ height: 600, width: 248 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view
    .getByRole("textbox", { name: /^Filter files in / })
    .element()
    .getBoundingClientRect();
  const tools = view
    .getByRole("toolbar", { name: "File tree actions" })
    .element()
    .getBoundingClientRect();
  expect(filter.width).toBeGreaterThanOrEqual(60);
  expect(tools.top).toBeLessThan(filter.bottom);
  expect(filter.right).toBeLessThanOrEqual(tools.left);
});

it.each([200, 248, 448])(
  "keeps the project name readable beside a long path at %i px",
  async (width) => {
    const f = await fixture();
    const path = "/home/" + "long-directory/".repeat(10);
    const view = await render(
      <div style={{ height: 600, width }}>
        <Inspector {...f} project={{ ...project, name: "Home", path }} visible />
      </div>,
    );
    const name = view.getByRole("tree").getByText("Home", { exact: true }).element();
    const location = view.getByRole("tree").getByText(path, { exact: true }).element();
    expect(name.clientWidth).toBe(name.scrollWidth);
    expect(location.clientWidth).toBeGreaterThan(0);
    expect(location.clientWidth).toBeLessThan(location.scrollWidth);
  },
);

it("keeps a path hint and contains a long project name in the minimum dock", async () => {
  const f = await fixture();
  const longName = "project-".repeat(80);
  const view = await render(
    <div style={{ height: 600, width: 200 }}>
      <Inspector {...f} project={{ ...project, name: longName }} visible />
    </div>,
  );
  const root = view.getByRole("treeitem", { name: new RegExp(longName) });
  const name = root.getByText(longName, { exact: true }).element();
  const path = root.getByText(project.path, { exact: true }).element();
  expect(name.clientWidth).toBeLessThan(name.scrollWidth);
  expect(path.clientWidth).toBeGreaterThan(0);
  expect(root.element().scrollWidth).toBe(root.element().clientWidth);
});

it("heads Files with the filter, icon tools and the project folder as the first row", async () => {
  const f = await fixture();
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={{ ...project, path: "/home/me/work" }} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  const tools = view.getByRole("toolbar", { name: "File tree actions" });
  await Promise.all(
    ["Refresh", "Collapse all folders", "Project folder actions"].map((name) =>
      expect.element(tools.getByRole("button", { name, exact: true })).toBeVisible(),
    ),
  );
  await expect
    .element(tools.getByRole("button", { name: "Filter files" }))
    .toHaveAttribute("aria-expanded", "false");
  // The root row names the folder and dims its path; its tooltip says where it is.
  const root = view
    .getByRole("tree", { name: "Files in Work" })
    .getByRole("treeitem", { name: /^Work/u });
  await expect.element(root).toHaveAttribute("title", "This computer: /home/me/work");
  await expect.element(root).toHaveAttribute("aria-expanded", "true");
  await expect.element(root).toHaveTextContent("Work/home/me/work");
  await expect.element(root).toHaveAttribute("aria-level", "1");
  root.element().focus();
  await userEvent.keyboard("{ArrowLeft}");
  await expect.element(root).toHaveAttribute("aria-expanded", "false");
  expect(row("src").checkVisibility()).toBe(false);
  await userEvent.keyboard("{ArrowRight}{ArrowDown}");
  expect(document.activeElement).toBe(row("src"));
  expect(row("src").getAttribute("aria-level")).toBe("2");
  await userEvent.keyboard("{ArrowLeft}");
  await expect.element(root).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}{ArrowUp}");
  await expect.element(root).toHaveFocus();
  // No Git line, listing line, text-button row or relative-path form.
  expect(view.getByText(/Listed|Listing/u).query()).toBeNull();
  expect(view.getByText(/Not a repository|Git unavailable/u).query()).toBeNull();
  expect(view.getByText(/raw-byte|not inspected/u).query()).toBeNull();
  expect(view.getByText("Folder actions", { exact: true }).query()).toBeNull();
  expect(view.getByRole("textbox", { name: "Open relative path" }).query()).toBeNull();
});

it("says Listing… while the first listing loads, then nothing", async () => {
  const f = await fixture();
  let finish!: () => void;
  const list = vi.mocked(f.client.list).getMockImplementation()!;
  vi.mocked(f.client.list).mockImplementationOnce(async (...args) => {
    await new Promise<void>((resolve) => {
      finish = resolve;
    });
    return list(...args);
  });
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  // A slow host would otherwise leave a blank panel with nothing announced.
  await expect.element(view.getByRole("status").filter({ hasText: "Listing…" })).toBeVisible();
  finish();
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  expect(view.getByText(/Listed|Listing/u).query()).toBeNull();
});

it("reads and copies the full folder path from the keyboard", async () => {
  const f = await fixture();
  const path = String.raw`C:\Users\vinh\worktrees\customer portal billing migration\release-candidate`;
  const view = await render(
    <div style={{ height: 600, width: 247 }}>
      <Inspector {...f} project={{ ...project, path }} visible />
    </div>,
  );
  const trigger = view.getByRole("button", { name: "Project folder actions" });
  await expect.element(trigger).toHaveAttribute("aria-expanded", "false");
  trigger.element().focus();
  await userEvent.keyboard("{Enter}");
  const menu = view.getByRole("menu", { name: "Project folder actions" });
  await expect.element(view.getByRole("tree").getByText(path, { exact: true })).toBeVisible();
  expect(menu.getByText(path, { exact: true }).query()).toBeNull();
  await expect
    .element(menu.getByRole("menuitem", { name: "Open in VS Code" }))
    .toHaveAccessibleDescription("No launcher in this build");
  await expect.element(trigger).toHaveAttribute("aria-expanded", "true");
  await userEvent.keyboard("{End}{Enter}");
  expect(f.writeText).toHaveBeenCalledWith(path);
  await expect.element(trigger).toHaveFocus();
  await trigger.click();
  await trigger.click();
  await expect.element(trigger).toHaveAttribute("aria-expanded", "false");
  expect(menu.query()).toBeNull();
});

it("reports a rejected folder path copy and returns focus to the folder actions button", async () => {
  const f = await fixture();
  f.writeText.mockRejectedValue(new Error("Clipboard write denied."));
  const toast = vi.fn<Parameters<typeof f.shell.onToast>[0]>();
  f.shell.onToast(toast);
  const view = await render(<Inspector {...f} project={project} visible />);
  const trigger = view.getByRole("button", { name: "Project folder actions" });
  await trigger.click();
  await view.getByRole("menuitem", { name: "Copy absolute path" }).click();
  expect(f.writeText).toHaveBeenCalledWith(project.path);
  await vi.waitFor(() =>
    expect(toast).toHaveBeenCalledWith("Clipboard write denied.", { kind: "error" }),
  );
  await expect.element(trigger).toHaveFocus();
});

it("shows the listing line only after Refresh", async () => {
  const f = await fixture();
  let finish!: () => void;
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  const list = vi.mocked(f.client.list).getMockImplementation()!;
  vi.mocked(f.client.list).mockImplementationOnce(async (...args) => {
    await new Promise<void>((resolve) => {
      finish = resolve;
    });
    return list(...args);
  });
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  const status = view.getByRole("status").filter({ hasText: /Listing|Listed/u });
  await expect.element(status).toHaveTextContent("Listing…");
  finish();
  await expect.element(status).toHaveTextContent("Listed just now, 2 visible");
  await view.getByRole("button", { name: "Project folder actions" }).click();
  await view.getByRole("menuitem", { name: "Show hidden files" }).click();
  await expect.element(status).toHaveTextContent("Listed just now, 3 visible");
});

it("toggles hidden files, filters, collapses and opens folder actions from the Files header", async () => {
  const f = await fixture();
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  expect(row(".hidden")).toBeNull();
  await view.getByRole("button", { name: "Project folder actions" }).click();
  await view.getByRole("menuitem", { name: "Show hidden files" }).click();
  await view.getByRole("button", { name: "Project folder actions" }).click();
  const hide = view.getByRole("menuitem", { name: "Hide hidden files" });
  await expect.element(hide).toBeVisible();
  await vi.waitFor(() => expect(row(".hidden")).not.toBeNull());
  await hide.click();
  await vi.waitFor(() => expect(row(".hidden")).toBeNull());

  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src/a.txt")).not.toBeNull());
  await view.getByRole("button", { name: "Collapse all folders" }).click();
  await vi.waitFor(() => expect(row("src/a.txt")).toBeNull());
  expect(row("src").getAttribute("aria-expanded")).toBe("false");

  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: "Filter files in Work", exact: true });
  await expect.element(filter).toHaveAttribute("placeholder", "Filter files");
  await filter.fill("READ");
  await vi.waitFor(() => expect(row("src")).toBeNull());
  expect(row("README")).not.toBeNull();
  await userEvent.keyboard("{Escape}");
  await expect.element(filter).toHaveValue("");

  await view.getByRole("button", { name: "Project folder actions" }).click();
  const menu = view.getByRole("menu", { name: "Project folder actions" });
  await expect.element(menu.getByRole("menuitem", { name: "New file", exact: true })).toBeVisible();
});

it("hides Changes for a plain folder, while the phone can still open the explanation", async () => {
  const f = await fixture();
  f.gitStatus.mockRejectedValue(
    new SessionCommandError({
      code: "not_a_repository",
      message: "The project folder is not in a Git repository",
    }),
  );
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  expect(view.getByText("main", { exact: true }).query()).toBeNull();
  expect(view.getByRole("tab", { name: "Changes" }).query()).toBeNull();
  await view.rerender(<Inspector {...f} project={project} visible screenTab="changes" />);
  await expect.element(view.getByText("Not a Git repository")).toBeVisible();
  await expect
    .element(view.getByText(`${project.path} works as a plain folder. Files are in the Files tab.`))
    .toBeVisible();
  expect(view.getByRole("toolbar", { name: "Changes actions" }).query()).toBeNull();
});

it("rechecks repository availability on reactivation and ignores a late failure", async () => {
  const f = await fixture();
  let fail!: (e: Error) => void;
  f.gitStatus.mockReturnValueOnce(
    new Promise((_, reject) => {
      fail = reject;
    }),
  );
  const view = await render(<Inspector {...f} project={project} visible />);
  await vi.waitFor(() => expect(f.gitStatus).toHaveBeenCalledOnce());
  await view.rerender(<Inspector {...f} project={project} visible={false} />);
  await view.rerender(<Inspector {...f} project={project} visible />);
  const changes = view.getByRole("tab", { name: "Changes" });
  await expect.element(changes).toBeEnabled();
  fail(new Error("Old connection failed"));
  await changes.click();
  await expect.element(view.getByRole("region", { name: "Git changes" })).toBeVisible();
  expect(f.gitStatus).toHaveBeenCalledTimes(3);
});

it("opens Changes after a temporary repository check failure and reads Git again", async () => {
  const f = await fixture();
  f.gitStatus.mockRejectedValueOnce(new Error("Temporarily offline"));
  const view = await render(<Inspector {...f} project={project} visible />);
  const changes = view.getByRole("tab", { name: "Changes" });
  await expect.element(view.getByRole("alert")).toHaveTextContent("Temporarily offline");
  expect(changes.query()).toBeNull();
  await view.getByRole("button", { name: "Retry Git status" }).click();
  await expect.element(changes).toBeVisible();
  view.getByRole("tab", { name: "Files" }).element().focus();
  await userEvent.keyboard("{ArrowRight}");
  await expect.element(changes).toHaveAttribute("aria-selected", "true");
  await expect.element(view.getByRole("toolbar", { name: "Changes actions" })).toBeVisible();
  expect(view.getByText("Temporarily offline").query()).toBeNull();
});

it("tells the user when a filter only checked the first listed names", async () => {
  const f = await fixture();
  const dirs = ["big0", "big1", "big2", "big3", "needle-big4"];
  vi.mocked(f.client.branches).mockResolvedValue(branches(dirs));
  vi.mocked(f.client.list).mockImplementation(async (_p, path) => ({
    path,
    entries:
      path === ""
        ? dirs.map((name) => listed(name, "dir"))
        : Array.from({ length: 5000 }, (_, i) => listed(`needle-${path}-${i}.txt`, "file")),
  }));
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(f.client.list).toHaveBeenCalledTimes(6));
  await vi.waitFor(() => expect(view.getByRole("tree").elements()).toHaveLength(1));
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("needle-big");
  await expect
    .element(view.getByRole("status").filter({ hasText: "Filter checked the first 20,000" }))
    .toBeVisible();
  row("big0").focus();
  await userEvent.keyboard("{End}");
  await vi.waitFor(() => expect(row("needle-big4")?.getAttribute("aria-expanded")).toBe("true"));
  expect(row("needle-big4")?.textContent).not.toContain("No listed children match");
  await filter.fill("needle-needle-big4-1234");
  await vi.waitFor(() => expect(row("needle-big4/needle-needle-big4-1234.txt")).not.toBeNull());
  expect(document.body.textContent).not.toContain("Filter checked the first");
});

it("Reveal in tree keeps dotfiles hidden unless the target is hidden", async () => {
  const f = await fixture();
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  expect(row(".hidden")).toBeNull();
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await vi.waitFor(() => expect(f.client.status).toHaveBeenCalledOnce());
  await view.getByRole("tab", { name: "Changes" }).click();
  await view
    .getByRole("treeitem", { name: /^a\.txt,/u })
    .first()
    .click({ button: "right" });
  await view.getByRole("menuitem", { name: "Reveal in tree" }).click();
  await vi.waitFor(() => expect(row("src/a.txt")).not.toBeNull());
  expect(row(".hidden")).toBeNull();
  await vi.waitFor(() => expect(document.activeElement).toBe(row("src/a.txt")));
  await view.unmount();
});

it("Collapse all cancels a directory link while target resolution is pending", async () => {
  const f = await fixture();
  const original = vi.mocked(f.client.list).getMockImplementation()!;
  vi.mocked(f.client.list).mockImplementation(async (p, path) => {
    const listing = await original(p, path);
    return path
      ? listing
      : {
          ...listing,
          entries: [...listing.entries, { ...listed("alias", "file"), kind: "link" as const }],
        };
  });
  let resolve!: (target: { path: string; directory: boolean }) => void;
  f.client.linkTarget = vi.fn<InspectorClient["linkTarget"]>(
    () =>
      new Promise<{ path: string; directory: boolean }>((r) => {
        resolve = r;
      }),
  );
  const view = await render(
    <div style={{ width: 340, height: 400 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("alias")).not.toBeNull());
  await userEvent.click(row("alias"));
  await vi.waitFor(() => expect(f.client.linkTarget).toHaveBeenCalledOnce());
  await view.getByRole("button", { name: "Collapse all folders" }).click();
  resolve({ path: "src", directory: true });
  await new Promise((r) => setTimeout(r, 30));
  expect(row("src").getAttribute("aria-expanded")).toBe("false");
  expect(vi.mocked(f.client.list).mock.calls.map(([, path]) => path)).not.toContain("src");
  expect(vi.mocked(f.client.saveBranches).mock.calls.every(([, paths]) => paths.length === 0)).toBe(
    true,
  );
  await view.unmount();
});

it.each(["resolved", "rejected"])(
  "ignores a %s link lookup after its folder closes",
  async (outcome) => {
    const f = await fixture();
    const list = vi.mocked(f.client.list).getMockImplementation()!;
    vi.mocked(f.client.list).mockImplementation(async (id, path) => {
      const listing = await list(id, path);
      return path === "src"
        ? {
            ...listing,
            entries: [...listing.entries, { ...listed("alias", "file"), kind: "link" }],
          }
        : listing;
    });
    const target = deferred<{ path: string; directory: boolean }>();
    const lookup = vi.spyOn(f.client, "linkTarget").mockReturnValue(target.promise);
    const toast = vi.spyOn(f.shell, "toast");
    const view = await render(<Inspector {...f} project={project} visible />);
    await view.getByRole("treeitem", { name: /^src/ }).click();
    await view.getByRole("treeitem", { name: "alias" }).dblClick();
    expect(lookup).toHaveBeenCalledOnce();
    row("src").focus();
    await userEvent.keyboard("{ArrowLeft}");
    await expect.element(view.getByRole("treeitem", { name: "alias" })).not.toBeInTheDocument();
    if (outcome === "resolved") target.resolve({ path: "README", directory: false });
    else target.reject(new Error("Late lookup failure"));
    await userEvent.keyboard("{Home}");
    expect(f.client.read).not.toHaveBeenCalled();
    expect(toast).not.toHaveBeenCalledWith("Late lookup failure");
  },
);

it("scans only on request and forwards one suggestion into the selected project's tunnel list", async () => {
  const f = await fixture();
  const scan = vi
    .fn<NonNullable<InspectorClient["scanPorts"]>>()
    .mockRejectedValueOnce(new Error("Host disconnected"))
    .mockResolvedValue([
      { address: "0.0.0.0", port: 3000, process: "web" },
      { address: "127.0.0.1", port: 4100, process: "worker" },
      { address: "fe80::1", port: 4101, process: "unscoped" },
    ]);
  f.client.scanPorts = scan;
  await f.shell.hosts.saveHost({
    id: "dev",
    label: "Dev",
    address: "dev.test",
    forwards: [
      {
        id: "other",
        project: "other-project",
        label: "Other service",
        kind: "dynamic",
        bind: "loopback",
        port: 1080,
      },
    ],
  });
  const view = await render(
    <Framed f={f} height={400} selectedProject={{ ...project, host: "dev" }} />,
  );
  await view.getByRole("button", { name: "Show Inspector" }).click();
  await view.getByRole("tab", { name: "Ports", exact: true }).click();
  await expect.element(view.getByText("No services declared")).toBeVisible();
  expect(view.getByText("Other service").query()).toBeNull();
  expect(scan).not.toHaveBeenCalled();
  await view.getByRole("button", { name: "Scan ports" }).click();
  await expect.element(view.getByText("Host disconnected")).toBeVisible();
  await view.getByRole("button", { name: "Retry" }).click();
  const suggestions = view.getByRole("list", { name: "Listening ports" });
  const first = suggestions.getByRole("listitem").filter({ hasText: "web" });
  const unscoped = suggestions.getByRole("listitem").filter({ hasText: "unscoped" });
  await expect.element(unscoped.getByRole("button", { name: "Forward" })).toBeDisabled();
  await expect.element(unscoped.getByText(/remote interface .* unknown/)).toBeVisible();
  await expect.element(first.getByRole("button", { name: "Forward", exact: true })).toBeVisible();
  expect(f.shell.hosts.getSnapshot().view.hosts[0]?.forwards).toHaveLength(1);
  await first.getByRole("button", { name: "Forward", exact: true }).click();
  const service = view
    .getByRole("region", { name: "Project services" })
    .getByRole("listitem", { name: "web", exact: true });
  await expect.element(service.getByText("Forwarding", { exact: true })).toBeVisible();
  const rule = f.shell.hosts
    .getSnapshot()
    .view.hosts[0]?.forwards.find((r) => r.project === project.id);
  expect(rule).toMatchObject({
    kind: "local",
    bind: "loopback",
    toHost: "127.0.0.1",
    toPort: 3000,
    port: 3000,
  });
  expect(f.shell.forwards!.isRunning("dev", rule!.id!)).toBe(true);
  await service.getByRole("button", { name: "Open preview" }).click();
  expect(f.shell.workspace.activeTab).toMatchObject({
    kind: "preview",
    project: project.id,
    host: "dev",
    previewRule: rule!.id,
  });
  const second = suggestions.getByRole("listitem").filter({ hasText: "worker" });
  await second.getByRole("button", { name: "Forward", exact: true }).click();
  await expect
    .element(view.getByRole("listitem", { name: "worker", exact: true }).getByText("Forwarding"))
    .toBeVisible();
  const openTools = () =>
    render(
      <HostToolsDialog
        shell={f.shell}
        initialHost="dev"
        initialSection="Tunnels"
        onClose={() => {}}
      />,
    );
  const cardIn = (tools: Awaited<ReturnType<typeof openTools>>) =>
    tools
      .getByRole("dialog", { name: "Host tools" })
      .getByRole("listitem", { name: "web", exact: true });

  const tools = await openTools();
  const card = cardIn(tools);
  await expect
    .element(card.getByRole("button", { name: "Stop", exact: true }).first())
    .toBeVisible();
  await card.getByRole("button", { name: "Stop", exact: true }).first().click();
  await expect.element(service.getByText("Stopped", { exact: true })).toBeVisible();
  await card.getByRole("button", { name: "Start", exact: true }).first().click();
  await expect.element(service.getByText("Forwarding", { exact: true })).toBeVisible();
  await tools.unmount();

  await service.getByRole("button", { name: "Stop" }).click();
  await expect.element(service.getByText("Stopped", { exact: true })).toBeVisible();
  const reopened = await openTools();
  await expect
    .element(cardIn(reopened).getByRole("button", { name: "Start", exact: true }).first())
    .toBeVisible();
  await reopened.unmount();
  await view.getByRole("button", { name: "Add forward" }).click();
  expect(f.shell.getState().hostTools).toMatchObject({
    host: "dev",
    section: "Tunnels",
    tunnelProject: project.id,
  });
  expect(scan).toHaveBeenCalledTimes(2);
});

function deferred<T>() {
  let resolve!: (result: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

async function scanDuringForwardSave() {
  const f = await fixture();
  const reply = deferred<ListeningService[]>();
  const saved = deferred<void>();
  const verification = deferred<string>();
  const context = vi.fn<InspectorClient["context"]>().mockResolvedValue("same connection");
  f.client.context = context;
  const scan = vi
    .fn<NonNullable<InspectorClient["scanPorts"]>>()
    .mockResolvedValueOnce([{ address: "127.0.0.1", port: 3000, process: "web" }])
    .mockReturnValueOnce(reply.promise)
    .mockResolvedValue([]);
  f.client.scanPorts = scan;
  await f.shell.hosts.saveHost({ id: "dev", label: "Dev", address: "dev.test" });
  const edit = f.shell.hosts.editForward.bind(f.shell.hosts);
  vi.spyOn(f.shell.hosts, "editForward").mockImplementation(async (...args) => {
    await saved.promise;
    return edit(...args);
  });
  const view = await render(
    <Framed f={f} height={400} selectedProject={{ ...project, host: "dev" }} />,
  );
  await view.getByRole("button", { name: "Show Inspector" }).click();
  await view.getByRole("tab", { name: "Ports", exact: true }).click();
  const scanButton = view.getByRole("button", { name: "Scan ports" });
  await scanButton.click();
  await view.getByRole("button", { name: "Forward", exact: true }).click();
  await scanButton.click();
  await expect.element(scanButton).toBeDisabled();
  context.mockReturnValue(verification.promise);
  saved.resolve();
  await expect.element(view.getByText("Verifying connection context...")).toBeVisible();
  return { reply, verification, scan, view, scanButton };
}

it("keeps a scan error received during tunnel-save verification and allows retry", async () => {
  const { reply, verification, view, scan } = await scanDuringForwardSave();
  reply.reject(new Error("Scan interrupted"));
  verification.resolve("same connection");
  await expect.element(view.getByRole("alert")).toHaveTextContent("Scan interrupted");
  await view.getByRole("button", { name: "Retry" }).click();
  await expect.element(view.getByText("No listening ports found.")).toBeVisible();
  expect(scan).toHaveBeenCalledTimes(3);
});

it("keeps a scan pending after tunnel-save verification and shows the returned listeners", async () => {
  const { reply, verification, view, scan, scanButton } = await scanDuringForwardSave();
  verification.resolve("same connection");
  await expect.element(scanButton).toBeDisabled();
  await expect.element(view.getByText("Reading listening ports…")).toBeVisible();
  reply.resolve([{ address: "127.0.0.1", port: 4100, process: "worker" }]);
  await expect.element(view.getByText("worker")).toBeVisible();
  await expect.element(scanButton).toBeEnabled();
  expect(scan).toHaveBeenCalledTimes(2);
});

it.each(["project", "connection"])("discards a late scan after switching %s", async (change) => {
  const f = await fixture();
  const old = deferred<ListeningService[]>();
  const fresh = deferred<ListeningService[]>();
  const scan = vi
    .fn<NonNullable<InspectorClient["scanPorts"]>>()
    .mockReturnValueOnce(old.promise)
    .mockReturnValueOnce(fresh.promise);
  f.client.scanPorts = scan;
  await f.shell.hosts.saveHost({ id: "dev", label: "Dev", address: "dev.test" });
  const original = { ...project, host: "dev" };
  const pane = (selectedProject: ProjectView) => (
    <Framed f={f} height={400} selectedProject={selectedProject} />
  );
  const view = await render(pane(original));
  await view.getByRole("button", { name: "Show Inspector" }).click();
  const ports = view.getByRole("tab", { name: "Ports", exact: true });
  await ports.click();
  const scanButton = view.getByRole("button", { name: "Scan ports" });
  await scanButton.click();
  await expect.element(scanButton).toBeDisabled();
  if (change === "project") {
    await view.rerender(pane({ ...original, id: "another-project" }));
    await ports.click();
  } else {
    f.client.context = async () => "another connection";
    await f.shell.hosts.saveHost({ id: "dev", label: "Dev", address: "other.test" });
  }
  await scanButton.click();
  await expect.element(scanButton).toBeDisabled();
  fresh.resolve([{ address: "127.0.0.1", port: 4100, process: "new-listener" }]);
  await expect.element(view.getByText("new-listener")).toBeVisible();
  await act(async () => {
    old.resolve([{ address: "127.0.0.1", port: 3000, process: "old-listener" }]);
    await old.promise;
  });
  await expect.element(view.getByText("new-listener")).toBeVisible();
  await expect.element(view.getByText("old-listener")).not.toBeInTheDocument();
  expect(scan).toHaveBeenCalledTimes(2);
});

it("clears listening ports when the project or its verified connection changes", async () => {
  const f = await fixture();
  let account = "first";
  f.client.context = async () => account;
  const scan = vi
    .fn<NonNullable<InspectorClient["scanPorts"]>>()
    .mockResolvedValue([{ address: "127.0.0.1", port: 4444, process: "scoped-listener" }]);
  f.client.scanPorts = scan;
  await f.shell.hosts.saveHost({ id: "dev", label: "Dev", address: "dev.test" });
  const original = { ...project, host: "dev" };
  const pane = (selectedProject: ProjectView) => (
    <Framed f={f} height={400} selectedProject={selectedProject} />
  );
  const view = await render(pane(original));
  await view.getByRole("button", { name: "Show Inspector" }).click();
  await view.getByRole("tab", { name: "Ports", exact: true }).click();
  const results = view.getByRole("list", { name: "Listening ports" });
  const scanButton = view.getByRole("button", { name: "Scan ports" });
  await scanButton.click();
  await expect.element(results.getByText("scoped-listener")).toBeVisible();

  account = "second";
  await f.shell.hosts.saveHost({ id: "dev", label: "Dev", address: "other.test" });
  await expect.element(scanButton).toBeVisible();
  await expect.element(results).not.toBeInTheDocument();
  await scanButton.click();
  await expect.element(results.getByText("scoped-listener")).toBeVisible();

  await view.rerender(pane({ ...original, id: "different-project" }));
  await view.getByRole("tab", { name: "Ports", exact: true }).click();
  await expect.element(results).not.toBeInTheDocument();
  await view.rerender(pane(original));
  await view.getByRole("tab", { name: "Ports", exact: true }).click();
  await expect.element(results).not.toBeInTheDocument();
  expect(scan).toHaveBeenCalledTimes(2);
});

it("scrolls Changes and Ports to their last rows in a short Inspector sheet", async () => {
  const f = await fixture();
  vi.mocked(f.client.status).mockResolvedValue({
    branch: "main",
    skipped: 0,
    changes: Array.from({ length: 40 }, (_, i) => ({ path: `change-${i}.txt`, status: " M" })),
  });
  const raw = await f.git.status("p", "manual");
  f.gitStatus.mockResolvedValue({
    ...raw,
    entries: Array.from({ length: 40 }, (_, i) => ({
      path: "change-" + i + ".txt",
      origPath: null,
      exactPath: true,
      staged: false,
      state: "modified",
    })),
  });
  await f.shell.hosts.saveHost({
    id: "saved",
    label: "dev",
    address: "dev.test",
    forwards: Array.from({ length: 40 }, (_, i) => ({
      id: "rule-" + i,
      label: "Service " + i,
      project: project.id,
      kind: "local",
      bind: "loopback",
      port: 41000 + i,
      toHost: "localhost",
      toPort: 3000 + i,
    })),
  });
  const view = await render(
    <Framed f={f} height={360} selectedProject={{ ...project, host: "saved" }} />,
  );
  await view.getByRole("button", { name: "Show Inspector" }).click();
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await view.getByRole("tab", { name: "Changes", exact: true }).click();

  const change = view.getByTitle("change-39.txt", { exact: true });
  await expect.element(change).toBeInTheDocument();
  // A click selects a change; a double click shows its diff.
  await change.dblClick();
  expect(f.shell.workspace.getSnapshot().tabs.at(-1)?.diff?.path).toBe("change-39.txt");
  await view.getByRole("tab", { name: "Ports", exact: true }).click();
  expect(scrollToLast().querySelector("li:last-child")?.textContent).toContain("41039");
  await view.unmount();
});

function scrollToLast() {
  const body = document.querySelector<HTMLElement>(".inspector-scroll")!;
  expect(getComputedStyle(body).overflowY).toBe("auto");
  expect(body.scrollHeight).toBeGreaterThan(body.clientHeight);
  body.scrollTop = body.scrollHeight;
  const last = body.querySelector("li:last-child")!.getBoundingClientRect();
  const bounds = body.getBoundingClientRect();
  expect(last.top).toBeGreaterThanOrEqual(bounds.top);
  expect(last.bottom).toBeLessThanOrEqual(bounds.bottom + 1);
  return body;
}

it("keeps Changes open and says why after its refresh fails offline", async () => {
  const f = await fixture();
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  const changes = view.getByRole("tab", { name: "Changes", exact: true });
  await changes.click();
  const draft = view.getByRole("textbox", { name: "Commit message for main" });
  await draft.fill("Local draft");
  f.gitStatus.mockRejectedValueOnce(new Error("Git needs an available connection."));
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect
    .element(view.getByRole("alert"))
    .toHaveTextContent("Git needs an available connection.");
  await expect.element(changes).toHaveAttribute("aria-selected", "true");
  await expect.element(draft).toHaveValue("Local draft");
  await expect.element(view.getByRole("button", { name: "Commit", exact: true })).toBeDisabled();
  await view.getByRole("button", { name: "Retry Git status" }).click();
  await expect.element(draft).toHaveValue("Local draft");
  await expect.element(changes).toHaveAttribute("tabindex", "0");
  expect(document.querySelectorAll('[role="tab"][tabindex="0"]')).toHaveLength(1);
  changes.element().focus();
  await userEvent.keyboard("{ArrowLeft}");
  await expect
    .element(view.getByRole("tab", { name: "Files", exact: true }))
    .toHaveAttribute("aria-selected", "true");
  expect(document.activeElement?.textContent).toBe("Files");
  await view.unmount();
});

it("Retry restores saved nested descendants after a denied startup listing while filtered rows stay closed", async () => {
  const f = await fixture();
  await f.files.create("p", "src/inner", "dir");
  await f.files.create("p", "src/inner/leaf.txt", "file");
  vi.mocked(f.client.branches).mockResolvedValue(branches(["src", "src/inner"]));
  const original = vi.mocked(f.client.list).getMockImplementation()!;
  let denied = true;
  vi.mocked(f.client.list).mockImplementation(async (id, path) => {
    if (path === "src" && denied) throw new Error("Temporarily denied");
    return original(id, path);
  });
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await expect.element(view.getByRole("button", { name: "Retry", exact: true })).toBeVisible();
  expect(row("src").getAttribute("aria-expanded")).toBe("false");
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("src");
  expect(row("src").getAttribute("aria-expanded")).toBe("false");
  expect(row("src/inner")).toBeNull();
  await filter.fill("");
  denied = false;
  await view.getByRole("button", { name: "Retry", exact: true }).click();
  await vi.waitFor(() => expect(row("src/inner")?.getAttribute("aria-expanded")).toBe("true"));
  expect(row("src/inner/leaf.txt")).not.toBeNull();
  await view.getByRole("button", { name: "Collapse all folders", exact: true }).click();
  await vi.waitFor(() => expect(vi.mocked(f.client.saveBranches).mock.lastCall?.[1]).toEqual([]));
  expect(row("src").getAttribute("aria-expanded")).toBe("false");
  await view.unmount();
});

it.each(["count", "bytes"])(
  "shows the authoritative %s expansion limit and restores the complete saved boundary",
  async (kind) => {
    const f = await fixture();
    await f.files.create("p", "lib", "dir");
    let saved: readonly string[] = [];
    vi.mocked(f.client.branches).mockImplementation(async () => ({
      ...branches(saved),
      maxCount: kind === "count" ? 1 : 512,
      maxPathsBytes:
        kind === "bytes" ? new TextEncoder().encode(JSON.stringify(["src"])).length : 16000,
    }));
    vi.mocked(f.client.saveBranches).mockImplementation(async (_id, paths) => {
      saved = [...paths];
    });
    const view = await render(
      <div style={{ height: 500, width: 340 }}>
        <Inspector {...f} project={project} visible />
      </div>,
    );
    await vi.waitFor(() => expect(row("src")).not.toBeNull());
    await userEvent.click(row("src"));
    await vi.waitFor(() => expect(saved).toEqual(["src"]));
    await userEvent.click(row("lib"));
    await expect.element(view.getByText(/Open-folder limit reached/)).toBeVisible();
    expect(row("src").getAttribute("aria-expanded")).toBe("true");
    expect(row("lib").getAttribute("aria-expanded")).toBe("false");
    expect(saved).toEqual(["src"]);
    await view.unmount();
    const restarted = await render(
      <div style={{ height: 500, width: 340 }}>
        <Inspector {...f} store={new InspectorStore(f.client)} project={project} visible />
      </div>,
    );
    await vi.waitFor(() => expect(row("src")?.getAttribute("aria-expanded")).toBe("true"));
    expect(row("lib").getAttribute("aria-expanded")).toBe("false");
    await userEvent.click(row("src"));
    await userEvent.click(row("lib"));
    await vi.waitFor(() => expect(saved).toEqual(["lib"]));
    await restarted.unmount();
  },
);

it("a directory link exposes its denied nested target closed with an actionable Retry", async () => {
  const f = await fixture();
  await f.files.create("p", "src/inner", "dir");
  await f.files.create("p", "src/inner/leaf.txt", "file");
  const original = vi.mocked(f.client.list).getMockImplementation()!;
  let denied = true;
  vi.mocked(f.client.list).mockImplementation(async (id, path) => {
    if (path === "src/inner" && denied) throw new Error("Target permission denied");
    const listing = await original(id, path);
    return path
      ? listing
      : {
          ...listing,
          entries: [...listing.entries, { ...listed("alias", "file"), kind: "link" as const }],
        };
  });
  f.client.linkTarget = async () => ({ path: "src/inner", directory: true });
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("alias")).not.toBeNull());
  await userEvent.click(row("alias"));
  await expect.element(view.getByRole("button", { name: "Retry", exact: true })).toBeVisible();
  expect(row("src").getAttribute("aria-expanded")).toBe("true");
  expect(row("src/inner").getAttribute("aria-expanded")).toBe("false");
  await expect.element(view.getByText("Target permission denied")).toBeVisible();
  denied = false;
  await view.getByRole("button", { name: "Retry", exact: true }).click();
  await vi.waitFor(() => expect(row("src/inner/leaf.txt")).not.toBeNull());
  expect(row("src/inner").getAttribute("aria-expanded")).toBe("true");
  await view.unmount();
});

it.each(["visible", "hidden", "ports", "project"])(
  "dispatches queued root Refresh after Collapse all only while %s remains current",
  async (kind) => {
    const f = await fixture();
    vi.mocked(f.client.branches).mockResolvedValue(branches(["src"]));
    let obsolete!: () => void;
    let fresh!: () => void;
    vi.mocked(f.client.list).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          obsolete = () => resolve({ path: "", entries: [listed("obsolete", "file")] });
        }),
    );
    const remote = { ...project, host: "saved" };
    const pane = (visible: boolean, selected = remote) => (
      <div style={{ height: 500, width: 340 }}>
        <Inspector {...f} project={selected} visible={visible} />
      </div>
    );
    const view = await render(pane(true));
    await vi.waitFor(() => expect(f.client.list).toHaveBeenCalledTimes(1));
    await view.getByRole("button", { name: "Refresh", exact: true }).click();
    await view.getByRole("button", { name: "Collapse all folders", exact: true }).click();
    if (kind === "visible")
      vi.mocked(f.client.list).mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            fresh = () =>
              resolve({ path: "", entries: [listed("fresh-root", "file"), listed("src", "dir")] });
          }),
      );
    if (kind === "hidden") await view.rerender(pane(false));
    if (kind === "ports") await view.getByRole("tab", { name: "Ports", exact: true }).click();
    if (kind === "project")
      await view.rerender(pane(true, { ...remote, id: "q", path: "/replacement" }));
    obsolete();
    await vi.waitFor(() =>
      expect(vi.mocked(f.client.list).mock.calls.filter(([id]) => id === "p")).toHaveLength(
        kind === "visible" ? 2 : 1,
      ),
    );
    if (kind === "visible") {
      fresh();
      await vi.waitUntil(() => row("fresh-root") !== null);
    }
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(
      vi
        .mocked(f.client.list)
        .mock.calls.filter(([id]) => id === "p")
        .map(([, path]) => path),
    ).toEqual(kind === "visible" ? ["", ""] : [""]);
    expect(row("obsolete")).toBeNull();
    expect(row("src/a.txt")).toBeNull();
    expect(f.client.status).not.toHaveBeenCalled();
    await view.unmount();
  },
);

it.each(["unchanged", "root", "close", "switch", "hide", "unmount"])(
  "dispatches a range preview only for the unchanged captured scope: %s",
  async (kind) => {
    const f = await fixture();
    let initial!: () => void;
    vi.mocked(f.client.read).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          initial = () =>
            resolve({
              kind: "readOnlyRange",
              encoding: "utf-8",
              encodingProvisional: true,
              bom: "none",
              entry: listed("a.txt", "file"),
              rangeSize: 1024 * 1024,
            });
        }),
    );
    f.client.readRange = vi.fn<InspectorClient["readRange"]>(async () => ({
      entry: listed("a.txt", "file"),
      offset: 0,
      length: 5,
      bom: "none",
      eof: true,
      bytes: new TextEncoder().encode("scope"),
    }));
    const pane = (visible: boolean, selected = project) => (
      <div style={{ height: 500, width: 340 }}>
        <Inspector {...f} project={selected} visible={visible} />
      </div>
    );
    const view = await render(pane(true));
    await vi.waitFor(() => expect(row("src")).not.toBeNull());
    await userEvent.click(row("src"));
    await vi.waitFor(() => expect(row("src/a.txt")).not.toBeNull());
    row("src/a.txt").focus();
    await userEvent.keyboard("{Enter}");
    await vi.waitFor(() => expect(f.client.read).toHaveBeenCalledTimes(1));
    if (kind === "root") await view.rerender(pane(true, { ...project, path: "/replacement" }));
    if (kind === "close") await view.getByRole("button", { name: "Close preview" }).click();
    if (kind === "switch") {
      row("README").focus();
      await userEvent.keyboard("{Enter}");
    }
    if (kind === "hide") await view.rerender(pane(false));
    if (kind === "unmount") await view.unmount();
    initial();
    if (kind === "unchanged")
      await vi.waitUntil(() => vi.mocked(f.client.readRange).mock.calls.length === 1);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(f.client.readRange).toHaveBeenCalledTimes(kind === "unchanged" ? 1 : 0);
    expect(vi.mocked(f.client.read).mock.calls[0]?.[2]).toEqual({
      host: null,
      root: "/work",
      context: "test",
    });
    expect(vi.mocked(f.client.readRange).mock.calls[0]?.[4]).toEqual(
      kind === "unchanged" ? { host: null, root: "/work", context: "test" } : undefined,
    );
    if (kind !== "unmount") await view.unmount();
  },
);

it("keeps partial Refresh proofs through a child disconnect and fully revalidates Reconnect", async () => {
  const f = await fixture();
  await f.files.create("p", "src/inner", "dir");
  await f.files.create("p", "src/inner/old-nested.txt", "file");
  const remote = { ...project, host: "saved" };
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src/inner")).not.toBeNull());
  await userEvent.click(row("src/inner"));
  await vi.waitFor(() => expect(row("src/inner/old-nested.txt")).not.toBeNull());
  await vi.waitFor(() =>
    expect(vi.mocked(f.client.saveBranches).mock.lastCall?.[1]).toEqual(["src", "src/inner"]),
  );
  const saves = vi.mocked(f.client.saveBranches).mock.calls.length;
  await f.files.create("p", "new-root.txt", "file");
  const original = vi.mocked(f.client.list).getMockImplementation()!;
  vi.mocked(f.client.list)
    .mockImplementationOnce(original)
    .mockRejectedValueOnce(
      new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
    );
  vi.mocked(f.client.list).mockClear();
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  for (const path of ["new-root.txt", "src", "src/inner", "src/inner/old-nested.txt"])
    expect(
      row(path)?.querySelector('[aria-label="Cached offline listing"]') ?? null,
    ).not.toBeNull();
  expect(vi.mocked(f.client.list).mock.calls.map(([, path]) => path)).toEqual(["", "src"]);
  expect(f.client.status).not.toHaveBeenCalled();
  expect(f.client.saveBranches).toHaveBeenCalledTimes(saves);
  expect([...f.store.tree(remote, "test").getSnapshot().open]).toEqual(["src", "src/inner"]);
  await f.files.rename("p", "src/inner/old-nested.txt", "src/inner/renamed-nested.txt", false);
  vi.spyOn(f.shell.projects, "connect").mockResolvedValue(undefined);
  vi.mocked(f.client.list).mockClear();
  await view.getByRole("button", { name: "Reconnect", exact: true }).click();
  await vi.waitFor(() => expect(row("src/inner/renamed-nested.txt")).not.toBeNull());
  expect(row("src/inner/old-nested.txt")).toBeNull();
  expect(document.querySelector('[aria-label="Cached offline listing"]')).toBeNull();
  expect(vi.mocked(f.client.list).mock.calls.map(([, path]) => path)).toEqual([
    "",
    "src",
    "src/inner",
  ]);
  expect(f.client.saveBranches).toHaveBeenCalledTimes(saves);
  await view.unmount();
});

it("preserves verified filtered descendants across hiding a pending root revalidation", async () => {
  const f = await fixture();
  await f.files.create("p", "src/inner", "dir");
  await f.files.create("p", "src/inner/needle.txt", "file");
  const remote = { ...project, host: "saved" };
  const pane = (visible: boolean) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible={visible} />
    </div>
  );
  const view = await render(pane(true));
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src/inner")).not.toBeNull());
  await userEvent.click(row("src/inner"));
  await vi.waitFor(() => expect(row("src/inner/needle.txt")).not.toBeNull());
  await view.getByRole("button", { name: "Collapse all folders", exact: true }).click();
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("needle");
  await vi.waitFor(() => expect(row("src/inner/needle.txt")).not.toBeNull());
  await vi.waitFor(() => expect(vi.mocked(f.client.saveBranches).mock.lastCall?.[1]).toEqual([]));
  const saved = vi.mocked(f.client.saveBranches).mock.calls.length;
  let obsolete!: () => void;
  vi.mocked(f.client.list).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        obsolete = () => resolve({ path: "", entries: [listed("obsolete", "file")] });
      }),
  );
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await vi.waitFor(() => expect(obsolete).toBeTypeOf("function"));
  const revalidation = f.store.tree(remote, "test").refresh();
  await view.rerender(pane(false));
  const hiddenCalls = vi.mocked(f.client.list).mock.calls.length;
  await new Promise((resolve) => setTimeout(resolve, 30));
  expect(f.client.list).toHaveBeenCalledTimes(hiddenCalls);
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await view.rerender(pane(true));
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  obsolete();
  await revalidation;
  await vi.waitFor(() =>
    expect(f.store.tree(remote, "test").getSnapshot().folders.get("")?.offline).toBe(true),
  );
  await expect
    .element(view.getByRole("textbox", { name: /^Filter files in / }))
    .toHaveValue("needle");
  for (const path of ["src", "src/inner", "src/inner/needle.txt"])
    expect(
      row(path)?.querySelector('[aria-label="Cached offline listing"]') ?? null,
    ).not.toBeNull();
  expect(row("obsolete")).toBeNull();
  expect(f.client.list).toHaveBeenCalledTimes(hiddenCalls + 1);
  expect(f.client.saveBranches).toHaveBeenCalledTimes(saved);
  expect([...f.store.tree(remote, "test").getSnapshot().open]).toEqual([]);
  await view.unmount();
});

it.each([" M", "M "])("opens a read-only mode-only diff tab for %s changes", async (status) => {
  const f = await fixture();
  vi.mocked(f.client.status).mockResolvedValue({
    branch: "main",
    skipped: 0,
    changes: [{ path: "src/a.txt", status }],
  });
  const writes = [
    vi.spyOn(f.git, "stage"),
    vi.spyOn(f.git, "unstage"),
    vi.spyOn(f.git, "commit"),
    vi.mocked(f.client.write),
  ];
  const modes = ["old mode 100644", "new mode 100755"];
  const read = vi.spyOn(f.git, "diff").mockResolvedValue({
    path: "src/a.txt",
    origPath: null,
    metadata: modes,
    content: { kind: "patch", hunks: [], stats: { binary: false, additions: 0, deletions: 0 } },
  });
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src/a.txt")).not.toBeNull());
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await vi.waitFor(() => expect(f.client.status).toHaveBeenCalled());
  row("src/a.txt").focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await view.getByRole("menuitem", { name: "Open diff", exact: true }).click();
  const tab = f.shell.workspace.activeTab!;
  expect(tab.diff).toMatchObject({ path: "src/a.txt", scope: "head", editorPath: "src/a.txt" });
  expect(f.shell.workspace.getSnapshot().tabs.filter((t) => t.diff)).toHaveLength(1);
  const document = await render(
    <GitDiffTab git={f.git} project={tab.project} path={tab.diff!.path} scope={tab.diff!.scope} />,
  );
  await expect.element(document.getByLabelText("File changes")).toHaveTextContent(modes.join(" "));
  expect(
    document.getByRole("region", { name: "Diff for src/a.txt" }).getByRole("textbox").elements(),
  ).toHaveLength(0);
  expect(read).toHaveBeenCalledWith("p", "src/a.txt", "tabHead");
  for (const write of writes) expect(write).not.toHaveBeenCalled();
  await view.unmount();
});

it("keeps visible filter results and cached markers after an offline Refresh", async () => {
  const f = await fixture();
  await f.files.create("p", "src/inner", "dir");
  await f.files.create("p", "src/inner/needle.txt", "file");
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={{ ...project, host: "saved" }} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src/inner")).not.toBeNull());
  await userEvent.click(row("src/inner"));
  await vi.waitFor(() => expect(row("src/inner/needle.txt")).not.toBeNull());
  await userEvent.click(row("src"));
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("needle");
  await vi.waitFor(() => expect(row("src/inner/needle.txt")).not.toBeNull());
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  await expect
    .element(view.getByRole("status").filter({ hasText: "Offline; showing the last listing." }))
    .toBeVisible();
  await expect.element(filter).toHaveValue("needle");
  for (const path of ["src", "src/inner", "src/inner/needle.txt"])
    expect(
      row(path)?.querySelector('[aria-label="Cached offline listing"]') ?? null,
    ).not.toBeNull();
  expect(row("src").getAttribute("aria-expanded")).toBe("true");
  expect(row("src/inner").getAttribute("aria-expanded")).toBe("true");
  await view.unmount();
});

it("preserves a cached filter projection across Ports, offline Files activation, and failed root Reconnect", async () => {
  const f = await fixture();
  await f.files.create("p", "src/inner", "dir");
  await f.files.create("p", "src/inner/needle.txt", "file");
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={{ ...project, host: "saved" }} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src/inner")).not.toBeNull());
  await userEvent.click(row("src/inner"));
  await vi.waitFor(() => expect(row("src/inner/needle.txt")).not.toBeNull());
  await userEvent.click(row("src"));
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("needle");
  await vi.waitFor(() => expect(row("src/inner/needle.txt")).not.toBeNull());
  await view.getByRole("tab", { name: "Ports", exact: true }).click();
  const disconnected = new SessionCommandError({ code: "connect_failed", message: "Disconnected" });
  vi.mocked(f.client.list).mockRejectedValueOnce(disconnected);
  await view.getByRole("tab", { name: "Files", exact: true }).click();
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  await expect.element(filter).toHaveValue("needle");
  for (const path of ["src", "src/inner", "src/inner/needle.txt"])
    expect(
      row(path)?.querySelector('[aria-label="Cached offline listing"]') ?? null,
    ).not.toBeNull();
  vi.spyOn(f.shell.projects, "connect").mockResolvedValue(undefined);
  vi.mocked(f.client.list).mockRejectedValueOnce(disconnected);
  await view.getByRole("button", { name: "Reconnect", exact: true }).click();
  await expect.element(filter).toHaveValue("needle");
  await vi.waitFor(() => expect(row("src/inner/needle.txt")).not.toBeNull());
  expect(vi.mocked(f.client.saveBranches).mock.lastCall?.[1]).toEqual([]);
  await view.unmount();
});

it("keeps a short Inspector sheet tree usable with one Reconnect for overlapping disconnects", async () => {
  const f = await fixture();
  const names = Array.from({ length: 8 }, (_, i) => `err${i}`);
  await Promise.all(
    names.map(async (name) => {
      await f.files.create("p", name, "dir");
      await f.files.create("p", `${name}/leaf.txt`, "file");
    }),
  );
  const original = vi.mocked(f.client.list).getMockImplementation()!;
  let connected = false;
  const releases = new Map<string, () => void>();
  vi.mocked(f.client.list).mockImplementation(async (id, path) => {
    if (path && !connected)
      return new Promise((_resolve, reject) => {
        releases.set(path, () =>
          reject(new SessionCommandError({ code: "connect_failed", message: "Disconnected" })),
        );
      });
    return original(id, path);
  });
  const connect = vi.spyOn(f.shell.projects, "connect").mockImplementation(async () => {
    connected = true;
  });
  const view = await render(
    <Framed f={f} height={360} selectedProject={{ ...project, host: "saved" }} />,
  );
  await view.getByRole("button", { name: "Show Inspector" }).click();
  await vi.waitFor(() => expect(row(names[0]!)).not.toBeNull());
  // oxlint-disable-next-line no-await-in-loop -- Pointer gestures are sequential while their listing requests overlap.
  for (const name of names) await userEvent.click(row(name));
  expect(releases.size).toBe(names.length);
  for (const release of releases.values()) release();
  // The host being down is one cause: one card offers Reconnect.
  await vi.waitFor(() =>
    expect(view.getByRole("button", { name: "Reconnect", exact: true }).elements()).toHaveLength(1),
  );
  const errors = document.querySelector<HTMLElement>(".inspector-errors")!;
  const tree = document.querySelector<HTMLElement>(".inspector-tree")!;
  expect(errors.clientHeight).toBeGreaterThan(0);
  expect(tree.clientHeight).toBeGreaterThanOrEqual(56);
  const reconnect = view.getByRole("button", { name: "Reconnect", exact: true }).element();
  const bounds = errors.getBoundingClientRect();
  expect(reconnect.getBoundingClientRect().top).toBeGreaterThanOrEqual(bounds.top);
  expect(reconnect.getBoundingClientRect().bottom).toBeLessThanOrEqual(bounds.bottom + 1);
  await userEvent.click(reconnect);
  await vi.waitFor(() => expect(row("err0").getAttribute("aria-expanded")).toBe("true"));
  expect(row("err0/leaf.txt")).not.toBeNull();
  expect(connect).toHaveBeenCalledOnce();
  await view.unmount();
});

it("preserves all eligible offline cache while filters change during delayed connect and root listing", async () => {
  const f = await fixture();
  await f.files.create("p", "src/inner", "dir");
  await f.files.create("p", "src/inner/needle-a.txt", "file");
  await f.files.create("p", "lib", "dir");
  await f.files.create("p", "lib/inner", "dir");
  await f.files.create("p", "lib/inner/needle-b.txt", "file");
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={{ ...project, host: "saved" }} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src/inner")).not.toBeNull());
  await userEvent.click(row("src/inner"));
  await vi.waitFor(() => expect(row("src/inner/needle-a.txt")).not.toBeNull());
  await userEvent.click(row("lib"));
  await vi.waitFor(() => expect(row("lib/inner")).not.toBeNull());
  await userEvent.click(row("lib/inner"));
  await vi.waitFor(() => expect(row("lib/inner/needle-b.txt")).not.toBeNull());
  await view.getByRole("button", { name: "Collapse all folders", exact: true }).click();
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("needle");
  const disconnected = new SessionCommandError({ code: "connect_failed", message: "Disconnected" });
  vi.mocked(f.client.list).mockRejectedValueOnce(disconnected);
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect.element(view.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
  await filter.fill("needle-a");
  expect(row("lib/inner/needle-b.txt")).toBeNull();
  let finishConnect!: () => void;
  const connect = vi.spyOn(f.shell.projects, "connect").mockImplementationOnce(
    () =>
      new Promise<void>((resolve) => {
        finishConnect = resolve;
      }),
  );
  let finishListing!: () => void;
  const listing = new Promise<void>((resolve) => {
    finishListing = resolve;
  });
  vi.mocked(f.client.list).mockImplementationOnce(async () => {
    await listing;
    throw disconnected;
  });
  const before = vi.mocked(f.client.list).mock.calls.length;
  await view.getByRole("button", { name: "Reconnect", exact: true }).click();
  await vi.waitFor(() => expect(connect).toHaveBeenCalledOnce());
  await filter.fill("needle");
  expect(row("lib/inner/needle-b.txt")).not.toBeNull();
  finishConnect();
  await vi.waitFor(() =>
    expect(vi.mocked(f.client.list).mock.calls.length).toBeGreaterThan(before),
  );
  await filter.fill("needle-b");
  await filter.fill("needle");
  finishListing();
  await vi.waitFor(() =>
    expect(
      row("lib/inner/needle-b.txt")?.querySelector('[aria-label="Cached offline listing"]') ?? null,
    ).not.toBeNull(),
  );
  expect(
    row("src/inner/needle-a.txt")?.querySelector('[aria-label="Cached offline listing"]') ?? null,
  ).not.toBeNull();
  await expect.element(filter).toHaveValue("needle");
  expect(vi.mocked(f.client.saveBranches).mock.lastCall?.[1]).toEqual([]);
  await view.unmount();
});

it("navigates filter-expanded ancestors without saving or relisting them", async () => {
  const f = await fixture();
  await f.files.create("p", "src/inner", "dir");
  await f.files.create("p", "src/inner/needle", "file");
  let saved: readonly string[] = ["src", "src/inner"];
  vi.mocked(f.client.branches).mockImplementation(async () => branches(saved));
  vi.mocked(f.client.saveBranches).mockImplementation(async (_id, paths) => {
    saved = [...paths];
  });
  const pane = (store: InspectorStore) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} store={store} project={project} visible />
    </div>
  );
  const view = await render(pane(f.store));
  await vi.waitFor(() => expect(row("src/inner/needle")).not.toBeNull());
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("needle");
  row("src/inner").focus();
  await userEvent.keyboard("{ArrowLeft}");
  await vi.waitFor(() => expect(saved).toEqual(["src"]));
  expect(row("src/inner").getAttribute("aria-expanded")).toBe("true");
  await userEvent.keyboard("{ArrowLeft}");
  expect(document.activeElement).toBe(row("src"));
  await filter.fill("");
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(saved).toEqual([]));
  expect(row("src").getAttribute("aria-expanded")).toBe("false");
  await filter.fill("needle");
  await vi.waitFor(() => expect(row("src/inner/needle")).not.toBeNull());
  vi.mocked(f.client.list).mockClear();
  vi.mocked(f.client.saveBranches).mockClear();
  row("src").focus();
  await userEvent.keyboard("{ArrowLeft}");
  await expect.element(view.getByRole("treeitem", { name: /^Work/u })).toHaveFocus();
  await userEvent.keyboard("{ArrowRight}{ArrowRight}");
  expect(document.activeElement).toBe(row("src/inner"));
  await userEvent.click(row("src/inner"));
  await userEvent.keyboard("{Enter}");
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await view.getByRole("menuitem", { name: "Open", exact: true }).click();
  await vi.waitFor(() => expect(document.activeElement).toBe(row("src/inner")));
  await userEvent.keyboard("{ArrowRight}");
  expect(document.activeElement).toBe(row("src/inner/needle"));
  expect(row("src/inner").getAttribute("aria-expanded")).toBe("true");
  await filter.fill("");
  expect(row("src").getAttribute("aria-expanded")).toBe("false");
  expect(row("src/inner")).toBeNull();
  expect(f.client.list).not.toHaveBeenCalled();
  expect(f.client.saveBranches).not.toHaveBeenCalled();
  await view.unmount();
  const restarted = await render(pane(new InspectorStore(f.client)));
  await vi.waitFor(() => expect(row("src")?.getAttribute("aria-expanded")).toBe("false"));
  expect(row("src/inner")).toBeNull();
  expect(vi.mocked(f.client.list).mock.calls).toEqual([["p", ""]]);
  await restarted.unmount();
});

it("expands and collapses a filtered ready empty folder after real row clicks", async () => {
  const f = await fixture();
  await f.files.create("p", "empty", "dir");
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("empty");
  await vi.waitFor(() => expect(row("empty")).not.toBeNull());
  expect(row("empty").getAttribute("aria-expanded")).toBe("false");
  let finish!: () => void;
  const listing = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const original = vi.mocked(f.client.list).getMockImplementation()!;
  vi.mocked(f.client.list).mockImplementationOnce(async (id, path) => {
    await listing;
    return original(id, path);
  });
  await userEvent.click(row("empty"));
  await vi.waitFor(() => expect(row("empty").textContent).toContain("Loading"));
  expect(row("empty").getAttribute("aria-expanded")).toBe("false");
  expect(row("empty").textContent).not.toContain("Empty folder");
  finish();
  await vi.waitFor(() => expect(row("empty").getAttribute("aria-expanded")).toBe("true"));
  expect(row("empty").textContent).toContain("Empty folder");
  await userEvent.click(row("empty"));
  await vi.waitFor(() => expect(row("empty").getAttribute("aria-expanded")).toBe("false"));
  expect(row("empty").textContent).not.toContain("Empty folder");

  // Opening the matching folder keeps unrelated children out of the projection.
  await filter.fill("src");
  await userEvent.click(row("src"));
  await vi.waitFor(() =>
    expect(f.client.saveBranches).toHaveBeenCalledWith("p", ["src"], project.path, "test"),
  );
  expect(row("src").getAttribute("aria-expanded")).toBe("true");
  expect(row("src").textContent).toContain("No listed children match");
  expect(row("src").textContent).not.toContain("Empty folder");
  vi.mocked(f.client.saveBranches).mockClear();
  row("src").focus();
  await userEvent.keyboard("{ArrowRight}");
  expect(document.activeElement).toBe(row("src"));
  expect(f.client.saveBranches).not.toHaveBeenCalled();
  await filter.fill("a.txt");
  await vi.waitFor(() => expect(row("src/a.txt")).not.toBeNull());
  expect(row("src").getAttribute("aria-expanded")).toBe("true");

  await filter.fill("empty");
  await userEvent.click(row("empty"));
  await vi.waitFor(() => expect(row("empty").getAttribute("aria-expanded")).toBe("true"));
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await vi.waitFor(() => expect(row("empty").getAttribute("aria-expanded")).toBe("false"));
  expect(row("empty").textContent).not.toContain("Empty folder");
  await view.unmount();
});

it("restores a matching folder expanded without displaying unrelated or hidden children", async () => {
  const f = await fixture();
  await f.files.create("p", "docs", "dir");
  await f.files.create("p", "docs/.private", "file");
  let saved: readonly string[] = [];
  vi.mocked(f.client.branches).mockImplementation(async () => branches(saved));
  vi.mocked(f.client.saveBranches).mockImplementation(async (_id, paths) => {
    saved = [...paths];
  });
  const pane = (store: InspectorStore) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} store={store} project={project} visible />
    </div>
  );
  const view = await render(pane(f.store));
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  const filter = view.getByRole("textbox", { name: /^Filter files in / });
  await filter.fill("docs");
  await vi.waitFor(() => expect(row("docs")?.getAttribute("aria-expanded")).toBe("false"));
  vi.mocked(f.client.list).mockClear();
  vi.mocked(f.client.saveBranches).mockClear();
  await userEvent.click(row("docs"));
  await vi.waitFor(() => expect(saved).toEqual(["docs"]));
  const expanded = () => {
    expect(row("docs").getAttribute("aria-expanded")).toBe("true");
    expect(row("docs").textContent).toContain("No listed children match");
    expect(row("docs").textContent).not.toContain("Empty folder");
    expect(row("docs/.private")).toBeNull();
  };
  expanded();
  await userEvent.keyboard("{ArrowRight}");
  expect(document.activeElement).toBe(row("docs"));
  expect(f.client.saveBranches).toHaveBeenCalledTimes(1);
  await userEvent.keyboard("{ArrowLeft}");
  await vi.waitFor(() => expect(saved).toEqual([]));
  expect(row("docs").getAttribute("aria-expanded")).toBe("false");
  expect(row("docs").textContent).not.toContain("No listed children match");
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() => expect(saved).toEqual(["docs"]));
  expanded();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await view.getByRole("menuitem", { name: "Open", exact: true }).click();
  await vi.waitFor(() => expect(saved).toEqual([]));
  row("docs").focus();
  await userEvent.keyboard("{ArrowRight}");
  await vi.waitFor(() => expect(saved).toEqual(["docs"]));
  expanded();
  expect(vi.mocked(f.client.list).mock.calls).toEqual([["p", "docs"]]);
  expect(f.client.saveBranches).toHaveBeenCalledTimes(5);
  await view.unmount();
  const restarted = await render(pane(new InspectorStore(f.client)));
  await vi.waitFor(() => expect(row("docs")?.getAttribute("aria-expanded")).toBe("true"));
  await restarted.getByRole("button", { name: "Filter files", exact: true }).click();
  await restarted.getByRole("textbox", { name: /^Filter files in / }).fill("docs");
  expanded();
  await restarted.unmount();
});

it.each(["denied", "offline"])(
  "keeps recovery reachable in a short sheet with many open empty folders after %s failure",
  async (kind) => {
    const f = await fixture();
    const empties = Array.from({ length: 20 }, (_, i) => `empty${String(i).padStart(2, "0")}`);
    await Promise.all(empties.map((name) => f.files.create("p", name, "dir")));
    await f.files.create("p", "z-recovery", "dir");
    await f.files.create("p", "z-recovery/leaf.txt", "file");
    vi.mocked(f.client.branches).mockResolvedValue(branches(empties));
    const original = vi.mocked(f.client.list).getMockImplementation()!;
    let failing = true;
    vi.mocked(f.client.list).mockImplementation(async (id, path) => {
      if (path === "z-recovery" && failing)
        throw new SessionCommandError({
          code: kind === "offline" ? "connect_failed" : "not_allowed",
          message: "Recovery required",
        });
      return original(id, path);
    });
    vi.spyOn(f.shell.projects, "connect").mockImplementation(async () => {
      failing = false;
    });
    const view = await render(
      <Framed f={f} height={360} selectedProject={{ ...project, host: "saved" }} />,
    );
    await view.getByRole("button", { name: "Show Inspector" }).click();
    await vi.waitFor(() =>
      expect(
        [...document.querySelectorAll(".inspector-row")].filter((element) =>
          element.textContent?.includes("Empty folder"),
        ),
      ).toHaveLength(empties.length),
    );
    // The reference's 22 px rows.
    expect(row(empties[0]!).getBoundingClientRect().height).toBe(22);
    await userEvent.click(row("z-recovery"));
    const recovery = view.getByRole("button", {
      name: kind === "offline" ? "Reconnect" : "Retry",
      exact: true,
    });
    await expect.element(recovery).toBeVisible();
    const errors = document.querySelector<HTMLElement>(".inspector-errors")!;
    const tree = document.querySelector<HTMLElement>(".inspector-tree")!;
    expect(errors.clientHeight).toBeGreaterThan(0);
    expect(tree.clientHeight).toBeGreaterThanOrEqual(56);
    errors.scrollTop = errors.scrollHeight;
    const button = errors.querySelector<HTMLButtonElement>("button")!;
    const bounds = errors.getBoundingClientRect();
    expect(button.getBoundingClientRect().top).toBeGreaterThanOrEqual(bounds.top);
    expect(button.getBoundingClientRect().bottom).toBeLessThanOrEqual(bounds.bottom + 1);
    if (kind === "denied") failing = false;
    await recovery.click();
    await vi.waitFor(() => expect(row("z-recovery/leaf.txt")).not.toBeNull());
    await view.unmount();
  },
);

it("renames with F2 and validates names next to the inline input", async () => {
  const f = await fixture();
  const view = await render(<Inspector {...f} project={project} visible />);
  await vi.waitFor(() => expect(row("README")).not.toBeNull());
  row("README").focus();
  await userEvent.keyboard("{ContextMenu}");
  await expect.element(view.getByRole("menu", { name: "Actions for README" })).toBeVisible();
  await userEvent.keyboard("{Escape}");

  await userEvent.keyboard("{F2}");
  const input = view.getByRole("textbox", { name: "Rename" });
  const invalid = async (value: string, reason: string) => {
    await input.fill(value);
    await userEvent.keyboard("{Enter}");
    await expect.element(view.getByRole("alert")).toHaveTextContent(reason);
  };
  await invalid("", "A name is required.");
  await invalid("one/two", "The name contains forbidden characters.");
  await invalid("src", "That name already exists.");
  await input.fill("renamed.txt");
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() => expect(row("renamed.txt")).not.toBeNull());
  expect(row("README")).toBeNull();
  row("renamed.txt").focus();
  await userEvent.keyboard("{F2}{Escape}");
  await expect.element(input).not.toBeInTheDocument();
  await view.getByRole("button", { name: "Project folder actions" }).click();
  await view.getByRole("menuitem", { name: "New file", exact: true }).click();
  await view.getByRole("button", { name: "Filter files", exact: true }).click();
  await view.getByRole("textbox", { name: /^Filter files in / }).click();
  await expect.element(view.getByRole("textbox", { name: "New file" })).not.toBeInTheDocument();
});

it.each([
  ["Copy", "README", "README (2)", "README (3)"],
  ["Move", "report.tar.gz", "report.tar (2).gz", "report.tar (3).gz"],
  ["Copy", ".env", ".env (2)", ".env (3)"],
] as const)(
  "confirms the displayed %s destination for %s after every collision",
  async (operation, raw, first, second) => {
    const f = await fixture();
    if (raw !== "README") await f.files.create("p", raw, "file");
    await f.files.create("p", "src/" + raw, "file");
    await f.files.create("p", "src/" + first.replace("(2)", "(1)"), "file");
    const mutate = vi.spyOn(f.client, "mutate");
    const view = await render(<Inspector {...f} project={project} visible />);
    await vi.waitFor(() => expect(row("src")).not.toBeNull());
    await userEvent.click(row("src"));
    await view.getByRole("button", { name: "Project folder actions" }).click();
    await view.getByRole("menuitem", { name: "Show hidden files" }).click();
    await vi.waitFor(() => expect(row("src/" + raw)).not.toBeNull());
    await userEvent.click(row(raw).querySelector("button")!);
    await view.getByRole("menuitem", { name: operation, exact: true }).click();
    const paste = async () => {
      await view.getByRole("button", { name: "Actions for src", exact: true }).click();
      await view
        .getByRole("menuitem", { name: operation === "Move" ? "Move here" : "Paste", exact: true })
        .click();
      await view.getByRole("button", { name: "Keep both" }).click();
    };
    await paste();
    await expect.element(view.getByText("To /work/src/" + first, { exact: true })).toBeVisible();
    await view.getByRole("button", { name: "Cancel", exact: true }).click();
    expect(mutate).not.toHaveBeenCalled();
    await paste();
    await f.files.create("p", "src/" + first, "file");
    const displayed = () =>
      view
        .getByRole("region", { name: "Confirm file transfer" })
        .element()
        .querySelectorAll("p")[1]!
        .textContent.replace("To /work/", "");
    const tried = displayed();
    await view.getByRole("button", { name: "Confirm", exact: true }).click();
    await expect.element(view.getByText("To /work/src/" + second, { exact: true })).toBeVisible();
    const kind = operation === "Move" ? "rename" : "copy";
    expect(mutate.mock.calls.map((call) => call[2])).toEqual([
      { kind, from: raw, to: tried, replace: false },
    ]);
    const confirmed = displayed();
    await view.getByRole("button", { name: "Confirm", exact: true }).click();
    await vi.waitFor(() => expect(row("src/" + second)).not.toBeNull());
    expect(mutate.mock.calls[1]?.[2]).toEqual({ kind, from: raw, to: confirmed, replace: false });
  },
);

it("reconciles folders after a host failure and displays its reason", async () => {
  const f = await fixture();
  const view = await render(<Inspector {...f} project={project} visible />);
  await vi.waitFor(() => expect(row("README")).not.toBeNull());
  vi.spyOn(f.client, "mutate").mockImplementationOnce(async () => {
    await f.files.create("p", "external", "file");
    throw new SessionCommandError({ code: "not_allowed", message: "Host denied permission." });
  });
  row("README").focus();
  await userEvent.keyboard("{F2}");
  await view.getByRole("textbox", { name: "Rename" }).fill("renamed");
  await userEvent.keyboard("{Enter}");
  await expect.element(view.getByRole("alert")).toHaveTextContent("Host denied permission.");
  await vi.waitFor(() => expect(row("external")).not.toBeNull());
  expect(row("README")).not.toBeNull();
  expect(row("renamed")).toBeNull();
});

it("rejects external or cross-tree drag tokens before opening a confirmation", async () => {
  const f = await fixture();
  const view = await render(<Inspector {...f} project={project} visible />);
  await vi.waitFor(() => expect(row("README")).not.toBeNull());
  const transfer = new DataTransfer();
  transfer.setData("application/x-tauminus-inspector", "foreign");
  row("src").dispatchEvent(
    new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer: transfer }),
  );
  expect(view.getByRole("region", { name: "Confirm file transfer" }).query()).toBeNull();
  const local = new DataTransfer();
  row("README").dispatchEvent(
    new DragEvent("dragstart", { bubbles: true, cancelable: true, dataTransfer: local }),
  );
  local.items.add(new File(["outside"], "other.txt"));
  row("src").dispatchEvent(
    new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer: local }),
  );
  expect(view.getByRole("region", { name: "Confirm file transfer" }).query()).toBeNull();
});

const entry = (tree: string, path: string) =>
  document.querySelector<HTMLElement>(`#${tree}-tree [data-file-path="${path}"]`)!;

it("accepts a real drag in its source tree and refuses it on another host", async () => {
  const a = await fixture();
  const b = await fixture();
  const mutateA = vi.spyOn(a.client, "mutate");
  const mutateB = vi.spyOn(b.client, "mutate");
  const view = await render(
    <>
      <div id="source-tree">
        <Inspector {...a} project={project} visible />
      </div>
      <div id="other-tree">
        <Inspector {...b} project={{ ...project, host: "another-host" }} visible />
      </div>
    </>,
  );
  await vi.waitFor(() => expect(entry("other", "src")).not.toBeNull());
  const transfer = new DataTransfer();
  const send = (target: HTMLElement, type: string) =>
    target.dispatchEvent(
      new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: transfer }),
    );
  send(entry("source", "README"), "dragstart");
  expect(transfer.types).toContain("application/x-tauminus-inspector");
  send(entry("other", "src"), "drop");
  expect(view.getByRole("region", { name: "Confirm file transfer" }).query()).toBeNull();
  send(entry("source", "src"), "drop");
  await expect.element(view.getByRole("region", { name: "Confirm file transfer" })).toBeVisible();
  expect(mutateA).not.toHaveBeenCalled();
  expect(mutateB).not.toHaveBeenCalled();
});

it.each(["copy", "rename"] as const)(
  "keeps delayed %s errors with the operation after filtering",
  async (kind) => {
    const f = await fixture();
    const view = await render(<Inspector {...f} project={project} visible />);
    await vi.waitFor(() => expect(row("README")).not.toBeNull());
    let reject!: (error: Error) => void;
    const mutate = vi.spyOn(f.client, "mutate").mockImplementationOnce(
      () =>
        new Promise((_, fail) => {
          reject = fail;
        }),
    );
    if (kind === "copy") {
      await view.getByRole("button", { name: "Actions for README" }).click();
      await view.getByRole("menuitem", { name: "Copy", exact: true }).click();
      await view.getByRole("button", { name: "Actions for src" }).click();
      await view.getByRole("menuitem", { name: "Paste", exact: true }).click();
      await view.getByRole("button", { name: "Confirm", exact: true }).click();
    } else {
      row("README").focus();
      await userEvent.keyboard("{F2}");
      await view.getByRole("textbox", { name: "Rename" }).fill("target");
      await userEvent.keyboard("{Enter}");
    }
    await vi.waitFor(() => expect(mutate).toHaveBeenCalledTimes(1));
    await view.getByRole("button", { name: "Project folder actions" }).click();
    await expect
      .element(view.getByRole("menuitem", { name: /New folder/ }))
      .toHaveAttribute("aria-disabled", "true");
    await userEvent.keyboard("{Escape}");
    await view.getByRole("button", { name: "Filter files", exact: true }).click();
    await view.getByRole("textbox", { name: /^Filter files in / }).fill("only-unrelated-paths");
    reject(new Error("Host refused operation."));
    await expect.element(view.getByRole("alert")).toHaveTextContent("Host refused operation.");
    expect(document.querySelector('[aria-label="New folder"]')).toBeNull();
    const owner = view
      .getByRole("alert")
      .element()
      .closest('form, section[aria-label="Confirm file transfer"]');
    expect(owner?.textContent).toContain("/work/README");
    await view.rerender(<Inspector {...f} project={{ ...project, id: "other" }} visible />);
    await expect.element(view.getByRole("alert")).not.toBeInTheDocument();
  },
);

it("drops a numbered destination when the project host changes before confirmation", async () => {
  const f = await fixture();
  await f.files.create("p", "src/README", "file");
  const mutate = vi.spyOn(f.client, "mutate");
  const view = await render(<Inspector {...f} project={project} visible />);
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src/README")).not.toBeNull());
  await userEvent.click(row("README").querySelector("button")!);
  await view.getByRole("menuitem", { name: "Copy", exact: true }).click();
  await view.getByRole("button", { name: "Actions for src", exact: true }).click();
  await view.getByRole("menuitem", { name: "Paste", exact: true }).click();
  await view.getByRole("button", { name: "Keep both" }).click();
  await expect.element(view.getByText("To /work/src/README (1)", { exact: true })).toBeVisible();
  await view.rerender(
    <Inspector {...f} project={{ ...project, host: "different-host" }} visible />,
  );
  await expect
    .element(view.getByRole("button", { name: "Confirm", exact: true }))
    .not.toBeInTheDocument();
  expect(mutate).not.toHaveBeenCalled();
});

it("previews a PDF inline without showing its source and opens it in the editor", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const path = "manual.pdf";
  const source = "%PDF-1.4\n%%EOF";
  await f.files.write(project.id, path, source);
  f.shell.settings.take(await fakeSettings().set("files.preview", "preview"));
  const view = await render(<Inspector {...f} project={project} visible editor={editor} />);
  await view.getByRole("treeitem", { name: /manual\.pdf/ }).click();

  const preview = view.getByRole("region", { name: "Preview manual.pdf" });
  await expect
    .element(preview.getByText("PDF file. Open it in the editor to preview."))
    .toBeVisible();
  await expect.element(preview.getByRole("textbox")).toHaveValue("");
  await preview.getByRole("button", { name: "Open in editor" }).click();
  await vi.waitFor(() =>
    expect(editor.getSnapshot().docs.get(project.id)).toMatchObject({
      path,
      body: { kind: "pdf", bytes: new TextEncoder().encode(source) },
    }),
  );
  await expect.element(preview).not.toBeInTheDocument();
});

it("stops finding in the terminal an open file covers, and offers no find there", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  vi.spyOn(f.shell.projects, "getSnapshot").mockReturnValue({
    status: "ready",
    projects: [project],
  });
  f.shell.workspace.newTab({ host: null, project: project.id, kind: "terminal" });
  const view = await render(
    <div style={{ width: 1500, height: 800 }}>
      <Root shell={f.shell} inspector={f.store} editor={editor} />
    </div>,
  );
  const controller = await vi.waitFor(() => {
    const active = f.shell.activeController();
    expect(active?.getStatus().kind).toBe("running");
    return active!;
  });
  const write = (text: string) =>
    new Promise<void>((done) => controller.terminal.write(text, done));
  await write("hit\r\n");
  controller.find.open("hit");
  await vi.waitFor(() => expect(controller.find.state.count).toBe(1), FIRST_REPLY);
  expect(f.shell.commands.unavailableReason("terminal.find")).toBeUndefined();
  await view.getByRole("treeitem", { name: /^README/ }).dblClick();
  await expect.element(view.getByRole("textbox", { name: "Edit README" })).toBeVisible();
  expect(controller.find.held).toBe(0);
  expect(f.shell.commands.unavailableReason("terminal.find")).toBe(
    "The open file covers the terminal",
  );
  await write("hit again\r\n");
  await new Promise((resolve) => setTimeout(resolve, 300));
  expect(controller.find.state.count).toBe(1);
  await view.unmount();
});

it("opens a file in the editor, and answers the editor's Reveal in tree and View diff", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const inspector = (visible: boolean) => (
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible={visible} editor={editor} />
    </div>
  );
  const view = await render(inspector(true));
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  row("src").focus();
  await userEvent.keyboard("{ArrowRight}");
  await vi.waitFor(() => expect(row("src/a.txt")).not.toBeNull());
  row("src/a.txt").focus();
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() => expect(editor.getSnapshot().docs.get("p")?.body.kind).toBe("text"));
  expect(editor.getSnapshot().docs.get("p")).toMatchObject({
    path: "src/a.txt",
    projectName: "Work",
    host: "This computer",
  });
  expect(f.client.read).toHaveBeenCalledWith("p", "src/a.txt", {
    host: null,
    root: "/work",
    context: "test",
  });
  expect(document.querySelector('textarea[aria-label="Read-only file contents"]')).toBeNull();

  // View diff offers only tracked changes, once Git status is read.
  const navigator = () => editor.getSnapshot().navigators.get("p");
  expect(navigator()?.changed.size).toBe(0);
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await vi.waitFor(() => expect([...(navigator()?.changed ?? [])]).toEqual(["src/a.txt"]));
  navigator()?.diff("src/a.txt");
  await vi.waitFor(() =>
    expect(f.shell.workspace.activeTab?.diff).toMatchObject({
      path: "src/a.txt",
      scope: "head",
      editorPath: "src/a.txt",
    }),
  );

  row("src").focus();
  await userEvent.keyboard("{ArrowLeft}");
  await vi.waitFor(() => expect(row("src/a.txt")).toBeNull());
  navigator()?.reveal("src/a.txt");
  await vi.waitFor(() => expect(document.activeElement).toBe(row("src/a.txt")));

  // A hidden Inspector reveals nothing: the editor says so on its button.
  await view.rerender(inspector(false));
  expect(navigator()).toBeUndefined();
  await view.unmount();
});

it("keeps the dirty editor and its selection when inspecting a conflicted POSIX path", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const local = { ...project, path: "/repo/team\\dev" };
  vi.spyOn(f.shell.projects, "getSnapshot").mockReturnValue({ status: "ready", projects: [local] });
  const status = await f.git.status("p", "manual");
  const file = "src/a.txt";
  const literal = "team\\dev/" + file;
  const sibling = "team/dev/" + file;
  f.gitStatus.mockResolvedValue({
    ...status,
    repoRoot: "/repo",
    entries: [
      { path: literal, origPath: null, exactPath: true, staged: false, state: "modified" },
      { path: sibling, origPath: null, exactPath: true, staged: false, state: "modified" },
    ],
  });
  const diff = vi.spyOn(f.git, "diff").mockImplementation(async (_project, path, scope) => ({
    path,
    origPath: null,
    content: {
      kind:
        path === literal && (scope === "tabHead" || scope === "unstaged") ? "conflicted" : "empty",
    },
  }));
  const place = { host: null, project: local.id, kind: "terminal" } as const;
  f.shell.workspace.newTab(place);
  const opener = f.shell.workspace.activeTab!.id;
  const view = await render(
    <div style={{ width: 1500, height: 800 }}>
      <Root shell={f.shell} inspector={f.store} editor={editor} />
    </div>,
  );
  editor.open({
    projectId: "p",
    projectName: local.name,
    host: "This computer",
    hostId: null,
    scope: { host: null, root: local.path, context: "test" },
    files: f.client,
    path: file,
  });
  const textbox = view.getByRole("textbox", { name: "Edit " + file });
  await expect.element(textbox).toBeVisible();
  await textbox.click();
  await userEvent.keyboard("dirty text{ArrowLeft}");
  const node = textbox.element();
  if (!(node instanceof HTMLElement)) throw new Error("Missing editor element");
  const { EditorView } = await import("@codemirror/view");
  const mounted = EditorView.findFromDOM(node)!;
  const selection = mounted.state.selection.main.head;
  const doc = editor.getSnapshot().docs.get("p");
  expect(doc?.dirty).toBe(true);
  // Open through the editor, then the Files menu, then Changes.
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await vi.waitFor(() =>
    expect(editor.getSnapshot().navigators.get("p")?.changed.has(file)).toBe(true),
  );
  editor.getSnapshot().navigators.get("p")!.diff(file);
  const conflict = view.getByText("Conflict: edit the file to remove the markers, then stage.");
  await expect.element(conflict).toBeVisible();
  expect(node.closest("[hidden]")).toBeTruthy();
  const closeDiff = () => f.shell.workspace.closeTab(f.shell.workspace.activeTab!.id);
  closeDiff();
  await expect.element(textbox).toBeVisible();
  expect(textbox.element()).toBe(node);
  expect(mounted.state.selection.main.head).toBe(selection);
  expect(mounted.state.doc.toString()).toContain("dirty text");
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row(file)).not.toBeNull());
  row(file).focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await view.getByRole("menuitem", { name: "Open diff", exact: true }).click();
  await expect.element(conflict).toBeVisible();
  await view.getByRole("button", { name: "Open file", exact: true }).click();
  await expect.element(textbox).toBeVisible();
  expect(textbox.element()).toBe(node);
  expect(EditorView.findFromDOM(node)).toBe(mounted);
  closeDiff();
  await view.getByRole("tab", { name: "Changes", exact: true }).click();
  await view.getByTitle(literal, { exact: true }).dblClick();
  await expect.element(conflict).toBeVisible();
  expect(f.shell.workspace.activeTab?.diff?.editorPath).toBe(file);
  await view.getByTitle(sibling, { exact: true }).dblClick();
  expect(f.shell.workspace.activeTab?.diff?.editorPath).toBeUndefined();
  await expect
    .element(view.getByText("No working tree changes. It matches the index."))
    .toBeVisible();
  f.shell.workspace.activateTab(opener);
  await expect.element(textbox).toBeVisible();
  expect(mounted.state.selection.main.head).toBe(selection);
  const { undo } = await import("@codemirror/commands");
  expect(undo(mounted)).toBe(true);
  expect(mounted.state.doc.toString()).not.toContain("dirty text");
  expect(editor.getSnapshot().docs.get("p")?.generation).toBe(doc?.generation);
  expect(editor.getSnapshot().asking).toBeUndefined();
  expect(
    diff.mock.calls
      .filter(([, path]) => path === literal)
      .map(([, , scope]) => scope)
      .includes("tabHead"),
  ).toBe(true);
});

it("with Open files with set to Double click, a click only selects a file", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const settings = f.shell.settings.fileSettings;
  vi.spyOn(f.shell.settings, "fileSettings", "get").mockReturnValue({
    ...settings,
    doubleClick: true,
  });
  await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible editor={editor} />
    </div>,
  );
  await vi.waitFor(() => expect(row("README")).not.toBeNull());
  await userEvent.click(row("README"));
  await expect.element(row("README")).toHaveAttribute("aria-selected", "true");
  expect(f.client.read).not.toHaveBeenCalled();
  // A folder still opens on one click.
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src/a.txt")).not.toBeNull());
  await userEvent.dblClick(row("README"));
  await vi.waitFor(() =>
    expect(f.client.read).toHaveBeenCalledWith("p", "README", expect.anything()),
  );
  expect(editor.getSnapshot().docs.get("p")?.keepTab).toBe(true);
});

it("marks the open file, locates it and colours names by Git state", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const view = await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible editor={editor} />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await view.getByRole("button", { name: "Project folder actions" }).click();
  const locate = view.getByRole("menuitem", { name: "Locate opened file" });
  await expect.element(locate).toHaveAccessibleDescription("No file is open");
  await userEvent.keyboard("{Escape}");
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect.element(view.getByLabelText("src, 3 changes inside")).toBeVisible();
  expect(row("src").querySelector(".inspector-name")?.classList.contains("vcs-modified")).toBe(
    true,
  );
  // src is closed, so Locate has to open it.
  expect(row("src/a.txt")).toBeNull();
  editor.open({
    projectId: "p",
    projectName: project.name,
    host: "This computer",
    hostId: null,
    scope: { host: null, root: project.path, context: "test" },
    files: f.client,
    path: "src/a.txt",
  });
  await view.getByRole("button", { name: "Project folder actions" }).click();
  await expect.element(locate).toBeEnabled();
  await locate.click();
  await vi.waitFor(() => expect(document.activeElement).toBe(row("src/a.txt")));
  expect(row("src/a.txt").classList.contains("is-open")).toBe(true);
  expect(row("src/a.txt").getAttribute("aria-label")).toBe("a.txt, Modified");
  expect(row("src/a.txt").querySelector(".inspector-name")?.className).toContain("vcs-modified");
  expect(row("README").classList.contains("is-open")).toBe(false);
});

it("dims what Git ignores, with the folders below it, and asks once per listing", async () => {
  const f = await fixture();
  await f.files.create("p", "src/gen", "dir");
  await f.files.create("p", "src/gen/out.js", "file");
  const ignored = vi
    .spyOn(f.git, "ignored")
    .mockImplementation(async (_p, paths) => paths.filter((path) => path === "src/gen"));
  await render(
    <div style={{ height: 600, width: 340 }}>
      <Inspector {...f} project={project} visible />
    </div>,
  );
  await vi.waitFor(() => expect(row("src")).not.toBeNull());
  await vi.waitFor(() =>
    expect(ignored).toHaveBeenCalledWith("p", expect.arrayContaining(["src", "README"])),
  );
  await userEvent.click(row("src"));
  await vi.waitFor(() => expect(row("src/gen")?.classList.contains("vcs-ignored")).toBe(true));
  expect(row("src/gen").getAttribute("aria-label")).toBe("gen, Ignored");
  expect(row("src/a.txt").classList.contains("vcs-ignored")).toBe(false);
  expect(row("src").classList.contains("vcs-ignored")).toBe(false);
  // Below an ignored folder everything is dimmed without asking Git again.
  const asked = ignored.mock.calls.length;
  await userEvent.click(row("src/gen"));
  await vi.waitFor(() => expect(row("src/gen/out.js")).not.toBeNull());
  expect(row("src/gen/out.js").classList.contains("vcs-ignored")).toBe(true);
  expect(ignored.mock.calls.length).toBe(asked);
});

it("rechecks a plain folder when the project menu requests Changes after git init", async () => {
  const f = await fixture();
  const pending = deferred<never>();
  f.gitStatus.mockReturnValueOnce(pending.promise);
  const view = await render(<Inspector {...f} project={project} visible />);
  await vi.waitFor(() => expect(f.gitStatus).toHaveBeenCalledTimes(1));
  pending.reject(new SessionCommandError({ code: "not_a_repository", message: "Plain folder" }));
  await view.rerender(<Inspector {...f} project={project} visible />);
  const changes = view.getByRole("tab", { name: "Changes" });
  expect(changes.query()).toBeNull();
  f.shell.inspectorRequests.show("p", "changes");
  await expect.element(changes).toHaveAttribute("aria-selected", "true");
});

it("keeps focus on Ports when a delayed Git probe confirms a plain folder", async () => {
  const f = await fixture();
  const pending = deferred<never>();
  f.gitStatus.mockReturnValueOnce(pending.promise);
  const view = await render(<Inspector {...f} project={project} visible />);
  view.getByRole("tab", { name: "Files" }).element().focus();
  await userEvent.keyboard("{ArrowRight}");
  const ports = view.getByRole("tab", { name: "Ports" });
  await expect.element(ports).toHaveFocus();
  pending.reject(new SessionCommandError({ code: "not_a_repository", message: "Plain folder" }));
  await expect.element(ports).toHaveAttribute("aria-selected", "true");
  await expect.element(ports).toHaveFocus();
});

it("defers a requested Changes view until verified, then refocuses Files on repository removal", async () => {
  const f = await fixture();
  const status = await f.git.status("p", "manual");
  let finish!: (value: typeof status) => void;
  const pending = {
    promise: new Promise<typeof status>((resolve) => {
      finish = resolve;
    }),
  };
  f.gitStatus.mockReturnValueOnce(pending.promise);
  f.shell.inspectorRequests.show("p", "changes");
  const view = await render(<Inspector {...f} project={project} visible />);
  await expect
    .element(view.getByRole("tab", { name: "Files" }))
    .toHaveAttribute("aria-selected", "true");
  const changes = view.getByRole("tab", { name: "Changes" });
  expect(changes.query()).toBeNull();
  finish(status);
  await expect.element(changes).toHaveAttribute("aria-selected", "true");
  f.gitStatus.mockRejectedValueOnce(
    new SessionCommandError({ code: "not_a_repository", message: "No repository" }),
  );
  const refresh = view.getByRole("button", { name: "Refresh", exact: true });
  refresh.element().focus();
  await userEvent.keyboard("{Enter}");
  await expect.element(changes).not.toBeInTheDocument();
  await expect.element(view.getByRole("tab", { name: "Files" })).toHaveFocus();
});

it("ignores a late verified repository after switching to another project", async () => {
  const f = await fixture();
  const status = await f.git.status("p", "manual");
  let finish!: (value: typeof status) => void;
  f.gitStatus
    .mockReturnValueOnce(
      new Promise((resolve) => {
        finish = resolve;
      }),
    )
    .mockRejectedValueOnce(
      new SessionCommandError({ code: "not_a_repository", message: "Plain folder" }),
    );
  f.shell.inspectorRequests.show("p", "changes");
  const view = await render(<Inspector {...f} project={project} visible />);
  await vi.waitFor(() => expect(f.gitStatus).toHaveBeenCalledTimes(2));
  await view.rerender(
    <Inspector {...f} project={{ ...project, id: "other", path: "/other" }} visible />,
  );
  await vi.waitFor(() => expect(f.gitStatus).toHaveBeenCalledTimes(3));
  await act(async () => finish(status));
  expect(view.getByRole("tab", { name: "Changes" }).query()).toBeNull();
  await expect
    .element(view.getByRole("tab", { name: "Files" }))
    .toHaveAttribute("aria-selected", "true");
});

it("keeps commit edits when switching Inspector tabs or hiding the sidebar", async () => {
  const f = await fixture();
  f.shell.inspectorRequests.show("p", "changes");
  const panel = (visible: boolean) => <Inspector {...f} project={project} visible={visible} />;
  const view = await render(panel(true));
  const message = view.getByRole("textbox", { name: /Commit message/u });
  await message.fill("Do not lose this");
  await view.getByRole("tab", { name: "Files", exact: true }).click();
  await expect.element(message).not.toBeInTheDocument();
  await view.getByRole("tab", { name: "Changes", exact: true }).click();
  await expect.element(message).toHaveValue("Do not lose this");
  await view.getByRole("tab", { name: "Ports", exact: true }).click();
  await expect.element(message).not.toBeInTheDocument();
  await view.getByRole("tab", { name: "Changes", exact: true }).click();
  await expect.element(message).toHaveValue("Do not lose this");
  await view.rerender(panel(false));
  await expect.element(message).not.toBeInTheDocument();
  await view.rerender(panel(true));
  await expect.element(message).toHaveValue("Do not lose this");
});

it("answers a sign-in question from a folder outside the project after that folder goes", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  let ask: ((question: PromptKind) => Promise<AnswerSpec>) | undefined;
  vi.spyOn(f.shell.projects, "connect").mockImplementation((_host, prompt) => {
    ask = prompt;
    return new Promise(() => {});
  });
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  const { list } = outsideFolders(f, elsewhere);
  list.mockRejectedValueOnce(
    new SessionCommandError({
      code: "connect_failed",
      message: "File listing needs a connection.",
    }),
  );
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/tmp/out"));
  await expect.poll(rootName).toBe("out");
  await view.getByRole("button", { name: "Reconnect" }).click();
  await vi.waitFor(() => expect(ask).toBeDefined());
  // The shell moves back into the project before the question arrives.
  await view.rerender(shown("/work"));
  await expect.poll(rootName).toBe("Work");
  let answered: Promise<AnswerSpec> | undefined;
  act(() => {
    answered = ask?.({ kind: "password", endpoint: "me@saved" });
  });
  const dialog = page.getByRole("dialog");
  await expect.element(dialog).toBeVisible();
  expect(dialog.element().closest("[hidden]")).toBeNull();
  // An open question survives the next change of folder too.
  await view.rerender(shown("/tmp/other"));
  await expect.poll(rootName).toBe("other");
  await expect.element(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(answered).resolves.toEqual({ kind: "cancel" });
  await expect.element(dialog).not.toBeInTheDocument();
});

it("answers a sign-in question from the project's tree after a project switch", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  const other: ProjectView = { ...project, id: "q", path: "/other", name: "Other" };
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({
      code: "connect_failed",
      message: "File listing needs a connection.",
    }),
  );
  let ask: ((question: PromptKind) => Promise<AnswerSpec>) | undefined;
  vi.spyOn(f.shell.projects, "connect").mockImplementation((_host, prompt) => {
    ask = prompt;
    return new Promise(() => {});
  });
  const shown = (p: ProjectView) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={p} visible />
    </div>
  );
  const view = await render(shown(remote));
  await view.getByRole("button", { name: "Reconnect" }).click();
  await vi.waitFor(() => expect(ask).toBeDefined());
  // A question already open stays open through the switch.
  let first: Promise<AnswerSpec> | undefined;
  act(() => {
    first = ask?.({ kind: "password", endpoint: "me@saved" });
  });
  const dialog = page.getByRole("dialog");
  await expect.element(dialog).toBeVisible();
  await view.rerender(shown(other));
  await expect.poll(rootName).toBe("Other");
  await expect.element(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(first).resolves.toEqual({ kind: "cancel" });
  // And one that arrives after it is shown.
  let answered: Promise<AnswerSpec> | undefined;
  act(() => {
    answered = ask?.({ kind: "password", endpoint: "me@saved" });
  });
  await expect.element(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(answered).resolves.toEqual({ kind: "cancel" });
});

it("answers cancel for a sign-in question once the Inspector itself is gone", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  vi.mocked(f.client.list).mockRejectedValue(
    new SessionCommandError({
      code: "connect_failed",
      message: "File listing needs a connection.",
    }),
  );
  let ask: ((question: PromptKind) => Promise<AnswerSpec>) | undefined;
  vi.spyOn(f.shell.projects, "connect").mockImplementation((_host, prompt) => {
    ask = prompt;
    return new Promise(() => {});
  });
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible />
    </div>,
  );
  await view.getByRole("button", { name: "Reconnect" }).click();
  await vi.waitFor(() => expect(ask).toBeDefined());
  let open: Promise<AnswerSpec> | undefined;
  act(() => {
    open = ask?.({ kind: "password", endpoint: "me@saved" });
  });
  await expect.element(page.getByRole("dialog")).toBeVisible();
  await view.unmount();
  await expect(open).resolves.toEqual({ kind: "cancel" });
  // A question that arrives after the Inspector went is answered too.
  await expect(ask?.({ kind: "password", endpoint: "me@saved" })).resolves.toEqual({
    kind: "cancel",
  });
});

it("keeps each project's Project root choice for a folder outside it through a project switch", async () => {
  const f = await fixture();
  const other: ProjectView = { ...project, id: "q", path: "/other", name: "Other" };
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  await elsewhere.create("q", "notes.md", "file");
  outsideFolders(f, elsewhere);
  const shown = (p: ProjectView, followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={p} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown(project, "/tmp/out"));
  await expect.poll(rootName).toBe("out");
  await view.getByRole("button", { name: "Project root" }).click();
  await expect.poll(rootName).toBe("Work");
  // Another project with a shell in the same folder still follows it.
  await view.rerender(shown(other, "/tmp/out"));
  await expect.poll(rootName).toBe("out");
  await view.rerender(shown(other));
  await expect.poll(rootName).toBe("Other");
  await view.rerender(shown(project, "/tmp/out"));
  await expect.poll(rootName).toBe("Work");
  await new Promise((done) => setTimeout(done, 50));
  expect(rootName()).toBe("Work");
  // The next cd in A follows again.
  await view.rerender(shown(project, "/tmp/next"));
  await expect.poll(rootName).toBe("next");
});

it("keeps the project shown, not the folder left, while the next folder outside is looked up", async () => {
  const f = await fixture();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  const late = lateResolve();
  f.client.resolveFolder = late.resolveFolder;
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/tmp/x"));
  await late.answer("/tmp/x");
  await expect.poll(rootName).toBe("x");
  await view.getByRole("button", { name: "Project root" }).click();
  await expect.poll(rootName).toBe("Work");
  await view.rerender(shown("/tmp/y"));
  await vi.waitFor(() => expect(late.waiting.has("/tmp/y")).toBe(true));
  await new Promise((done) => setTimeout(done, 50));
  expect(rootName()).toBe("Work");
  await late.answer("/tmp/y");
  await expect.poll(rootName).toBe("y");
});

it("looks up each new folder outside the project once on a connected host", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  const links = hostLinks({ replay: true });
  Object.assign(f.shell, { hostLinks: links.client });
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  const resolveFolder = vi.fn<NonNullable<InspectorClient["resolveFolder"]>>(
    async (_p, scope) => scope.root,
  );
  f.client.resolveFolder = resolveFolder;
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/tmp/a"));
  await expect.poll(rootName).toBe("a");
  links.send({ kind: "connected" });
  await view.rerender(shown("/tmp/b"));
  await expect.poll(rootName).toBe("b");
  await view.rerender(shown("/tmp/c"));
  await expect.poll(rootName).toBe("c");
  await new Promise((done) => setTimeout(done, 50));
  const asked = (root: string) =>
    resolveFolder.mock.calls.filter(([, scope]) => scope.root === root).length;
  expect([asked("/tmp/b"), asked("/tmp/c")]).toEqual([1, 1]);
});

it("asks where a shell folder leads again on each cd, after its link was moved", async () => {
  const f = await fixture();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  let target = "/work/src";
  f.client.resolveFolder = vi.fn<NonNullable<InspectorClient["resolveFolder"]>>(async (_p, scope) =>
    scope.root === "/home/me/link" ? target : scope.root,
  );
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/home/me/link"));
  await expect.poll(rootName).toBe("src");
  await view.rerender(shown("/tmp/other"));
  await expect.poll(rootName).toBe("other");
  // The link now leads outside the project.
  target = "/srv/elsewhere";
  await view.rerender(shown("/home/me/link"));
  await expect.poll(rootName).toBe("link");
  await expect.poll(() => row("notes.md")).toBeTruthy();
});

it("leaves Reveal in tree off while the Inspector is hidden behind a folder outside the project", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  const shown = (visible: boolean) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector
        {...f}
        project={project}
        visible={visible}
        followFolder="/tmp/out"
        editor={editor}
      />
    </div>
  );
  const view = await render(shown(true));
  await expect.poll(rootName).toBe("out");
  await vi.waitFor(() => expect(editor.getSnapshot().navigators.get("p")).toBeDefined());
  await view.rerender(shown(false));
  await vi.waitFor(() => expect(editor.getSnapshot().navigators.get("p")).toBeUndefined());
});

it("closes the sign-in dialog when the question is withdrawn, and cancels a newer question while one is open", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({
      code: "connect_failed",
      message: "File listing needs a connection.",
    }),
  );
  let ask: ((question: PromptKind, withdrawn?: AbortSignal) => Promise<AnswerSpec>) | undefined;
  vi.spyOn(f.shell.projects, "connect").mockImplementation((_host, prompt) => {
    ask = prompt;
    return new Promise(() => {});
  });
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible />
    </div>,
  );
  await view.getByRole("button", { name: "Reconnect" }).click();
  await vi.waitFor(() => expect(ask).toBeDefined());
  const dialog = page.getByRole("dialog");
  // Withdrawn by the backend: the dialog goes.
  const withdrawn = new AbortController();
  let taken: Promise<AnswerSpec> | undefined;
  act(() => {
    taken = ask?.({ kind: "password", endpoint: "me@saved" }, withdrawn.signal);
  });
  await expect.element(dialog).toBeVisible();
  act(() => withdrawn.abort());
  await expect.element(dialog).not.toBeInTheDocument();
  await expect(taken).resolves.toEqual({ kind: "cancel" });
  // A newer question is answered with `cancel`; the open one stays and
  // takes the dialog's answer.
  let first: Promise<AnswerSpec> | undefined;
  let second: Promise<AnswerSpec> | undefined;
  act(() => {
    first = ask?.({ kind: "password", endpoint: "me@saved" });
  });
  await expect.element(dialog).toBeVisible();
  act(() => {
    second = ask?.({ kind: "password", endpoint: "me@saved" });
  });
  await expect(second).resolves.toEqual({ kind: "cancel" });
  await expect.element(dialog).toBeVisible();
  await userEvent.keyboard("first secret");
  await dialog.getByRole("button", { name: "Continue" }).click();
  await expect(first).resolves.toEqual({ kind: "secret", value: "first secret" });
  await expect.element(dialog).not.toBeInTheDocument();
});

type Ask = (question: PromptKind, withdrawn?: AbortSignal) => Promise<AnswerSpec>;
/** A saved host's Reconnect is pressed; `ask` raises the backend's questions. */
async function signIn(wrap = (inspector: ReactNode) => inspector) {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  vi.mocked(f.client.list).mockRejectedValueOnce(
    new SessionCommandError({
      code: "connect_failed",
      message: "File listing needs a connection.",
    }),
  );
  let asked: Ask | undefined;
  vi.spyOn(f.shell.projects, "connect").mockImplementation((_host, prompt) => {
    asked = prompt;
    return new Promise(() => {});
  });
  const shown = (inspector: ReactNode) => (
    <div style={{ height: 500, width: 340 }}>{wrap(inspector)}</div>
  );
  const inspector = <Inspector {...f} project={remote} visible />;
  const view = await render(shown(inspector));
  await view.getByRole("button", { name: "Reconnect" }).click();
  await vi.waitFor(() => expect(asked).toBeDefined());
  const ask = (question: PromptKind, withdrawn?: AbortSignal) => {
    let answer!: Promise<AnswerSpec>;
    act(() => {
      answer = asked!(question, withdrawn);
    });
    return answer;
  };
  return { view, ask, rerender: (outer: typeof wrap) => view.rerender(shown(outer(inspector))) };
}
const challenge = (endpoint: string, text = "Code:"): PromptKind => ({
  kind: "keyboardInteractive",
  endpoint,
  name: "",
  instructions: "",
  fields: [{ text, echo: true }],
});
const hostKey = (host: string, fingerprint: string): PromptKind => ({
  kind: "unknownHostKey",
  host,
  port: 22,
  algorithm: "ssh-ed25519",
  fingerprint,
  certificateExpected: false,
});

it("keeps what was typed for one host when another host's question arrives", async () => {
  const { ask } = await signIn();
  const dialog = page.getByRole("dialog");
  const first = ask(challenge("me@a.example"));
  await expect.element(dialog.getByRole("textbox", { name: "Code:" })).toBeVisible();
  await dialog.getByRole("textbox", { name: "Code:" }).fill("code for a");
  const second = ask(challenge("me@b.example"));
  await expect(second).resolves.toEqual({ kind: "cancel" });
  await expect.element(dialog.getByText("Asked by the server me@a.example")).toBeVisible();
  await expect.element(dialog.getByRole("textbox", { name: "Code:" })).toHaveValue("code for a");
  await dialog.getByRole("button", { name: "Continue" }).click();
  await expect(first).resolves.toEqual({ kind: "responses", values: ["code for a"] });
});

it("trusts only the host key on screen when another host key question arrives", async () => {
  const { ask } = await signIn();
  const dialog = page.getByRole("dialog");
  const first = ask(hostKey("a.example", "SHA256:first"));
  await expect.element(dialog.getByText("SHA256:first")).toBeVisible();
  const trust = dialog.getByRole("button", { name: "Trust and remember" });
  const trustButton = trust.element();
  if (trustButton instanceof HTMLElement) trustButton.focus();
  const second = ask(hostKey("b.example", "SHA256:second"));
  await expect(second).resolves.toEqual({ kind: "cancel" });
  await expect.element(trust).toHaveFocus();
  await userEvent.keyboard("{Enter}");
  await expect(first).resolves.toEqual({ kind: "trustHostKey", remember: true });
  expect(dialog.getByText("SHA256:second").elements()).toHaveLength(0);
});

it("starts a question that follows a withdrawn one with empty fields", async () => {
  const { ask } = await signIn();
  const dialog = page.getByRole("dialog");
  const withdrawn = new AbortController();
  const first = ask(challenge("me@a.example"), withdrawn.signal);
  await dialog.getByRole("textbox", { name: "Code:" }).fill("typed for a");
  let second!: Promise<AnswerSpec>;
  act(() => {
    withdrawn.abort();
    second = ask(challenge("me@a.example"));
  });
  await expect(first).resolves.toEqual({ kind: "cancel" });
  await expect.element(dialog.getByRole("textbox", { name: "Code:" })).toHaveValue("");
  await dialog.getByRole("textbox", { name: "Code:" }).fill("fresh");
  await dialog.getByRole("button", { name: "Continue" }).click();
  await expect(second).resolves.toEqual({ kind: "responses", values: ["fresh"] });
});

it("shows a second factor that follows a password in the same connect", async () => {
  const { ask } = await signIn();
  const dialog = page.getByRole("dialog");
  const password = ask({ kind: "password", endpoint: "me@saved" });
  await expect.element(dialog).toBeVisible();
  await userEvent.keyboard("secret");
  await dialog.getByRole("button", { name: "Continue" }).click();
  await expect(password).resolves.toEqual({ kind: "secret", value: "secret" });
  // The backend asks the next one after the first answer.
  const factor = ask(challenge("me@saved", "Verification code:"));
  await dialog.getByRole("textbox", { name: "Verification code:" }).fill("123456");
  await dialog.getByRole("button", { name: "Continue" }).click();
  await expect(factor).resolves.toEqual({ kind: "responses", values: ["123456"] });
});

it.each(["unmount", "hidden"] as const)(
  "answers cancel for the open question when the Inspector goes (%s)",
  async (gone) => {
    const { view, ask, rerender } = await signIn((inspector) => (
      <Activity mode="visible">{inspector}</Activity>
    ));
    const first = ask({ kind: "password", endpoint: "me@saved" });
    await expect.element(page.getByRole("dialog")).toBeVisible();
    await expect(ask({ kind: "password", endpoint: "me@saved" })).resolves.toEqual({
      kind: "cancel",
    });
    await (gone === "unmount"
      ? view.unmount()
      : rerender((inspector) => <Activity mode="hidden">{inspector}</Activity>));
    await expect(first).resolves.toEqual({ kind: "cancel" });
  },
);

it("asks where a shell folder leads once more when the host is back after a failed lookup", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  const links = hostLinks({ replay: true });
  Object.assign(f.shell, { hostLinks: links.client });
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  // Where the link leads; `undefined` while the host cannot be asked.
  let leads: string | undefined = "/work/src";
  f.client.resolveFolder = vi.fn<NonNullable<InspectorClient["resolveFolder"]>>(
    async (_p, scope) => {
      if (scope.root !== "/home/me/link") return scope.root;
      if (leads === undefined) throw new Error("not connected");
      return leads;
    },
  );
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/home/me/link"));
  await expect.poll(rootName).toBe("src");
  await view.rerender(shown("/tmp/other"));
  await expect.poll(rootName).toBe("other");
  // The link moved and the host dropped. The old answer does not settle the
  // folder, nor does the failed lookup: the folder left holds until the host
  // answers.
  leads = undefined;
  const names = sampleRootNames();
  await view.rerender(shown("/home/me/link"));
  await vi.waitFor(() =>
    expect(
      vi.mocked(f.client.resolveFolder!).mock.calls.filter(([, s]) => s.root === "/home/me/link"),
    ).toHaveLength(2),
  );
  await new Promise((done) => setTimeout(done, 150));
  expect(rootName()).toBe("other");
  expect(names.stop()).not.toContain("src");
  leads = "/srv/elsewhere";
  links.send({ kind: "connected" });
  await expect.poll(rootName).toBe("link");
  await expect.poll(() => row("notes.md")).toBeTruthy();
});

/** Records each name the tree root shows until `stop`. */
function sampleRootNames() {
  const names = new Set<string>();
  const take = () => {
    const name = rootName();
    if (name) names.add(name);
  };
  const observer = new MutationObserver(take);
  observer.observe(document.body, { subtree: true, childList: true, characterData: true });
  return {
    stop: () => {
      take();
      observer.disconnect();
      return [...names];
    },
  };
}

it("holds the folder left, not the old place, while a moved link is looked up", async () => {
  const f = await fixture();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  const late = lateResolve();
  f.client.resolveFolder = late.resolveFolder;
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  // `/home/me/link` leads to `/work/src`, inside the project.
  const view = await render(shown("/home/me/link"));
  await late.answer("/home/me/link", "/work/src");
  await expect.poll(rootName).toBe("src");
  await view.rerender(shown("/tmp/other"));
  await late.answer("/tmp/other");
  await expect.poll(rootName).toBe("other");
  // The link was moved; back in it, the writable tree never shows the old place.
  const names = sampleRootNames();
  await view.rerender(shown("/home/me/link"));
  await vi.waitFor(() => expect(late.waiting.has("/home/me/link")).toBe(true));
  await new Promise((done) => setTimeout(done, 150));
  expect(rootName()).toBe("other");
  expect(names.stop()).not.toContain("src");
  await late.answer("/home/me/link", "/srv/elsewhere");
  await expect.poll(rootName).toBe("link");
  await expect.poll(() => row("notes.md")).toBeTruthy();
});

it("says a folder outside the project is read-only while its host is down", async () => {
  const f = await fixture();
  const remote = { ...project, host: "saved" };
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  const { list } = outsideFolders(f, elsewhere);
  list.mockRejectedValue(
    new SessionCommandError({
      code: "connect_failed",
      message: "File listing needs a connection.",
    }),
  );
  f.client.resolveFolder = vi.fn<NonNullable<InspectorClient["resolveFolder"]>>(
    async (_p, scope) => scope.root,
  );
  const view = await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={remote} visible followFolder="/tmp/out" />
    </div>,
  );
  await expect.poll(rootName).toBe("out");
  await expect.element(view.getByRole("button", { name: "Reconnect" })).toBeVisible();
  await expect
    .element(
      view.getByRole("status").filter({ hasText: "outside the project, so it is read-only" }),
    )
    .toBeVisible();
});

it("opens View diff on the first click from behind a folder outside the project", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  // Git answers only when the test says so: the project's pane has not
  // checked it yet when View diff is pressed.
  const gate = deferred<void>();
  const status = f.gitStatus.getMockImplementation()!;
  f.gitStatus.mockImplementation(async (...args) => {
    await gate.promise;
    return status(...args);
  });
  await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder="/tmp/out" editor={editor} />
    </div>,
  );
  await expect.poll(rootName).toBe("out");
  await vi.waitFor(() => expect(editor.getSnapshot().navigators.get("p")).toBeDefined());
  const toast = vi.spyOn(f.shell, "toast");
  editor.getSnapshot().navigators.get("p")?.diff("src/a.txt");
  await expect.poll(rootName).toBe("Work");
  gate.resolve();
  await vi.waitFor(() =>
    expect(f.shell.workspace.activeTab?.diff).toMatchObject({
      path: "src/a.txt",
      editorPath: "src/a.txt",
    }),
  );
  expect(toast).not.toHaveBeenCalled();
});

it("drops a View diff still waiting for Git once the project's pane is hidden again", async () => {
  const f = await fixture();
  const editor = new EditorStore();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  const gate = deferred<void>();
  const status = f.gitStatus.getMockImplementation()!;
  f.gitStatus.mockImplementation(async (...args) => {
    await gate.promise;
    return status(...args);
  });
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} editor={editor} />
    </div>
  );
  const view = await render(shown("/tmp/out"));
  await expect.poll(rootName).toBe("out");
  await vi.waitFor(() => expect(editor.getSnapshot().navigators.get("p")).toBeDefined());
  editor.getSnapshot().navigators.get("p")?.diff("src/a.txt");
  await expect.poll(rootName).toBe("Work");
  // The shell moves to another folder outside before Git answers.
  await view.rerender(shown("/tmp/next"));
  await expect.poll(rootName).toBe("next");
  gate.resolve();
  await view.getByRole("button", { name: "Project root" }).click();
  await expect.poll(rootName).toBe("Work");
  await expect.element(view.getByRole("tab", { name: "Changes", exact: true })).toBeEnabled();
  await new Promise((done) => setTimeout(done, 100));
  expect(f.shell.workspace.activeTab?.diff).toBeUndefined();
});

it("focuses the project's selected tab after Project root when its pane shows Changes", async () => {
  const f = await fixture();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown("/work"));
  const changes = view.getByRole("tab", { name: "Changes", exact: true });
  await expect.element(changes).toBeEnabled();
  await changes.click();
  await expect.element(changes).toHaveAttribute("aria-selected", "true");
  await view.rerender(shown("/tmp/out"));
  await expect.poll(rootName).toBe("out");
  await view.getByRole("button", { name: "Project root" }).click();
  await expect
    .poll(() => document.activeElement?.getAttribute("data-inspector-tab"))
    .toBe("changes");
  expect(document.activeElement?.closest(".inspector-shelf")).not.toBeNull();
});

/** Rows of the pane on screen, not the project's pane kept behind it. */
const shownRow = (path: string) =>
  document.querySelector<HTMLElement>(
    `.inspector-shelf:not([hidden]) [data-file-path="${CSS.escape(path)}"]`,
  );

it("does not mark a file outside the project as in a project file's diff tab", async () => {
  const f = await fixture();
  await f.files.create("p", "notes.md", "file");
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  outsideFolders(f, elsewhere);
  f.shell.workspace.openDiff(project, "notes.md", "head", "notes.md");
  const shown = (followFolder?: string) => (
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder={followFolder} />
    </div>
  );
  const view = await render(shown());
  await expect.poll(() => shownRow("notes.md")?.classList.contains("is-tabbed")).toBe(true);
  await view.rerender(shown("/tmp/out"));
  await expect.poll(rootName).toBe("out");
  await expect.poll(() => shownRow("notes.md")).toBeTruthy();
  expect(shownRow("notes.md")?.classList.contains("is-tabbed")).toBe(false);
});

it("says a link to the folder outside the project opens that folder, not the project root", async () => {
  const f = await fixture();
  const elsewhere = new FakeProjectFilesClient();
  await elsewhere.create("p", "notes.md", "file");
  f.client.folder = () =>
    readOnlyFolder(f.client, {
      list: async (p, path) => {
        const listing = await elsewhere.list(p, path);
        if (path) return listing;
        const link = Object.assign(listed("to-top", "file"), { kind: "link" as const });
        return { ...listing, entries: [...listing.entries, link] };
      },
      read: (p, path) => elsewhere.read(p, path),
      readRange: (p, path, offset, length) => elsewhere.readRange(p, path, offset, length),
      linkTarget: async () => ({ path: "", directory: true }),
    });
  const toast = vi.spyOn(f.shell, "toast");
  await render(
    <div style={{ height: 500, width: 340 }}>
      <Inspector {...f} project={project} visible followFolder="/tmp/out" />
    </div>,
  );
  await expect.poll(() => shownRow("to-top")).toBeTruthy();
  await userEvent.click(shownRow("to-top")!);
  await vi.waitFor(() =>
    expect(toast).toHaveBeenCalledWith("Link opens the folder this tree shows."),
  );
  expect(toast).not.toHaveBeenCalledWith("Link opens the project root.");
});
