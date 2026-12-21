// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import "@/design/tokens.css";
import "@/design/primitives.css";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { BUILTIN_DEFINITIONS, fakeSettings } from "@/ipc/fake-settings.ts";
import { SessionCommandError, type SettingsClient, settingFromSpec } from "@/ipc/index.ts";

import { SettingsDialog } from "./SettingsDialog.tsx";

const HOSTS = [
  { id: "h1", name: "dev-box" },
  { id: "h2", name: "db-1" },
];
const DEFS = BUILTIN_DEFINITIONS;
const root = document.documentElement;

afterEach(() => {
  root.classList.remove("light", "dark");
  root.style.removeProperty("--tm-fs-md");
  for (const a of ["data-density", "data-motion"]) root.removeAttribute(a);
});

/** The button of a row, found by the row's label and the start of the button's text. */
function rowButton(label: string, text: string): HTMLElement {
  const row = [...document.querySelectorAll(".tm-set-row")].find(
    (r) => r.querySelector(".tm-set-label")?.textContent === label,
  );
  const button = [...(row?.querySelectorAll("button") ?? [])].find((b) =>
    b.textContent?.startsWith(text),
  );
  if (!button) throw new Error(`no ${text} button on ${label}`);
  return button;
}

/** A promise settled by the test. */
function gate<T = void>() {
  let resolve!: (v: T) => void;
  let reject!: (e: Error) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function value(client: SettingsClient, id: string, host?: string) {
  const view = (await client.list(host)).find((v) => v.id === id);
  return view ? settingFromSpec(view.value) : undefined;
}

describe("Apply while saving", () => {
  it("keeps a draft staged during the save and writes only the batch", async () => {
    const real = fakeSettings(undefined, DEFS);
    const first = gate();
    const client: SettingsClient = {
      ...real,
      set: async (id, v) => {
        if (id === "terminal.scrollback" && v === 20000) await first.promise;
        return real.set(id, v);
      },
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} group="terminal" onClose={() => undefined} />,
    );
    await screen.getByText("Appearance and behavior").click();
    const box = screen.getByRole("textbox", { name: "Scrollback lines" });
    await box.fill("20000");
    await screen.getByRole("button", { name: "Apply" }).click();
    await box.fill("30000");
    first.resolve();
    await expect.poll(() => value(real, "terminal.scrollback")).toBe(20000);
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    await expect.element(box).toHaveValue("30000");
    await expect.element(screen.getByText("1 change not applied")).toBeVisible();
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.poll(() => value(real, "terminal.scrollback")).toBe(30000);
    await expect.element(screen.getByText("Not applied yet")).not.toBeInTheDocument();
  });
});

describe("overlapping instant writes", () => {
  it("a refused Theme goes back alone and leaves the saved density in the preview", async () => {
    const real = fakeSettings();
    const held = gate();
    const client: SettingsClient = {
      ...real,
      set: async (id, v) => {
        if (id === "appearance.theme") await held.promise;
        return real.set(id, v);
      },
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Theme" }).click();
    await screen.getByRole("option", { name: "Dark" }).click();
    await screen.getByRole("button", { name: "Density" }).click();
    await screen.getByRole("option", { name: "Compact" }).click();
    expect(root.classList.contains("dark")).toBe(true);
    expect(root.getAttribute("data-density")).toBe("compact");
    held.reject(new Error("the file is read only"));
    await expect.element(screen.getByText("Not saved. the file is read only")).toBeVisible();
    await expect.poll(() => value(real, "appearance.density")).toBe("compact");
    expect(await value(real, "appearance.theme")).toBe("system");
    expect(root.classList.contains("dark")).toBe(false);
    expect(root.getAttribute("data-density")).toBe("compact");
  });

  it("a slow answer does not undo a newer edit", async () => {
    const real = fakeSettings();
    const held = gate();
    const client: SettingsClient = {
      ...real,
      set: async (id, v) => {
        if (id === "appearance.theme") await held.promise;
        return real.set(id, v);
      },
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Theme" }).click();
    await screen.getByRole("option", { name: "Dark" }).click();
    await screen.getByRole("button", { name: "Increase Interface font size" }).click();
    held.resolve();
    await expect.poll(() => value(real, "appearance.uiSize")).toBe(14);
    expect(root.style.getPropertyValue("--tm-fs-md")).toBe("14px");
    expect(root.classList.contains("dark")).toBe(true);
  });
});

const busy = () => new SessionCommandError({ code: "busy", message: "the store is busy" });

describe("a store that answers Busy", () => {
  it("follows a late commit: the dialog and the preview end on the committed value", async () => {
    const real = fakeSettings();
    let asked = 0;
    const client: SettingsClient = {
      ...real,
      set: async (id, v) => {
        await real.set(id, v);
        throw busy();
      },
      settled: async () => {
        asked += 1;
        return { pending: asked < 2, settings: await real.list() };
      },
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Theme" }).click();
    await screen.getByRole("option", { name: "Dark" }).click();
    await expect.poll(() => asked).toBeGreaterThanOrEqual(2);
    await expect.element(screen.getByRole("button", { name: "Theme" })).toHaveTextContent("Dark");
    expect(root.classList.contains("dark")).toBe(true);
    expect(document.body.textContent).not.toContain("Not saved");
  });

  it("goes back and says so when the store never took the change", async () => {
    const real = fakeSettings();
    const client: SettingsClient = {
      ...real,
      set: () => Promise.reject(busy()),
      settled: async () => ({ pending: false, settings: await real.list() }),
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Theme" }).click();
    await screen.getByRole("option", { name: "Dark" }).click();
    await expect
      .element(screen.getByText("Not saved. the store was busy and did not take the change"))
      .toBeVisible();
    expect(root.classList.contains("dark")).toBe(false);
  });

  it("Apply waits for the settlement too", async () => {
    const real = fakeSettings();
    const client: SettingsClient = {
      ...real,
      set: async (id, v) => {
        await real.set(id, v);
        throw busy();
      },
      settled: async () => ({ pending: false, settings: await real.list() }),
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} group="workspace" onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "On launch" }).click();
    await screen.getByRole("option", { name: "New local terminal" }).click();
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.element(screen.getByText(/^Applied 1 setting/)).toBeVisible();
    await expect.element(screen.getByText("Not applied yet")).not.toBeInTheDocument();
  });
});

describe("Try again", () => {
  it("a retry left behind by a scope change does not bring Loading back", async () => {
    const real = fakeSettings(undefined, DEFS);
    const retry = gate<Awaited<ReturnType<SettingsClient["list"]>>>();
    let h1Reads = 0;
    const client: SettingsClient = {
      ...real,
      list: (host) => {
        if (host !== "h1") return real.list(host);
        h1Reads += 1;
        return h1Reads === 1 ? Promise.reject(new Error("no answer")) : retry.promise;
      },
    };
    const screen = await render(
      <SettingsDialog
        client={client}
        hosts={HOSTS}
        group="terminal"
        host="h1"
        onClose={() => undefined}
      />,
    );
    await expect.element(screen.getByText("Could not read the settings. no answer")).toBeVisible();
    await screen.getByRole("button", { name: "Try again" }).click();
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: "Host: db-1" }).click();
    await expect.element(screen.getByText("Scrollback lines")).toBeVisible();
    retry.resolve(await real.list("h1"));
    await new Promise((r) => setTimeout(r, 50));
    await expect.element(screen.getByText("Scrollback lines")).toBeVisible();
    await expect.element(screen.getByText("Loading settings")).not.toBeInTheDocument();
  });

  it("Try again reads the scope again and shows it", async () => {
    const real = fakeSettings();
    let reads = 0;
    const client: SettingsClient = {
      ...real,
      list: (host) => (reads++ === 0 ? Promise.reject(new Error("no answer")) : real.list(host)),
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Try again" }).click();
    await expect.element(screen.getByText("Interface font")).toBeVisible();
  });
});

describe("returning to the previous value while Apply is saving", () => {
  it("keeps the retyped old value as a new change", async () => {
    const real = fakeSettings(undefined, DEFS);
    const first = gate();
    const client: SettingsClient = {
      ...real,
      set: async (id, v) => {
        if (id === "terminal.scrollback" && v === 20000) await first.promise;
        return real.set(id, v);
      },
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} group="terminal" onClose={() => undefined} />,
    );
    await screen.getByText("Appearance and behavior").click();
    const box = screen.getByRole("textbox", { name: "Scrollback lines" });
    await box.fill("20000");
    await screen.getByRole("button", { name: "Apply" }).click();
    await box.fill("10000");
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    first.resolve();
    await expect.poll(() => value(real, "terminal.scrollback")).toBe(20000);
    await expect.element(box).toHaveValue("10000");
    await expect.element(screen.getByText("1 change not applied")).toBeVisible();
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.poll(() => value(real, "terminal.scrollback")).toBe(10000);
  });
});

describe("a recovery read after a refused edit", () => {
  it("does not undo a density saved while the read is paused", async () => {
    const real = fakeSettings();
    const held = gate();
    const readGate = gate();
    let pauseNext = false;
    const client: SettingsClient = {
      ...real,
      set: async (id, v) => {
        if (id === "appearance.theme") await held.promise;
        return real.set(id, v);
      },
      list: async (host) => {
        const old = await real.list(host);
        if (pauseNext) {
          pauseNext = false;
          await readGate.promise;
        }
        return old;
      },
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await expect.element(screen.getByText("Interface font")).toBeVisible();
    await screen.getByRole("button", { name: "Theme" }).click();
    await screen.getByRole("option", { name: "Dark" }).click();
    pauseNext = true;
    held.reject(new Error("the file is read only"));
    await expect.element(screen.getByText("Not saved. the file is read only")).toBeVisible();
    await screen.getByRole("button", { name: "Density" }).click();
    await screen.getByRole("option", { name: "Compact" }).click();
    readGate.resolve();
    await expect.poll(() => value(real, "appearance.density")).toBe("compact");
    await new Promise((r) => setTimeout(r, 50));
    expect(root.getAttribute("data-density")).toBe("compact");
    expect(root.classList.contains("dark")).toBe(false);
  });
});

const settledNothing = (real: SettingsClient): Pick<SettingsClient, "settled"> => ({
  settled: async () => ({ pending: false, settings: await real.list() }),
});

describe("Busy that does not commit", () => {
  it("a group reset reports what the store holds and keeps the drafts", async () => {
    const real = fakeSettings();
    await real.set("workspace.railLabels", false);
    const client: SettingsClient = {
      ...real,
      ...settledNothing(real),
      resetGroup: () => Promise.reject(busy()),
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} group="workspace" onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "On launch" }).click();
    await screen.getByRole("option", { name: "New local terminal" }).click();
    await screen.getByRole("button", { name: "Reset group" }).click();
    await screen.getByRole("button", { name: "Reset", exact: true }).click();
    await expect
      .element(
        screen.getByText(
          "Could not reset Workspace & navigation. The store was busy and did not apply it.",
        ),
      )
      .toBeVisible();
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    expect(await value(real, "workspace.railLabels")).toBe(false);
  });

  it("an override the store did not take shows an error row", async () => {
    const real = fakeSettings(undefined, DEFS);
    const client: SettingsClient = {
      ...real,
      ...settledNothing(real),
      override: () => Promise.reject(busy()),
    };
    const screen = await render(
      <SettingsDialog
        client={client}
        hosts={HOSTS}
        group="terminal"
        host="h1"
        onClose={() => undefined}
      />,
    );
    await vi.waitFor(() => expect(rowButton("Scrollback lines", "Pin value")).toBeTruthy());
    rowButton("Scrollback lines", "Pin value").click();
    await expect
      .element(screen.getByText("Not saved. the store was busy and did not take the change"))
      .toBeVisible();
    const row = rowButton("Scrollback lines", "Pin value").closest(".tm-set-row");
    expect(row?.textContent).toContain("Inherited from App");
  });
});

describe("a host that is not saved", () => {
  it("falls back to App and says so when opened on an unknown host", async () => {
    const real = fakeSettings();
    const override = vi.fn<SettingsClient["override"]>((h, id, v) => real.override(h, id, v));
    const screen = await render(
      <SettingsDialog
        client={{ ...real, override }}
        hosts={[HOSTS[0] ?? { id: "h1", name: "dev-box" }]}
        host="gone"
        onClose={() => undefined}
      />,
    );
    await expect
      .element(screen.getByText("The host you asked for is no longer saved. Showing App settings."))
      .toBeVisible();
    await expect
      .poll(() => screen.getByRole("button", { name: "Settings scope" }).element().textContent)
      .toContain("App");
    await expect.element(screen.getByText("Interface font")).toBeVisible();
    await expect.element(screen.getByText("Overridden for")).not.toBeInTheDocument();
    await screen.getByRole("button", { name: "Theme" }).click();
    await screen.getByRole("option", { name: "Dark" }).click();
    await expect.poll(() => value(real, "appearance.theme")).toBe("dark");
    expect(override).not.toHaveBeenCalled();
  });

  it("does not load local agents or launch permissions after losing the selected host", async () => {
    const client = fakeSettings();
    const preflight = new FakeInventory();
    const read = vi.spyOn(preflight, "get");
    const dialog = (hosts: typeof HOSTS) => (
      <SettingsDialog
        client={client}
        hosts={hosts}
        host="h1"
        group="agents"
        preflight={preflight}
        onClose={() => undefined}
      />
    );
    const screen = await render(dialog(HOSTS));
    const inventory = screen.getByRole("region", { name: "Agent CLIs" });
    await expect.element(inventory).toBeVisible();
    await screen.rerender(dialog([]));
    await expect
      .element(screen.getByText("The host you asked for is no longer saved. Showing App settings."))
      .toBeVisible();
    await expect.element(screen.getByText("Session behavior")).toBeVisible();
    await expect.element(inventory).not.toBeInTheDocument();
    expect(read).not.toHaveBeenCalledWith(null);
  });

  it("falls back to App when the host is removed while the dialog is open", async () => {
    const client = fakeSettings();
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} host="h1" onClose={() => undefined} />,
    );
    await expect
      .element(screen.getByText("Edits apply only to dev-box.", { exact: false }))
      .toBeVisible();
    await screen.rerender(
      <SettingsDialog client={client} hosts={[]} host="h1" onClose={() => undefined} />,
    );
    await expect
      .element(screen.getByText("The host you asked for is no longer saved. Showing App settings."))
      .toBeVisible();
    await expect
      .poll(() => screen.getByRole("button", { name: "Settings scope" }).element().textContent)
      .toContain("App");
  });
});

describe("Discard", () => {
  it("clears the drafts' failure messages and the could-not-be-saved status", async () => {
    const real = fakeSettings(undefined, DEFS);
    const client: SettingsClient = {
      ...real,
      set: (id, v) =>
        id === "terminal.scrollback" ? Promise.reject(new Error("disk full")) : real.set(id, v),
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} group="terminal" onClose={() => undefined} />,
    );
    await screen.getByText("Appearance and behavior").click();
    await screen.getByRole("textbox", { name: "Scrollback lines" }).fill("20000");
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.element(screen.getByText("Not saved. disk full")).toBeVisible();
    await screen.getByRole("button", { name: "Discard" }).click();
    await expect.element(screen.getByText("Not saved. disk full")).not.toBeInTheDocument();
    await expect.element(screen.getByText(/could not be saved/)).not.toBeInTheDocument();
    await expect.element(screen.getByText("Not applied yet")).not.toBeInTheDocument();
  });
});

async function openWithReset(resetGate: { promise: Promise<void> }) {
  const real = fakeSettings();
  await real.set("workspace.railLabels", false);
  const client: SettingsClient = {
    ...real,
    resetGroup: async (g, h) => {
      await resetGate.promise;
      return real.resetGroup(g, h);
    },
  };
  return render(
    <SettingsDialog client={client} hosts={HOSTS} group="workspace" onClose={() => undefined} />,
  );
}

describe("drafts and Reset group", () => {
  it("keeps a draft staged while the reset is saving", async () => {
    const held = gate();
    const screen = await openWithReset(held);
    await screen.getByRole("button", { name: "Reset group" }).click();
    await screen.getByRole("button", { name: "Reset", exact: true }).click();
    await screen.getByRole("button", { name: "On launch" }).click();
    await screen.getByRole("option", { name: "New local terminal" }).click();
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    held.resolve();
    await expect
      .element(screen.getByText("Workspace & navigation reset to defaults. Host overrides kept."))
      .toBeVisible();
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    await expect.element(screen.getByText("1 change not applied", { exact: false })).toBeVisible();
  });

  it("clears a draft staged before the click", async () => {
    const held = gate();
    const screen = await openWithReset(held);
    await screen.getByRole("button", { name: "On launch" }).click();
    await screen.getByRole("option", { name: "New local terminal" }).click();
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    await screen.getByRole("button", { name: "Reset group" }).click();
    await screen.getByRole("button", { name: "Reset", exact: true }).click();
    held.resolve();
    await expect
      .element(screen.getByText("Workspace & navigation reset to defaults. Host overrides kept."))
      .toBeVisible();
    await expect.element(screen.getByText("Not applied yet")).not.toBeInTheDocument();
  });

  it("keeps a draft made again with the same value while the reset is saving", async () => {
    const held = gate();
    const screen = await openWithReset(held);
    await screen.getByRole("button", { name: "On launch" }).click();
    await screen.getByRole("option", { name: "New local terminal" }).click();
    await screen.getByRole("button", { name: "Reset group" }).click();
    await screen.getByRole("button", { name: "Reset", exact: true }).click();
    await screen.getByRole("button", { name: "On launch" }).click();
    await screen.getByRole("option", { name: "Restore last workspace" }).click();
    await screen.getByRole("button", { name: "On launch" }).click();
    await screen.getByRole("option", { name: "New local terminal" }).click();
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    held.resolve();
    await expect
      .element(screen.getByText("Workspace & navigation reset to defaults. Host overrides kept."))
      .toBeVisible();
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
  });
});

describe("a scope read that started before a write committed", () => {
  it("does not put the old value back, and the next edit builds on the new one", async () => {
    const real = fakeSettings();
    const writeGate = gate();
    const listGate = gate();
    let holdNext = false;
    const client: SettingsClient = {
      ...real,
      set: async (id, v) => {
        if (id === "appearance.theme") await writeGate.promise;
        return real.set(id, v);
      },
      list: async (host) => {
        const old = await real.list(host);
        if (holdNext && host === undefined) {
          holdNext = false;
          await listGate.promise;
        }
        return old;
      },
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await expect.element(screen.getByText("Interface font")).toBeVisible();
    await screen.getByRole("button", { name: "Theme" }).click();
    await screen.getByRole("option", { name: "Dark" }).click();
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: "Host: dev-box" }).click();
    holdNext = true;
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: /^App: / }).click();
    // The App read has captured System. The write commits first, then the old answer arrives.
    writeGate.resolve();
    await expect.poll(() => value(real, "appearance.theme")).toBe("dark");
    await new Promise((r) => setTimeout(r, 50));
    listGate.resolve();
    await new Promise((r) => setTimeout(r, 100));
    await expect
      .poll(() => screen.getByRole("button", { name: "Theme" }).element().textContent)
      .toContain("Dark");
    expect(root.classList.contains("dark")).toBe(true);
    // A following edit starts from Dark.
    await screen.getByRole("button", { name: "Theme" }).click();
    await expect
      .element(screen.getByRole("option", { name: "Dark" }))
      .toHaveAttribute("aria-selected", "true");
    await screen.getByRole("option", { name: "Light" }).click();
    await expect.poll(() => value(real, "appearance.theme")).toBe("light");
  });
});

it("drops only a removed host's drafts while another host is selected", async () => {
  const client = fakeSettings();
  const override = vi.spyOn(client, "override");
  const dialog = (hosts: typeof HOSTS) => (
    <SettingsDialog
      client={client}
      hosts={hosts}
      host="h1"
      group="terminal"
      onClose={() => undefined}
    />
  );
  const screen = await render(dialog(HOSTS));
  const field = screen.getByRole("textbox", { name: "Scrollback lines" });
  await field.fill("20000");
  await screen.getByRole("button", { name: "Settings scope" }).click();
  await screen.getByRole("option", { name: "Host: db-1" }).click();
  await field.fill("25000");
  await expect.element(screen.getByText(/2 changes not applied/)).toBeVisible();
  await screen.rerender(dialog(HOSTS.slice(1)));
  await screen.getByRole("button", { name: "Apply" }).click();
  await expect.poll(() => value(client, "terminal.scrollback", "h2")).toBe(25000);
  expect(override.mock.calls).toEqual([["h2", "terminal.scrollback", 25000]]);
});

it("pins an equal value until Use app value even when App changes elsewhere", async () => {
  const client = fakeSettings();
  const id = "terminal.historySuggestions";
  await client.set(id, false);
  const screen = await render(
    <SettingsDialog
      client={client}
      hosts={HOSTS}
      group="terminal"
      host="h1"
      onClose={() => undefined}
    />,
  );
  const field = screen.getByRole("switch", { name: "History suggestions" });
  await expect.element(field).not.toBeChecked();
  const control = field.element();
  if (!(control instanceof HTMLElement)) throw new Error("Missing switch");
  control.focus();
  expect((await client.list("h1")).find((v) => v.id === id)?.source).not.toBe("host");
  rowButton("History suggestions", "Pin value").click();
  await expect.element(screen.getByText("Custom", { exact: true })).toBeVisible();
  await client.set(id, true);
  expect(await value(client, id, "h1")).toBe(false);
  expect(await value(client, id, "h2")).toBe(true);
  rowButton("History suggestions", "Use app value").click();
  await expect.element(field).toBeChecked();
  expect((await client.list("h1")).find((v) => v.id === id)?.source).not.toBe("host");
});

it("reveals Keepalive from search and routes a host font match to App", async () => {
  const screen = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      host="h1"
      group="terminal"
      onClose={() => undefined}
    />,
  );
  const search = screen.getByRole("searchbox", { name: "Search all settings" });
  await search.fill("Keepalive");
  await screen.getByRole("button", { name: "Connections & hosts" }).nth(1).click();
  await expect.element(screen.getByRole("textbox", { name: "Keepalive interval" })).toHaveFocus();
  await search.fill("font");
  await screen.getByRole("button", { name: /App .* Font/ }).click();
  await expect.element(screen.getByRole("button", { name: "Font", exact: true })).toHaveFocus();
  await expect
    .element(screen.getByRole("button", { name: "Settings scope" }))
    .toHaveTextContent("App: This computer and synced devices");
});
