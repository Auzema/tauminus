// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readFileSync } from "node:fs";
import { join } from "node:path";

import { describe, expect, it } from "vitest";

import {
  SECRET_PROMPT,
  type Screen,
  afterPrompts,
  atSecretPrompt,
  isPasswordPrompt,
  leftSecretPrompt,
  readLine,
} from "./screen-line.ts";

/** A screen of fixed-width rows; `wrapped` marks rows that continue the one above. */
class FakeScreen implements Screen {
  type: "normal" | "alternate" = "normal";
  rows: { text: string; wrapped: boolean }[] = [{ text: "", wrapped: false }];
  cursorX = 0;
  cursorY = 0;
  baseY = 0;
  readonly cols: number;

  get length(): number {
    return this.rows.length;
  }

  constructor(cols = 20) {
    this.cols = cols;
  }

  getLine(y: number) {
    const row = this.rows[y];
    if (!row) return undefined;
    return {
      isWrapped: row.wrapped,
      translateToString: (trimRight = false, start = 0, end = this.cols) => {
        const text = row.text.padEnd(this.cols).slice(start, end);
        return trimRight ? text.trimEnd() : text;
      },
    };
  }

  /** Writes like a terminal echo: wraps at the edge and moves the cursor. */
  echo(text: string): void {
    for (const char of text) {
      const y = this.baseY + this.cursorY;
      const row = this.rows[y] ?? { text: "", wrapped: false };
      row.text = row.text.padEnd(this.cursorX).slice(0, this.cursorX) + char;
      this.rows[y] = row;
      this.cursorX += 1;
      if (this.cursorX === this.cols) {
        this.rows.push({ text: "", wrapped: true });
        this.cursorX = 0;
        this.cursorY += 1;
      }
    }
  }

  newline(): void {
    this.rows.push({ text: "", wrapped: false });
    this.cursorX = 0;
    this.cursorY += 1;
  }
}

// The lines the domain's `secret_prompt` is tested on too, so the two
// rules cannot drift apart: `yes|<line>|` or `no|<line>|`.
const lines = readFileSync(
  join(import.meta.dirname, "../../../../../crates/tauminus-domain/tests/secret_prompt/lines.txt"),
  "utf8",
)
  .split("\n")
  .filter((entry) => entry && !entry.startsWith("#"))
  .map((entry) => {
    const [expected, ...rest] = entry.split("|");
    return [rest.join("|").slice(0, -1), expected === "yes"] as const;
  });

describe("SECRET_PROMPT", () => {
  it("reads the shared lines", () => expect(lines.length).toBeGreaterThanOrEqual(30));

  it.each(lines)("decides %j as the domain does (%s)", (line, secret) =>
    expect(SECRET_PROMPT.test(line)).toBe(secret),
  );
});

describe("readLine", () => {
  it("reads from the anchor to the end of the wrapped line", () => {
    const screen = new FakeScreen(10);
    screen.echo("$ ");
    const anchor = { line: 0, x: screen.cursorX };
    screen.echo("echo 12345678");
    expect(readLine(screen, anchor)).toEqual({
      anchored: "echo 12345678",
      whole: "$ echo 12345678",
      below: "",
    });
  });

  it("falls back to the whole line when the anchor is elsewhere or after the cursor", () => {
    const screen = new FakeScreen(10);
    screen.echo("out");
    screen.newline();
    screen.echo("$ ls");
    expect(readLine(screen, { line: 0, x: 0 }).anchored).toBe("$ ls");
    expect(readLine(screen, { line: 1, x: 8 }).anchored).toBe("$ ls");
    expect(readLine(screen, undefined).anchored).toBe("$ ls");
  });
});

describe("readLine below the cursor", () => {
  it("reads the rows with text right after the cursor's line", () => {
    const screen = new FakeScreen(10);
    screen.echo("$ ");
    const anchor = { line: 0, x: 2 };
    screen.echo("echo a");
    // zsh shows the rest of a recalled multi-line command below the cursor.
    screen.rows.push({ text: "rm -rf /", wrapped: false }, { text: "", wrapped: false });
    screen.rows.push({ text: "unrelated", wrapped: false });
    expect(readLine(screen, anchor).below).toBe("echo a\nrm -rf /");
  });
});

describe("leftSecretPrompt", () => {
  it("reads the wrapped line a line feed left, not the one the cursor is on", () => {
    const screen = new FakeScreen(10);
    screen.echo("[sudo] password for me: ");
    screen.newline();
    expect(atSecretPrompt(screen)).toBe(false);
    expect(leftSecretPrompt(screen)).toBe(true);
    screen.echo("$ ");
    expect(leftSecretPrompt(screen)).toBe(true);
    screen.newline();
    expect(leftSecretPrompt(screen)).toBe(false);
  });

  it("reads a prompt whose * echoes wrapped onto a row of their own", () => {
    const screen = new FakeScreen(10);
    screen.echo("Password: *****");
    screen.newline();
    expect(screen.rows[1]).toEqual({ text: "*****", wrapped: true });
    expect(leftSecretPrompt(screen)).toBe(true);
  });

  // Its check on the last row must let through every line the rule takes.
  it.each(
    lines.flatMap(([line, secret]) => [8, 13, 40].map((cols) => [line, cols, secret] as const)),
  )("decides %j left at %i columns as the domain does (%s)", (line, cols, secret) => {
    const screen = new FakeScreen(cols);
    screen.echo(line);
    screen.newline();
    expect(leftSecretPrompt(screen)).toBe(secret);
  });

  it("finds no line left on the first row", () => {
    const screen = new FakeScreen(20);
    screen.echo("Password: ");
    expect(atSecretPrompt(screen)).toBe(true);
    expect(leftSecretPrompt(screen)).toBe(false);
  });
});

describe("afterPrompts", () => {
  it("reads what follows each prompt ending", () => {
    expect(afterPrompts("/ # rm -rf /srv")).toEqual(["rm -rf /srv"]);
    expect(afterPrompts("prod> rm -rf /srv")).toEqual(["rm -rf /srv"]);
    expect(afterPrompts("ls")).toEqual([]);
    expect(afterPrompts("$ $ $ $ $ x")).toHaveLength(4);
    expect(afterPrompts("a > b # $ % > rm -rf /srv")[0]).toBe("rm -rf /srv");
  });
});

describe("isPasswordPrompt", () => {
  it("knows sudo's and OpenSSH's prompts, as the backend does", () => {
    for (const line of [
      "[sudo] password for ops: ",
      "[sudo] Passwort für ops: ",
      "ops@db.example's password: ",
      "(ops@db.example) Password: ",
      "ops@[2001:db8::5]'s password: ",
      "ops@code-server's password: ",
    ]) {
      expect([line, isPasswordPrompt(line)]).toEqual([line, true]);
    }
  });

  it("refuses prompts that do not say whose login, other secrets, and lines with typing", () => {
    for (const line of [
      "Password: ",
      "Enter password: ",
      "Password for 'ops@other':",
      "ops@other.example\u2019s password: ",
      "Enter passphrase for key '/home/ops/.ssh/id_ed25519': ",
      "One-time password (OATH) for `ops': ",
      "New password: ",
      "Your password has expired. Change it now? [y/N]? ",
      "Password for 'https://ops@github.com': ",
      "[sudo] password for ops: hunter2",
    ]) {
      expect([line, isPasswordPrompt(line)]).toEqual([line, false]);
    }
  });
});
