// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { commands } from "./bindings.ts";
import * as lifecycle from "./lifecycle.ts";
import { checkCliModel, checkOpenCodeProvider, inspectCli } from "./cli-catalog.ts";

it("passes the chosen host and requires a separate opt-in for a test prompt", async () => {
  using native = vi.spyOn(lifecycle, "hasNativeWindow").mockReturnValue(true);
  const info = {
    signedIn: "unknown",
    account: null,
    plan: null,
    usage: null,
    balance: null,
    models: ["gemini-pro"],
    canCheck: true,
    note: "fixture",
  };
  using inspect = vi
    .spyOn(commands, "cliInspect")
    .mockResolvedValue({ status: "ok", data: JSON.stringify(info) });
  using check = vi.spyOn(commands, "cliCheckModel").mockResolvedValue({
    status: "ok",
    data: JSON.stringify({ status: "available", note: "fixture" }),
  });
  expect(await inspectCli("build-id", "agy")).toEqual(info);
  expect(inspect).toHaveBeenCalledExactlyOnceWith(
    JSON.stringify({ hostId: "build-id", command: "agy" }),
  );
  expect(check).not.toHaveBeenCalled();
  await checkCliModel("build-id", "agy", "gemini-pro");
  await checkCliModel(null, "agy", "gemini-pro", true);
  expect(check.mock.calls).toEqual([
    [JSON.stringify({ hostId: "build-id", command: "agy", model: "gemini-pro", inference: false })],
    [JSON.stringify({ hostId: null, command: "agy", model: "gemini-pro", inference: true })],
  ]);
  inspect.mockResolvedValueOnce({ status: "ok", data: JSON.stringify({ models: [1] }) });
  await expect(inspectCli(null, "codex")).rejects.toThrow("complete result");
  expect(native).toHaveBeenCalled();
});

it("keeps simulated catalogs separate from a real connectivity test", async () => {
  const info = await inspectCli(null, "agy");
  expect(info.models.length).toBeGreaterThan(0);
  expect(info.note).toContain("Preview");
  const model = info.models[0]!;
  expect((await checkCliModel(null, "agy", model)).status).toBe("available");
  expect((await checkCliModel(null, "codex", model)).status).toBe("unavailable");
  expect(await checkCliModel(null, "agy", model, true)).toMatchObject({
    status: "unknown",
    note: expect.stringContaining("No request"),
  });
});

it("does not offer test prompts for detected custom commands", async () => {
  expect(await inspectCli("build-id", "aider")).toMatchObject({
    canCheck: false,
    models: [],
    account: null,
    signedIn: "unknown",
  });
  expect((await checkCliModel("build-id", "aider", "test")).status).toBe("unknown");
});

const baseUrl = "https://provider.example.test/v1";

it("sends only local OpenCode endpoint settings and opts in to model tests separately", async () => {
  using native = vi.spyOn(lifecycle, "hasNativeWindow").mockReturnValue(true);
  const listing = { status: "available", note: "Listed.", models: ["vendor/chat"] };
  const tested = { status: "limited", note: "Rate limit.", models: [] };
  using inspect = vi
    .spyOn(commands, "cliInspect")
    .mockResolvedValueOnce({ status: "ok", data: JSON.stringify(listing) })
    .mockResolvedValueOnce({ status: "ok", data: JSON.stringify(tested) });
  const provider = { baseUrl, apiKey: "test-only", model: "vendor/chat" };
  expect(await checkOpenCodeProvider({ baseUrl })).toEqual(listing);
  expect(await checkOpenCodeProvider(provider)).toEqual(tested);
  await expect(checkOpenCodeProvider({ baseUrl, model: " " })).rejects.toThrow("model ID");
  expect(inspect.mock.calls).toEqual([
    [JSON.stringify({ hostId: null, command: "opencode", provider: { baseUrl } })],
    [JSON.stringify({ hostId: null, command: "opencode", provider })],
  ]);
  expect(native).toHaveBeenCalled();
});

it("rejects invalid endpoint results and does not surface request details on failure", async () => {
  using native = vi.spyOn(lifecycle, "hasNativeWindow").mockReturnValue(true);
  using inspect = vi.spyOn(commands, "cliInspect");
  const provider = { baseUrl, apiKey: "test-only" };
  const invalidResults = [
    { status: "available", note: "", models: [1] },
    { status: "ok", note: "", models: [] },
    { status: "limited", models: [] },
    { status: "unknown", note: "" },
    { status: "available", note: "Listed.", models: ["vendor/" + provider.apiKey] },
    { status: "unknown", note: provider.apiKey, models: [] },
  ];
  await Promise.all(
    invalidResults.map(async (invalid) => {
      inspect.mockResolvedValueOnce({ status: "ok", data: JSON.stringify(invalid) });
      await expect(checkOpenCodeProvider(provider)).rejects.toThrow("provider response");
    }),
  );
  inspect.mockRejectedValueOnce(new Error(JSON.stringify(provider)));
  await expect(checkOpenCodeProvider(provider)).rejects.toThrow("provider response");
  inspect.mockResolvedValueOnce({
    status: "error",
    error: { code: "check_failed", message: "Offline." },
  });
  await expect(checkOpenCodeProvider(provider)).rejects.toThrow("Offline.");
  expect(native).toHaveBeenCalled();
});

it("keeps endpoint previews offline, including the explicit model test", async () => {
  using inspect = vi.spyOn(commands, "cliInspect");
  const listing = await checkOpenCodeProvider({ baseUrl });
  expect(listing.models.length).toBeGreaterThan(0);
  expect(listing.status).toBe("unknown");
  expect(await checkOpenCodeProvider({ baseUrl, model: "vendor/chat" })).toMatchObject({
    status: "unknown",
    models: [],
    note: expect.stringContaining("No request"),
  });
  expect(inspect).not.toHaveBeenCalled();
});
