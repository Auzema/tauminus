// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useSyncExternalStore } from "react";
import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { Workspace } from "@/features/workspace/workspace.ts";
import { FakeGitClient } from "@/ipc/fake-git.ts";
import type { GitDiffView } from "@/ipc/git.ts";
import { GitDiffTab } from "./GitDiffTab.tsx";

it("reads again on reopening the active diff and ignores an older response", async () => {
  const git = new FakeGitClient();
  const workspace = new Workspace(() => {
    throw new Error("Diff must not create a terminal");
  });
  const project = { id: "p", host: null, path: "/demo" };
  const reopen = () => workspace.openDiff(project, "README.md", "staged");
  let first!: (diff: GitDiffView) => void;
  const diff = vi
    .spyOn(git, "diff")
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          first = resolve;
        }),
    )
    .mockResolvedValueOnce({ path: "README.md", origPath: null, content: { kind: "empty" } });
  function ActiveDiff() {
    const snapshot = useSyncExternalStore(workspace.subscribe, workspace.getSnapshot);
    const tab = snapshot.tabs.find((t) => t.id === snapshot.activeTabId)!;
    return (
      <GitDiffTab
        key={JSON.stringify([tab.id, tab.diff!.revision])}
        git={git}
        project={tab.project}
        path={tab.diff!.path}
        scope={tab.diff!.scope}
      />
    );
  }
  reopen();
  const original = workspace.activeTab?.id;
  const view = await render(<ActiveDiff />);
  await vi.waitFor(() => expect(diff).toHaveBeenCalledTimes(1));
  reopen();
  await expect.element(view.getByText("No differences.")).toBeVisible();
  expect(workspace.getSnapshot().tabs.map((tab) => tab.id)).toEqual([original]);
  expect(diff.mock.calls).toEqual([
    ["p", "README.md", "staged"],
    ["p", "README.md", "staged"],
  ]);
  first({ path: "README.md", origPath: null, content: { kind: "conflicted" } });
  await new Promise((resolve) => setTimeout(resolve, 0));
  await expect.element(view.getByText("No differences.")).toBeVisible();
  expect(view.getByText("Merge conflict.").query()).toBeNull();
  await view.unmount();
  workspace.dispose();
});
