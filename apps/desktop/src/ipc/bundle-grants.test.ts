// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { encode } from "@jridgewell/sourcemap-codec";
import { expect, test } from "vitest";
import { compareGrants, shippedCommands } from "../../scripts/bundle-grants.ts";

test("counts emitted consumers, including raw IPC, but excludes wrappers and pruned calls", () => {
  const bindings = [
    "export const commands = {",
    '  first: () => __TAURI_INVOKE("first"),',
    '  retired: () => __TAURI_INVOKE("retired"),',
    "};",
  ].join("\n");
  const lines = [
    'import { commands as app } from "./bindings.ts";',
    'import { invoke as send } from "@tauri-apps/api/core";',
    "app.first();",
    "app.retired();",
    'send("binary_write", new Uint8Array());',
    "other.retired();",
  ];
  const commands = shippedCommands(bindings, [
    {
      sources: ["../src/ipc/bindings.ts", "../src/ipc/example.ts"],
      sourcesContent: [bindings, lines.join("\n")],
      mappings: encode([
        [[0, 0, 2, 2]],
        [[0, 1, 2, lines[2]!.indexOf("first")]],
        [[0, 1, 4, lines[4]!.indexOf('"binary_write"')]],
        [[0, 1, 5, lines[5]!.indexOf("retired")]],
      ]),
    },
  ]);
  expect([...commands].toSorted()).toEqual(["binary_write", "first"]);
  expect(compareGrants(commands, ["allow-first", "allow-retired"])).toEqual({
    withoutGrant: ["binary_write"],
    withoutBundledConsumer: ["retired"],
  });
});

const fixtureBindings = 'export const commands = { first: () => __TAURI_INVOKE("first") };';

test.each([
  [
    'import("./bindings.ts").then(({ commands: app = fallback }) => app.first());',
    /Unrecognized dynamic commands binding/u,
  ],
  ['import * as api from "@tauri-apps/api/core"; api.invoke("first");', /Unrecognized IPC import/u],
  ['import * as ipc from "./bindings.ts"; ipc.commands.first();', /Unrecognized IPC import/u],
  [
    'import { commands } from "./bindings.ts"; function local(commands: object) { return commands.first; }',
    /Shadowed or unsupported IPC reference/u,
  ],
  [
    'import { commands } from "./bindings.ts"; consume(commands);',
    /Shadowed or unsupported IPC reference/u,
  ],
])("reports unsupported or ambiguous IPC access: %s", (source, error) => {
  expect(() =>
    shippedCommands(fixtureBindings, [
      {
        sources: ["../src/ipc/fixture.ts"],
        sourcesContent: [source],
        mappings: "",
      },
    ]),
  ).toThrow(error);
});

test("requires the raw adapter to forward the command from its shipped caller", () => {
  const caller = 'import { rawWrite } from "./project-files.ts"; rawWrite("write_note", buffer);';
  const adapter =
    'import { invoke } from "@tauri-apps/api/core"; export function rawWrite(command, buffer) { return invoke(command, buffer); }';
  const map = {
    sources: ["../src/ipc/notes.ts", "../src/ipc/project-files.ts"],
    sourcesContent: [caller, adapter],
    mappings: encode([
      [[0, 0, 0, caller.indexOf('"write_note"')]],
      [[0, 1, 0, adapter.lastIndexOf("command")]],
    ]),
  };
  expect([...shippedCommands(fixtureBindings, [map])]).toEqual(["write_note"]);
  const rewritingAdapter = adapter.replace("return invoke", 'command = "save_name"; return invoke');
  expect(() =>
    shippedCommands(fixtureBindings, [
      {
        ...map,
        sourcesContent: [caller, rewritingAdapter],
        mappings: encode([
          [[0, 0, 0, caller.indexOf('"write_note"')]],
          [[0, 1, 0, rewritingAdapter.lastIndexOf("command")]],
        ]),
      },
    ]),
  ).toThrow("Unsupported rawWrite command flow");
  expect(() =>
    shippedCommands(fixtureBindings, [
      { ...map, mappings: encode([[[0, 0, 0, caller.indexOf('"write_note"')]]]) },
    ]),
  ).toThrow("no mapped Tauri invoke");
});
