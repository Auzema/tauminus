// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { type FakeRule, MAX_PATH, addressPath, fakePreview, reportUrl } from "./fake-preview.ts";
import type { PreviewEventSpec } from "./preview.ts";

const bounds = { x: 10, y: 20, width: 800, height: 600 };

const web: FakeRule = {
  project: "p1",
  running: true,
  local: true,
  prod: false,
  destination: "dev-box:3000",
};

function setup(table: Record<string, FakeRule>) {
  const events: PreviewEventSpec[] = [];
  const client = fakePreview((rule) => table[rule]);
  const open = (
    project: string,
    rule = "web",
    extra: Partial<Parameters<typeof client.open>[0]> = {},
  ) =>
    client.open({ project, rule, bounds, confirmProd: false, allowWrites: false, ...extra }, (e) =>
      events.push(e),
    );
  return { client, events, open };
}

describe("the fake preview", () => {
  it("opens a running local rule on a loopback origin of its own", async () => {
    const { client, open } = setup({ web });
    const opened = await open("p1");
    expect(opened).toEqual({ id: "1", origin: "http://127.0.0.1:41001" });
    expect(client.views()).toHaveLength(1);
  });

  it("a rule that is not Active has no preview and says why", async () => {
    const { open } = setup({ web: { ...web, running: false } });
    await expect(open("p1")).rejects.toMatchObject({
      code: "not_allowed",
      message: "Tunnel not running",
    });
    await expect(open("p1", "nope")).rejects.toMatchObject({ message: "Tunnel not running" });
  });

  it("only a local rule of the project has a preview", async () => {
    const { open } = setup({
      web,
      remote: { ...web, local: false },
      other: { ...web, project: "p2" },
    });
    await expect(open("p1", "remote")).rejects.toMatchObject({ code: "unsupported" });
    await expect(open("p1", "other")).rejects.toMatchObject({ code: "not_allowed" });
  });

  it("keeps one view per project and eight in all", async () => {
    // Each rule belongs to the project of its own name.
    const world = fakePreview((rule) => ({ ...web, project: rule }));
    const open = (project: string) =>
      world.open(
        { project, rule: project, bounds, confirmProd: false, allowWrites: false },
        () => {},
      );
    await open("p1");
    await expect(open("p1")).rejects.toMatchObject({ code: "limit_reached" });
    // oxlint-disable-next-line no-await-in-loop -- ids follow the order of opening
    for (let n = 2; n <= 8; n += 1) await open(`p${n}`);
    await expect(open("p9")).rejects.toMatchObject({
      code: "limit_reached",
      message: expect.stringContaining("8"),
    });
    expect(await world.close("3")).toBe(true);
    // A freed slot is reused, an id is not.
    expect((await open("p9")).id).toBe("9");
    expect(await world.close("9")).toBe(true);
    expect(await world.close("9")).toBe(false);
  });

  it("a prod host asks first and then passes reads only until writes are allowed", async () => {
    const { client, open } = setup({ web: { ...web, prod: true } });
    await expect(open("p1")).rejects.toMatchObject({ code: "needs_confirmation" });
    await open("p1", "web", { confirmProd: true });
    expect(client.views()[0]?.readOnly).toBe(true);
    await client.close("1");
    await open("p1", "web", { confirmProd: true, allowWrites: true });
    expect(client.views()[0]?.readOnly).toBe(false);
  });

  it("loads paths and the two allowed origins, and blocks and reports the rest", async () => {
    const { client, events, open } = setup({ web });
    const { id, origin } = await open("p1");
    await client.navigate(id, "/docs?x=1");
    expect(client.views()[0]?.path).toBe("/docs?x=1");
    await client.navigate(id, `${origin}/a#b`);
    expect(client.views()[0]?.path).toBe("/a#b");
    await client.navigate(id, "http://dev-box:3000/c");
    expect(client.views()[0]?.path).toBe("/c");

    const outside = [
      "http://internal.example/",
      "https://dev-box:3000/",
      "http://localhost:3000/",
      "http://[::1]:3000/",
      "http://127.0.0.1:41001@evil.test/",
      "file:///etc/passwd",
      "javascript:alert(1)",
      "//evil.test/x",
    ];
    for (const url of outside) {
      // oxlint-disable-next-line no-await-in-loop -- each refusal is reported in order
      await expect(client.navigate(id, url)).rejects.toMatchObject({
        code: "invalid_argument",
        message: "outside this preview",
      });
    }
    expect(client.views()[0]?.path).toBe("/c");
    expect(events).toHaveLength(outside.length);
    expect(events[0]).toEqual({ kind: "blocked", url: "http://internal.example/" });
  });

  it("reports each failure class to its tab", async () => {
    const { client, events, open } = setup({ web });
    const { id } = await open("p1");
    for (const failure of [
      "tunnelNotRunning",
      "dnsError",
      "tlsError",
      "serviceNotResponding",
      "remoteUnknown",
    ] as const) {
      client.fail(id, failure);
    }
    expect(events.map((e) => (e.kind === "failed" ? e.class : e.kind))).toEqual([
      "tunnelNotRunning",
      "dnsError",
      "tlsError",
      "serviceNotResponding",
      "remoteUnknown",
    ]);
    expect(events[0]).toMatchObject({ message: "Tunnel not running" });
    expect(events[4]).toMatchObject({
      message: expect.stringContaining("cause is not known over SSH"),
    });
  });

  it("closing frees the view and reports nothing more", async () => {
    const { client, events, open } = setup({ web });
    const { id } = await open("p1");
    expect(await client.close(id)).toBe(true);
    expect(client.views()).toHaveLength(0);
    await expect(client.reload(id)).rejects.toMatchObject({ code: "not_found" });
    expect(events).toHaveLength(0);
  });

  it("reload and place reach the view", async () => {
    const { client, open } = setup({ web });
    const { id } = await open("p1");
    await client.reload(id);
    await client.place(id, { x: 0, y: 0, width: 10, height: 10 });
    expect(client.views()[0]).toMatchObject({ reloads: 1, bounds: { width: 10 } });
  });
});

describe("a stale id", () => {
  it("is refused and never touches the preview that replaced it", async () => {
    const { client, open } = setup({ web });
    const old = await open("p1");
    expect(await client.close(old.id)).toBe(true);
    const fresh = await open("p1");
    expect(fresh.id).not.toBe(old.id);
    await expect(client.navigate(old.id, "/x")).rejects.toMatchObject({ code: "not_found" });
    await expect(client.reload(old.id)).rejects.toMatchObject({ code: "not_found" });
    await expect(client.place(old.id, bounds)).rejects.toMatchObject({ code: "not_found" });
    expect(await client.close(old.id)).toBe(false);
    expect(client.views()).toHaveLength(1);
    expect(client.views()[0]).toMatchObject({ id: fresh.id, path: "/", reloads: 0 });
  });
});

describe("an unavailable platform", () => {
  it("says why and refuses to open", async () => {
    const client = fakePreview(() => web, "engine checks not run");
    expect(await client.availability()).toEqual({
      available: false,
      reason: "engine checks not run",
    });
    await expect(
      client.open(
        { project: "p1", rule: "web", bounds, confirmProd: false, allowWrites: false },
        () => {},
      ),
    ).rejects.toMatchObject({ code: "unsupported_platform" });
    expect(await fakePreview(() => web).availability()).toEqual({ available: true, reason: null });
  });
});

describe("addressPath", () => {
  const origin = "http://127.0.0.1:41001";
  it("refuses a path that is too long or holds a space or backslash", () => {
    expect(addressPath(origin, "d:1", `/${"a".repeat(MAX_PATH)}`)).toBeNull();
    expect(addressPath(origin, "d:1", "/a b")).toBeNull();
    expect(addressPath(origin, "d:1", "/a\\b")).toBeNull();
    expect(addressPath(origin, "d:80", "http://d")).toBe("/");
  });
});

describe("reportUrl", () => {
  it("is clean and at most 200 bytes", () => {
    const rlo = String.fromCharCode(0x202e);
    const nul = String.fromCharCode(0);
    const shown = reportUrl(`http://x/${rlo}${"é".repeat(300)}${nul}`);
    expect(new TextEncoder().encode(shown).length).toBeLessThanOrEqual(200);
    expect(shown.includes(rlo)).toBe(false);
    expect(shown.includes(nul)).toBe(false);
  });
});
