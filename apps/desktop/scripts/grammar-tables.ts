// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { gzipSync } from "node:zlib";
import { fileURLToPath } from "node:url";
import type { Plugin } from "vite";
import { MagicString } from "magic-string";
import {
  readLezerNumbers,
  restoreGrammarTable,
  type Column,
} from "../src/features/editor/grammar-tables.ts";

const runtime = fileURLToPath(
  new URL("../src/features/editor/grammar-tables.ts", import.meta.url),
).replaceAll("\\", "/");
const grammars = /\/node_modules\/@lezer\/(?:javascript|css|html)\/dist\/index\.js$/u;

function writeNumbers(values: readonly number[]): string {
  const digits: string[] = [];
  function write(n: number) {
    if (n === 65535) {
      digits.push("~");
      return;
    }
    const group = [46 + (n % 46)];
    for (n = Math.floor(n / 46); n; n = Math.floor(n / 46)) group.push(n % 46);
    for (const digit of group.toReversed()) {
      let c = digit + 32;
      if (c >= 34) c++;
      if (c >= 92) c++;
      digits.push(String.fromCharCode(c));
    }
  }
  write(values.length);
  for (const value of values) write(value);
  return digits.join("");
}

function word(table: Uint32Array, index: number): number {
  const value = table.at(index);
  if (value === undefined) throw new Error("Incomplete Lezer parser table");
  return value;
}

function unsigned(n: number) {
  return n < 0 ? -2 * n - 1 : 2 * n;
}
function compressed(source: string) {
  return gzipSync(source, { level: 9 }).length;
}

function chooseColumn(values: number[]): Column {
  let best: Column = [0, writeNumbers(values)];
  let size = compressed(JSON.stringify(best));
  function consider(candidate: Column) {
    const length = compressed(JSON.stringify(candidate));
    if (length < size) {
      size = length;
      best = candidate;
    }
  }
  for (const predictor of [0, 1, 2]) {
    let previous = 0,
      maximum = 0;
    const codes = values.map((n) => {
      const code = predictor ? unsigned(n - (predictor === 1 ? previous : maximum)) : n;
      previous = n;
      maximum = Math.max(maximum, n);
      return code;
    });
    if (predictor) consider([predictor, writeNumbers(codes)]);
    const counts = new Map<number, number>();
    for (const code of codes) counts.set(code, (counts.get(code) ?? 0) + 1);
    const keys = [...counts.keys()].toSorted((a, b) => counts.get(b)! - counts.get(a)!);
    const index = new Map(keys.map((value, i) => [value, i]));
    consider([
      predictor,
      writeNumbers(codes.map((value) => index.get(value)!)),
      writeNumbers(keys),
    ]);
  }
  return best;
}

function actionColumns(table: Uint32Array, states: Uint32Array): number[][] {
  // Lezer addresses action lists from slots 1 and 2 of each six-word state. Beyond
  // the last list are the dialect and precedence tables, which stay verbatim.
  let lastList = 0;
  for (let i = 0; i < states.length; i += 6)
    lastList = Math.max(lastList, word(states, i + 1), word(states, i + 2));
  const terms: number[] = [],
    low: number[] = [],
    high: number[] = [],
    stops: number[] = [];
  let pos = 0,
    previous = 0;
  while (pos < table.length) {
    const term = word(table, pos++);
    if (term === 65535) {
      const marker = word(table, pos++);
      if (marker !== 0 && marker !== 1 && marker !== 2)
        throw new Error("Unknown Lezer action marker");
      terms.push(0);
      stops.push(marker);
      previous = 0;
      if (marker !== 0) {
        low.push(word(table, pos++));
        high.push(word(table, pos++));
      }
      if (pos > lastList) break;
    } else {
      terms.push(1 + unsigned(term - previous));
      previous = term;
      low.push(word(table, pos++));
      high.push(word(table, pos++));
    }
  }
  return [terms, low, high, stops, Array.from(table.subarray(pos))];
}

function gotoColumns(table: Uint32Array): number[][] {
  let pos = word(table, 0) + 1;
  const header = Array.from(table.subarray(1, pos)),
    tags: number[] = [],
    targets: number[] = [],
    states: number[] = [];
  while (pos < table.length) {
    const tag = word(table, pos++);
    tags.push(tag);
    targets.push(word(table, pos++));
    let previous = 0;
    for (let i = 0; i < tag >>> 1; i++) {
      const state = word(table, pos++);
      if (state < previous) throw new Error("Unsorted Lezer goto group");
      states.push(state - previous);
      previous = state;
    }
  }
  return [header, tags, targets, states];
}

function tokenColumns(table: Uint32Array): number[][] {
  const masks: number[] = [],
    accepts: number[] = [],
    edges: number[] = [],
    tokens: number[] = [];
  const groups: number[] = [],
    gaps: number[] = [],
    widths: number[] = [],
    destinations: number[] = [];
  const states = new Map<number, number>();
  let pos = 0;
  // Token-group offsets change with the number of accepting pairs and outgoing
  // triples. Number the states first so repeated references use small ordinals.
  while (pos < table.length) {
    states.set(pos, states.size);
    masks.push(word(table, pos++));
    const end = word(table, pos++),
      edgeCount = word(table, pos++);
    if (end < pos || end > table.length || (end - pos) % 2 || end + edgeCount * 3 > table.length)
      throw new Error("Unknown Lezer token layout");
    accepts.push((end - pos) / 2);
    edges.push(edgeCount);
    while (pos < end) {
      tokens.push(word(table, pos++));
      groups.push(word(table, pos++));
    }
    let previous = 0;
    for (let i = 0; i < edgeCount; i++) {
      const from = word(table, pos++),
        to = word(table, pos++);
      gaps.push((from - previous) & 65535);
      widths.push((to - from) & 65535);
      previous = to;
      destinations.push(word(table, pos++));
    }
  }
  const targets = destinations.map((offset) => {
    const ordinal = states.get(offset);
    if (ordinal === undefined) throw new Error("Unknown Lezer token destination");
    return ordinal;
  });
  return [masks, accepts, edges, tokens, groups, gaps, widths, targets];
}

/** Keep generated parser inputs reviewable in their upstream packages and compress only at build time. */
export function grammarTables(): Plugin {
  return {
    name: "tauminus-grammar-tables",
    apply: "build",
    enforce: "pre",
    transform: {
      filter: {
        id: [
          grammars,
          /[/]src[/]features[/]editor[/]codemirror[.]ts$/u,
          /[/]node_modules[/]@codemirror[/]lang-html[/]dist[/]index[.]js$/u,
        ],
      },
      handler(source, id) {
        if (!grammars.test(id)) {
          // Only the two grammar consumers use this entry. Other imports keep
          // CodeMirror's full public API in production and development.
          const imports = new MagicString(source);
          for (const quote of ["'", '"']) {
            const name = "@codemirror/lang-javascript";
            imports.replaceAll(quote + name + quote, quote + name + "/grammar" + quote);
          }
          return {
            code: imports.toString(),
            map: imports.generateMap({ source: id, includeContent: true, hires: "boundary" }),
          };
        }
        const states = /^ +states: ("[^"\n]*"),$/mu.exec(source)?.[1];
        if (!states) throw new Error("Missing Lezer parser states");
        const stateTable = readLezerNumbers(JSON.parse(states));
        const rewritten = new MagicString(source);
        const fields = /^( +)(stateData|goto|tokenData): ("[^"\n]*"),$/gmu;
        for (const match of source.matchAll(fields)) {
          const [original, indent, name, literal] = match;
          if (!literal || (name !== "stateData" && name !== "goto" && name !== "tokenData"))
            continue;
          const table = readLezerNumbers(JSON.parse(literal));
          const columns =
            name === "stateData"
              ? actionColumns(table, stateTable)
              : name === "goto"
                ? gotoColumns(table)
                : tokenColumns(table);
          const packed = columns.map(chooseColumn);
          const restored = restoreGrammarTable(name, packed);
          if (table.length !== restored.length || table.some((n, i) => n !== restored[i]))
            throw new Error("Lezer round trip failed for " + name);
          const replacement =
            indent +
            name +
            ": restoreGrammarTable(" +
            JSON.stringify(name) +
            "," +
            JSON.stringify(packed) +
            "),";
          if (compressed(replacement) + 30 < compressed(original))
            rewritten.update(match.index, match.index + original.length, replacement);
        }
        if (!rewritten.hasChanged()) return null;
        rewritten.prepend("import { restoreGrammarTable } from " + JSON.stringify(runtime) + ";\n");
        return {
          code: rewritten.toString(),
          map: rewritten.generateMap({ source: id, includeContent: true, hires: "boundary" }),
        };
      },
    },
  };
}
