// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** The four tables in an LRParser serialization, in Lezer's base-46 alphabet. */
export function readLezerNumbers(input: string): Uint32Array {
  let result = new Uint32Array(0);
  let index = -1;
  let next = 0;
  for (let pos = 0; pos < input.length; pos++) {
    const code = input.charCodeAt(pos);
    if (code === 126) next = 65535;
    else {
      const digit = code - 32 - Number(code > 34) - Number(code > 92);
      if (digit < 46) {
        next = (next + digit) * 46;
        continue;
      }
      next += digit - 46;
    }
    if (index === -1) result = new Uint32Array(next);
    else result[index] = next;
    index++;
    next = 0;
  }
  return result;
}

/** A stream of absolute values, deltas from the preceding value or deltas from the maximum so far. */
export type Column = [predictor: number, numbers: string, dictionary?: string];
export type TableKind = "stateData" | "goto" | "tokenData";

function signed(n: number): number {
  return (n >>> 1) ^ -(n & 1);
}

function readColumn([predictor, stream, keys]: Column): Uint32Array {
  const values = readLezerNumbers(stream);
  const dictionary = keys && readLezerNumbers(keys);
  let previous = 0;
  let maximum = 0;
  for (let i = 0; i < values.length; i++) {
    const code = dictionary ? dictionary[values[i]!]! : values[i]!;
    const value = predictor === 0 ? code : signed(code) + (predictor === 1 ? previous : maximum);
    values[i] = previous = value;
    maximum = Math.max(maximum, value);
  }
  return values;
}

/** Reconstruct the upstream Uint16Array before handing it to LRParser.deserialize. */
export function restoreGrammarTable(kind: TableKind, packed: Column[]): Uint16Array {
  const columns = packed.map(readColumn);
  const output: number[] = [];
  if (kind === "stateData") {
    const terms = columns[0]!;
    const lows = columns[1]!;
    const highs = columns[2]!;
    const stops = columns[3]!;
    const tail = columns[4]!;
    let action = 0,
      stop = 0,
      term = 0;
    for (const delta of terms) {
      if (delta === 0) {
        const marker = stops[stop++]!;
        output.push(65535, marker);
        term = 0;
        if (marker === 0) continue;
      } else {
        term += signed(delta - 1);
        output.push(term);
      }
      output.push(lows[action]!, highs[action++]!);
    }
    for (const value of tail) output.push(value);
  } else if (kind === "goto") {
    const header = columns[0]!;
    const tags = columns[1]!;
    const targets = columns[2]!;
    const states = columns[3]!;
    output.push(header.length, ...header);
    let source = 0;
    for (let group = 0; group < tags.length; group++) {
      const tag = tags[group]!;
      output.push(tag, targets[group]!);
      let previous = 0;
      for (let i = 0; i < tag >>> 1; i++) output.push((previous += states[source++]!));
    }
  } else {
    const masks = columns[0]!;
    const accepts = columns[1]!;
    const edges = columns[2]!;
    const tokens = columns[3]!;
    const groups = columns[4]!;
    const gaps = columns[5]!;
    const widths = columns[6]!;
    const targets = columns[7]!;
    let token = 0,
      edge = 0;
    const offsets: number[] = [],
      pointers: number[] = [];
    for (let state = 0; state < masks.length; state++) {
      offsets.push(output.length);
      const count = accepts[state]!;
      output.push(masks[state]!, output.length + 3 + 2 * count, edges[state]!);
      for (let i = 0; i < count; i++, token++) output.push(tokens[token]!, groups[token]!);
      let previousEnd = 0;
      for (let i = 0; i < edges[state]!; i++, edge++) {
        const from = (previousEnd + gaps[edge]!) & 65535;
        previousEnd = (from + widths[edge]!) & 65535;
        pointers.push(output.length + 2);
        output.push(from, previousEnd, targets[edge]!);
      }
    }
    for (const pointer of pointers) output[pointer] = offsets[output[pointer]!]!;
  }
  return Uint16Array.from(output);
}
