// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import "@/app/styles.css";
import type { MakeRunner } from "@/features/terminal/find-session.ts";
import { FinderCore } from "@/features/terminal/find-worker-core.ts";
import type { FoundPage } from "@/features/terminal/find.ts";
import { FIRST_REPLY_MS } from "@/features/terminal/test-support.ts";
import {
  type CommandOutputsClient,
  type FullOutputSpec,
  SessionCommandError,
} from "@/ipc/index.ts";

import { OutputViewer } from "./OutputViewer.tsx";

const encoded = (text: string) => [...new TextEncoder().encode(text)];

/** What the viewer said last, to a screen reader. */
const said = () => document.querySelector("output")?.textContent;

const OUTPUT: FullOutputSpec = { id: "b".repeat(32), bytes: 21, cut: false, kept: true };

function frame(tag: number, payload: number[]): Uint8Array<ArrayBuffer> {
  const len = payload.length;
  return Uint8Array.from([tag, len & 0xff, len >> 8, 0, 0, ...payload]);
}

const RECORDS = [
  frame(1, [1, 0, 0, 0, 0, 0, 0, 0, 0, 100, 0, 10, 0]),
  frame(2, [...new TextEncoder().encode("\u001b[31mred\u001b[0m\r\nneedle\r\n")]),
  frame(4, [1, 0, 8, 0, 0, 0, 0, 0, 0]),
  frame(5, [0, 0, 0, 0, 0, 0, 0, 0, 1, 3, 0, 0, 0, 0]),
];

function client(overrides: Partial<CommandOutputsClient> = {}): CommandOutputsClient {
  return {
    watch: async () => ({ on: true, why: null }),
    read: async (_id, format, onChunk) => {
      if (format === "records") {
        // Split mid-record, as a channel may deliver it.
        const all = new Uint8Array(RECORDS.reduce((n, part) => n + part.length, 0));
        let at = 0;
        for (const part of RECORDS) {
          all.set(part, at);
          at += part.length;
        }
        onChunk(all.subarray(0, 9));
        onChunk(all.subarray(9));
      } else onChunk(new TextEncoder().encode("red\nneedle\n"));
      return true;
    },
    usage: async () => ({ files: 1, bytes: 21 }),
    clear: async () => 1,
    ...overrides,
  };
}

it("draws the output at its width, says what was left out, and finds and copies", async () => {
  const copy = vi.fn<(text: string) => Promise<void>>(async () => {});
  const screen = await render(
    <OutputViewer
      client={client()}
      output={OUTPUT}
      title="make test"
      copy={copy}
      onUnlock={() => {}}
      onClose={() => {}}
    />,
  );
  const dialog = page.getByRole("dialog", { name: "Command output" });
  await expect.element(dialog).toBeVisible();
  await expect.element(page.getByText("21 B · exit 3")).toBeVisible();
  // Ready, the keys go to Find.
  await expect.element(page.getByRole("searchbox", { name: "Find in output" })).toHaveFocus();
  const rows = () => screen.container.ownerDocument.querySelector(".xterm-rows")?.textContent ?? "";
  await expect.poll(rows).toContain("needle");
  expect(rows()).toContain("2.0 KiB of full-screen output not kept");
  await page.getByRole("searchbox", { name: "Find in output" }).fill("needle");
  await page.getByRole("button", { name: "Next match" }).click();
  expect(said()).toBe("");
  await page.getByRole("searchbox", { name: "Find in output" }).fill("absent");
  await userEvent.keyboard("{Enter}");
  // The first answer from Find's worker, which may still be loading.
  await expect.poll(said, { timeout: FIRST_REPLY_MS }).toBe("No match");
  await expect.element(dialog.getByText("No match", { exact: true }).first()).toBeVisible();
  await page.getByRole("button", { name: "Copy output" }).click();
  await expect.poll(() => copy.mock.calls[0]?.[0]).toBe("red\nneedle\n");
  await expect.poll(said).toBe("Copied output");
  // Copied again, it is said again: the text clears before it returns.
  const region = document.querySelector("output");
  let announced = 0;
  const watcher = new MutationObserver(() => {
    if (region?.textContent === "Copied output") announced += 1;
  });
  if (region) watcher.observe(region, { childList: true, characterData: true, subtree: true });
  await page.getByRole("button", { name: "Copy output" }).click();
  await expect.poll(() => announced).toBe(1);
  watcher.disconnect();
});

it("applies only the Find for the query as it is when the worker answers", async () => {
  // The worker's code in this thread, its answers to searches held.
  const core = new FinderCore();
  const held: (() => void)[] = [];
  const searches: string[] = [];
  const runner: MakeRunner = (reply) => ({
    post: (message) => {
      if (message.type === "search") {
        searches.push(message.source);
        held.push(() => core.handle(message, reply));
      } else core.handle(message, reply);
    },
    terminate: () => {},
  });
  await render(
    <OutputViewer
      client={client()}
      output={OUTPUT}
      title="make"
      copy={async () => {}}
      onUnlock={() => {}}
      onClose={() => {}}
      findRunner={runner}
    />,
  );
  const field = page.getByRole("searchbox", { name: "Find in output" });
  await expect.element(field).toHaveFocus();
  await field.fill("needle");
  await userEvent.keyboard("{Enter}");
  await expect.poll(() => searches.length).toBe(1);
  // The query changes, and is asked for, before the worker answers.
  await field.fill("absent");
  await userEvent.keyboard("{Enter}");
  for (const answer of held.splice(0)) answer();
  // The answer for "needle" applies nothing; the latest query runs.
  await expect.poll(() => searches).toEqual(["needle", "absent"]);
  for (const answer of held.splice(0)) answer();
  await expect.poll(said).toBe("No match");
});

it("says when the clipboard refused the output", async () => {
  await render(
    <OutputViewer
      client={client()}
      output={OUTPUT}
      title="make"
      copy={async () => {
        throw new Error("Clipboard unavailable");
      }}
      onUnlock={() => {}}
      onClose={() => {}}
    />,
  );
  await expect.element(page.getByText("21 B · exit 3")).toBeVisible();
  await page.getByRole("button", { name: "Copy output" }).click();
  await expect.element(page.getByRole("alert")).toHaveTextContent("Clipboard unavailable");
  expect(said()).not.toBe("Copied output");
});

it("asks for the vault; opened again, it reads", async () => {
  let locked = true;
  const base = client();
  const reading = client({
    read: async (...args) => {
      if (locked)
        throw new SessionCommandError({ code: "vault_locked", message: "vault is locked" });
      return base.read(...args);
    },
  });
  const unlock = vi.fn<() => void>(() => {
    locked = false;
  });
  const viewer = (key: number) => (
    <OutputViewer
      key={key}
      client={reading}
      output={OUTPUT}
      title="make"
      copy={async () => {}}
      onUnlock={unlock}
      onClose={() => {}}
    />
  );
  const screen = await render(viewer(1));
  // Locked, the keys go to Unlock.
  await expect.element(page.getByRole("button", { name: "Unlock the vault" })).toHaveFocus();
  await page.getByRole("button", { name: "Unlock the vault" }).click();
  expect(unlock).toHaveBeenCalledOnce();
  // The window opens it again once the vault is open.
  await screen.rerender(viewer(2));
  await expect.element(page.getByText("21 B · exit 3")).toBeVisible();
});

it("says when the output is gone", async () => {
  await render(
    <OutputViewer
      client={client({
        read: async () => {
          throw new SessionCommandError({ code: "not_found", message: "no such output" });
        },
      })}
      output={OUTPUT}
      title="make"
      copy={async () => {}}
      onUnlock={() => {}}
      onClose={() => {}}
    />,
  );
  await expect.element(page.getByText("Full output no longer kept.")).toBeVisible();
});

it("draws output before a resize at the width it ran at", async () => {
  const records = [
    frame(1, [1, 0, 0, 0, 0, 0, 0, 0, 0, 100, 0, 10, 0]),
    // Column 50 exists only at the first width.
    frame(2, encoded("\u001b[1;50HX")),
    frame(3, [20, 0, 10, 0]),
    frame(2, encoded("\r\nafter")),
    frame(5, [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0]),
  ];
  const screen = await render(
    <OutputViewer
      client={client({
        read: async (_id, _format, onChunk) => {
          for (const record of records) onChunk(Uint8Array.from(record));
          return true;
        },
      })}
      output={OUTPUT}
      title="make"
      copy={async () => {}}
      onUnlock={() => {}}
      onClose={() => {}}
    />,
  );
  const rows = () => [
    ...(screen.container.ownerDocument.querySelector(".xterm-rows")?.children ?? []),
  ];
  // The first part is drawn at 100 columns: the X at column 50, where at
  // 20 it would sit at the end of the first row.
  await expect.element(page.getByText(/part 1 of 2$/u)).toBeVisible();
  await expect.poll(() => rows()[0]?.textContent?.indexOf("X")).toBe(49);
  expect(rows().some((row) => row.textContent?.includes("after"))).toBe(false);
  // The new width starts the next part, drawn at it.
  await page.getByRole("button", { name: "Later part" }).click();
  await expect.element(page.getByText(/part 2 of 2$/u)).toBeVisible();
  await expect.poll(() => rows().some((row) => row.textContent?.includes("after"))).toBe(true);
  expect(rows().every((row) => (row.textContent ?? "").trimEnd().length <= 20)).toBe(true);
});

/** A whole output of `text`, drawn at `cols`, as records in pieces of the size a channel sends. */
function recordsOf(text: string, cols: number): Uint8Array<ArrayBuffer>[] {
  const bytes = new TextEncoder().encode(text);
  const records = [frame(1, [1, 0, 0, 0, 0, 0, 0, 0, 0, cols, 0, 10, 0])];
  for (let at = 0; at < bytes.length; at += 60_000) {
    records.push(frame(2, [...bytes.subarray(at, at + 60_000)]));
  }
  records.push(frame(5, [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0]));
  return records;
}

/** The pane's find worker's code in this thread, and each search's answer. */
function answering(): { runner: MakeRunner; answers: FoundPage[] } {
  const core = new FinderCore();
  const answers: FoundPage[] = [];
  const runner: MakeRunner = (reply) => ({
    post: (message) =>
      core.handle(message, (answer) => {
        if (answer.type === "found") answers.push(answer);
        reply(answer);
      }),
    terminate: () => {},
  });
  return { runner, answers };
}

/** The viewer over `records`, and the text of the rows it shows. */
async function viewing(records: Uint8Array<ArrayBuffer>[], findRunner?: MakeRunner) {
  const screen = await render(
    <OutputViewer
      client={client({
        read: async (_id, _format, onChunk) => {
          for (const record of records) onChunk(record);
          return true;
        },
      })}
      output={{ ...OUTPUT, bytes: records.reduce((n, record) => n + record.length, 0) }}
      title="seq"
      copy={async () => {}}
      onUnlock={() => {}}
      onClose={() => {}}
      {...(findRunner ? { findRunner } : {})}
    />,
  );
  const rows = () => screen.container.ownerDocument.querySelector(".xterm-rows")?.textContent ?? "";
  return rows;
}

it("keeps the first line of a line that wraps past the scrollback in a narrow pane", async () => {
  // At 32 columns the long line takes 60,000 rows.
  const rows = await viewing(
    recordsOf(`FIRST-LINE\r\n${"x".repeat(1_920_000)}\r\nLAST-LINE\r\n`, 32),
  );
  const field = page.getByRole("searchbox", { name: "Find in output" });
  await expect.element(field).toHaveFocus();
  await expect.poll(rows).toContain("FIRST-LINE");
  await field.fill("last-line");
  await userEvent.keyboard("{Enter}");
  await expect.poll(rows, { timeout: FIRST_REPLY_MS }).toContain("LAST-LINE");
  await field.fill("first-line");
  await userEvent.keyboard("{Enter}");
  await expect.poll(rows).toContain("FIRST-LINE");
  expect(said()).not.toBe("No match");
});

it("keeps the first line when repeats wrap it past the scrollback in a narrow pane", async () => {
  // Each group draws 128 cells: at 32 columns, 60,000 rows with no line end.
  const rows = await viewing(
    recordsOf(`FIRST\r\n${"x\u001b[127b".repeat(15_000)}\r\nLAST-LINE\r\n`, 32),
  );
  const field = page.getByRole("searchbox", { name: "Find in output" });
  await expect.element(field).toHaveFocus();
  await expect.poll(rows).toContain("FIRST");
  await field.fill("last-line");
  await userEvent.keyboard("{Enter}");
  await expect.poll(rows, { timeout: FIRST_REPLY_MS }).toContain("LAST-LINE");
  await field.fill("first");
  await userEvent.keyboard("{Enter}");
  await expect.poll(rows).toContain("FIRST");
  expect(said()).not.toBe("No match");
});

it("keeps the first line when cursor moves wrap it past the scrollback", async () => {
  // To column 32 of 32, then two characters, the second wrapping: 60,000 rows.
  const rows = await viewing(
    recordsOf(`FIRST\r\n${"\u001b[32Gxx".repeat(60_000)}\r\nLAST-LINE\r\n`, 32),
  );
  const field = page.getByRole("searchbox", { name: "Find in output" });
  await expect.element(field).toHaveFocus();
  await expect.poll(rows).toContain("FIRST");
  await field.fill("last-line");
  await userEvent.keyboard("{Enter}");
  await expect.poll(rows, { timeout: FIRST_REPLY_MS }).toContain("LAST-LINE");
  await field.fill("first");
  await userEvent.keyboard("{Enter}");
  await expect.poll(rows).toContain("FIRST");
  expect(said()).not.toBe("No match");
});

it("keeps the first line when tabs past cleared stops wrap it past the scrollback", async () => {
  // Stops cleared: each tab goes to column 32 of 32, and the second x wraps.
  const rows = await viewing(
    recordsOf(`FIRST\r\n${"\u001b[3g\r\txx".repeat(60_000)}\r\nLAST-LINE\r\n`, 32),
  );
  const field = page.getByRole("searchbox", { name: "Find in output" });
  await expect.element(field).toHaveFocus();
  await expect.poll(rows).toContain("FIRST");
  await field.fill("last-line");
  await userEvent.keyboard("{Enter}");
  await expect.poll(rows, { timeout: FIRST_REPLY_MS }).toContain("LAST-LINE");
  await field.fill("first");
  await userEvent.keyboard("{Enter}");
  await expect.poll(rows).toContain("FIRST");
  expect(said()).not.toBe("No match");
});

it("draws a later part in the state the parts before leave, tab stops included", async () => {
  // Stops cleared once; 40,000 rows of tabs to the last column fill a part.
  // In the second, each * takes the last column and the word after it
  // wraps: with the terminal's own stops, xxxxxx would overwrite UNIQUE.
  const fill = "\r\txx".repeat(40_000);
  const rows = await viewing(
    recordsOf(`\u001b[3g${fill}\r\t*UNIQUE\r\t*xxxxxx${fill}\r\nEND\r\n`, 32),
  );
  const field = page.getByRole("searchbox", { name: "Find in output" });
  await expect.element(field).toHaveFocus();
  await expect.element(page.getByText(/part 1 of 3$/u)).toBeVisible();
  // Drawn on from the part before.
  await field.fill("unique");
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByText(/part 2 of 3$/u)).toBeVisible();
  await expect.poll(rows).toContain("UNIQUE");
  expect(said()).not.toBe("No match");
  // Drawn anew, after the parts before it are read again for their state.
  await page.getByRole("button", { name: "Later part" }).click();
  await expect.element(page.getByText(/part 3 of 3$/u)).toBeVisible();
  await page.getByRole("button", { name: "Earlier part" }).click();
  await expect.element(page.getByText(/part 2 of 3$/u)).toBeVisible();
  await expect.poll(rows).toContain("UNIQUE");
});

it("restores a cursor saved in an earlier part as the terminal did", async () => {
  // Saved on the row before the last of the first part. The second part
  // writes UNIQUE on the bottom row and restores the cursor to the row
  // above it for xxxxxx: on the wrong row, xxxxxx would overwrite UNIQUE.
  const { runner, answers } = answering();
  const rows = await viewing(
    recordsOf(
      `${"\r\n".repeat(9_999)}\u001b7\r\n\u001b[10;1HUNIQUE\u001b8xxxxxx${"\r\n".repeat(10_001)}END\r\n`,
      32,
    ),
    runner,
  );
  const field = page.getByRole("searchbox", { name: "Find in output" });
  await expect.element(field).toHaveFocus();
  await expect.element(page.getByText(/part 1 of 3$/u)).toBeVisible();
  // Drawn on from the part before: searched in the first part, then found
  // in the second.
  await field.fill("unique");
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByText(/part 2 of 3$/u)).toBeVisible();
  await expect.poll(rows).toContain("UNIQUE");
  await expect.poll(() => answers.length).toBe(2);
  const unique = answers[1]?.currentHit?.line ?? -1;
  expect(unique).toBeGreaterThan(0);
  // xxxxxx is on the row above the part's first, which the part wrote over.
  await field.fill("xxxxxx");
  await userEvent.keyboard("{Enter}");
  await expect.poll(() => answers.length).toBe(3);
  expect(answers[2]?.currentHit?.line).toBe(unique - 1);
  await expect.element(page.getByText(/part 2 of 3$/u)).toBeVisible();
  // Drawn anew, after the part before it is read again.
  await page.getByRole("button", { name: "Later part" }).click();
  await expect.element(page.getByText(/part 3 of 3$/u)).toBeVisible();
  await page.getByRole("button", { name: "Earlier part" }).click();
  await expect.element(page.getByText(/part 2 of 3$/u)).toBeVisible();
  await expect.poll(rows).toContain("UNIQUE");
  await field.fill("unique");
  await userEvent.keyboard("{Enter}");
  await expect.poll(() => answers.length).toBe(4);
  expect(answers[3]?.currentHit?.line).toBe(unique);
  await field.fill("xxxxxx");
  await userEvent.keyboard("{Enter}");
  await expect.poll(() => answers.length).toBe(5);
  expect(answers[4]?.currentHit?.line).toBe(unique - 1);
  await expect.element(page.getByText(/part 2 of 3$/u)).toBeVisible();
  expect(said()).not.toBe("No match");
});

it("leaves out of a part's Find the rows before it that the part did not write", async () => {
  // EARLIER ends the first part and is on the screen as the second begins;
  // the second writes nothing over it.
  const rows = await viewing(
    recordsOf(`${"\r\n".repeat(9_999)}EARLIER\r\n${"\r\n".repeat(10_001)}END\r\n`, 32),
  );
  const field = page.getByRole("searchbox", { name: "Find in output" });
  await expect.element(field).toHaveFocus();
  await page.getByRole("button", { name: "Later part" }).click();
  await expect.element(page.getByText(/part 2 of 3$/u)).toBeVisible();
  await field.fill("earlier");
  await userEvent.keyboard("{Enter}");
  // Found in the part that wrote it, not in the second.
  await expect.element(page.getByText(/part 1 of 3$/u)).toBeVisible();
  await expect.poll(rows).toContain("EARLIER");
  expect(said()).not.toBe("No match");
});

it("keeps the first lines of a long output, and finds both ends", async () => {
  // More lines than the viewer's scrollback holds at once.
  const lines = [
    "FIRST-LINE",
    ...Array.from({ length: 60_000 }, (_, n) => `row ${n}`),
    "LAST-LINE",
  ];
  const rows = await viewing(recordsOf(lines.map((line) => `${line}\r\n`).join(""), 100));
  const field = page.getByRole("searchbox", { name: "Find in output" });
  await expect.element(field).toHaveFocus();
  // The start is drawn, not pushed out by what came after it.
  await expect.poll(rows).toContain("FIRST-LINE");
  await expect.element(page.getByText(/part 1 of \d+/u)).toBeVisible();
  // Find goes on to the part that has the end.
  await field.fill("last-line");
  await userEvent.keyboard("{Enter}");
  await expect.poll(rows, { timeout: FIRST_REPLY_MS }).toContain("LAST-LINE");
  await expect.element(page.getByText(/part (\d+) of \1$/u)).toBeVisible();
  // And round again to the start.
  await field.fill("first-line");
  await userEvent.keyboard("{Enter}");
  await expect.poll(rows).toContain("FIRST-LINE");
  await expect.element(page.getByText(/part 1 of \d+$/u)).toBeVisible();
  expect(said()).not.toBe("No match");
  // The parts go one by one too.
  await page.getByRole("button", { name: "Later part" }).click();
  await expect.element(page.getByText(/part 2 of \d+$/u)).toBeVisible();
  await expect.poll(rows).toContain("row 9999");
});
