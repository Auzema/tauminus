// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Two rules of docs/design.md that a stylesheet can break without any test
// noticing: colors are written only in tokens.css, and no font is fetched.

import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

import { parseSync, Visitor } from "vite";
import { expect, test } from "vitest";

const src = join(import.meta.dirname, "..");

function files(dir: string, ext: RegExp): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return files(path, ext);
    return ext.test(name) ? [path] : [];
  });
}

const NAMED = new Set(
  (
    "aliceblue antiquewhite aqua aquamarine azure beige bisque black blanchedalmond blue blueviolet brown " +
    "burlywood cadetblue chartreuse chocolate coral cornflowerblue cornsilk crimson cyan darkblue darkcyan " +
    "darkgoldenrod darkgray darkgreen darkgrey darkkhaki darkmagenta darkolivegreen darkorange darkorchid " +
    "darkred darksalmon darkseagreen darkslateblue darkslategray darkslategrey darkturquoise darkviolet " +
    "deeppink deepskyblue dimgray dimgrey dodgerblue firebrick floralwhite forestgreen fuchsia gainsboro " +
    "ghostwhite gold goldenrod gray green greenyellow grey honeydew hotpink indianred indigo ivory khaki " +
    "lavender lavenderblush lawngreen lemonchiffon lightblue lightcoral lightcyan lightgoldenrodyellow " +
    "lightgray lightgreen lightgrey lightpink lightsalmon lightseagreen lightskyblue lightslategray " +
    "lightslategrey lightsteelblue lightyellow lime limegreen linen magenta maroon mediumaquamarine " +
    "mediumblue mediumorchid mediumpurple mediumseagreen mediumslateblue mediumspringgreen mediumturquoise " +
    "mediumvioletred midnightblue mintcream mistyrose moccasin navajowhite navy oldlace olive olivedrab " +
    "orange orangered orchid palegoldenrod palegreen paleturquoise palevioletred papayawhip peachpuff peru " +
    "pink plum powderblue purple rebeccapurple red rosybrown royalblue saddlebrown salmon sandybrown " +
    "seagreen seashell sienna silver skyblue slateblue slategray slategrey snow springgreen steelblue tan " +
    "teal thistle tomato turquoise violet wheat white whitesmoke yellow yellowgreen"
  ).split(" "),
);

/** Declarations whose words are names, not colors. */
const NOT_COLOR =
  /^(?:font|font-family|content|animation|animation-name|transition-property|will-change|grid-template-areas|--font[\w-]*)$/u;

/**
 * A reference to a token, with its name dropped and its fallback kept: in
 * `var(--tm-red, red)` the identifier is exempt and `red` is inspected. A url()
 * and a quoted string are removed. Nesting resolves from the inside out.
 */
function withoutRefs(value: string): string {
  let text = value
    .replaceAll(/url\((?:[^()]|\([^()]*\))*\)/gu, " ")
    .replaceAll(/"[^"]*"|'[^']*'/gu, " ");
  // Only the token name is exempt. A fallback, even one with parentheses, stays
  // in the text; the closing parenthesis holds no letters and is harmless.
  text = text.replaceAll(/var\(\s*--[\w-]+\s*,?/gu, " ");
  return text;
}

/** Comments and inline SVG removed: they hold prose and attribute values, not styles. */
function bare(css: string): string {
  return css.replaceAll(/\/\*[\s\S]*?\*\//gu, "").replaceAll(/url\("data:[^"]*"\)/gu, "");
}

const FUNCTIONS = /#[\da-f]{3,8}\b|\b(?:rgba?|hsla?|oklch|oklab|lab|lch|hwb|color)\(/iu;

/** What a stylesheet writes as a color value: a hex, a color function, or a named color. */
function rawColors(css: string): string[] {
  const found: string[] = [];
  const text = bare(css);
  const hit = FUNCTIONS.exec(text);
  if (hit) found.push(hit[0]);
  for (const decl of text.matchAll(/(?:^|[;{\s])(--[\w-]+|[a-z-]+)\s*:\s*([^;{}]+)/giu)) {
    const prop = (decl[1] ?? "").toLowerCase();
    if (NOT_COLOR.test(prop)) continue;
    for (const word of withoutRefs(decl[2] ?? "")
      .toLowerCase()
      .matchAll(/[a-z]+/gu)) {
      if (NAMED.has(word[0])) found.push(`${prop}: ${word[0]}`);
    }
  }
  return found;
}

test("the color check catches hex, functions and named colors", () => {
  expect(rawColors("a { color: red; }")).toEqual(["color: red"]);
  expect(rawColors("a { background: white url(x.png); }")).toEqual(["background: white"]);
  expect(rawColors("a { color: color(srgb 1 0 0); }")).not.toEqual([]);
  expect(rawColors("a { color: #fff; }")).not.toEqual([]);
  expect(rawColors("a { box-shadow: 0 0 0 1px rgb(0 0 0); }")).not.toEqual([]);
  expect(rawColors("a { color: var(--tm-text); border-color: transparent; }")).toEqual([]);
  expect(rawColors("a { background: color-mix(in srgb, var(--a) 40%, transparent); }")).toEqual([]);
  expect(rawColors("/* color(red) is prose */ a { margin: 0; }")).toEqual([]);
  // A token reference is how a component uses the palette, even when its name holds a color word.
  expect(
    rawColors("a { color: var(--tm-red); background: var(--tm-green, var(--tm-amber)); }"),
  ).toEqual([]);
  expect(rawColors("a { font-family: Tahoma, system-ui; }")).toEqual([]);
  // The token name is exempt, its fallback is not, and property names ignore case.
  expect(rawColors("a { color: var(--tm-red); }")).toEqual([]);
  expect(rawColors("a { color: var(--tm-red, red); }")).toEqual(["color: red"]);
  expect(rawColors("a { color: var(--a, var(--b, blue)); }")).toEqual(["color: blue"]);
  expect(rawColors("a { COLOR: red; }")).toEqual(["color: red"]);
  // A fallback that is a function keeps the palette reference valid and is still scanned.
  expect(
    rawColors("a { background: var(--tm-red, linear-gradient(transparent, transparent)); }"),
  ).toEqual([]);
  expect(rawColors("a { background: var(--tm-red, linear-gradient(red, blue)); }")).toEqual([
    "background: red",
    "background: blue",
  ]);
  // Custom properties and gradients are color values too.
  expect(rawColors("a { --local: red; color: var(--local); }")).toEqual(["--local: red"]);
  expect(rawColors("a { background-image: linear-gradient(red, blue); }")).toEqual([
    "background-image: red",
    "background-image: blue",
  ]);
  expect(
    rawColors("a { border-image: linear-gradient(to right, white, var(--tm-line)) 1; }"),
  ).toEqual(["border-image: white"]);
});

test("no stylesheet except tokens.css writes a color value", () => {
  const offenders = files(src, /\.css$/u)
    .filter((path) => !path.endsWith(join("design", "tokens.css")))
    .map((path) => [path, rawColors(readFileSync(path, "utf8"))] as const)
    .filter(([, colors]) => colors.length > 0);
  expect(offenders).toEqual([]);
});

function jsxColors(source: string): string[] {
  const found: string[] = [];
  const { program } = parseSync("view.tsx", source);
  let inline = false;
  function inspect(value: string) {
    if (inline) found.push(...rawColors(`color: ${value}`));
    // Utility strings also occur in class maps and conditional branches.
    for (const match of value.matchAll(/(?:-\[|\[[\w-]+:)([^\]\s]+)\]/gu)) {
      found.push(...rawColors(`color: ${match[1]?.replaceAll("_", " ")}`));
    }
  }
  new Visitor({
    JSXAttribute(node) {
      inline =
        node.name.type === "JSXIdentifier" && /^(style|fill|stroke|color)$/u.test(node.name.name);
    },
    "JSXAttribute:exit"() {
      inline = false;
    },
    Literal(node) {
      if (typeof node.value === "string") inspect(node.value);
    },
    TemplateElement(node) {
      inspect(node.value.raw);
    },
  }).visit(program);
  return found;
}

test.each([
  '<div style={{color: "#fff"}} />',
  '<div style={{background: active ? "red" : "transparent"}} />',
  '<path stroke="rgb(1 2 3)" />',
  '<div className="hover:bg-[#123456]" />',
  '<div className={active ? "[color:blue]" : "text-muted"} />',
  "const classes = `shadow-[0_0_2px_red] ${size}`;",
])("rejects literal UI colors in %s", (source) => {
  expect(jsxColors(source)).not.toEqual([]);
});

test("JSX permits token references, inherited marks, dynamic themes and non-color text", () => {
  expect(
    jsxColors(
      '<div title="red" className="text-[13px] bg-[var(--tm-red)]" style={{color: theme.text}}><svg fill="currentColor" /></div>',
    ),
  ).toEqual([]);
});

test("production JSX uses semantic colors", () => {
  const offenders = files(src, /\.tsx$/u)
    .filter((path) => !path.endsWith(".test.tsx"))
    .flatMap((path) => jsxColors(readFileSync(path, "utf8")).map((color) => [path, color]));
  expect(offenders).toEqual([]);
});

test("the Tauri CSP keeps fonts and styles local", () => {
  const conf = JSON.parse(readFileSync(join(src, "..", "src-tauri", "tauri.conf.json"), "utf8"));
  const csp: Record<string, string> = conf.app.security.csp;
  expect(csp["default-src"]).toBe("'self'");
  expect(csp["font-src"]).toBe("'self' data:");
  expect(csp["style-src"]).toBe("'self' 'unsafe-inline'");
  // Icons, OS marks and forge marks are inline SVG or bundled files: an
  // image from the network is refused.
  expect(csp["img-src"]).toBe("'self' data: blob:");
  for (const [directive, value] of Object.entries(csp)) {
    // The one remote-looking origin is the IPC bridge.
    expect(`${directive}: ${value.replace("http://ipc.localhost", "")}`).not.toMatch(/https?:|\*/u);
  }
});

test("fonts come from bundled packages, never from the network", () => {
  // An inline SVG carries its xmlns, which is a name and not a request.
  const sheets = files(src, /\.css$/u).map((path) =>
    readFileSync(path, "utf8").replaceAll(/url\("data:[^"]*"\)/gu, ""),
  );
  for (const sheet of sheets) {
    expect(sheet).not.toMatch(/https?:\/\//u);
    expect(sheet).not.toMatch(/fonts\.googleapis|fonts\.gstatic/u);
  }
  const html = readFileSync(join(src, "..", "index.html"), "utf8");
  expect(html).not.toMatch(/fonts\.googleapis|fonts\.gstatic/u);
});

test("the favicon is the bundled T mark", () => {
  const html = readFileSync(join(src, "..", "index.html"), "utf8");
  expect(html).toContain(
    '<link rel="icon" type="image/svg+xml" href="/brand/tauminus-mark.svg" />',
  );
  expect(existsSync(join(src, "..", "public", "brand", "tauminus-mark.svg"))).toBe(true);
});

test("the webview CSP forbids img-src to remote origins", () => {
  const conf = JSON.parse(readFileSync(join(src, "..", "src-tauri", "tauri.conf.json"), "utf8"));
  const csp: Record<string, string> = conf.app.security.csp;
  // GitHub owner avatars reach the webview as data: URLs the backend made.
  const sources = (csp["img-src"] ?? "").split(/\s+/u).filter(Boolean);
  expect(sources.length).toBeGreaterThan(0);
  for (const source of sources) expect(["'self'", "data:", "blob:"]).toContain(source);
  // No fallback lets an image through either.
  expect(csp["default-src"]).toBe("'self'");
});

test("the host tree draws its marks from bundled icons, never from a URL", () => {
  const tree = files(join(src, "features", "hosts"), /\.tsx$/u).filter(
    (p) => !p.endsWith(".test.tsx"),
  );
  expect(tree.length).toBeGreaterThan(0);
  for (const path of tree) {
    const text = readFileSync(path, "utf8");
    // The project icon shows the avatar the backend hands over as a data: URL.
    const img = !path.endsWith("ProjectIcon.tsx") && /<img\b/u.test(text);
    expect({ path, url: img || /https?:\/\//u.test(text) }).toEqual({ path, url: false });
  }
  const icon = readFileSync(join(src, "features", "hosts", "ProjectIcon.tsx"), "utf8");
  expect(icon).toContain('image.startsWith("data:image/")');
});

test("every font the app preloads is declared by a bundled package", () => {
  const main = readFileSync(join(src, "main.tsx"), "utf8");
  const families = [...main.matchAll(/fonts\.load\('[^"']*"([^"]+)"/gu)].map((m) => m[1] ?? "");
  expect(families.length).toBeGreaterThan(0);
  const styles = readFileSync(join(src, "app", "styles.css"), "utf8");
  for (const family of families) {
    const pkg = family.replace(" Variable", "").toLowerCase().replaceAll(" ", "-");
    expect(styles).toContain(`@fontsource-variable/${pkg}/`);
  }
});

test("focus is the reference's neutral ring and the appearance attributes rewrite the scales", () => {
  const tokens = readFileSync(join(src, "design", "tokens.css"), "utf8");
  const styles = readFileSync(join(src, "app", "styles.css"), "utf8");
  // One ring for the whole app, from the token: styles.css never spells it out.
  expect(tokens).toMatch(/--tm-focus-ring:\s*1px solid var\(--tm-muted\)/u);
  expect(styles).not.toMatch(/outline:[^;]*accent/u);
  expect(styles).not.toMatch(/\.field:focus \{[^}]*accent/u);
  for (const selector of [
    '[data-density="compact"]',
    '[data-density="comfortable"]',
    '[data-motion="reduced"]',
  ]) {
    expect(tokens).toContain(`:root${selector} {`);
  }
  for (const name of ["attention", "progress", "completed", "idle"]) {
    expect(tokens).toContain(`--tm-status-${name}:`);
  }
});

test("every reference role has a Tailwind color", () => {
  const styles = readFileSync(join(src, "app", "styles.css"), "utf8");
  const roles = [
    ["primary", "tm-primary"],
    ["on-primary", "tm-on-primary"],
    ["hover", "tm-hover"],
    ["pressed", "tm-pressed"],
    ["off", "tm-off"],
    ["stage", "tm-stage"],
    ["danger-bg", "tm-red-soft"],
    ["danger-line", "tm-danger-line"],
    ["warn-bg", "tm-warn-bg"],
    ["warn-line", "tm-warn-line"],
    ["close-hover", "tm-close-hover"],
    ["focus-border", "tm-focus-border"],
    ["status-attention", "tm-status-attention"],
    ["status-progress", "tm-status-progress"],
    ["status-completed", "tm-status-completed"],
    ["status-idle", "tm-status-idle"],
    ["tooltip", "tm-tooltip-bg"],
    ["tooltip-fg", "tm-tooltip-fg"],
    ["scroll", "tm-scroll"],
    ["scroll-hover", "tm-scroll-hover"],
    ["select", "tm-select"],
    ["text-2", "tm-text2"],
  ] as const;
  for (const [utility, token] of roles) {
    expect(styles).toContain(`--color-${utility}: var(--${token});`);
  }
});

test("Tailwind shadows use design tokens and theme entries cannot refer to themselves", () => {
  const css = bare(readFileSync(join(src, "app", "styles.css"), "utf8"));
  const theme = Array.from(css.matchAll(/@theme\b[^{]*\{([^}]*)\}/gu), (m) => m[1]).join("\n");
  expect(theme).toContain("--shadow-lg: var(--tm-shadow-lg);");
  for (const [, value] of theme.matchAll(/--shadow-[\w-]+:\s*([^;]+);/gu)) {
    expect(value).toMatch(/^var\(--tm-[\w-]+\)$/u);
  }
  expect(theme).not.toMatch(/(--[\w-]+)\s*:[^;]*var\(\s*\1\s*[,)]/u);
});

test("the desktop uses feature controllers and current component classes", () => {
  const retired = ["shell.ts", "LegacyDialogs.tsx", "legacy-bridge.ts"];
  expect(retired.filter((file) => existsSync(join(src, "app", file)))).toEqual([]);
  const oldImport =
    /(?:from\s*|import\s*(?:\(\s*)?)["\x27][^"\x27]*(?:LegacyDialogs|legacy-bridge|app\/shell)(?:\.[tj]sx?)?["\x27]/u;
  const oldClass = /(?:^|\s)(?:btn|modal|panel|chip)(?:\s|$)/u;
  const modules = files(src, /\.tsx?$/u).filter((file) => !/\.test\.tsx?$/u.test(file));
  const offenders = modules.filter((file) => {
    const text = readFileSync(file, "utf8");
    if (oldImport.test(text)) return true;
    if (!file.endsWith(".tsx")) return false;
    const classes = text.matchAll(
      /(?:className=\s*(?:\{\s*(?:cx\(\s*)?)?|const\s+(\w+)\s*=\s*)["\x27\x60]([^"\x27\x60]*)["\x27\x60]/gu,
    );
    return Array.from(classes).some(
      ([, binding, value]) =>
        oldClass.test(value ?? "") &&
        (!binding || new RegExp(`className=\\{[^}]*\\b${binding}\\b`, "u").test(text)),
    );
  });
  expect(offenders).toEqual([]);
  for (const file of ["app/styles.css", "design/primitives.css"]) {
    const css = bare(readFileSync(join(src, file), "utf8"));
    expect(css).not.toMatch(/\.(?:btn|modal|panel|chip)(?![\w-])[^{}]*\{/u);
  }
});

test("a tooltip never changes the pointer and a danger button is a solid red", () => {
  const helped = files(src, /\.css$/u).filter((file) =>
    /cursor:\s*help/u.test(readFileSync(file, "utf8")),
  );
  expect(helped).toEqual([]);
  const primitives = readFileSync(join(src, "design", "primitives.css"), "utf8");
  const danger = /\.tm-btn-danger \{([^}]*)\}/u.exec(primitives)?.[1] ?? "";
  // A faint red outline read as disabled until pointed at; the fill reads at rest.
  expect(danger).toContain("background: var(--tm-danger-fill);");
  expect(danger).toContain("color: var(--tm-on-danger);");
});

test("the rail draws no edge line; a panel edge shows only while pointed at, focused or dragged", () => {
  const styles = readFileSync(join(src, "app", "styles.css"), "utf8");
  const rail = /\.tm-rail \{([^}]*)\}/u.exec(styles)?.[1] ?? "";
  expect(rail).not.toContain("border-right");
  const line = /\.tm-sidebar-edge::after,[^{]*\{([^}]*)\}/u.exec(styles)?.[1] ?? "";
  expect(line).toContain("opacity: 0;");
  expect(styles).toMatch(/\.tm-sidebar-edge:hover::after,[^{]*\{\s*opacity: 1;/u);
});

/** The UI text in `source` that holds an em dash: string literals, template text and JSX text. */
function emDashes(source: string): string[] {
  const found: string[] = [];
  const { program } = parseSync("view.tsx", source);
  const check = (text: string) => {
    if (text.includes("\u2014")) found.push(text.trim());
  };
  new Visitor({
    Literal(node) {
      if (typeof node.value === "string") check(node.value);
    },
    TemplateElement(node) {
      check(node.value.cooked ?? node.value.raw);
    },
    JSXText(node) {
      check(node.value);
    },
  }).visit(program);
  return found;
}

test("the em dash check reads strings, templates and JSX text, not comments", () => {
  expect(emDashes('const a = "Saved \u2014 done";')).toEqual(["Saved \u2014 done"]);
  expect(emDashes("const a = `${x} \u2014 ${y}`;")).not.toEqual([]);
  expect(emDashes("<p>Saved \u2014 done</p>")).not.toEqual([]);
  expect(emDashes("// a comment \u2014 aside\nconst a = 1;")).toEqual([]);
});

test("no UI text writes an em dash", () => {
  const offenders = files(src, /(?<!\.test)\.tsx?$/u)
    .filter((path) => !path.endsWith("bindings.ts"))
    .map((path) => [path, emDashes(readFileSync(path, "utf8"))] as const)
    .filter(([, found]) => found.length > 0);
  expect(offenders).toEqual([]);
});
