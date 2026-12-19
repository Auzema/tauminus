// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import "./inspector.css";
import { expect, it, vi } from "vitest";
import { render, type RenderOptions } from "vitest-browser-react";
import { cdp, page, userEvent } from "vitest/browser";
import { SessionCommandError } from "@/ipc/sessions.ts";
import type { GitCommitView } from "@/ipc/git.ts";
import { FakeGitClient } from "@/ipc/fake-git.ts";
import { FakeProjectFilesClient } from "@/ipc/fake-project-files.ts";
import { notifyGitRefresh } from "@/ipc/git-refresh.ts";
import { TooltipLayer } from "@/design/Tooltip.tsx";
import { ChangesPanel } from "./ChangesPanel.tsx";
const stable = () => {};
async function setup(
  git = new FakeGitClient(),
  options?: RenderOptions,
  openPath?: string,
  projectRoot = "/demo",
  checkoutContext = "host:one",
) {
  const toast = vi.fn<(text: string) => void>();
  const open = vi.fn<(path: string, scope: string, editorPath?: string) => void>();
  const view = await render(
    <ChangesPanel
      project="p"
      checkoutContext={checkoutContext}
      projectRoot={projectRoot}
      git={git}
      onUnavailable={stable}
      toast={toast}
      open={open}
      openPath={openPath}
    />,
    options,
  );
  return { git, view, toast, open };
}
/** A fake whose conflict is resolved and whose index is empty. */
async function resolved() {
  const git = new FakeGitClient();
  await git.stage("p", ["conflict.txt"]);
  await git.unstage("p", ["conflict.txt", "new name.txt"]);
  return git;
}
const escape = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&");
const item = (name: string) =>
  page.getByRole("treeitem", { name: new RegExp(`^${escape(name)},`, "u") });
const box = (name: string) =>
  page.getByRole("checkbox", { name: `Include ${name} in the commit`, exact: true });

it("restores commit choices and PR edits only for the same checkout after remount", async () => {
  const git = await resolved();
  const current = await git.status("p", "manual");
  const status = vi.spyOn(git, "status");
  vi.spyOn(git, "pullRequestText").mockResolvedValue("Generated");
  const { view } = await setup(git);
  const message = page.getByRole("textbox", { name: /Commit message/u });
  const description = page.getByRole("textbox", { name: "Pull request description" });
  await message.fill("Only this checkout");
  await box("README.md").click();
  await view.getByRole("button", { name: "Draft pull request" }).click();
  await view.getByRole("textbox", { name: "Base branch" }).fill("base");
  await view.getByRole("button", { name: "Generate from committed changes" }).click();
  await description.fill("Edited PR");
  await view.unmount();
  const other = await setup(git, undefined, undefined, "/demo", "host:two");
  await expect.element(message).toHaveValue("");
  await expect.element(box("README.md")).toBeChecked();
  await expect.element(description).not.toBeInTheDocument();
  await other.view.unmount();
  status.mockResolvedValueOnce({ ...current, repoRoot: "/different" });
  const changed = await setup(git);
  await expect.element(message).toHaveValue("");
  await expect.element(description).not.toBeInTheDocument();
  await changed.view.unmount();
  status.mockRejectedValueOnce(new Error("Offline"));
  const back = await setup(git);
  await back.view.getByRole("button", { name: "Retry Git status" }).click();
  await expect.element(message).toHaveValue("Only this checkout");
  await expect.element(box("README.md")).not.toBeChecked();
  await expect.element(description).toHaveValue("Edited PR");
});

it("explains a missing upstream on keyboard focus when Commit is available", async () => {
  const git = await resolved();
  const status = await git.status("p", "manual");
  vi.spyOn(git, "status").mockResolvedValue({
    ...status,
    branch: { ...status.branch, upstream: null },
  });
  await render(<TooltipLayer />);
  const { view } = await setup(git);
  await view.getByRole("textbox").fill("Ready");
  const commit = view.getByRole("button", { name: "Commit", exact: true });
  const push = view.getByRole("button", { name: /Commit and Push/u });
  await expect.element(commit).toBeEnabled();
  commit.element().focus();
  await userEvent.keyboard("{Tab}");
  await expect.element(push).toHaveFocus();
  await expect.element(push).toHaveAccessibleDescription(/has no upstream branch/u);
  const tip = page.getByRole("tooltip");
  await expect.element(tip).toBeVisible();
  expect(tip.element().textContent).toContain("has no upstream branch");
  expect(push.element().hasAttribute("title")).toBe(false);
});

it("never retries an uncertain write on stale status or another checkout", async () => {
  const git = await resolved();
  const current = await git.status("p", "manual");
  const status = vi.spyOn(git, "status");
  const commit = vi.spyOn(git, "commit").mockRejectedValue(new Error("Lost reply"));
  const { view } = await setup(git);
  await view.getByRole("textbox").fill("Reviewed");
  status.mockResolvedValueOnce({ ...current, stale: true });
  await view.getByRole("button", { name: "Commit", exact: true }).click();
  const retry = page.getByRole("button", { name: "Retry Commit", exact: true });
  await expect.element(retry).toBeDisabled();
  view.getByRole("textbox").element().focus();
  await userEvent.keyboard("{Control>}{Enter}{/Control}");
  expect(commit).toHaveBeenCalledTimes(1);
  await view.unmount();
  const other = await setup(git, undefined, undefined, "/demo", "host:two");
  await expect.element(other.view.getByRole("textbox")).toHaveValue("");
  await expect.element(retry).not.toBeInTheDocument();
  await other.view.unmount();
  status.mockResolvedValueOnce({ ...current, repoRoot: "/different" });
  const changed = await setup(git);
  await expect.element(changed.view.getByRole("textbox")).toHaveValue("");
  await expect.element(retry).not.toBeInTheDocument();
  await changed.view.unmount();
  await setup(git);
  await expect.element(retry).toBeEnabled();
  await expect.element(box("README.md")).toBeChecked();
  item("README.md").element().focus();
  await userEvent.keyboard(" ");
  await expect.element(box("README.md")).toBeChecked();
  await expect.element(box("README.md")).toBeDisabled();
  expect(commit).toHaveBeenCalledTimes(1);
});

it("lists Merge Conflicts, Changes and Unversioned Files with names coloured by state", async () => {
  const { view, open } = await setup(undefined, undefined, "README.md");
  await expect.element(item("Merge Conflicts")).toBeVisible();
  expect(
    [...document.querySelectorAll('.change-row[aria-level="1"]')].map(
      (e) => e.querySelector(".change-group-name")?.textContent,
    ),
  ).toEqual(["Merge Conflicts", "Changes", "Unversioned Files"]);
  // A conflict cannot go into a commit from here, and says why.
  await expect.element(box("conflict.txt")).toBeDisabled();
  await expect
    .element(box("conflict.txt"))
    .toHaveAttribute("title", "Resolve the conflict markers, then stage");
  // The state is in the colour and in the row's name, never colour alone.
  await expect.element(item("README.md")).toHaveAccessibleName("README.md, Modified");
  expect(
    document
      .querySelector('[data-state="modified"] .change-name')
      ?.classList.contains("vcs-modified"),
  ).toBe(true);
  await expect.element(item("new name.txt")).toHaveAccessibleName(/Renamed from old name.txt/u);
  // The file open in the editor is marked.
  expect(item("README.md").element().classList.contains("is-open")).toBe(true);
  // Unversioned Files starts closed; the keyboard opens it.
  expect(item("new notes.txt").elements()).toHaveLength(0);
  item("Unversioned Files").element().focus();
  await userEvent.keyboard("{ArrowRight}");
  await expect.element(item("new notes.txt")).toBeVisible();
  await expect.element(item("Unversioned Files")).toHaveAttribute("aria-expanded", "true");
  // A double click shows the file's diff.
  await item("README.md").dblClick();
  expect(open).toHaveBeenCalledWith("README.md", "unstaged", "README.md");
  expect(view.container.textContent).not.toMatch(/discard|revert/iu);
});

it("includes files with tri-state boxes and stages only what the boxes show on commit", async () => {
  const git = await resolved();
  const stage = vi.spyOn(git, "stage");
  const unstage = vi.spyOn(git, "unstage");
  const select = vi.spyOn(git, "selectCommitTree");
  const { view, toast } = await setup(git);
  // With an empty index every tracked change starts included; unversioned files do not.
  await expect.element(box("README.md")).toBeChecked();
  await expect.element(box("Changes")).toBeChecked();
  await expect.element(box("Unversioned Files")).not.toBeChecked();
  await expect.element(view.getByText(/^\d+ files included$/u)).toBeVisible();
  await box("Changes").click();
  await expect.element(view.getByText("No files included")).toBeVisible();
  const message = view.getByRole("textbox");
  await message.fill("Ready");
  await expect
    .element(view.getByText("Select at least one file to commit", { exact: true }))
    .toBeVisible();
  await expect.element(view.getByRole("button", { name: "Commit", exact: true })).toBeDisabled();
  await box("README.md").click();
  expect(box("Changes").element()).toHaveProperty("indeterminate", true);
  await expect.element(view.getByText("1 file included")).toBeVisible();
  await message.fill("");
  await expect.element(view.getByText("Write a commit message", { exact: true })).toBeVisible();
  await message.fill("First line\nDetails");
  // Nothing touched Git's index yet.
  expect(stage).not.toHaveBeenCalled();
  expect(unstage).not.toHaveBeenCalled();
  expect(select).not.toHaveBeenCalled();
  await userEvent.keyboard("{Control>}{Enter}{/Control}");
  await vi.waitFor(() =>
    expect(toast).toHaveBeenCalledWith("Committed 1 file to main: First line"),
  );
  expect(select).toHaveBeenLastCalledWith(
    "p",
    ["README.md"],
    [],
    expect.any(String),
    expect.objectContaining({ name: "main" }),
    expect.objectContaining({ before: expect.any(String), after: expect.any(String) }),
  );
  expect(stage).not.toHaveBeenCalled();
  expect(unstage).not.toHaveBeenCalled();
  await expect.element(item("README.md")).not.toBeInTheDocument();
});

it("mirrors a staged index, a partly staged file showing as mixed", async () => {
  const git = new FakeGitClient();
  const status = await git.status("p", "manual");
  const base = { origPath: null, exactPath: true, state: "modified" as const };
  status.entries = [
    { ...base, path: "both.txt", staged: true },
    { ...base, path: "both.txt", staged: false },
    { ...base, path: "staged.txt", staged: true },
    { ...base, path: "other", staged: false },
  ];
  vi.spyOn(git, "status").mockResolvedValue(status);
  const { view } = await setup(git);
  await expect.element(box("staged.txt")).toBeChecked();
  await expect.element(box("other")).not.toBeChecked();
  expect(box("both.txt").element()).toHaveProperty("indeterminate", true);
  expect(box("Changes").element()).toHaveProperty("indeterminate", true);
  await expect.element(view.getByText("2 files included")).toBeVisible();
});

/** The fake with its conflict resolved; the index holds the staged rename. */
async function renameStaged() {
  const git = new FakeGitClient();
  await git.stage("p", ["conflict.txt"]);
  await git.unstage("p", ["conflict.txt"]);
  return git;
}
const messageField = () => page.getByRole("textbox", { name: /^Commit message for /u });
const draftButton = () => page.getByRole("button", { name: "Draft commit message" });

it("drafts the message from the included files and commits only on Commit", async () => {
  const git = await renameStaged();
  const commit = vi.spyOn(git, "commit");
  await setup(git);
  // The index holds the rename, so the boxes mirror it.
  await expect.element(box("new name.txt")).toBeChecked();
  await expect.element(box("README.md")).not.toBeChecked();
  await draftButton().click();
  await expect
    .element(messageField())
    .toHaveValue(
      "Rename old name.txt to new name.txt\n\n- Rename old name.txt to new name.txt (+1, -0)",
    );
  expect(commit).not.toHaveBeenCalled();
  await messageField().fill("Keep the rename history");
  await expect.element(draftButton()).toBeDisabled();
  await page.getByRole("button", { name: "Commit", exact: true }).click();
  await vi.waitFor(() => expect(commit).toHaveBeenCalledOnce());
  expect(commit.mock.calls[0]?.[1]).toBe("Keep the rename history");
});

it("drafts from the boxes the person changed", async () => {
  const git = await renameStaged();
  await setup(git);
  await box("README.md").click();
  await expect.element(box("README.md")).toBeChecked();
  await draftButton().click();
  await expect
    .element(messageField())
    .toHaveValue(
      "Update 2 files\n\n- Update README.md (+1, -0)\n- Rename old name.txt to new name.txt (+1, -0)",
    );
});

it("drafts from the index Git reports when Draft is pressed", async () => {
  const git = await renameStaged();
  await setup(git);
  await expect.element(draftButton()).toBeEnabled();
  await git.unstage("p", ["new name.txt"]);
  await git.stage("p", ["new notes.txt"]);
  await draftButton().click();
  await expect
    .element(messageField())
    .toHaveValue("Add new notes.txt\n\n- Add new notes.txt (+1, -0)");
});

it.each(["Preserve this wording", ""])(
  "keeps what is typed while the status is read: %j",
  async (text) => {
    const git = await renameStaged();
    await setup(git);
    await expect.element(draftButton()).toBeEnabled();
    const next = await git.status("p", "manual", true);
    let finish!: (value: typeof next) => void;
    const status = vi.spyOn(git, "status").mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    await draftButton().click();
    await messageField().fill("Editing");
    await messageField().fill(text);
    finish(next);
    await expect.element(page.getByRole("button", { name: "Refresh" })).toBeEnabled();
    expect(status).toHaveBeenCalledExactlyOnceWith("p", "manual", true);
    await expect.element(messageField()).toHaveValue(text);
  },
);

it("lets the message Amend fills in win over a draft still reading the status", async () => {
  const git = await renameStaged();
  const status = await git.status("p", "manual", true);
  // Without an upstream the last commit can be amended.
  const unpushed = { ...status, branch: { ...status.branch, upstream: null } };
  const read = vi.spyOn(git, "status").mockResolvedValue(unpushed);
  await setup(git);
  await expect.element(draftButton()).toBeEnabled();
  let finish!: (value: typeof unpushed) => void;
  read.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  );
  await draftButton().click();
  await page.getByRole("checkbox", { name: "Amend" }).click();
  await expect.element(messageField()).toHaveValue("Initial commit");
  finish(unpushed);
  await expect.element(page.getByRole("button", { name: "Refresh" })).toBeEnabled();
  await expect.element(messageField()).toHaveValue("Initial commit");
});

it("drafts only the files the proposed commit tree changes", async () => {
  // a.txt and b.txt are staged; a.txt's working copy is back at HEAD.
  const git = new FakeGitClient();
  const status = await git.status("p", "manual", true);
  const base = { origPath: null, exactPath: true, state: "modified" as const };
  status.entries = [
    { ...base, path: "a.txt", staged: true },
    { ...base, path: "a.txt", staged: false },
    { ...base, path: "b.txt", staged: true },
  ];
  vi.spyOn(git, "status").mockResolvedValue(status);
  const trees = { before: "index", after: "proposed" };
  const select = vi.spyOn(git, "selectCommitTree").mockResolvedValue(trees);
  // The backend's list: staging a.txt's working copy leaves it as in HEAD.
  const changes = vi
    .spyOn(git, "commitTreeChanges")
    .mockResolvedValue([{ ...base, path: "b.txt", staged: true }]);
  await setup(git);
  await box("a.txt").click();
  await expect.element(box("a.txt")).toBeChecked();
  await draftButton().click();
  await expect.element(messageField()).toHaveValue("Update b.txt\n\n- Update b.txt");
  expect(select).toHaveBeenCalledExactlyOnceWith(
    "p",
    ["a.txt"],
    [],
    status.reviewId,
    expect.objectContaining({ name: "main" }),
    null,
  );
  expect(changes).toHaveBeenCalledExactlyOnceWith("p", "proposed", status.branch.oid);
});

it("says why when the proposed commit tree changes nothing", async () => {
  // a.txt alone: staged, then its working copy restored to HEAD.
  const git = new FakeGitClient();
  const status = await git.status("p", "manual", true);
  const base = { origPath: null, exactPath: true, state: "modified" as const };
  status.entries = [
    { ...base, path: "a.txt", staged: true },
    { ...base, path: "a.txt", staged: false },
  ];
  vi.spyOn(git, "status").mockResolvedValue(status);
  vi.spyOn(git, "selectCommitTree").mockResolvedValue({ before: "index", after: "head" });
  vi.spyOn(git, "commitTreeChanges").mockResolvedValue([]);
  await setup(git);
  await box("a.txt").click();
  await expect.element(box("a.txt")).toBeChecked();
  await draftButton().click();
  await expect
    .element(page.getByRole("alert"))
    .toHaveTextContent("The included files match the last commit. There is nothing to draft.");
  await expect.element(messageField()).toHaveValue("");
});

it("asks for a refresh when the branch moved after the preview", async () => {
  const git = await renameStaged();
  await setup(git);
  await expect.element(draftButton()).toBeEnabled();
  vi.spyOn(git, "commitTreeChanges").mockRejectedValueOnce(
    new SessionCommandError({
      code: "unavailable",
      message: "The branch moved. Refresh and draft again.",
    }),
  );
  await draftButton().click();
  await expect
    .element(page.getByRole("alert"))
    .toHaveTextContent("The branch moved. Refresh and draft again.");
  await expect.element(messageField()).toHaveValue("");
});

it("drops a draft whose tree arrives after the message was edited", async () => {
  const git = await renameStaged();
  await setup(git);
  await expect.element(draftButton()).toBeEnabled();
  let finish!: (value: Awaited<ReturnType<typeof git.commitTreeChanges>>) => void;
  vi.spyOn(git, "commitTreeChanges").mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  );
  await draftButton().click();
  await vi.waitFor(() => expect(finish).toBeDefined());
  await messageField().fill("Typed");
  finish([]);
  await expect.element(page.getByRole("button", { name: "Refresh" })).toBeEnabled();
  await expect.element(messageField()).toHaveValue("Typed");
  expect(page.getByRole("alert").elements()).toHaveLength(0);
});

it("refuses to draft from a fresh status with new conflicts", async () => {
  const git = new FakeGitClient();
  const conflicted = await git.status("p", "manual", true);
  await git.stage("p", ["conflict.txt"]);
  await setup(git);
  await expect.element(draftButton()).toBeEnabled();
  vi.spyOn(git, "status").mockResolvedValueOnce(conflicted);
  await draftButton().click();
  await expect
    .element(page.getByRole("alert"))
    .toHaveTextContent(
      "A complete set of included files without conflicts is required to draft a commit message.",
    );
  await expect.element(messageField()).toHaveValue("");
  await expect.element(draftButton()).toBeDisabled();
});

it("prepares an editable pull request description from a base on a clean checkout", async () => {
  const git = new FakeGitClient();
  const status = await git.status("p", "manual");
  const refreshStatus = vi.spyOn(git, "status").mockResolvedValue({ ...status, entries: [] });
  const read = vi
    .spyOn(git, "pullRequestText")
    .mockRejectedValueOnce(new Error("Base branch not found in this checkout"))
    .mockResolvedValueOnce("## Summary\n\nOnly committed changes.");
  const commit = vi.spyOn(git, "commit");
  const { view } = await setup(git);
  await expect.element(view.getByText("Working tree clean")).toBeVisible();
  await view.getByRole("button", { name: "Draft pull request" }).click();
  const base = view.getByRole("textbox", { name: "Base branch" });
  await base.fill("missing");
  const generate = view.getByRole("button", { name: "Generate from committed changes" });
  await generate.click();
  await expect
    .element(view.getByRole("alert"))
    .toHaveTextContent("Base branch not found in this checkout");
  await base.fill("refs/remotes/origin/main");
  await generate.click();
  const draft = view.getByRole("textbox", { name: "Pull request description" });
  await expect.element(draft).toHaveValue("## Summary\n\nOnly committed changes.");
  await draft.fill("Edited description");
  refreshStatus.mockRejectedValueOnce(new Error("Disconnected"));
  await view.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect.element(draft).toHaveValue("Edited description");
  await expect.element(draft).toBeDisabled();
  await view.getByRole("button", { name: "Retry Git status" }).click();
  await expect.element(draft).toBeEnabled();
  await expect.element(draft).toHaveValue("Edited description");
  await view.getByRole("button", { name: "Draft pull request" }).click();
  await view.getByRole("button", { name: "Draft pull request" }).click();
  await expect.element(draft).toHaveValue("Edited description");
  expect(read.mock.calls).toEqual([
    ["p", "missing"],
    ["p", "refs/remotes/origin/main"],
  ]);
  expect(commit).not.toHaveBeenCalled();
});

it("refreshes for a successful project file save and project command end", async () => {
  const { git } = await setup();
  await expect.element(item("Merge Conflicts")).toBeVisible();
  const status = vi.spyOn(git, "status");
  const files = new FakeProjectFilesClient();
  await files.write("p", "hello", "saved");
  await vi.waitFor(() => expect(status).toHaveBeenCalledWith("p", "editorSaved", true));
  notifyGitRefresh("other", "commandEnded");
  notifyGitRefresh("p", "commandEnded");
  await vi.waitFor(() => expect(status).toHaveBeenCalledWith("p", "commandEnded", true));
  expect(status).toHaveBeenCalledTimes(2);
});

async function largeList() {
  const git = new FakeGitClient();
  const status = await git.status("p", "manual");
  status.entries = Array.from({ length: 500 }, (_, i) => ({
    path: "file-" + String(i).padStart(3, "0"),
    state: "modified",
    staged: false,
    exactPath: true,
    origPath: null,
  }));
  const readStatus = vi.spyOn(git, "status").mockResolvedValue(status);
  return { git, status, readStatus };
}

it("keeps keyboard focus when collapsing and reopening a windowed group", async () => {
  const { git } = await largeList();
  await setup(git);
  const group = item("Changes");
  await expect.element(group).toBeVisible();
  group.element().focus();
  await userEvent.keyboard("{ArrowLeft}");
  await expect.element(group).toHaveAttribute("aria-expanded", "false");
  expect(group.element().matches(":focus")).toBe(true);
  await userEvent.keyboard("{Enter}");
  await expect.element(group).toHaveAttribute("aria-expanded", "true");
  expect(group.element().matches(":focus")).toBe(true);
});

it("follows the focused file across chunks on refresh without stealing focus", async () => {
  const { git, status, readStatus } = await largeList();
  await setup(git);
  const file = item("file-022");
  await expect.element(file).toBeVisible();
  file.element().focus();
  readStatus.mockResolvedValue({
    ...status,
    entries: [{ ...status.entries[0]!, path: "a" }, ...status.entries],
  });
  notifyGitRefresh("p", "editorSaved");
  await expect.element(item("a")).toBeVisible();
  expect(file.element().matches(":focus")).toBe(true);
  const message = page.getByRole("textbox", { name: /Commit message/u });
  message.element().focus();
  readStatus.mockResolvedValue(status);
  notifyGitRefresh("p", "editorSaved");
  await expect.element(item("a")).not.toBeInTheDocument();
  expect(message.element().matches(":focus")).toBe(true);
});

it("keeps a tab stop before first focus and preserves focus while scrolling a large list", async () => {
  const { git } = await largeList();
  const { view, open } = await setup(git, {
    wrapper: ({ children }) => (
      <div className="inspector-panel" style={{ height: 260 }}>
        {children}
      </div>
    ),
  });
  // The list scrolls; the tools above it and the commit box below stay put.
  const panel = view
    .getByRole("region", { name: "Git changes" })
    .element()
    .querySelector<HTMLElement>(".changes-list")!;
  const first = view.getByTitle("file-000", { exact: true });
  const middle = view.getByTitle("file-250", { exact: true });
  const last = view.getByTitle("file-499", { exact: true });
  await expect.element(first).toBeVisible();
  expect(panel.scrollHeight).toBeGreaterThan(panel.clientHeight);
  expect(last.elements()).toHaveLength(0);
  const rect = panel.getBoundingClientRect();
  await cdp().send("Input.dispatchMouseEvent", {
    type: "mouseWheel",
    x: rect.x + rect.width / 2,
    y: rect.y + rect.height / 2,
    deltaX: 0,
    deltaY: panel.scrollHeight,
  });
  await expect.element(last).toBeVisible();
  expect(panel.querySelectorAll('[role="treeitem"][tabindex="0"]')).toHaveLength(1);
  await expect.element(item("Changes")).toHaveAttribute("tabindex", "0");
  panel.scrollTop = 0;
  await vi.waitFor(() => expect(last.elements()).toHaveLength(0));
  first.element().focus();
  panel.scrollTop = panel.scrollHeight;
  await expect.element(last).toBeVisible();
  expect(document.activeElement).toBe(first.element());
  await vi.waitFor(() => expect(middle.elements()).toHaveLength(0));
  expect(panel.querySelectorAll(".change-row").length).toBeLessThan(500);
  await last.click();
  await userEvent.keyboard("{Enter}");
  expect(open).toHaveBeenCalledWith("file-499", "unstaged", "file-499");
});

it("opens a deleted file the project folder replaced without an editor path", async () => {
  // The tracked file `web` was deleted and a folder `web` now stands in its
  // place, opened as the project. The deletion is the project folder itself,
  // which is no file in its tree: an empty editor path would fail every save.
  const git = new FakeGitClient();
  const status = await git.status("p", "manual");
  status.entries = [
    { path: "web", state: "deleted", staged: true, exactPath: true, origPath: null },
  ];
  vi.spyOn(git, "status").mockResolvedValue(status);
  const { open } = await setup(git, undefined, undefined, "/demo/web");
  await expect.element(item("web")).toBeVisible();
  await item("web").dblClick();
  expect(open).toHaveBeenCalledWith("web", "staged", undefined);
});

it("says the tree is clean and offers a push when commits are ahead", async () => {
  const git = new FakeGitClient();
  const status = await git.status("p", "manual");
  vi.spyOn(git, "status").mockResolvedValue({
    ...status,
    entries: [],
    branch: { ...status.branch, ahead: 2 },
  });
  const { view } = await setup(git);
  await expect.element(view.getByText("Working tree clean")).toBeVisible();
  await expect.element(view.getByRole("button", { name: "Push 2 commits…" })).toBeVisible();
  await expect
    .element(view.getByLabelText("2 commits ahead of origin/main"))
    .toHaveTextContent("↑2");
});

it("retains commit feedback after closing the panel using the host receipt", async () => {
  const git = await resolved();
  let finish!: (value: Awaited<ReturnType<typeof git.commit>>) => void;
  const commit = vi.spyOn(git, "commit").mockImplementation(
    () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  );
  const { view, toast } = await setup(git);
  await view.getByRole("textbox").fill("receipt");
  await view.getByRole("button", { name: "Commit", exact: true }).click();
  await vi.waitFor(() => expect(commit).toHaveBeenCalledOnce());
  await view.unmount();
  finish({ oid: "abcd", summary: "receipt", branch: "published", fileCount: 9 });
  await vi.waitFor(() =>
    expect(toast).toHaveBeenCalledWith("Committed 9 files to published: receipt"),
  );
});

it("rolls the selected file back to HEAD after a confirm that keeps Cancel first", async () => {
  const { view, toast } = await setup();
  const toolbar = view.getByRole("toolbar", { name: "Changes actions" });
  const rollBack = toolbar.getByRole("button", { name: "Roll back…" });
  const showDiff = toolbar.getByRole("button", { name: "Show diff" });
  await expect
    .element(rollBack)
    .toHaveAccessibleDescription("Select a file or a list to roll back");
  await expect.element(showDiff).toBeDisabled();
  // A renamed file has no simple HEAD version to return to.
  await item("new name.txt").click();
  await expect.element(rollBack).toHaveAccessibleDescription(/renamed file/u);
  await item("Merge Conflicts").click();
  await expect.element(rollBack).toHaveAccessibleDescription(/Resolve the conflict/u);
  await item("README.md").click();
  await expect.element(showDiff).toBeEnabled();
  await rollBack.click();
  const dialog = page.getByRole("dialog", { name: "Roll back 1 file?" });
  await expect.element(dialog.getByText(/^Local changes in these files are lost\./u)).toBeVisible();
  await expect.element(dialog.getByRole("listitem")).toHaveTextContent("README.md");
  await expect.element(dialog.getByRole("button", { name: "Cancel" })).toHaveFocus();
  await dialog.getByRole("button", { name: "Roll back", exact: true }).click();
  await expect.poll(() => toast.mock.calls.flat()).toContain("Rolled back 1 file to HEAD");
  await expect.element(item("README.md")).not.toBeInTheDocument();
});

it("folds and opens every list with one button and groups files by directory", async () => {
  const git = new FakeGitClient();
  const status = await git.status("p", "manual");
  const base = { origPath: null, exactPath: true, staged: false };
  status.entries = [
    { ...base, path: "src/a.ts", state: "modified" },
    { ...base, path: "top.md", state: "modified" },
  ];
  vi.spyOn(git, "status").mockResolvedValue(status);
  const { view } = await setup(git);
  const toolbar = view.getByRole("toolbar", { name: "Changes actions" });
  await expect.element(item("a.ts")).toHaveAccessibleName("a.ts, Modified, in src");
  await toolbar.getByRole("button", { name: "Group by directory" }).click();
  await expect
    .element(toolbar.getByRole("button", { name: "Group by directory" }))
    .toHaveAttribute("aria-pressed", "true");
  await expect.element(item("src")).toHaveAttribute("aria-level", "2");
  await expect.element(item("a.ts")).toHaveAttribute("aria-level", "3");
  await toolbar.getByRole("button", { name: "Collapse all" }).click();
  await expect.element(item("a.ts")).not.toBeInTheDocument();
  await toolbar.getByRole("button", { name: "Expand all" }).click();
  await expect.element(item("a.ts")).toBeVisible();
});

it("amends an unpushed commit, then commits and pushes after a review", async () => {
  const git = await resolved();
  const { view, toast } = await setup(git);
  const amend = view.getByRole("checkbox", { name: "Amend" });
  await expect.element(amend).toBeDisabled();
  // HEAD is already on origin/main: amending it would need a force push.
  await expect.element(amend).toHaveAccessibleDescription(/already pushed/u);

  const message = view.getByRole("textbox");
  await box("Changes").click();
  await box("README.md").click();
  await message.fill("first");
  await view.getByRole("button", { name: "Commit", exact: true }).click();
  await expect.poll(() => toast.mock.calls.flat()).toContain("Committed 1 file to main: first");
  await expect.element(view.getByLabelText("1 commit ahead of origin/main")).toBeVisible();

  // The commit is not pushed yet, so it can be amended, with only a new message.
  await expect.element(amend).toBeEnabled();
  await box("Changes").click();
  await amend.click();
  // It starts from the last commit's message; unticking takes that back.
  await expect.element(message).toHaveValue("first");
  await amend.click();
  await expect.element(message).toHaveValue("");
  await amend.click();
  await expect.element(message).toHaveValue("first");
  await message.fill("first, better");
  await view.getByRole("button", { name: "Commit", exact: true }).click();
  await expect
    .poll(() => toast.mock.calls.flat())
    .toContain("Amended the last commit on main: first, better");
  expect((await git.status("p", "manual")).branch.ahead).toBe(1);

  await box("image.png").click();
  await message.fill("second");
  await view.getByRole("button", { name: "Commit and Push…" }).click();
  const review = page.getByRole("dialog", { name: "Commit and push to origin/main?" });
  await expect.element(review.getByText(/Nothing is forced/u)).toBeVisible();
  await review.getByRole("button", { name: "Commit and Push" }).click();
  await expect.poll(() => toast.mock.calls.flat()).toContain("Pushed 2 commits to origin/main");
  await expect
    .element(amend)
    .toHaveAccessibleDescription(/already pushed; amending it needs a force push/u);
});

/** A two-file repository that keeps the index bytes separate from HEAD and the working tree. */
async function twoFileRepository() {
  const git = new FakeGitClient();
  const initial = await git.status("p", "manual");
  const branch = { ...initial.branch, ahead: 1 };
  const a = { path: "a.txt", head: "original a", index: "original a", worktree: "selected a" };
  const b = { path: "b.txt", head: "original b", index: "original b", worktree: "external b" };
  const files = [a, b];
  const publications: GitCommitView[] = [];
  let lastRequest: string | undefined;
  const indexTree = () => JSON.stringify(files.map((file) => file.index));
  const changedIndex = new SessionCommandError({
    code: "unavailable",
    message: "The Git index or selected contents changed. Refresh Changes and review again.",
  });
  git.status = async () => ({
    ...initial,
    branch: { ...branch },
    reviewId: JSON.stringify(files),
    entries: files.flatMap(({ path, head, index, worktree }) => {
      const entry = { path, origPath: null, exactPath: true, state: "modified" as const };
      return [
        ...(index !== head ? [{ ...entry, staged: true }] : []),
        ...(worktree !== index ? [{ ...entry, staged: false }] : []),
      ];
    }),
  });
  const stage = (paths: readonly string[]) => {
    for (const file of files) if (paths.includes(file.path)) file.index = file.worktree;
  };
  git.stage = async (_project, paths) => stage(paths);
  git.unstage = async (_project, paths) => {
    for (const file of files) if (paths.includes(file.path)) file.index = file.head;
  };
  git.selectCommitTree = async (project, add, remove, statusId, review, expected) => {
    if (statusId !== JSON.stringify(files)) throw changedIndex;
    const trees = {
      before: indexTree(),
      after: JSON.stringify(
        files.map((file) => {
          if (add.includes(file.path)) return file.worktree;
          if (remove.includes(file.path)) return file.head;
          return file.index;
        }),
      ),
    };
    if (expected) {
      if (expected.before !== trees.before || expected.after !== trees.after) throw changedIndex;
      await git.unstage(project, remove, review);
      stage(add);
    }
    return trees;
  };
  git.commit = async (project, message, amend, review, expectedTree) => {
    const request = JSON.stringify([project, message, amend, review, expectedTree]);
    const receipt = publications.at(-1);
    if (expectedTree !== undefined && receipt && request === lastRequest) return receipt;
    if (expectedTree !== undefined && expectedTree !== indexTree()) throw changedIndex;
    const fileCount = files.filter((file) => file.head !== file.index).length;
    for (const file of files) file.head = file.index;
    branch.oid = (publications.length + 1).toString(16).padStart(40, "0");
    if (!amend) branch.ahead++;
    const result = { branch: branch.name, oid: branch.oid, summary: message, fileCount };
    publications.push(result);
    lastRequest = request;
    return result;
  };
  return { git, a, b, otherClient: { stage }, publications };
}

it.each(["Commit", "Amend"])(
  "%s refuses a file staged by another client after applying the selection and succeeds on a fresh action",
  async (action) => {
    const { git, a, b, otherClient } = await twoFileRepository();
    const original = (await git.status("p", "manual")).branch;
    const { view, toast } = await setup(git);
    const button = view.getByRole("button", { name: "Commit", exact: true });
    await expect.element(box("a.txt")).toBeChecked();
    await expect.element(box("b.txt")).toBeChecked();
    await box("b.txt").click();
    await expect.element(box("b.txt")).not.toBeChecked();
    if (action === "Amend") await view.getByRole("checkbox", { name: "Amend" }).click();
    await view.getByRole("textbox").fill("Keep only a");
    const commit = git.commit.bind(git);
    let indexBeforeRace: string[] = [];
    const attempt = vi.spyOn(git, "commit").mockImplementationOnce((...args) => {
      indexBeforeRace = [a.index, b.index];
      otherClient.stage(["b.txt"]);
      b.worktree = "later unstaged b";
      return commit(...args);
    });
    await button.click();
    await expect
      .poll(() => attempt.mock.settledResults[0]?.type)
      .toMatch(/^(fulfilled|rejected)$/u);
    expect(indexBeforeRace).toEqual(["selected a", "original b"]);
    expect(attempt.mock.calls[0]?.[2]).toBe(action === "Amend");
    const refused = await git.status("p", "manual");
    expect({ oid: refused.branch.oid, committedB: b.head }).toEqual({
      oid: original.oid,
      committedB: "original b",
    });
    expect(b.index).toBe("external b");
    expect(refused.entries.filter((file) => file.staged).map((file) => file.path)).toEqual([
      "a.txt",
      "b.txt",
    ]);
    await expect.element(view.getByText(/index or selected contents changed/u)).toBeVisible();
    await expect
      .element(view.getByRole("button", { name: `Retry ${action}`, exact: true }))
      .not.toBeInTheDocument();

    await expect.element(box("a.txt")).toBeChecked();
    await expect.element(box("b.txt")).not.toBeChecked();
    await button.click();
    const receipt =
      action === "Amend" ? "Amended the last commit on main" : "Committed 1 file to main";
    await vi.waitFor(() => expect(toast).toHaveBeenCalledWith(receipt + ": Keep only a"));
    expect(attempt).toHaveBeenCalledTimes(2);
    const fresh = await git.status("p", "manual");
    expect(fresh.branch.oid).not.toBe(original.oid);
    expect(fresh.branch.ahead).toBe(action === "Amend" ? original.ahead : original.ahead + 1);
    expect([a.head, b.head, b.worktree]).toEqual(["selected a", "original b", "later unstaged b"]);
  },
);

it.each(["Commit", "Amend"])(
  "%s recovers the original receipt after two lost replies without publishing the other hunk",
  async (action) => {
    const { git, a, b, publications } = await twoFileRepository();
    const context = "\n1\n2\n3\n4\n5\n6\n7\n8\n";
    a.head = "old first" + context + "old last\n";
    const firstHunk = (a.index = "new first" + context + "old last\n");
    const bothHunks = (a.worktree = "new first" + context + "new last\n");
    b.worktree = b.head;
    const reviewed = await git.status("p", "manual");
    const tree = JSON.stringify([firstHunk, b.head]);
    const amend = action === "Amend";
    const message = "Record the first hunk";
    const request = ["p", message, amend, reviewed.branch, tree];
    const select = vi.spyOn(git, "selectCommitTree");
    const stage = vi.spyOn(git, "stage");
    const unstage = vi.spyOn(git, "unstage");
    const push = vi.spyOn(git, "push");
    const hostCommit = git.commit.bind(git);
    const commit = vi
      .spyOn(git, "commit")
      .mockImplementationOnce(async (...args) => {
        await hostCommit(...args);
        throw new Error("Commit reply lost");
      })
      .mockImplementationOnce(async (...args) => {
        await hostCommit(...args);
        throw new SessionCommandError({
          code: "unconfirmed",
          message: "Receipt still unconfirmed",
        });
      });
    const { view } = await setup(git);
    await expect.element(box("a.txt")).toBeVisible();
    expect(box("a.txt").element()).toHaveProperty("indeterminate", true);
    if (amend) await view.getByRole("checkbox", { name: "Amend" }).click();
    await view.getByRole("textbox").fill(message);
    await view.getByRole("button", { name: "Commit", exact: true }).click();
    await expect.element(view.getByRole("alert")).toHaveTextContent("Commit reply lost");
    expect(publications).toHaveLength(1);
    const receipt = publications[0]!;
    expect(receipt.oid).not.toBe(reviewed.branch.oid);
    expect(commit.mock.calls).toEqual([request]);
    expect(select.mock.calls).toEqual([
      ["p", [], [], reviewed.reviewId, reviewed.branch, null],
      ["p", [], [], reviewed.reviewId, reviewed.branch, { before: tree, after: tree }],
    ]);
    expect([a.head, a.index, a.worktree]).toEqual([firstHunk, firstHunk, bothHunks]);
    select.mockClear();
    stage.mockClear();
    unstage.mockClear();
    const status = vi.spyOn(git, "status");
    notifyGitRefresh("p", "editorSaved");
    await vi.waitFor(() => expect(status).toHaveBeenCalledWith("p", "editorSaved", true));
    // Follow the available action after refresh, including the ordinary Commit that caused the regression.
    await view
      .getByRole("button", {
        name: new RegExp(`^(?:Commit|Retry ${action})$`, "u"),
        disabled: false,
      })
      .click();
    await expect.element(view.getByRole("alert")).toHaveTextContent("Receipt still unconfirmed");
    expect({ publications: publications.length, head: a.head }).toEqual({
      publications: 1,
      head: firstHunk,
    });
    await view.unmount();

    // The repository still has the second hunk even if the reopened panel cannot show the form.
    status.mockRejectedValueOnce(new Error("Status temporarily unavailable"));
    const reopened = await setup(git);
    await expect
      .element(reopened.view.getByRole("alert"))
      .toHaveTextContent("Status temporarily unavailable");
    await expect.element(reopened.view.getByRole("textbox")).not.toBeInTheDocument();
    const retry = reopened.view.getByRole("button", { name: `Retry ${action}`, exact: true });
    await expect.element(retry).not.toBeInTheDocument();
    await reopened.view.getByRole("button", { name: "Retry Git status" }).click();
    await retry.click();
    const feedback = amend ? "Amended the last commit on main" : "Committed 1 file to main";
    await vi.waitFor(() => expect(reopened.toast).toHaveBeenCalledWith(feedback + ": " + message));
    expect(commit.mock.calls).toEqual([request, request, request]);
    expect(commit.mock.settledResults.at(-1)).toEqual({ type: "fulfilled", value: receipt });
    expect(publications).toEqual([receipt]);
    const current = await git.status("p", "manual");
    expect(current.branch.oid).toBe(receipt.oid);
    expect(current.entries).toEqual([expect.objectContaining({ path: "a.txt", staged: false })]);
    expect([a.head, a.index, a.worktree]).toEqual([firstHunk, firstHunk, bothHunks]);
    expect(select).not.toHaveBeenCalled();
    expect(stage).not.toHaveBeenCalled();
    expect(unstage).not.toHaveBeenCalled();
    expect(push).not.toHaveBeenCalled();
    await expect.element(retry).not.toBeInTheDocument();
  },
);

it.each(["Commit", "Amend"])(
  "%s releases an uncertain submission after a definite refusal and accepts a new selection",
  async (action) => {
    const { git, a, b, publications } = await twoFileRepository();
    const commit = vi
      .spyOn(git, "commit")
      .mockRejectedValueOnce(
        new SessionCommandError({ code: "timed_out", message: "Commit timed out" }),
      )
      .mockRejectedValueOnce(
        new SessionCommandError({ code: "not_allowed", message: "Commit definitely refused" }),
      );
    const select = vi.spyOn(git, "selectCommitTree");
    const push = vi.spyOn(git, "push");
    const { view, toast } = await setup(git);
    const button = view.getByRole("button", { name: "Commit", exact: true });
    const retry = view.getByRole("button", { name: `Retry ${action}`, exact: true });
    const amend = action === "Amend";
    if (amend) await view.getByRole("checkbox", { name: "Amend" }).click();
    await view.getByRole("textbox").fill("First attempt");
    await button.click();
    await expect.element(view.getByRole("alert")).toHaveTextContent("Commit timed out");
    await expect.element(box("b.txt")).toBeDisabled();
    await retry.click();
    await expect.element(view.getByRole("alert")).toHaveTextContent("Commit definitely refused");
    await expect.element(retry).not.toBeInTheDocument();
    expect(publications).toHaveLength(0);
    expect(commit.mock.calls[1]).toEqual(commit.mock.calls[0]);
    expect(select).toHaveBeenCalledTimes(2);
    await box("b.txt").click();
    await view.getByRole("textbox").fill("Only a this time");
    await button.click();
    await vi.waitFor(() => expect(toast).toHaveBeenCalledOnce());
    expect(select).toHaveBeenCalledTimes(4);
    expect(commit.mock.calls[2]).toEqual([
      "p",
      "Only a this time",
      amend,
      commit.mock.calls[0]?.[3],
      JSON.stringify([a.worktree, b.head]),
    ]);
    expect(publications).toHaveLength(1);
    expect([a.head, b.head]).toEqual(["selected a", "original b"]);
    expect(push).not.toHaveBeenCalled();
  },
);

it("refuses Commit and Push when another client stages an unchecked file after review opens", async () => {
  const git = await resolved();
  const commit = vi.spyOn(git, "commit");
  const push = vi.spyOn(git, "push");
  const { view } = await setup(git);
  await box("image.png").click();
  await expect.element(box("image.png")).not.toBeChecked();
  await view.getByRole("textbox").fill("Reviewed selection");
  await view.getByRole("button", { name: "Commit and Push…" }).click();
  const dialog = page.getByRole("dialog", { name: "Commit and push to origin/main?" });
  await expect.element(dialog).toBeVisible();
  await git.stage("p", ["image.png"]);
  await dialog.getByRole("button", { name: "Commit and Push" }).click();
  await expect.element(view.getByText(/index or selected contents changed/u)).toBeVisible();
  expect(commit).not.toHaveBeenCalled();
  expect(push).not.toHaveBeenCalled();
  const index = (await git.status("p", "manual")).entries.filter((entry) => entry.staged);
  expect(index.map((entry) => entry.path)).toEqual(["image.png"]);
});

it("keeps the reviewed branch and HEAD when status refreshes behind an open rollback dialog", async () => {
  const git = await resolved();
  const original = await git.status("p", "manual");
  const { view } = await setup(git);
  await item("README.md").click();
  await view
    .getByRole("toolbar", { name: "Changes actions" })
    .getByRole("button", { name: "Roll back…" })
    .click();
  const dialog = page.getByRole("dialog");
  await expect.element(dialog).toBeVisible();
  const changed = { ...original, branch: { ...original.branch, name: "another" } };
  const status = vi.spyOn(git, "status").mockResolvedValue(changed);
  const rollback = vi.spyOn(git, "rollback");
  notifyGitRefresh("p", "editorSaved");
  await vi.waitFor(() => expect(status).toHaveBeenCalled());
  await expect.element(dialog.getByText(/on main/u)).toBeVisible();
  await dialog.getByRole("button", { name: "Roll back", exact: true }).click();
  await vi.waitFor(() =>
    expect(rollback).toHaveBeenCalledWith("p", ["README.md"], original.branch),
  );
});

it.each([true, false])(
  "blocks an ambiguous staged filename, including a display-name collision (staged = %s)",
  async (staged) => {
    const git = new FakeGitClient();
    const current = await git.status("p", "manual");
    current.entries = [
      {
        path: "normal.txt",
        origPath: null,
        state: "modified",
        staged: true,
        exactPath: true,
      },
      {
        path: "unknown",
        stats: null,
        origPath: null,
        state: "added",
        staged,
        exactPath: false,
      },
    ];
    if (!staged)
      current.entries.push({
        path: "unknown",
        origPath: null,
        state: "added",
        staged: true,
        exactPath: true,
        stats: null,
      });
    vi.spyOn(git, "status").mockResolvedValue(current);
    const { view } = await setup(git);
    await view.getByRole("textbox").fill("Reviewed change");
    await expect.element(box("normal.txt")).toBeChecked();
    await expect.element(box("unknown")).toBeDisabled();
    expect(box("unknown").element()).toMatchObject({ checked: staged, indeterminate: !staged });
    await expect.element(view.getByText("Included file count unavailable")).toBeVisible();
    await box("normal.txt").click();
    expect(box("Changes").element()).toHaveProperty("indeterminate", true);
    await expect.element(view.getByText("Included file count unavailable")).toBeVisible();
    await expect.element(view.getByRole("button", { name: "Commit", exact: true })).toBeDisabled();
    await expect.element(view.getByRole("button", { name: "Commit and Push…" })).toBeDisabled();
    await expect.element(view.getByRole("checkbox", { name: "Amend" })).toBeDisabled();
    await expect
      .element(view.getByText(/A staged filename cannot be displayed exactly/u).last())
      .toBeVisible();
  },
);

it.each([false, true])(
  "recovers a lost commit reply after reopening Changes (clean = %s)",
  async (clean) => {
    const git = await resolved();
    const initial = await git.status("p", "manual");
    const entry = { path: "both.txt", state: "modified" as const, origPath: null, exactPath: true };
    const reviewed = {
      ...initial,
      entries: [
        { ...entry, staged: true },
        { ...entry, staged: false },
      ],
    };
    const after = {
      ...reviewed,
      branch: { ...initial.branch, ahead: 1, oid: "published" },
      entries: clean ? [] : [{ ...entry, staged: false }],
      reviewId: "changed",
    };
    let published = false;
    vi.spyOn(git, "status").mockImplementation(async () => (published ? after : reviewed));
    const trees = { before: "staged-hunk", after: "staged-hunk" };
    const select = vi.spyOn(git, "selectCommitTree").mockResolvedValue(trees);
    const stage = vi.spyOn(git, "stage");
    const commit = vi
      .spyOn(git, "commit")
      .mockImplementationOnce(async () => {
        published = true;
        throw new Error("Commit reply lost");
      })
      .mockRejectedValueOnce(
        new SessionCommandError({ code: "unconfirmed", message: "Reconnecting" }),
      )
      .mockResolvedValueOnce({
        branch: "main",
        oid: "published",
        fileCount: 1,
        summary: "Reviewed hunk",
      });
    const push = vi
      .spyOn(git, "push")
      .mockResolvedValue({ branch: "main", upstream: "origin/main", commits: 1 });
    const { view } = await setup(git);
    await expect.element(box("both.txt")).toBeVisible();
    expect(box("both.txt").element()).toHaveProperty("indeterminate", true);
    await view.getByRole("textbox").fill("Reviewed hunk");
    await view.getByRole("button", { name: "Commit and Push…", exact: true }).click();
    const dialog = page.getByRole("dialog");
    const confirm = dialog.getByRole("button", { name: "Commit and Push", exact: true });
    await confirm.click();
    await expect.element(view.getByRole("alert")).toHaveTextContent("Commit reply lost");
    expect(select).toHaveBeenCalledTimes(2);
    expect(select).toHaveBeenLastCalledWith("p", [], [], reviewed.reviewId, reviewed.branch, trees);
    await view.unmount();

    const reopened = await setup(git);
    const retry = reopened.view.getByRole("button", { name: "Retry Commit and Push…" });
    await retry.click();
    await expect.element(dialog.getByText(/Check whether “Reviewed hunk”/u)).toBeVisible();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    expect(commit).toHaveBeenCalledTimes(1);
    await retry.click();
    await confirm.click();
    await expect.element(reopened.view.getByRole("alert")).toHaveTextContent("Reconnecting");
    expect(push).not.toHaveBeenCalled();
    await retry.click();
    await confirm.click();
    await vi.waitFor(() =>
      expect(reopened.toast).toHaveBeenCalledWith("Pushed 1 commit to origin/main"),
    );
    const submitted = ["p", "Reviewed hunk", false, reviewed.branch, trees.after];
    expect(commit.mock.calls).toEqual([submitted, submitted, submitted]);
    expect(select).toHaveBeenCalledTimes(2);
    expect(stage).not.toHaveBeenCalled();
    expect(push).toHaveBeenCalledExactlyOnceWith("p", { ...reviewed.branch, oid: "published" });
    await expect.element(retry).not.toBeInTheDocument();
  },
);

async function reviewDuringRefresh() {
  const git = await resolved();
  const { view } = await setup(git);
  const commit = vi.spyOn(git, "commit");
  const push = vi.spyOn(git, "push");
  const select = vi.spyOn(git, "selectCommitTree");
  await view.getByRole("textbox").fill("Review during refresh");
  await view.getByRole("button", { name: "Commit and Push…" }).click();
  const dialog = page.getByRole("dialog");
  const confirm = dialog.getByRole("button", { name: "Commit and Push", exact: true });
  await expect.element(confirm).toBeEnabled();
  const status = await git.status("p", "manual");
  let finish!: (value: typeof status) => void;
  vi.spyOn(git, "status").mockReturnValueOnce(
    new Promise((resolve) => {
      finish = resolve;
    }),
  );
  notifyGitRefresh("p", "editorSaved");
  await expect.element(confirm).toBeDisabled();
  await expect.element(confirm).toHaveAccessibleDescription("Refreshing Git status");
  confirm.element().dispatchEvent(new MouseEvent("click", { bubbles: true }));
  await expect.element(dialog).toBeVisible();
  expect(select).toHaveBeenCalledTimes(1);
  expect(commit).not.toHaveBeenCalled();
  return { view, dialog, confirm, commit, push, select, finish: () => finish(status) };
}

it("keeps the review open during a delayed refresh and admits confirmation when it finishes", async () => {
  const { confirm, commit, push, select, finish } = await reviewDuringRefresh();
  finish();
  await expect.element(confirm).toBeEnabled();
  await confirm.click();
  await vi.waitFor(() => expect(push).toHaveBeenCalledOnce());
  expect(commit).toHaveBeenCalledOnce();
  expect(select).toHaveBeenCalledTimes(2);
});

it("can cancel the review during a delayed refresh", async () => {
  const { view, dialog, commit, push, select, finish } = await reviewDuringRefresh();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  finish();
  await expect.element(dialog).not.toBeInTheDocument();
  await expect.element(view.getByRole("button", { name: "Refresh", exact: true })).toBeEnabled();
  expect(commit).not.toHaveBeenCalled();
  expect(push).not.toHaveBeenCalled();
  expect(select).toHaveBeenCalledTimes(1);
  await expect.element(view.getByRole("textbox")).toHaveValue("Review during refresh");
});
