// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Rules of docs/design.md that source text can break without a component
// test noticing: one icon adapter, named icon buttons, one infinite
// animation, durations from tokens.

import { readdirSync, readFileSync } from "node:fs";
import { join, relative, sep } from "node:path";

import { describe, expect, test } from "vitest";

import { iconButtonsWithoutLabel } from "./audit.ts";

const src = join(import.meta.dirname, "..");
const design = import.meta.dirname;

// Share one snapshot across source, motion and accessibility checks.
const paths = readdirSync(src, { recursive: true, withFileTypes: true })
  .filter((entry) => entry.isFile() && /\.(?:tsx?|css)$/u.test(entry.name))
  .map((entry) => join(entry.parentPath, entry.name));
function files(dir: string, ext: RegExp) {
  return paths.filter((path) => path.startsWith(dir + sep) && ext.test(path));
}

/** This file names the patterns it checks for, so it is not scanned for them. */
const self = import.meta.filename;
const snapshot = new Map(paths.map((path) => [path, readFileSync(path, "utf8")] as const));
const read = (path: string) => snapshot.get(path) ?? readFileSync(path, "utf8");
const rel = (path: string) => relative(src, path);

describe("icon adapter", () => {
  test("the lint rule forbids the package everywhere except the adapter", () => {
    const config = read(join(src, "..", "oxlint.config.ts"));
    expect(config).toContain('group: ["@hugeicons/**"]');
    expect(config).toMatch(
      /files: \["src\/design\/icons\.tsx"\],\s*rules: \{ "no-restricted-imports": "off" \}/u,
    );
  });

  test("no file requires the package", () => {
    const offenders = files(src, /\.(?:ts|tsx)$/u)
      .filter((path) => path !== self)
      .filter((path) => /require\(\s*["']@hugeicons\//u.test(read(path)))
      .map(rel);
    expect(offenders).toEqual([]);
    const config = read(join(src, "..", "oxlint.config.ts"));
    expect(config).toContain('"typescript/no-require-imports": "error"');
  });

  test("the adapter sticks to licensed named Hugeicons imports", () => {
    const adapter = read(join(design, "icons.tsx"));
    expect(adapter).toMatch(/import\s*\{[\w,\s]+\}\s*from "@hugeicons\/core-free-icons"/u);
    expect(adapter).not.toMatch(/import\s*(?:\*|\()/u);
    expect(read(join(src, "..", "public", "THIRD-PARTY-NOTICES.txt"))).toContain(
      read(join(src, "..", "node_modules", "@hugeicons", "core-free-icons", "LICENSE.md")).trim(),
    );
  });
});

describe("icon-only buttons", () => {
  test("the source check flags an IconButton without a label", () => {
    expect(iconButtonsWithoutLabel("<IconButton icon={<X />} onClick={f} />")).toEqual([1]);
    expect(iconButtonsWithoutLabel("<div>\n<IconButton\n  icon={<X />}\n/></div>")).toEqual([2]);
    expect(iconButtonsWithoutLabel('<IconButton label="Close" icon={<X />} />')).toEqual([]);
    expect(iconButtonsWithoutLabel("<IconButton\n label={name}\n icon={i} />")).toEqual([]);
  });

  test("labels must be explicit and nonblank even with spread props", () => {
    for (const attrs of [
      'label=""',
      'label="  "',
      'label={" "}',
      "label={''}",
      "label={undefined}",
      "{...props}",
    ]) {
      expect(iconButtonsWithoutLabel(`<IconButton ${attrs} icon={<X />} />`)).toEqual([1]);
    }
    expect(iconButtonsWithoutLabel("<IconButton {...props} label={name} />")).toEqual([]);
  });

  test("the source check is not fooled by a > inside a prop", () => {
    expect(iconButtonsWithoutLabel("<IconButton icon={<X />} onClick={() => f()} />")).toEqual([1]);
    expect(
      iconButtonsWithoutLabel(
        '<IconButton\n  icon={<X />}\n  onClick={(e) => a > b}\n  label="Close"\n/>',
      ),
    ).toEqual([]);
    expect(
      iconButtonsWithoutLabel(
        '<IconButton label="Go" icon={<Arrow direction={a > b ? 1 : 2} />} />',
      ),
    ).toEqual([]);
    expect(iconButtonsWithoutLabel('<IconButton title="label=x" icon={<X />} />')).toEqual([1]);
    expect(iconButtonsWithoutLabel("<IconButtonGroup />")).toEqual([]);
  });

  test("no source file renders an IconButton without a label", () => {
    const offenders = files(src, /\.tsx$/u)
      .filter((path) => !path.endsWith(".test.tsx"))
      .flatMap((path) => iconButtonsWithoutLabel(read(path)).map((line) => `${rel(path)}:${line}`));
    expect(offenders).toEqual([]);
  });
});

/** Declarations of every rule, with comments removed. */
function declarations(css: string): { selector: string; prop: string; value: string }[] {
  const text = css.replaceAll(/\/\*[\s\S]*?\*\//gu, "");
  const out: { selector: string; prop: string; value: string }[] = [];
  for (const block of text.matchAll(/([^{}]+)\{([^{}]*)\}/gu)) {
    const selector = (block[1] ?? "").trim();
    for (const decl of (block[2] ?? "").split(";")) {
      const colon = decl.indexOf(":");
      if (colon < 0) continue;
      out.push({
        selector,
        prop: decl.slice(0, colon).trim(),
        value: decl.slice(colon + 1).trim(),
      });
    }
  }
  return out;
}

const stylesheets = files(src, /\.css$/u);

describe("motion", () => {
  const infinite = stylesheets.flatMap((path) =>
    declarations(read(path))
      .filter(
        (d) => /^animation(?:-iteration-count)?$/u.test(d.prop) && /\binfinite\b/u.test(d.value),
      )
      .map((d) => ({ path: rel(path), selector: d.selector, prop: d.prop, value: d.value })),
  );

  test("the only infinite CSS animation is the busy spinner", () => {
    expect(infinite).toHaveLength(1);
    expect(infinite[0]?.selector).toBe(".tm-spinner .tm-spinner-arc");
    expect(infinite[0]?.value).toBe("tm-spin 1s linear infinite");
  });

  test("no script or markup starts a repeating animation either", () => {
    const utilities =
      /\banimate-(?:spin|pulse|ping|bounce)\b|animationIterationCount|iterations:\s*(?:Infinity|Number\.POSITIVE_INFINITY)/u;
    const offenders = files(src, /\.(?:tsx|ts)$/u)
      .filter((path) => !path.endsWith(".test.ts") && !path.endsWith(".test.tsx"))
      .filter((path) => utilities.test(read(path)))
      .map(rel);
    expect(offenders).toEqual([]);
  });

  test("the spinner keyframes change transform and nothing else", () => {
    const css = read(join(design, "primitives.css")).replaceAll(/\/\*[\s\S]*?\*\//gu, "");
    const frames = /@keyframes tm-spin\s*\{([\s\S]*?\}\s*)\}/u.exec(css)?.[1] ?? "";
    const props = [...frames.matchAll(/([a-z-]+)\s*:/gu)].map((m) => m[1]);
    expect(props).toEqual(["transform"]);
  });

  test("the spinner is 16 px or less, and the arc is absent under reduced motion", () => {
    const decls = declarations(read(join(design, "primitives.css")));
    const size = (selector: string, prop: string) =>
      decls.filter((d) => d.selector === selector && d.prop === prop).map((d) => d.value);
    expect(size(".tm-spinner", "width")).toEqual(["16px"]);
    expect(size(".tm-spinner", "height")).toEqual(["16px"]);
    expect(size(".tm-spinner svg", "width")).toEqual(["16px"]);
    const css = read(join(design, "primitives.css"));
    expect(css).toMatch(
      /@media \(prefers-reduced-motion: reduce\) \{\s*\.tm-spinner \.tm-spinner-arc \{\s*display: none;\s*animation-name: none;/u,
    );
    expect(css).toMatch(
      /:root\[data-motion="reduced"\] \.tm-spinner \.tm-spinner-arc \{\s*display: none;\s*animation-name: none;/u,
    );
    // Never positioned over its surroundings.
    expect(
      decls.filter((d) => d.selector.startsWith(".tm-spinner") && d.prop === "position"),
    ).toEqual([]);
  });

  test("primitives take every duration from a token, except the spinner's turn", () => {
    const offenders = declarations(read(join(design, "primitives.css")))
      .filter((d) => /^(?:transition|animation)(?:-duration)?$/u.test(d.prop))
      .filter((d) => /(?<![\w-])\d*\.?\d+m?s\b/u.test(d.value))
      .filter((d) => d.selector !== ".tm-spinner .tm-spinner-arc");
    expect(offenders).toEqual([]);
  });

  test("under reduced motion transitions stop too, not only animations", () => {
    const css = read(join(design, "primitives.css"));
    const block =
      /@media \(prefers-reduced-motion: reduce\) \{(\s*\.tm-dialog,[\s\S]*?)\n  \}\n/u.exec(
        css,
      )?.[1] ?? "";
    expect(block).toMatch(/\.tm-btn,[\s\S]*?\.tm-switch > span,[\s\S]*?\{\s*transition: none;/u);
    expect(block).toMatch(/\.tm-dialog,[\s\S]*?animation: none;/u);
  });

  test("touch targets come from the fixed tokens", () => {
    const css = read(join(design, "primitives.css"));
    const coarse = /@media \(pointer: coarse\) \{([\s\S]*?)\n  \}\n/u.exec(css)?.[1] ?? "";
    expect(coarse).toContain("var(--tm-touch-target)");
    expect(coarse).toContain("var(--tm-touch-field-text)");
    expect(coarse).not.toMatch(/\b(?:height|width|min-height|min-width|font-size):\s*\d+px/u);
    for (const cls of [
      ".tm-btn",
      ".tm-icon-btn",
      ".tm-input",
      ".tm-select",
      ".tm-menu-item",
      ".tm-select-opt",
      ".tm-switch",
      ".tm-choice",
    ]) {
      expect(coarse).toContain(cls);
    }
  });

  test("the spinner's development check is gated by import.meta.env.DEV", () => {
    expect(read(join(design, "Button.tsx"))).toMatch(
      /import\.meta\.env\.DEV && el\?\.closest\(TERMINAL_SURFACE\)/u,
    );
  });

  test("pressed states use the pressed token and focus rings stay inset on rows", () => {
    const css = read(join(design, "primitives.css"));
    expect(css).toMatch(
      /\.tm-btn:active:not\(:disabled, \[aria-disabled="true"\]\) \{\s*background: var\(--tm-pressed\)/u,
    );
    expect(css).toMatch(
      /\.tm-menu-item:focus-visible,\s*\.tm-menu:focus-visible \{\s*outline: none/u,
    );
    expect(css).toMatch(/\.tm-select-opt\.tm-hi \{\s*background: var\(--tm-hover\)/u);
    expect(css).toMatch(
      /\.tm-switch \{[^}]*border: 1px solid var\(--tm-switch-off\)[^}]*background: var\(--tm-switch-off\)/u,
    );
  });

  test("fields share a stable fill and keyboard outline", () => {
    const css = read(join(design, "primitives.css"));
    expect(css).toMatch(/\.tm-input,\s*\.tm-select \{[^}]*background: var\(--tm-field-bg\)/u);
    expect(css).not.toMatch(/\.tm-input\[type="search"\][^{}]*\{[^}]*background:/u);
    expect(css).toMatch(
      /:root:not\(\[data-pointer-focus\]\)[^{]+:focus-visible \{\s*outline: var\(--tm-focus-ring\)/u,
    );
    expect(css).not.toMatch(
      /\.tm-(?:input|select)(?:\[type="search"\])?(?::focus(?:-visible)?|\[aria-expanded="true"\])[^{}]*\{[^}]*(?:background|border-color):/u,
    );
    expect(read(join(design, "tokens.css"))).toMatch(
      /--tm-fill: color-mix\(in oklch, var\(--tm-text\) 7%, transparent\)/u,
    );
  });

  test("focus in the primitives is the ring token, never an ad hoc color", () => {
    const css = read(join(design, "primitives.css"));
    expect(css).toContain("outline: var(--tm-focus-ring);");
    expect(css).not.toMatch(/outline[^;]*(?:accent|primary|blue)/u);
    expect(css).not.toMatch(/box-shadow:[^;]*--tm-(?:accent|primary)/u);
  });
});

describe("source files", () => {
  // Built at run time, so the license scanner sees only each file's real header.
  const spdx = "SP".concat("DX");
  const sources = files(design, /\.(?:ts|tsx|css)$/u).filter((path) => path !== self);
  test("every file under design starts with the SPDX header", () => {
    const missing = sources.filter((path) => {
      const head = read(path).slice(0, 400);
      return !(
        new RegExp(`${spdx}-FileCopyrightText: 2026 Tauminus contributors`, "u").test(head) &&
        new RegExp(`${spdx}-License-Identifier: GPL-3.0-or-later`, "u").test(head)
      );
    });
    expect(missing.map(rel)).toEqual([]);
  });

  test("prose in the primitives has no em dash and no middle-dot connector", () => {
    const offenders = sources.filter((path) => /—| · /u.test(read(path))).map(rel);
    expect(offenders).toEqual([]);
  });
});
