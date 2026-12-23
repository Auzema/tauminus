// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

import { describe, expect, test } from "vitest";

import {
  type Mark,
  agentMark,
  forgeMark,
  productMark,
  linuxMark,
  osMark,
  shellMark,
  vsCodeMark,
} from "./brand.ts";

const desktop = join(import.meta.dirname, "..", "..");
const logos = join(desktop, "public", "logos");

describe("osMark", () => {
  test.each([
    ["Windows", "Windows", "/logos/windows.svg"],
    ["Windows 11 Pro", "Windows", "/logos/windows.svg"],
    ["macOS", "macOS", "/logos/apple.svg"],
    ["macOS 15.2", "macOS", "/logos/apple.svg"],
    ["Mac OS X", "macOS", "/logos/apple.svg"],
    // The preflight check reports a Mac as uname -s does.
    ["Darwin", "macOS", "/logos/apple.svg"],
    ["Ubuntu 24.04 LTS", "Ubuntu", "/logos/ubuntu.svg"],
    ["Debian GNU/Linux 12", "Debian", "/logos/debian.svg"],
    ["Alpine Linux v3.20", "Alpine Linux", "/logos/alpinelinux.svg"],
    ["Raspberry Pi OS", "Raspberry Pi OS", "/logos/raspberrypi.svg"],
    ["  windows ", "Windows", "/logos/windows.svg"],
  ])("%s shows the %s mark", (os, label, src) => {
    expect(osMark(os)).toMatchObject({ label, src });
  });

  test.each([undefined, "", "   ", "Linux", "FreeBSD", "SunOS", "Kubuntu", "my windows box"])(
    "%j has no mark, so the row keeps its generic icon",
    (os) => {
      expect(osMark(os)).toBeUndefined();
    },
  );

  test("a mark that would vanish on the dark theme takes the text color there", () => {
    // The tone names a token; the token's dark value is in tokens.css.
    expect(osMark("Debian")).toMatchObject({ mono: true, tone: "debian" });
    expect(osMark("macOS")).toMatchObject({ mono: true });
    expect(osMark("macOS")?.tone).toBeUndefined();
    expect(osMark("Windows")?.mono).toBeUndefined();
  });
});

describe("agentMark", () => {
  test.each([
    ["Claude Code", "/logos/claude.svg"],
    ["Codex", "/logos/codex.svg"],
    ["OpenCode", "/logos/opencode.svg"],
    ["Hermes", "/logos/hermes.svg"],
    ["oh-my-pi", "/logos/omp.svg"],
    ["Pi", "/logos/pi.svg"],
    ["Cursor", "/logos/cursor.svg"],
  ])("%s has its mark", (agent, src) => {
    expect(agentMark(agent)?.src).toBe(src);
  });

  test.each([undefined, "Gemini CLI", "Custom", "Agent", "claude-code", "toString", "__proto__"])(
    "%j has none: the caller's fallback shows",
    (agent) => {
      expect(agentMark(agent)).toBeUndefined();
    },
  );
});

describe("productMark", () => {
  test("gives a catalog product the mark of its display name", () => {
    for (const [id, name] of [
      ["claude-code", "Claude Code"],
      ["codex", "Codex"],
      ["opencode", "OpenCode"],
      ["hermes", "Hermes"],
      ["omp", "oh-my-pi"],
      ["pi", "Pi"],
      ["cursor", "Cursor"],
    ] as const) {
      expect(productMark(id)).toBeDefined();
      expect(productMark(id)).toBe(agentMark(name));
    }
  });

  test("gives no mark to a product without one, an unknown id or an inherited key", () => {
    for (const id of ["gemini-cli", "goose", "Claude Code", "toString", "", undefined]) {
      expect(productMark(id)).toBeUndefined();
    }
  });
});

describe("forgeMark", () => {
  test.each([
    ["github", "GitHub", undefined],
    ["gitlab", "GitLab", "gitlab"],
    ["bitbucket", "Bitbucket", "bitbucket"],
  ] as const)("%s shows the %s mark", (forge, label, tone) => {
    expect(forgeMark(forge)).toMatchObject({ label, mono: true });
    expect(forgeMark(forge)?.tone).toBe(tone);
  });

  test("a project without a forge has none", () => {
    expect(forgeMark(null)).toBeUndefined();
    expect(forgeMark(undefined)).toBeUndefined();
  });
});

describe("the vendored files", () => {
  const marks: Mark[] = [
    ...["Windows", "macOS", "Ubuntu", "Debian", "Alpine", "Raspberry Pi"].map((os) => osMark(os)),
    ...["Claude Code", "Codex", "OpenCode", "Hermes", "oh-my-pi", "Pi", "Cursor"].map((agent) =>
      agentMark(agent),
    ),
    ...(["github", "gitlab", "bitbucket"] as const).map((forge) => forgeMark(forge)),
    linuxMark,
    vsCodeMark,
    shellMark("pwsh"),
  ].filter((mark) => mark !== undefined);

  test("every mark is a bundled SVG, never a URL", () => {
    expect(marks).toHaveLength(19);
    for (const mark of marks) {
      expect(mark.src).toMatch(/^\/logos\/[a-z]+\.svg$/u);
      expect(existsSync(join(desktop, "public", mark.src))).toBe(true);
    }
  });

  test("every file is a mark, and each one from a vendor has its license in REUSE.toml", () => {
    const files = readdirSync(logos).toSorted();
    expect(files).toEqual(marks.map((mark) => mark.src.slice("/logos/".length)).toSorted());
    const reuse = readFileSync(join(desktop, "..", "..", "REUSE.toml"), "utf8");
    // Drawn for Tauminus, so they keep the default annotation.
    const own = new Set(["windows.svg", "powershell.svg"]);
    for (const file of files) {
      expect({ file, annotated: reuse.includes(`"apps/desktop/public/logos/${file}"`) }).toEqual({
        file,
        annotated: !own.has(file),
      });
    }
  });

  test("every one-color tone is a token in each theme", () => {
    const tokens = readFileSync(join(desktop, "src", "design", "tokens.css"), "utf8");
    const tones = new Set(marks.flatMap((mark) => (mark.tone ? [mark.tone] : [])));
    expect(tones.size).toBeGreaterThan(0);
    for (const tone of tones) {
      // :root, the dark media query, .dark and .light.
      expect(tokens.match(new RegExp(`--tm-mark-${tone}:`, "gu"))).toHaveLength(4);
    }
  });
});

describe("shellMark", () => {
  test.each([
    "pwsh",
    "powershell",
    "PowerShell",
    "Windows PowerShell",
    "C:\\Program Files\\PowerShell\\7\\pwsh.exe",
    "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
    "/usr/bin/pwsh",
    "pwsh -NoLogo",
  ])("%j is PowerShell", (name) => {
    expect(shellMark(name)).toMatchObject({ label: "PowerShell", src: "/logos/powershell.svg" });
  });

  test.each([undefined, "", "cmd", "bash", "zsh", "pwsh-preview-notes", "my powershell tab"])(
    "%j keeps the generic terminal icon",
    (name) => {
      expect(shellMark(name)).toBeUndefined();
    },
  );
});
