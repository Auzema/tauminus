// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Vendor marks of agent CLIs, host operating systems and Git forges, kept in
// public/logos. They are their owners' trademarks, shown only to say which
// CLI, system or forge a row refers to. Rows draw them through BrandMark and
// AgentIcon (BrandMark.tsx), never from a file path of their own.
//
// Sources (licenses in REUSE.toml and public/THIRD-PARTY-NOTICES.txt):
// - Claude, Codex, Cursor, Hermes Agent: @lobehub/icons-static-svg 1.107.0
//   (MIT), the files claude-color, codex-color, cursor and hermesagent with
//   their width, height and style attributes left out.
// - OpenCode: the inner <svg> of services/site/public/favicon.svg in
//   anomalyco/opencode (MIT), as opencode.ai/favicon.svg serves it.
// - oh-my-pi: site/public/favicon.svg in can1357/oh-my-pi (MIT), unchanged.
// - Pi: pi.dev/logo-auto.svg, the logo of earendil-works/pi (MIT), unchanged.
// - Linux, Ubuntu, Debian, Alpine Linux, Apple, Raspberry Pi, GitHub, GitLab,
//   Bitbucket: simple-icons 16.39.0 (CC0-1.0), unchanged; their brand hex is
//   a --tm-mark-* token in tokens.css.
// - Windows: four panes in #0078D4, drawn for Tauminus.
// - PowerShell: a prompt (`>_`) on blue, drawn for Tauminus.

/** A vendor mark and what it stands for. */
export interface Mark {
  /** The bundled file. */
  readonly src: string;
  /** The vendor's name for it, as a person reads it. */
  readonly label: string;
  /**
   * A one-color mark, painted through a CSS mask so it takes `tone` or the
   * text color. Without `mono` the file keeps its own colors.
   */
  readonly mono?: boolean;
  /** The color token of a one-color mark, `--tm-mark-<tone>`; the text color without one. */
  readonly tone?: string;
}

const mark = (file: string, label: string, extra: Omit<Mark, "src" | "label"> = {}): Mark => ({
  src: `/logos/${file}.svg`,
  label,
  ...extra,
});

/** Unmodified stable action mark from https://code.visualstudio.com/brand. */
export const vsCodeMark = mark("vscode", "Visual Studio Code");

/** This computer when no distribution was identified. */
export const linuxMark = mark("linux", "Linux", { mono: true });

/** Agent CLIs by the name the agents list shows (`cliName`). */
const AGENT_MARKS: Readonly<Record<string, Mark>> = {
  "Claude Code": mark("claude", "Claude Code"),
  Codex: mark("codex", "Codex"),
  OpenCode: mark("opencode", "OpenCode"),
  Hermes: mark("hermes", "Hermes Agent", { mono: true }),
  "oh-my-pi": mark("omp", "oh-my-pi"),
  Pi: mark("pi", "Pi"),
  Cursor: mark("cursor", "Cursor", { mono: true }),
};

/** The same marks by the agent catalog's stable product id (`claude-code`, `omp`). */
const PRODUCT_MARKS: Readonly<Record<string, Mark | undefined>> = {
  "claude-code": AGENT_MARKS["Claude Code"],
  codex: AGENT_MARKS["Codex"],
  opencode: AGENT_MARKS["OpenCode"],
  hermes: AGENT_MARKS["Hermes"],
  omp: AGENT_MARKS["oh-my-pi"],
  pi: AGENT_MARKS["Pi"],
  cursor: AGENT_MARKS["Cursor"],
};

/** The mark of a catalog product by its stable id, or `undefined` for one without a mark. */
export function productMark(id: string | undefined): Mark | undefined {
  return id !== undefined && Object.hasOwn(PRODUCT_MARKS, id) ? PRODUCT_MARKS[id] : undefined;
}

/** The mark of an agent CLI, or `undefined` for one without a mark (Gemini CLI, a custom command). */
export function agentMark(agent: string | undefined): Mark | undefined {
  return agent !== undefined && Object.hasOwn(AGENT_MARKS, agent) ? AGENT_MARKS[agent] : undefined;
}

const OS_MARKS: readonly (readonly [name: RegExp, mark: Mark, distroId?: string])[] = [
  [/^windows/iu, mark("windows", "Windows")],
  // The preflight check reports a Mac as uname does: Darwin.
  [/^(?:macos|mac os|os x|darwin)/iu, mark("apple", "macOS", { mono: true })],
  [/^ubuntu/iu, mark("ubuntu", "Ubuntu", { mono: true, tone: "ubuntu" }), "ubuntu"],
  [/^debian/iu, mark("debian", "Debian", { mono: true, tone: "debian" }), "debian"],
  [/^alpine/iu, mark("alpinelinux", "Alpine Linux", { mono: true, tone: "alpine" }), "alpine"],
  [
    /^raspberry pi/iu,
    mark("raspberrypi", "Raspberry Pi OS", { mono: true, tone: "raspberrypi" }),
    "raspbian",
  ],
];

/** The display name of an exact os-release ID with a bundled mark. */
export function linuxSystemName(id: string | null | undefined): string {
  if (!id) return "Linux";
  return OS_MARKS.find(([, , distroId]) => distroId === id)?.[1].label ?? "Linux";
}

/**
 * The mark of a host's operating system, such as `Windows`, `macOS 15` or
 * `Darwin`, or `undefined` when there is none for it (`Linux`, `FreeBSD`, an
 * unknown system): the row then keeps its generic icon. O(1).
 */
export function osMark(os: string | undefined): Mark | undefined {
  const name = os?.trim();
  if (!name) return undefined;
  return OS_MARKS.find(([pattern]) => pattern.test(name))?.[1];
}

const POWERSHELL = mark("powershell", "PowerShell");

/**
 * The mark of a shell named by its program (`pwsh`, `C:\…\powershell.exe`)
 * or a terminal title (`pwsh`, `Windows PowerShell`): PowerShell has one,
 * other shells keep the generic terminal icon. O(n) in the name's length.
 */
export function shellMark(name: string | undefined): Mark | undefined {
  const program = name?.trim().split(/[\\/]/u).at(-1);
  if (!program) return undefined;
  return /^(?:pwsh|(?:windows )?powershell)(?:\.exe)?(?:\s|$)/iu.test(program)
    ? POWERSHELL
    : undefined;
}

/** The forges the backend reads from a project's `origin` remote. */
type ForgeKind = "github" | "gitlab" | "bitbucket";

const FORGE_MARKS: Readonly<Record<ForgeKind, Mark>> = {
  github: mark("github", "GitHub", { mono: true }),
  gitlab: mark("gitlab", "GitLab", { mono: true, tone: "gitlab" }),
  bitbucket: mark("bitbucket", "Bitbucket", { mono: true, tone: "bitbucket" }),
};

/** The mark of a project's forge; `undefined` without one. */
export function forgeMark(forge: ForgeKind | null | undefined): Mark | undefined {
  return forge ? FORGE_MARKS[forge] : undefined;
}
