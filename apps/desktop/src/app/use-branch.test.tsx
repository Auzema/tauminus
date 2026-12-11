// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import { notifyGitRefresh } from "@/ipc/git-refresh.ts";
import type { ProjectCheck } from "@/ipc/index.ts";
import type { ProjectView } from "@/ipc/projects.ts";

import { type BranchSource, useBranch } from "./use-branch.ts";

const local: ProjectView = {
  id: "p",
  host: null,
  hostKnown: true,
  path: "/work",
  name: "Work",
  origin: { kind: "manual" },
  order: 0,
  home: false,
};

const git = (branch: string | null): ProjectCheck => ({
  problem: null,
  git: { root: "/work", branch, confirmed: true },
});

function Shown({ source, project }: { source: BranchSource; project: ProjectView | undefined }) {
  return <output>{useBranch(source, project) ?? "none"}</output>;
}

describe("useBranch", () => {
  it("reads a local project's branch, and again when its Git status refreshes", async () => {
    const checkLocal = vi.fn<BranchSource["checkLocal"]>().mockResolvedValue(git("main"));
    const view = await render(<Shown source={{ checkLocal }} project={local} />);
    await expect.element(view.getByRole("status")).toHaveTextContent("main");
    checkLocal.mockResolvedValue(git("feature/x"));
    notifyGitRefresh("other", "manual");
    notifyGitRefresh("p", "manual");
    await expect.element(view.getByRole("status")).toHaveTextContent("feature/x");
    expect(checkLocal).toHaveBeenCalledTimes(2);
  });

  it("shows no branch outside Git, on a detached HEAD or for a saved host", async () => {
    const plain = vi
      .fn<BranchSource["checkLocal"]>()
      .mockResolvedValue({ problem: null, git: null });
    const view = await render(<Shown source={{ checkLocal: plain }} project={local} />);
    await vi.waitFor(() => expect(plain).toHaveBeenCalled());
    await expect.element(view.getByRole("status")).toHaveTextContent("none");
    const detached = vi.fn<BranchSource["checkLocal"]>().mockResolvedValue(git(null));
    await view.rerender(<Shown source={{ checkLocal: detached }} project={local} />);
    await vi.waitFor(() => expect(detached).toHaveBeenCalled());
    await expect.element(view.getByRole("status")).toHaveTextContent("none");
    const remote = vi.fn<BranchSource["checkLocal"]>();
    await view.rerender(
      <Shown source={{ checkLocal: remote }} project={{ ...local, host: "box" }} />,
    );
    await expect.element(view.getByRole("status")).toHaveTextContent("none");
    expect(remote).not.toHaveBeenCalled();
  });
});
