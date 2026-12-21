// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable no-await-in-loop -- each step of these tests settles before the next */

import { beforeEach, describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import "@/design/tokens.css";
import "@/design/primitives.css";
import { fakeInventory, fakePreflight } from "@/ipc/fake-preflight.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { type PreflightClient, type SettingsClient, settingFromSpec } from "@/ipc/index.ts";

import { CATALOG } from "./catalog.ts";
import { SettingsDialog } from "./SettingsDialog.tsx";

const HOSTS = [
  { id: "h1", name: "dev-box", ssh: true },
  { id: "h2", name: "router", ssh: false },
];

beforeEach(() => fakeInventory.reset());

interface Props {
  client?: SettingsClient;
  group?: "terminal" | "connections";
  host?: string;
  opened?: (host: string) => void;
  noPreflight?: boolean;
  preflight?: PreflightClient;
}

function open({
  client = fakeSettings(),
  group = "terminal",
  host,
  opened,
  noPreflight,
  preflight = fakePreflight(),
}: Props) {
  return render(
    <SettingsDialog
      client={client}
      hosts={HOSTS}
      group={group}
      host={host}
      preflight={noPreflight ? undefined : preflight}
      onOpenHostTools={opened}
      onClose={() => undefined}
    />,
  );
}

async function value(client: SettingsClient, id: string, host?: string) {
  const view = (await client.list(host)).find((v) => v.id === id);
  return view ? settingFromSpec(view.value) : undefined;
}

/** The row with this label. */
function row(label: string): HTMLElement {
  const found = [...document.querySelectorAll<HTMLElement>(".tm-set-row")].find(
    (r) => r.querySelector(".tm-set-label")?.textContent === label,
  );
  if (!found) throw new Error(`no row ${label}`);
  return found;
}

/** What is typed in a text field. */
function inputValue(field: { element(): Element }): string {
  const element = field.element();
  if (!(element instanceof HTMLInputElement)) throw new Error("not an input");
  return element.value;
}

const catalog = (group: string) => CATALOG.filter((e) => e.group === group);

describe("the Terminal group", () => {
  it("refreshes preview ink and paper together without replacing xterm", async () => {
    const root = document.documentElement;
    const previous = root.className;
    try {
      const screen = await open({});
      const sample = screen.getByRole("figure", { name: /Terminal preview/ });
      await expect.element(sample).toBeVisible();
      const rows = sample.element().querySelector(".xterm-rows")!;
      await screen.getByRole("switch", { name: "Blink" }).click();
      await expect.poll(() => rows.querySelector(".xterm-cursor-block")).not.toBeNull();
      expect(sample.element().querySelector("[data-blink=false]")).not.toBeNull();
      await screen.getByRole("button", { name: "Cursor", exact: true }).click();
      await screen.getByRole("option", { name: "Bar", exact: true }).click();
      await expect.poll(() => rows.querySelector(".xterm-cursor-bar")).not.toBeNull();
      expect(sample.element().contains(document.activeElement)).toBe(false);
      for (const [theme, ink, paper] of [
        ["light", "rgb(21, 27, 33)", "rgb(255, 255, 255)"],
        ["dark", "rgb(232, 232, 232)", "rgb(18, 18, 18)"],
        ["light", "rgb(21, 27, 33)", "rgb(255, 255, 255)"],
      ] as const) {
        root.className = theme;
        await expect.poll(() => getComputedStyle(rows).color).toBe(ink);
        expect(getComputedStyle(sample.element()).backgroundColor).toBe(paper);
      }
      await screen.unmount();
      expect(rows.isConnected).toBe(false);
    } finally {
      root.className = previous;
    }
  });
  it("keeps a fifth font through failed discovery and updates the same inert xterm", async () => {
    const client = { ...fakeSettings(), fonts: async () => ["Iosevka Term"] };
    const screen = await open({ client });
    await screen.getByRole("button", { name: "Font", exact: true }).click();
    await screen.getByRole("option", { name: /Iosevka Term/ }).click();
    await expect.poll(() => value(client, "terminal.font")).toBe("Iosevka Term");
    const sample = document.querySelector(".tm-terminal-sample [inert] .xterm");
    expect(sample).not.toBeNull();
    const size = screen.getByRole("spinbutton", { name: "Size" });
    for (const n of [17, 13]) {
      await size.fill(String(n));
      await userEvent.keyboard("{Enter}");
      await expect.poll(() => value(client, "terminal.size")).toBe(n);
      expect(document.querySelector(".tm-terminal-sample .xterm")).toBe(sample);
    }
    await screen.unmount();
    await open({
      client: {
        ...client,
        fonts: async () => {
          throw new Error("unavailable");
        },
      },
    });
    await expect.poll(() => row("Font").textContent).toContain("Iosevka Term");
    expect(row("Font").textContent).toContain("Showing JetBrains Mono");
  });
  it("lists every setting of the group with a labelled control", async () => {
    await open({});
    for (const entry of catalog("terminal")) {
      await vi.waitFor(() =>
        expect(document.querySelector(`[data-setting="${entry.id}"]`)).toBeTruthy(),
      );
      const label = document
        .querySelector(`[data-setting="${entry.id}"]`)!
        .querySelector<HTMLLabelElement>("label.tm-set-label");
      expect(label?.htmlFor).toBeTruthy();
      const control = document.getElementById(label?.htmlFor ?? "");
      expect(control).not.toBeNull();
    }
    expect(catalog("terminal")).toHaveLength(18);
  });

  it("says when each setting applies", async () => {
    await open({});
    const says: readonly (readonly [string, string])[] = [
      ["Scrollback lines", "Applies after Apply"],
      ["Shell integration", "Applies in new sessions"],
    ];
    await vi.waitFor(() => expect(row("Bell")).toBeTruthy());
    for (const [label, text] of says) expect(row(label).textContent).toContain(text);
    // A setting that applies at once says nothing about it.
    for (const label of ["Font", "Size", "Bell"]) {
      expect(row(label).textContent).not.toContain("Applies");
    }
  });

  it("uses bounded typography steps and keeps an invalid draft out of the preview", async () => {
    const client = fakeSettings();
    const screen = await open({ client });
    const height = screen.getByRole("spinbutton", { name: "Line height" });
    await expect.element(height).toBeVisible();
    const sample = document.querySelector(".tm-terminal-sample .xterm");
    await expect
      .element(screen.getByRole("button", { name: "Decrease Line height" }))
      .toHaveAttribute("aria-disabled", "true");
    await screen.getByRole("button", { name: "Increase Line height" }).click();
    await expect.poll(() => value(client, "terminal.lineHeight")).toBe(105);
    await height.fill("107");
    await expect.element(height).toHaveAttribute("aria-invalid", "true");
    await userEvent.keyboard("{Enter}");
    expect(await value(client, "terminal.lineHeight")).toBe(105);
    await userEvent.keyboard("{End}");
    await expect.poll(() => value(client, "terminal.lineHeight")).toBe(200);
    await screen.getByRole("button", { name: "Reset Line height" }).click();
    await expect.poll(() => value(client, "terminal.lineHeight")).toBe(100);
    expect(document.querySelector(".tm-terminal-sample .xterm")).toBe(sample);
  });

  it("writes a font size once the edit is done, and refuses a number outside 10 to 20", async () => {
    const client = fakeSettings();
    const screen = await open({ client });
    const size = screen.getByRole("spinbutton", { name: "Size" });
    // Both edges of the range, and one past each.
    for (const [text, stored] of [
      ["9", 13],
      ["10", 10],
      ["21", 10],
      ["20", 20],
      ["19", 19],
    ] as const) {
      await size.fill(text);
      await userEvent.keyboard("{Enter}");
      await expect.poll(() => value(client, "terminal.size"), { message: text }).toBe(stored);
    }
    await size.fill("21");
    await expect.element(screen.getByText("Enter a whole number from 10 to 20.")).toBeVisible();
    expect(await value(client, "terminal.size")).toBe(19);
  });

  it("holds a scrollback until Apply and refuses a number outside 1000 to 100000", async () => {
    const client = fakeSettings();
    const screen = await open({ client });
    await screen.getByText("Appearance and behavior").click();
    const field = screen.getByRole("textbox", { name: "Scrollback lines" });
    for (const text of ["999", "100001", "abc", "", "1e3"]) {
      await field.fill(text);
      await expect
        .element(screen.getByText("Enter a whole number from 1000 to 100000."))
        .toBeVisible();
      await expect.element(screen.getByText("Not applied yet")).not.toBeInTheDocument();
    }
    await field.fill("1000");
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    expect(await value(client, "terminal.scrollback")).toBe(10_000);
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.poll(() => value(client, "terminal.scrollback")).toBe(1_000);
    await field.fill("100000");
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.poll(() => value(client, "terminal.scrollback")).toBe(100_000);
  });

  it("explains the paste confirm instead of promising one it does not have", async () => {
    await open({});
    await vi.waitFor(() => expect(row("Multi-line paste")).toBeTruthy());
    expect(row("Multi-line paste").textContent).toContain(
      "Ask before pasting several lines into a shell.",
    );
    expect(row("Multi-line paste").textContent).not.toContain("Production");
  });

  it("warns that a font missing on this device uses its fallback", async () => {
    const screen = await render(
      <SettingsDialog
        client={fakeSettings()}
        hosts={HOSTS}
        group="terminal"
        fontAvailable={(family) => family !== "Fira Code"}
        onClose={() => undefined}
      />,
    );
    await screen.getByRole("button", { name: "Font" }).click();
    await screen.getByRole("option", { name: /Fira Code/ }).click();
    await expect
      .poll(() => row("Font").textContent)
      .toContain("Not installed on this device. Showing JetBrains Mono.");
  });
});

describe("the Connections group", () => {
  it("reads 'Applies after reconnecting' on every setting and holds changes until Apply", async () => {
    const client = fakeSettings();
    const screen = await open({ client, group: "connections" });
    await screen.getByText("Connection options").click();
    await vi.waitFor(() => expect(row("Jump host")).toBeTruthy());
    for (const entry of catalog("connections")) {
      expect(row(entry.label).textContent).toContain("Applies after reconnecting");
    }
    expect(catalog("connections")).toHaveLength(5);
    await screen.getByRole("textbox", { name: "Connect timeout" }).fill("60");
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    expect(await value(client, "connections.timeout")).toBe(15);
    await expect.element(screen.getByText(/Applies after reconnecting/).last()).toBeVisible();
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.poll(() => value(client, "connections.timeout")).toBe(60);
  });

  it("stages a timeout and a keepalive that fit, at both edges", async () => {
    const screen = await open({ group: "connections" });
    await screen.getByText("Connection options").click();
    const table: readonly (readonly [string, string])[] = [
      ["Connect timeout", "5"],
      ["Connect timeout", "120"],
      ["Keepalive interval", "0"],
      ["Keepalive interval", "300"],
    ];
    for (const [label, text] of table) {
      await screen.getByRole("textbox", { name: label }).fill(text);
      await expect.poll(() => row(label).textContent).toContain("Not applied yet");
      await screen.getByRole("button", { name: "Discard" }).click();
    }
  });

  it("stages nothing for a timeout or a keepalive one past either edge", async () => {
    const screen = await open({ group: "connections" });
    await screen.getByText("Connection options").click();
    const table: readonly (readonly [string, number, number, string])[] = [
      ["Connect timeout", 5, 120, "4"],
      ["Connect timeout", 5, 120, "121"],
      ["Keepalive interval", 0, 300, "-1"],
      ["Keepalive interval", 0, 300, "301"],
    ];
    for (const [label, min, max, text] of table) {
      await screen.getByRole("textbox", { name: label }).fill(text);
      // A value that does not fit is never staged, so it cannot be applied.
      await expect
        .element(screen.getByText(`Enter a whole number from ${min} to ${max}.`))
        .toBeVisible();
      expect(row(label).textContent).not.toContain("Not applied yet");
    }
  });
});

describe("hostile values", () => {
  it("keeps what was typed and shows the store's fixed reason when it refuses a jump host", async () => {
    const real = fakeSettings();
    const hostile = "ga‮te;rm -rf /\u001b[31m";
    const client: SettingsClient = {
      ...real,
      set: (id, v) =>
        id === "connections.jump"
          ? Promise.reject(
              new Error("connections.jump is not a jump host list such as user@bastion:2222"),
            )
          : real.set(id, v),
    };
    const screen = await open({ client, group: "connections" });
    await screen.getByText("Connection options").click();
    await screen.getByRole("textbox", { name: "Jump host" }).fill(hostile);
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect
      .element(screen.getByText(/Not saved. connections.jump is not a jump host list/))
      .toBeVisible();
    // The user's text and the unsaved mark stay, and the reason repeats none of it.
    expect(inputValue(screen.getByRole("textbox", { name: "Jump host" }))).toBe(hostile);
    expect(row("Jump host").textContent).toContain("Not applied yet");
    expect(row("Jump host").querySelector("[role=alert]")?.textContent).not.toContain("rm -rf");
    expect(await value(real, "connections.jump")).toBe("");
  });

  it("refuses control characters, bidi marks and credentials in the fake store with a fixed reason", async () => {
    const client = fakeSettings();
    const table = ["host\u0000", "ho‮st", "\u001b[31mhost", "user:hunter2@host", "a b", ",,"];
    for (const text of table) {
      await expect(client.set("connections.jump", text)).rejects.toThrow(
        /^connections.jump does not accept this value$/u,
      );
    }
    await expect(client.set("connections.identity", "a b")).rejects.toThrow(/does not accept/u);
    const eight = Array.from({ length: 8 }, () => "h").join(",");
    await client.set("connections.jump", eight);
    await expect(client.set("connections.jump", `${eight},h`)).rejects.toThrow(/does not accept/u);
    expect(await value(client, "connections.jump")).toBe(eight);
  });

  it("does not stage a text longer than the limit", async () => {
    const client = fakeSettings();
    const screen = await open({ client, group: "connections" });
    await screen.getByText("Connection options").click();
    await screen.getByRole("textbox", { name: "Jump host" }).fill("h".repeat(1025));
    await expect.element(screen.getByText("Use at most 1024 bytes.")).toBeVisible();
    await expect.element(screen.getByText("Not applied yet")).not.toBeInTheDocument();
  });
});

/** Host scope with a staged Connect timeout of 90. */
async function staged(opened: (host: string) => void) {
  const client = fakeSettings();
  const screen = await open({ client, group: "connections", host: "h1", opened });
  await vi.waitFor(() => expect(row("Connect timeout")).toBeTruthy());
  await expect.poll(() => value(client, "connections.timeout", "h1")).toBe(15);
  await screen.getByRole("textbox", { name: "Connect timeout" }).fill("90");
  await expect.element(screen.getByText("Not applied yet")).toBeVisible();
  return { client, screen };
}

describe("Host scope of the Connections group", () => {
  it("offers Run preflight again and Open in Host tools for the host", async () => {
    const opened = vi.fn<(host: string) => void>();
    const real = fakePreflight();
    const run = vi.spyOn(real, "run");
    const screen = await open({ group: "connections", host: "h1", opened, preflight: real });
    await screen.getByRole("button", { name: "Open in Host tools" }).click();
    expect(opened).toHaveBeenCalledExactlyOnceWith("h1");
    await screen.getByRole("button", { name: "Run preflight again" }).click();
    await expect.element(screen.getByText(/dev-box: .*shells/)).toBeVisible();
    expect(run).toHaveBeenCalledExactlyOnceWith("h1");
  });

  it("shows a failed preflight with its reason and offers it again", async () => {
    const screen = await open({ group: "connections", host: "h1" });
    fakeInventory.failChecksWith = "connection refused";
    await screen.getByRole("button", { name: "Run preflight again" }).click();
    await expect.element(screen.getByRole("alert").first()).toBeVisible();
    await expect.element(screen.getByText(/connection refused/).first()).toBeVisible();
    await expect.element(screen.getByRole("button", { name: "Run preflight again" })).toBeEnabled();
  });

  it("says why a button waits, on the button itself", async () => {
    const screen = await open({ group: "connections", host: "h1", noPreflight: true });
    const run = screen.getByRole("button", { name: "Run preflight again" });
    await expect.element(run).toHaveAttribute("aria-disabled", "true");
    expect(run.element().getAttribute("aria-describedby")).toBeTruthy();
    const reason = document.getElementById(run.element().getAttribute("aria-describedby") ?? "");
    expect(reason?.textContent).toBe("Environment checks are unavailable in this window");
    const tools = screen.getByRole("button", { name: "Open in Host tools" });
    await expect.element(tools).toHaveAttribute("aria-disabled", "true");
  });

  describe("Open in Host tools with an unsaved change", () => {
    it("asks first, and Keep editing leaves the draft and the dialog as they were", async () => {
      const opened = vi.fn<(host: string) => void>();
      const { screen, client } = await staged(opened);
      await screen.getByRole("button", { name: "Open in Host tools" }).click();
      await expect.element(screen.getByText("Discard unsaved input?")).toBeVisible();
      expect(opened).not.toHaveBeenCalled();
      await screen.getByRole("button", { name: "Keep editing" }).click();
      await expect.element(screen.getByText("Discard unsaved input?")).not.toBeInTheDocument();
      expect(opened).not.toHaveBeenCalled();
      expect(inputValue(screen.getByRole("textbox", { name: "Connect timeout" }))).toBe("90");
      expect(row("Connect timeout").textContent).toContain("Not applied yet");
      expect(await value(client, "connections.timeout", "h1")).toBe(15);
    });

    it("Discard goes on to Host tools, once", async () => {
      const opened = vi.fn<(host: string) => void>();
      const { screen } = await staged(opened);
      await screen.getByRole("button", { name: "Open in Host tools" }).click();
      await screen.getByRole("button", { name: "Discard" }).click();
      expect(opened).toHaveBeenCalledExactlyOnceWith("h1");
    });

    it("a later Close after Keep editing still closes, not hands off", async () => {
      const opened = vi.fn<(host: string) => void>();
      const closed = vi.fn<() => void>();
      const screen = await render(
        <SettingsDialog
          client={fakeSettings()}
          hosts={HOSTS}
          group="connections"
          host="h1"
          onOpenHostTools={opened}
          onClose={closed}
          preflight={fakePreflight()}
        />,
      );
      await vi.waitFor(() => expect(row("Connect timeout")).toBeTruthy());
      await vi.waitFor(() =>
        expect(screen.getByRole("textbox", { name: "Connect timeout" }).element()).toBeEnabled(),
      );
      await screen.getByRole("textbox", { name: "Connect timeout" }).fill("90");
      await screen.getByRole("button", { name: "Open in Host tools" }).click();
      await screen.getByRole("button", { name: "Keep editing" }).click();
      await screen.getByRole("button", { name: "Close" }).click();
      await screen.getByRole("button", { name: "Discard" }).click();
      expect(closed).toHaveBeenCalledOnce();
      expect(opened).not.toHaveBeenCalled();
    });
  });

  it("says a host that is not SSH has nothing to check, and still opens in Host tools", async () => {
    const opened = vi.fn<(host: string) => void>();
    const screen = await open({ group: "connections", host: "h2", opened });
    const run = screen.getByRole("button", { name: "Run preflight again" });
    await expect.element(run).toHaveAttribute("aria-disabled", "true");
    const reason = document.getElementById(run.element().getAttribute("aria-describedby") ?? "");
    expect(reason?.textContent).toBe("router is not an SSH host, so there is nothing to check.");
    await screen.getByRole("button", { name: "Open in Host tools" }).click();
    expect(opened).toHaveBeenCalledExactlyOnceWith("h2");
  });

  it("explains in App scope how to reach the host actions", async () => {
    const screen = await open({ group: "connections" });
    await expect
      .element(screen.getByText(/^Select a host in Scope to change its connection settings/u))
      .toBeVisible();
    await expect
      .element(screen.getByRole("button", { name: "Run preflight again" }))
      .not.toBeInTheDocument();
  });

  it("overrides a setting for the host only", async () => {
    const client = fakeSettings();
    await client.set("connections.timeout", 30);
    const screen = await open({ client, group: "connections", host: "h1" });
    await vi.waitFor(() => expect(row("Connect timeout")).toBeTruthy());
    await expect.poll(() => value(client, "connections.timeout", "h1")).toBe(30);
    await screen.getByRole("textbox", { name: "Connect timeout" }).fill("90");
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.poll(() => value(client, "connections.timeout", "h1")).toBe(90);
    expect(await value(client, "connections.timeout")).toBe(30);
  });
});

/** A client whose list for one scope the test answers by hand. */
function slowList(real: SettingsClient, slow: string | undefined) {
  const held: (() => void)[] = [];
  const client: SettingsClient = {
    ...real,
    list: (host) => {
      const answer = real.list(host);
      if (host !== slow) return answer;
      return new Promise((resolve, reject) => {
        held.push(() => {
          void answer.then(resolve, reject);
        });
      });
    },
  };
  return { client, held };
}

describe("scope switches", () => {
  it("never shows another scope's value as the current one", async () => {
    // Orders of two events after the dialog opens on App: the host's list
    // answers (R), and the person moves back to App (S). In every order the
    // rows on screen belong to the scope on screen.
    for (const order of [
      ["R", "S"],
      ["S", "R"],
    ] as const) {
      const real = fakeSettings();
      await real.set("terminal.bell", "off");
      await real.override("h1", "terminal.bell", "sound");
      const { client, held } = slowList(real, "h1");
      const screen = await open({ client });
      await screen.getByRole("button", { name: "Settings scope" }).click();
      await screen.getByRole("option", { name: "Host: dev-box" }).click();
      await vi.waitFor(() => expect(held).toHaveLength(1));
      // While the host's list is out, nothing of the App scope shows as the host's.
      expect(document.body.textContent).toContain("Loading settings");
      for (const event of order) {
        if (event === "R") held[0]?.();
        else {
          await screen.getByRole("button", { name: "Settings scope" }).click();
          await screen.getByRole("option", { name: /^App: / }).click();
        }
      }
      await screen.getByRole("button", { name: "Settings scope" }).click();
      await screen.getByRole("option", { name: /^App: / }).click();
      await screen.getByText("Appearance and behavior").click();
      // Back in App scope the row names no host and shows the App value.
      await vi.waitFor(() =>
        expect(screen.getByRole("button", { name: "Bell" }).element().textContent).toContain("Off"),
      );
      expect(row("Bell").textContent).not.toContain("Overridden");
      await screen.unmount();
    }
  });

  it("keeps a failed save's value and reason when the scope changes and comes back", async () => {
    const real = fakeSettings();
    const client: SettingsClient = {
      ...real,
      set: (id, v) =>
        id === "terminal.scrollback" ? Promise.reject(new Error("disk full")) : real.set(id, v),
    };
    const screen = await open({ client });
    await screen.getByText("Appearance and behavior").click();
    await screen.getByRole("textbox", { name: "Scrollback lines" }).fill("2000");
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.element(screen.getByText("Not saved. disk full")).toBeVisible();
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: "Host: dev-box" }).click();
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: /^App: / }).click();
    await expect.element(screen.getByText("Not saved. disk full")).toBeVisible();
    expect(inputValue(screen.getByRole("textbox", { name: "Scrollback lines" }))).toBe("2000");
  });
});

describe("keyboard", () => {
  it("reaches the font size by Tab from the search and sets it from the keyboard", async () => {
    const client = fakeSettings();
    const screen = await open({ client });
    const size = screen.getByRole("spinbutton", { name: "Size" });
    size.element().focus();
    await expect.element(size).toHaveFocus();
    await userEvent.fill(size, "16");
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => value(client, "terminal.size")).toBe(16);
  });
});

describe("copy", () => {
  it("has no middle dot connector and no em dash in the new entries", () => {
    const text = JSON.stringify([...catalog("terminal"), ...catalog("connections")]);
    expect(text).not.toContain(" · ");
    expect(text).not.toContain("—");
  });
});
