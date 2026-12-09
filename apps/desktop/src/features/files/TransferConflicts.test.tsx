// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { MAX_SHOWN } from "@/features/terminal/visible-text.ts";
import type { ConflictChoice, CopyConflict } from "./sftp-copy.ts";
import { TransferConflicts } from "./TransferConflicts.tsx";

const HOSTILE = '<b>bad</b><img src=x onerror="window.cfXss=1">';
const CONTROLS = "\u0007\u0085\u202e\u206a\u0600";
const ESCAPED = "^G<U+0085><U+202E><U+206A><U+0600>";
const TAIL = "n".repeat(MAX_SHOWN + 50);

it("escapes and bounds host, path and incoming names while keeping conflict selection intact", async () => {
  const conflicts: CopyConflict[] = [
    {
      index: 0,
      incoming: { name: `alpha-${HOSTILE}${CONTROLS}${TAIL}`, kind: "file", size: 120 },
      existing: { name: "alpha", kind: "file", size: 240, canReplace: true },
      canReplace: true,
    },
    {
      index: 1,
      incoming: { name: `beta-${HOSTILE}${CONTROLS}`, kind: "file", size: 80 },
      existing: { name: "beta", kind: "file", size: 90 },
      canReplace: false,
    },
    {
      index: 2,
      incoming: { name: `gamma-${CONTROLS}`, kind: "file", size: 40 },
      existing: { name: "gamma", kind: "file", size: 50 },
      canReplace: false,
    },
  ];
  const verify = vi.fn<(index: number) => Promise<boolean>>(async () => true);
  const finish = vi.fn<(choices?: ReadonlyMap<number, ConflictChoice>) => void>();

  const view = await render(
    <TransferConflicts
      conflicts={conflicts}
      host={`Host-${HOSTILE}${CONTROLS}${TAIL}`}
      path={`/srv/${HOSTILE}${CONTROLS}${TAIL}`}
      verify={verify}
      finish={finish}
    />,
  );

  const dialog = view.getByRole("dialog", { name: "Resolve name conflicts" });
  await expect.element(dialog).toBeVisible();
  const root = dialog.element();
  expect(root.querySelectorAll("b, img, script, iframe")).toHaveLength(0);
  expect(Reflect.get(window, "cfXss")).toBeUndefined();

  const text = root.textContent ?? "";
  expect(text).toContain(`Host-${HOSTILE}${ESCAPED}`);
  expect(text).toContain(`/srv/${HOSTILE}${ESCAPED}`);
  expect(text).toContain(`alpha-${HOSTILE}${ESCAPED}`);
  expect(text).toContain(`beta-${HOSTILE}${ESCAPED}`);
  expect(text).toMatch(/… \d+ more characters/);

  const groups = dialog.getByRole("radiogroup").elements();
  expect(groups).toHaveLength(3);
  const firstLabel = groups[0]!.getAttribute("aria-label") ?? "";
  expect(firstLabel).toContain(`What to do with alpha-${HOSTILE}${ESCAPED}`);
  expect(firstLabel).toMatch(/… \d+ more characters$/);

  await dialog.getByRole("radiogroup").nth(0).getByRole("radio", { name: "Replace" }).click();
  await dialog.getByRole("radiogroup").nth(1).getByRole("radio", { name: "Skip" }).click();
  await dialog.getByRole("radiogroup").nth(2).getByRole("radio", { name: "Keep both" }).click();

  expect(verify).toHaveBeenCalledWith(0);
  await dialog.getByRole("button", { name: "Continue" }).click();
  expect(finish).toHaveBeenCalledOnce();
  expect(finish.mock.calls[0]?.[0]).toEqual(
    new Map<number, ConflictChoice>([
      [0, "replace"],
      [1, "skip"],
      [2, "keepBoth"],
    ]),
  );

  await view.unmount();
});

it("distinguishes BEL from a literal caret in the visible and accessible conflict names", async () => {
  const conflicts = ["a\u0007b", "a^Gb"].map((name, index) => {
    const entry = { name, kind: "file" as const, size: 1, modified: 0, canReplace: true };
    return { index, incoming: entry, existing: entry, canReplace: true };
  });
  const view = await render(
    <TransferConflicts
      conflicts={conflicts}
      host="Build"
      path="/dest"
      verify={async () => true}
      finish={() => {}}
    />,
  );
  const dialog = view.getByRole("dialog", { name: "Resolve name conflicts" });
  const checkRow = async (index: number, label: string) => {
    const row = dialog.getByRole("listitem").nth(index);
    await expect.element(row.getByText(label, { exact: true })).toBeVisible();
    await expect
      .element(row.getByRole("radiogroup", { name: `What to do with ${label}`, exact: true }))
      .toBeVisible();
  };
  await checkRow(0, "a^Gb");
  await checkRow(1, "a<U+005E>Gb");
});
