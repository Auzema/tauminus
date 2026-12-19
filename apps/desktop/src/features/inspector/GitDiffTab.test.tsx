// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "./inspector.css";
import { useSyncExternalStore } from "react";
import { expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workspace } from "@/features/workspace/workspace.ts";
import { FakeGitClient } from "@/ipc/fake-git.ts";
import type { GitDiffHunkView, GitDiffView } from "@/ipc/git.ts";
import { ChangesPanel } from "./ChangesPanel.tsx";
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
  await expect.element(view.getByText("No staged changes. The index matches HEAD.")).toBeVisible();
  expect(workspace.getSnapshot().tabs.map((tab) => tab.id)).toEqual([original]);
  expect(diff.mock.calls).toEqual([
    ["p", "README.md", "staged"],
    ["p", "README.md", "staged"],
  ]);
  first({ path: "README.md", origPath: null, content: { kind: "conflicted" } });
  await new Promise((resolve) => setTimeout(resolve, 0));
  await expect.element(view.getByText("No staged changes. The index matches HEAD.")).toBeVisible();
  expect(view.getByText("Merge conflict.").query()).toBeNull();
  await view.unmount();
  workspace.dispose();
});

it.each([
  { width: 800, layout: "Side by side diff", needsObserver: false },
  { width: 620, layout: "Unified diff", needsObserver: false },
  { width: 759.75, layout: "Unified diff", needsObserver: true },
  { width: 760.25, layout: "Side by side diff", needsObserver: true },
])(
  "mounts the correct layout at $width px on a fast read",
  async ({ width, layout, needsObserver }) => {
    const git = new FakeGitClient();
    vi.spyOn(git, "diff").mockResolvedValue({
      path: "sample.txt",
      origPath: null,
      content: {
        kind: "patch",
        stats: { additions: 1, deletions: 1, binary: false },
        hunks: [
          {
            header: "@@ -1 +1 @@",
            oldStart: 1,
            oldCount: 1,
            newStart: 1,
            newCount: 1,
            lines: [
              { kind: "deletion", oldLine: 1, newLine: null, text: "before", noNewline: false },
              { kind: "addition", oldLine: null, newLine: 1, text: "after", noNewline: false },
            ],
          },
        ],
      },
    });
    let measurePane: (() => void) | undefined;
    class DeferredPaneObserver extends ResizeObserver {
      override observe(target: Element, options?: ResizeObserverOptions) {
        if (target.classList.contains("git-diff-tab")) {
          measurePane = () => super.observe(target, options);
        } else {
          super.observe(target, options);
        }
      }
    }
    vi.stubGlobal("ResizeObserver", DeferredPaneObserver);
    const view = await render(
      <div style={{ width }}>
        <GitDiffTab git={git} project="p" path="sample.txt" />
      </div>,
    );
    try {
      await expect.element(view.getByText("+1 \u22121")).toBeVisible();
      await vi.waitFor(() => expect(measurePane).toBeDefined());
      const initialLayout = view.container
        .querySelector(".git-diff-body")
        ?.getAttribute("aria-label");
      expect(initialLayout).toBe(needsObserver ? undefined : layout);
      measurePane!();
      await expect.element(view.getByLabelText(layout)).toBeVisible();
      await vi.waitFor(() =>
        expect(
          [...view.container.querySelectorAll(".cm-content .cm-line")].some(
            (line) => line.textContent === "after",
          ),
        ).toBe(true),
      );
    } finally {
      await view.unmount();
      vi.unstubAllGlobals();
    }
  },
);

it("shows host coordinates across two hunks and switches at the width of the diff", async () => {
  const git = new FakeGitClient();
  const hunks = [
    { old: 3, next: 4 },
    { old: 41, next: 53 },
  ].map(({ old, next }) => ({
    header: "@@ -" + old + ",2 +" + next + ",2 @@",
    oldStart: old,
    newStart: next,
    oldCount: 2,
    newCount: 2,
    lines: [
      { kind: "context" as const, oldLine: old, newLine: next, text: "shared\r", noNewline: false },
      {
        kind: "deletion" as const,
        oldLine: old + 1,
        newLine: null,
        text: "before",
        noNewline: false,
      },
      {
        kind: "addition" as const,
        oldLine: null,
        newLine: next + 1,
        text: "after",
        noNewline: false,
      },
    ],
  }));
  const readDiff = vi.spyOn(git, "diff").mockResolvedValue({
    path: "code.ts",
    origPath: null,
    content: { kind: "patch", hunks, stats: { additions: 2, deletions: 2, binary: false } },
  });
  const renderAt = (width: number) => (
    <div style={{ width }}>
      <GitDiffTab git={git} project="p" path="code.ts" />
    </div>
  );
  const view = await render(renderAt(840));
  await vi.waitFor(() => expect(document.querySelectorAll(".cm-mergeView")).toHaveLength(2), {
    timeout: 10000,
  });
  for (const n of [3, 4, 5, 41, 42, 53, 54])
    expect(
      [...document.querySelectorAll(".cm-lineNumbers .cm-gutterElement")].some(
        (el) => el.textContent === String(n),
      ),
    ).toBe(true);
  await expect.element(view.getByText("+2 \u22122")).toBeVisible();
  await view.rerender(renderAt(720));
  await vi.waitFor(() => expect(document.querySelectorAll(".cm-deletedChunk")).toHaveLength(2));
  expect(document.querySelectorAll('[contenteditable="true"]')).toHaveLength(0);
  expect(document.querySelectorAll(".cm-mergeView")).toHaveLength(0);
  await expect.element(view.getByText(hunks[1]!.header, { exact: true })).toBeVisible();
  expect(document.querySelectorAll(".diff-coordinates")[1]?.textContent).toContain("41\t53");
  expect(document.querySelectorAll(".diff-coordinates")[1]?.textContent).toContain("42\t");
  expect(
    [...document.querySelectorAll(".cm-deletedChunk")].every(
      (el) => !el.textContent.includes("shared"),
    ),
  ).toBe(true);
  expect(readDiff).toHaveBeenCalledOnce();
});

it("reloads the active diff after a commit and preserves unstaged changes", async () => {
  const git = new FakeGitClient();
  await git.stage("p", ["conflict.txt"]);
  const noop = vi.fn<() => void>();
  const view = await render(
    <>
      <GitDiffTab git={git} project="p" path="new name.txt" />
      <GitDiffTab git={git} project="p" path="README.md" scope="unstaged" />
      <ChangesPanel
        checkoutContext="local"
        git={git}
        project="p"
        projectRoot="/demo"
        toast={noop}
        open={noop}
        onUnavailable={noop}
      />
    </>,
  );
  await vi.waitFor(() =>
    expect(document.querySelectorAll(".cm-editor").length).toBeGreaterThanOrEqual(2),
  );
  await view.getByRole("textbox", { name: /Commit message/ }).fill("Publish staged change");
  await view.getByRole("button", { name: "Commit", exact: true }).click();
  await expect
    .element(
      view
        .getByRole("region", { name: "Diff for new name.txt" })
        .getByText("No changes. It matches HEAD."),
    )
    .toBeVisible();
  await expect
    .element(
      view
        .getByRole("region", { name: "Diff for README.md" })
        .getByText("Updated content", { exact: true }),
    )
    .toBeVisible();
});

it.each([
  ["unified", "changed"],
  ["split", "changed"],
  ["unified", "context"],
  ["split", "context"],
])("copies across a virtualized %s patch with a %s EOF marker", async (mode, eof) => {
  const git = new FakeGitClient();
  const hunks: GitDiffHunkView[] = Array.from({ length: 128 }, (_, i) => ({
    header: "@@ " + i + " @@",
    oldStart: i * 1000 + 1,
    newStart: i * 1000 + 1,
    oldCount: 1,
    newCount: 1,
    lines: [
      {
        kind: "deletion" as const,
        oldLine: i * 1000 + 1,
        newLine: null,
        text: "old " + i,
        noNewline: false,
      },
      {
        kind: "addition" as const,
        oldLine: null,
        newLine: i * 1000 + 1,
        text: "new " + i,
        noNewline: false,
      },
    ],
  }));
  // Even a mounted endpoint hunk can contain offscreen CodeMirror line gaps.
  const first = hunks[0]!;

  for (let i = 0; i < 200; i++) {
    first.lines.push({
      kind: "context",
      oldLine: i + 2,
      newLine: i + 2,
      text: "after " + i,
      noNewline: false,
    });
  }
  first.oldCount = first.newCount = 201;
  const finalHunk = hunks[hunks.length - 1]!;
  if (eof === "changed") {
    finalHunk.lines[0]!.noNewline = true;
  } else {
    finalHunk.lines.push({
      kind: "context",
      oldLine: 127002,
      newLine: 127002,
      text: "final context",
      noNewline: true,
    });
    finalHunk.oldCount = finalHunk.newCount = 2;
  }
  vi.spyOn(git, "diff").mockResolvedValue({
    path: "long.ts",
    origPath: null,
    content: { kind: "patch", hunks, stats: { binary: false, additions: 128, deletions: 128 } },
  });
  const view = await render(
    <div style={{ height: 320, width: mode === "split" ? 840 : 640 }}>
      <GitDiffTab git={git} project="p" path="long.ts" />
      <textarea aria-label="Paste target" />
    </div>,
  );
  const panel = view.getByRole("region", { name: "Diff for long.ts" }).element();
  const selection = document.getSelection()!;
  type Surface = "code" | "marker" | "coordinate" | "sign";
  const findEnd = async (last: boolean, surface: Surface) => {
    const section = "section:" + (last ? "last" : "first") + "-of-type ";
    const atMarker = last && surface === "marker";
    const margin = last && (surface === "coordinate" || surface === "sign");
    const surfaces = {
      code: eof === "changed" ? "code" : ".cm-line",
      marker: "small",
      coordinate: ".diff-record.addition > .diff-coordinate",
      sign: ".diff-record.addition > .diff-coordinate + span",
    };
    const selector = section + (last ? surfaces[surface] : ".cm-line");
    const label = atMarker ? "No newline at end of file" : last ? "new 127" : "new 0";
    const line = await vi.waitFor(() => {
      panel.scrollTop = last ? panel.scrollHeight : 0;
      const el = [...panel.querySelectorAll(selector)].find(
        (n) => margin || n.textContent === label,
      );
      expect(el).toBeDefined();
      return el!;
    });
    const text = document.createTreeWalker(line, NodeFilter.SHOW_TEXT).nextNode()!;
    return { text, offset: margin ? 1 : last ? 2 : 1 };
  };
  const paste = view.getByRole("textbox", { name: "Paste target" });
  const checkCopy = async (backwards: boolean, surface: Surface) => {
    const anchor = await findEnd(backwards, surface);
    selection.collapse(anchor.text, anchor.offset);
    const focus = await findEnd(!backwards, surface);
    expect(selection.anchorNode).toBe(anchor.text);
    selection.extend(focus.text, focus.offset);
    expect(selection.toString().slice(0, 8)).toMatch(/^ew 0/);
    await userEvent.keyboard("{Control>}c{/Control}");
    await paste.fill("");
    await paste.click();
    await userEvent.keyboard("{Control>}v{/Control}");
    const full = hunks
      .flatMap((hunk) => {
        const lines =
          mode === "split"
            ? hunk.lines
                .filter((line) => line.oldLine !== null)
                .concat(hunk.lines.filter((line) => line.newLine !== null))
            : hunk.lines;
        return [hunk.header].concat(lines.map((line) => line.text));
      })
      .join("\n");
    const end =
      surface === "marker" ? (eof === "changed" ? "old 127" : "final context") : "new 127";
    const endOffset = surface === "marker" ? end.length : surface === "code" ? 2 : 0;
    await expect
      .element(paste)
      .toHaveValue(full.slice(full.indexOf("new 0") + 1, full.lastIndexOf(end) + endOffset));
    expect(panel.querySelectorAll(".cm-editor").length).toBeLessThan(64);
  };
  await checkCopy(false, "code");
  await checkCopy(false, "marker");
  await checkCopy(true, "marker");
  if (eof === "changed") {
    await checkCopy(false, "coordinate");
    await checkCopy(true, "coordinate");
    await checkCopy(false, "sign");
    await checkCopy(true, "sign");
  }
});

it.each([
  ["forward", "different hunks"],
  ["backward", "different hunks"],
  ["forward", "one hunk"],
  ["backward", "one hunk"],
])(
  "copies %s from a unified deleted widget after scrolling within %s",
  async (direction, location) => {
    const git = new FakeGitClient();
    const tail = Array.from({ length: 250 }, (_, i) => ({
      kind: "context" as const,
      oldLine: i + 4,
      newLine: i + 3,
      text: "unchanged " + i,
      noNewline: false,
    }));
    const hunks: GitDiffHunkView[] = [
      {
        header: "@@ -1,253 +1,252 @@",
        oldStart: 1,
        newStart: 1,
        oldCount: 253,
        newCount: 252,
        lines: [
          { kind: "context", oldLine: 1, newLine: 1, text: "// start", noNewline: false },
          {
            kind: "deletion",
            oldLine: 2,
            newLine: null,
            text: "const deletedFirst = 1;",
            noNewline: false,
          },
          {
            kind: "deletion",
            oldLine: 3,
            newLine: null,
            text: "const deletedSecond = 2;",
            noNewline: false,
          },
          {
            kind: "addition",
            oldLine: null,
            newLine: 2,
            text: "let replacement = 0;",
            noNewline: false,
          },
          ...tail,
        ],
      },
      {
        header: "@@ -500 +499 @@",
        oldStart: 500,
        newStart: 499,
        oldCount: 1,
        newCount: 1,
        lines: [
          { kind: "deletion", oldLine: 500, newLine: null, text: "before", noNewline: false },
          { kind: "addition", oldLine: null, newLine: 499, text: "finish", noNewline: false },
        ],
      },
    ];
    const sameHunk = location === "one hunk";
    if (sameHunk) {
      const first = hunks[0]!;
      hunks.pop();
      first.header = "@@ -1,254 +1,253 @@";
      first.lines.push(
        {
          kind: "deletion",
          oldLine: ++first.oldCount,
          newLine: null,
          text: "before",
          noNewline: false,
        },
        {
          kind: "addition",
          oldLine: null,
          newLine: ++first.newCount,
          text: "finish",
          noNewline: false,
        },
      );
    }
    vi.spyOn(git, "diff").mockResolvedValue({
      path: "widget.ts",
      origPath: null,
      content: { kind: "patch", hunks, stats: { binary: false, additions: 2, deletions: 3 } },
    });
    const view = await render(
      <div style={{ height: 320, width: 640 }}>
        <GitDiffTab git={git} project="p" path="widget.ts" />
        <textarea aria-label="Paste target" />
      </div>,
    );
    const panel = view.getByRole("region", { name: "Diff for widget.ts" }).element();
    const endpoint = (first: boolean) =>
      vi.waitFor(() => {
        panel.scrollTop = first ? 0 : panel.scrollHeight;
        const selector = first
          ? "section:first-of-type .cm-deletedChunk .cm-deletedLine:nth-child(2) del span"
          : sameHunk
            ? ".cm-deletedLine"
            : "section:last-of-type .cm-line";
        const element = [...panel.querySelectorAll(selector)].find(
          (el) => el.textContent === (first ? "const" : sameHunk ? "before" : "finish"),
        );
        expect(element).toBeDefined();
        return document.createTreeWalker(element!, NodeFilter.SHOW_TEXT).nextNode()!;
      });
    const selection = document.getSelection()!;
    const forward = direction === "forward";
    const anchor = await endpoint(forward);
    selection.collapse(anchor, 2);
    const focus = await endpoint(!forward);
    selection.extend(focus, 2);
    panel.scrollTop = panel.scrollHeight / 2;
    await vi.waitFor(() =>
      expect(
        [...panel.querySelectorAll(".cm-line")].some((line) =>
          /^unchanged 1[0-4]\d$/.test(line.textContent ?? ""),
        ),
      ).toBe(true),
    );
    expect(selection.anchorNode).toBe(anchor);
    expect(selection.focusNode).toBe(focus);
    expect(panel.querySelectorAll(".cm-line").length).toBeLessThan(tail.length);
    await userEvent.keyboard("{Control>}c{/Control}");
    const paste = view.getByRole("textbox", { name: "Paste target" });
    await paste.click();
    await userEvent.keyboard("{Control>}v{/Control}");
    await expect
      .element(paste)
      .toHaveValue(
        [
          "nst deletedSecond = 2;",
          "let replacement = 0;",
          ...tail.map((line) => line.text),
          ...(sameHunk ? ["be"] : [hunks[1]!.header, "before", "fi"]),
        ].join("\n"),
      );
  },
);

it.each(["unified", "split"])(
  "preserves Git's exact blank and newline-only records in %s mode",
  async (mode) => {
    const git = new FakeGitClient();
    const hunks = [
      {
        header: "@@ -0,0 +1 @@",
        oldStart: 0,
        newStart: 1,
        oldCount: 0,
        newCount: 1,
        lines: [
          { kind: "addition" as const, oldLine: null, newLine: 1, text: "", noNewline: false },
        ],
      },
      {
        header: "@@ -4 +3,0 @@",
        oldStart: 4,
        newStart: 3,
        oldCount: 1,
        newCount: 0,
        lines: [
          { kind: "deletion" as const, oldLine: 4, newLine: null, text: "", noNewline: false },
        ],
      },
      {
        header: "@@ -7 +7 @@",
        oldStart: 7,
        newStart: 7,
        oldCount: 1,
        newCount: 1,
        lines: [
          {
            kind: "deletion" as const,
            oldLine: 7,
            newLine: null,
            text: "const oldValue = 1;",
            noNewline: true,
          },
          {
            kind: "addition" as const,
            oldLine: null,
            newLine: 7,
            text: "const newValue = 2;",
            noNewline: false,
          },
        ],
      },
    ];
    vi.spyOn(git, "diff").mockResolvedValue({
      path: "a.ts",
      origPath: null,
      content: { kind: "patch", hunks, stats: { binary: false, additions: 2, deletions: 2 } },
    });
    const view = await render(
      <div style={{ width: mode === "split" ? 820 : 640, height: 500 }}>
        <GitDiffTab git={git} project="p" path="a.ts" />
      </div>,
    );
    const panel = view.getByRole("region", { name: "Diff for a.ts" }).element();
    await vi.waitFor(() =>
      expect(
        panel.querySelectorAll(mode === "split" ? ".diff-exact.split" : ".diff-exact:not(.split)"),
      ).toHaveLength(3),
    );
    expect(
      [...panel.querySelectorAll(".diff-record")].map((row) => [
        row.className,
        row.querySelector(".diff-coordinate")?.textContent,
        row.querySelector("code")?.textContent,
      ]),
    ).toEqual([
      ["diff-record addition", mode === "split" ? "1" : "\t1", ""],
      ["diff-record deletion", mode === "split" ? "4" : "4\t", ""],
      ["diff-record deletion", mode === "split" ? "7" : "7\t", "const oldValue = 1;"],
      ["diff-record addition", mode === "split" ? "7" : "\t7", "const newValue = 2;"],
    ]);
    expect(
      [...panel.querySelectorAll(".diff-record code span")].filter(
        (el) => el.textContent === "const",
      ),
    ).toHaveLength(2);
    expect(panel.querySelectorAll("small")).toHaveLength(1);
    expect(
      panel.querySelector("small")?.previousElementSibling?.classList.contains("deletion"),
    ).toBe(true);
  },
);

it("refreshes an open staged deletion after an external commit and keeps connection failures visible", async () => {
  const git = new FakeGitClient();
  const before = await git.status("p", "manual");
  const path = "removed.txt";
  let committed = false;
  let offline = false;
  let projectRemoved = false;
  const entry = { path, state: "deleted" as const, origPath: null, exactPath: true, staged: true };
  vi.spyOn(git, "status").mockImplementation(async () => ({
    ...before,
    entries: committed ? [] : [entry],
    branch: { ...before.branch, oid: committed ? "2222222" : before.branch.oid },
  }));
  vi.spyOn(git, "diff").mockImplementation(async () => {
    if (projectRemoved) throw Object.assign(new Error("Project removed"), { code: "not_found" });
    if (offline) throw Object.assign(new Error("Connection lost"), { code: "connect_failed" });
    if (committed) throw Object.assign(new Error("File absent"), { code: "git_file_absent" });
    return {
      path,
      origPath: null,
      metadata: ["deleted file mode 100644"],
      content: { kind: "patch", hunks: [], stats: { additions: 0, deletions: 1, binary: false } },
    };
  });
  const noop = vi.fn<() => void>();
  const view = await render(
    <>
      <ChangesPanel
        checkoutContext="local"
        git={git}
        project="p"
        projectRoot="/demo"
        toast={noop}
        open={noop}
        onUnavailable={noop}
      />
      <GitDiffTab git={git} project="p" path={path} scope="staged" />
    </>,
  );
  await expect.element(view.getByText("deleted file mode 100644")).toBeVisible();
  committed = true;
  await view.getByRole("button", { name: "Refresh" }).click();
  await expect.element(view.getByText("Working tree clean")).toBeVisible();
  await expect.element(view.getByText("No staged changes. The index matches HEAD.")).toBeVisible();
  offline = true;
  await view.getByRole("button", { name: "Refresh" }).click();
  await expect.element(view.getByRole("alert")).toHaveTextContent("Connection lost");
  offline = false;
  projectRemoved = true;
  await view.getByRole("button", { name: "Refresh" }).click();
  await expect.element(view.getByRole("alert")).toHaveTextContent("Project removed");
  await view.unmount();
  projectRemoved = false;
  // The backend has verified literal absence in status, the index and the worktree.
  // A saved diff may first mount after another tab has committed the deletion.
  const restored = await render(<GitDiffTab git={git} project="p" path={path} scope="staged" />);
  await expect
    .element(restored.getByText("No staged changes. The index matches HEAD."))
    .toBeVisible();
  await restored.unmount();
});

function textNode(el: Element) {
  return document.createTreeWalker(el, NodeFilter.SHOW_TEXT).nextNode()!;
}

it.each(
  ["unified", "split"].flatMap((layout) =>
    [
      "heading forward",
      "heading backward",
      "metadata forward",
      "metadata backward",
      "pointer",
      "focused pointer",
    ].map((scenario) => ({ layout, scenario })),
  ),
)("copies a virtualized $layout patch from a $scenario selection", async ({ layout, scenario }) => {
  const git = new FakeGitClient();
  const rows = Array.from({ length: 240 }, (_, i) => "selected row " + i);
  const hunks: GitDiffHunkView[] = [
    {
      header: "@@ -0,0 +1,240 @@",
      oldStart: 0,
      newStart: 1,
      oldCount: 0,
      newCount: rows.length,
      lines: rows.map((text, i) => ({
        kind: "addition",
        oldLine: null,
        newLine: i + 1,
        text,
        noNewline: false,
      })),
    },
    {
      header: "@@ -500,0 +501 @@",
      oldStart: 500,
      newStart: 501,
      oldCount: 0,
      newCount: 1,
      lines: [
        {
          kind: "addition",
          oldLine: null,
          newLine: 501,
          text: "last selected line",
          noNewline: false,
        },
      ],
    },
  ];
  vi.spyOn(git, "diff").mockResolvedValue({
    path: "focus.txt",
    origPath: null,
    metadata: ["old mode 100644", "new mode 100755"],
    content: { kind: "patch", hunks, stats: { binary: false, additions: 241, deletions: 0 } },
  });
  const view = await render(
    <div style={{ height: 320, width: layout === "split" ? 840 : 640 }}>
      <GitDiffTab git={git} project="p" path="focus.txt" />
      <textarea aria-label="Paste target" />
    </div>,
  );
  const panel = view.getByRole("region", { name: "Diff for focus.txt" }).element();
  const selection = document.getSelection()!;
  const line = (label: string, bottom: boolean) =>
    vi.waitFor(() => {
      panel.scrollTop = bottom ? panel.scrollHeight : 0;
      const element = [...panel.querySelectorAll<HTMLElement>(".cm-line")].find(
        (el) => el.textContent === label,
      );
      expect(element).toBeDefined();
      return element!;
    });
  const patch = [hunks[0]!.header, ...rows, hunks[1]!.header, "last selected line"].join("\n");
  let expectedPatch: string;
  let expectedPrefix: string[] = [];
  let pointerFocusInEditor = false;
  const contentFocus = vi.fn<() => void>();
  if (scenario.endsWith("pointer")) {
    // Aim at a character boundary using the actual glyph positions in Chromium.
    const clickColumn = async (el: HTMLElement, column: number, shift: boolean) => {
      el.scrollIntoView({ block: "nearest", inline: "start" });
      // Exercise content focus as well as the default scroller hit target.
      if (scenario === "focused pointer")
        el.closest<HTMLElement>(".cm-content")!.style.pointerEvents = "auto";
      const range = document.createRange();
      range.setStart(textNode(el), column);
      range.collapse(true);
      const rect = range.getBoundingClientRect();
      const hit = document.elementFromPoint(rect.left, rect.top + rect.height / 2)!;
      const box = hit.getBoundingClientRect();
      await userEvent.click(hit, {
        position: { x: rect.left - box.left, y: rect.top + rect.height / 2 - box.top },
        modifiers: shift ? ["Shift"] : [],
      });
    };
    await clickColumn(await line(rows[0]!, false), 3, false);
    const end = await line("last selected line", true);
    end.closest(".cm-content")!.addEventListener("focus", contentFocus, { once: true });
    await clickColumn(end, 4, true);
    pointerFocusInEditor = end.closest(".cm-editor")!.contains(document.activeElement);
    expectedPatch = patch.slice(
      patch.indexOf(rows[0]!) + 3,
      patch.lastIndexOf("last selected line") + 4,
    );
  } else {
    const heading = scenario.startsWith("heading");
    const prefix = panel.querySelector(
      heading ? ".git-diff-head strong" : 'pre[aria-label="File changes"]',
    )!.firstChild!;
    if (scenario.endsWith("forward")) {
      selection.collapse(prefix, 3);
      selection.extend(textNode(await line("last selected line", true)), 4);
    } else {
      selection.collapse(textNode(await line("last selected line", true)), 4);
      selection.extend(prefix, 3);
    }
    expectedPrefix = heading
      ? ["us.txt", "Working tree ↔ HEAD", "+241 −0", "old mode 100644", "new mode 100755"]
      : [" mode 100644", "new mode 100755"];
    expectedPatch = patch.slice(0, patch.lastIndexOf("last selected line") + 4);
  }
  await new Promise<void>((resolve) =>
    requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
  );
  expect([...panel.querySelectorAll(".cm-line")].some((el) => el.textContent === rows[120])).toBe(
    false,
  );
  await userEvent.keyboard("{Control>}c{/Control}");
  const paste = view.getByRole("textbox", { name: "Paste target" });
  await paste.click();
  await userEvent.keyboard("{Control>}v{/Control}");
  expect(pointerFocusInEditor).toBe(scenario.endsWith("pointer"));
  expect(contentFocus).toHaveBeenCalledTimes(scenario === "focused pointer" ? 1 : 0);
  const target = paste.element();
  if (!(target instanceof HTMLTextAreaElement)) throw new Error("Expected the paste textarea");
  const copied = target.value;
  expect(copied.endsWith(expectedPatch)).toBe(true);
  const prefix = copied.slice(0, copied.length - expectedPatch.length);
  expect(prefix.trimEnd().replace(/\s+/g, " ")).toBe(expectedPrefix.join(" "));
});
