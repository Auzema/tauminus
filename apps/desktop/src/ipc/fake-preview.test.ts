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
    const blocked = events.filter((event) => event.kind === "blocked");
    expect(blocked).toHaveLength(outside.length);
    expect(blocked[0]).toEqual({
      kind: "blocked",
      url: "http://internal.example/",
      suppressed: 0,
    });
  });

  it("reports each failure class to its tab", async () => {
    const { client, events, open } = setup({ web });
    const { id } = await open("p1");
    events.length = 0;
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
    expect(events).toEqual([]);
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

  it("is reported without an @, a query or a fragment, or not at all", () => {
    const table: [string, string][] = [
      ["  https://u:p@h/", "[omitted]"],
      ["\u0009https://u:p@h/", "[omitted]"],
      ["\u000ahttps://u:p@h/", "[omitted]"],
      ["\u0000https://u:p@h/", "[omitted]"],
      ["\u0001\u001f https://u:p@h/", "[omitted]"],
      ["\u000d\u000a\u0009 https://u:p@h/", "[omitted]"],
      ["https://u:p@h/  \u000a", "[omitted]"],
      ["https://u:p@h/\u0009", "[omitted]"],
      ["ht\u0009tps://u:p@h/", "[omitted]"],
      ["https://us\u000aer:pw@h/", "[omitted]"],
      ["https://u:p\u000d@h/", "[omitted]"],
      ["https://u:p@h\u0009/x?t=1#f", "[omitted]"],
      ["ht\u0000tps://u:p@h/", "[omitted]"],
      ["ht tps://u:p@h/", "[omitted]"],
      ["(https://u:p@h/", "[omitted]"],
      ["1http://u:p@h/", "[omitted]"],
      ["foo@bar", "[omitted]"],
      ["/a@b", "[omitted]"],
      ["user:pw@host/x", "[omitted]"],
      [" user:pw@host/x", "[omitted]"],
      ["https:u:p@h/x", "[omitted]"],
      ["https:/u:p@h/x", "[omitted]"],
      ["https:\\\\u:p@h/x", "[omitted]"],
      ["https:////u:p@h/x", "[omitted]"],
      ["https:/ /u:p@h", "[omitted]"],
      ["\\\\u:p@h/x", "[omitted]"],
      ["/\\u:p@h/x", "[omitted]"],
      ["//u:p@h/x", "[omitted]"],
      ["x-app://user:some\\password@outside.test/x", "[omitted]"],
      ["x-app://user:some\\password@outside.test/x?t=1", "[omitted]"],
      ["x-app:\\\\user:pw@outside.test/x", "[omitted]"],
      ["http://host/p@q", "[omitted]"],
      ["http://host?u=a@b", "[omitted]"],
      ["http://host#a@b", "[omitted]"],
      ["http://a@b@c@host/p", "[omitted]"],
      ["https://u@h", "[omitted]"],
      [" http://h:80/p?q ", "http://h:80/p"],
      [" http://h:80/p?q#f", "http://h:80/p"],
      ["https://evil.test/x?token=s3cret#f", "https://evil.test/x"],
      ["http://localhost:3000/a/b?token=s3cret#frag", "http://localhost:3000/a/b"],
      ["http://x/?a=1", "http://x/"],
      ["http://x#frag", "http://x"],
      ["about:blank", "about:blank"],
      ["data:text/html,hello", "data:text/html,hello"],
      ["file:///etc/passwd", "file:///etc/passwd"],
      ["tauri://localhost/", "tauri://localhost/"],
      ["http://[::1]:3000/x", "http://[::1]:3000/x"],
      ["http://a%40b/p", "http://a%40b/p"],
      ["https://user:pw%40host/", "https://user:pw%40host/"],
      ["http://a\uff20b/p", "http://a\uff20b/p"],
      [
        "x-app://user:some\\password\uff20outside.test/x",
        "x-app://user:some\\password\uff20outside.test/x",
      ],
      ["just/a/path?q=1", "just/a/path"],
      ["host.test:80/x", "host.test:80/x"],
      ["/just/a/path?q=1", "/just/a/path"],
      ["   ", ""],
      ["", ""],
      ["http://good\\evil/p", "http://good\\evil/p"],
    ];
    for (const [url, shown] of table) expect(reportUrl(url)).toBe(shown);
  });

  it("hides nothing because of a backslash before the @", () => {
    for (const url of [
      "x-app://user:some\\password@outside.test/x",
      "x-app://user:some\\\\password@outside.test/x?t=1#f",
      "https://good\\@evil/p",
      "a:\\b\\c\\@d",
    ]) {
      expect(reportUrl(url)).toBe("[omitted]");
    }
  });

  it("omits the whole text for a userinfo of any length", () => {
    for (const len of [1, 150, 198, 199, 200, 201, 202, 250, 1000, 8000, 8189, 8190, 9000]) {
      const secret = "Q9".repeat(len).slice(0, len);
      for (const url of [
        `http://${secret}@host.test:8080/p/a-t-h?x=1#f`,
        `${secret}@host`,
        `http://host/${secret}@`,
      ]) {
        expect(reportUrl(url)).toBe("[omitted]");
      }
    }
  });

  it("cuts a long URL without an @ at the limit and omits a huge one", () => {
    const url = `http://h/${"p".repeat(8192 - "http://h/".length)}`;
    expect(url.length).toBe(8192);
    expect(reportUrl(url)).toBe(url.slice(0, 200));
    expect(reportUrl(`${url}p`)).toBe("[omitted]");
    const blob = "a".repeat(1 << 20);
    for (const huge of [
      `http://${blob}`,
      `http://u:p@${blob}`,
      `${" ".repeat(1 << 20)}http://h/`,
      blob,
    ]) {
      expect(reportUrl(huge)).toBe("[omitted]");
    }
    for (const ch of ["é", "€", "😀"]) {
      for (let pad = 0; pad < 4; pad++) {
        const shown = reportUrl(`http://h/${"p".repeat(190 + pad)}${ch.repeat(40)}`);
        expect(new TextEncoder().encode(shown).length).toBeLessThanOrEqual(200);
        expect(shown).not.toContain("\uFFFD");
        expect(shown.startsWith("http://h/ppp")).toBe(true);
      }
    }
    expect(reportUrl(`http://x/${"p".repeat(300)}?secret=1`)).toBe(`http://x/${"p".repeat(191)}`);
  });

  it("never lets a piece of a secret before an @ through", () => {
    let seed = 0x2545f491;
    const below = (n: number) => {
      seed ^= seed << 13;
      seed ^= seed >>> 17;
      seed ^= seed << 5;
      return (seed >>> 0) % n;
    };
    const alphabet = "QXZ0189WKJV";
    const leads = [
      "",
      " ",
      "\t",
      "\n",
      "\r\n",
      "\u0000",
      "\u0001\u001f ",
      "  \t\n ",
      "\u000b\u000c",
    ];
    const schemes = ["http", "https", "x-app", "a", "custom+scheme.v1", "file", ""];
    const glues = ["://", ":", ":/", ":\\", ":\\\\", ":////", "//", "\\\\", ""];
    const sprinkle = (text: string) => {
      let out = "";
      for (const ch of text) {
        if (below(7) === 0) out += ["\t", "\n", "\r"][below(3)] ?? "";
        out += ch;
      }
      return out;
    };
    for (let i = 0; i < 1500; i++) {
      const len = [1, 4, 5, 50, 195, 199, 200, 201, 300][below(9)] ?? 1;
      let secret = "";
      for (let k = 0; k < len; k++) secret += alphabet[below(alphabet.length)];
      const inner = sprinkle(secret);
      const lead = leads[below(leads.length)] ?? "";
      const scheme = sprinkle(schemes[below(schemes.length)] ?? "");
      const glue = glues[below(glues.length)] ?? "";
      const trail = ["", " ", "\n", "\t \r", "/x", "/x?q=1#f"][below(6)] ?? "";
      const host = "h".repeat([1, 20, 190][below(3)] ?? 1);
      const urls = [
        `${lead}${scheme}${glue}${inner}@${host}${trail}`,
        `${lead}${scheme}${glue}${inner}:${inner}@${host}${trail}`,
        `${lead}${scheme}${glue}u\\${inner}@${host}${trail}`,
        `${lead}${scheme}${glue}${host}/${inner}@${host}${trail}`,
        `${lead}${scheme}${glue}${host}?${inner}@${host}${trail}`,
      ];
      const shown = reportUrl(urls[below(urls.length)] ?? "");
      expect(new TextEncoder().encode(shown).length).toBeLessThanOrEqual(200);
      let leaked = "";
      for (let at = 0; at + 4 <= secret.length && !leaked; at++) {
        if (shown.includes(secret.slice(at, at + 4))) leaked = secret.slice(at, at + 4);
      }
      expect(leaked).toBe("");
    }
  });
});
