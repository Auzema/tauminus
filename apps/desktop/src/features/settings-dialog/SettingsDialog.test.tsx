// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import "@/design/tokens.css";
import "@/design/primitives.css";
import { settingFromSpec } from "@/ipc/index.ts";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeAgentProducts } from "@/ipc/fake-agent-products.ts";
import type { PreflightClient } from "@/ipc/index.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";

import { SettingsController, SettingsMount } from "./controller.tsx";
import { SettingsHub } from "./hub.ts";
import { SettingsDialog } from "./SettingsDialog.tsx";

const HOSTS = [
  { id: "h1", name: "dev-box" },
  { id: "h2", name: "db-1" },
];

afterEach(() => {
  const root = document.documentElement;
  root.classList.remove("light", "dark");
  root.style.removeProperty("--tm-fs-md");
  for (const a of ["data-density", "data-motion"]) root.removeAttribute(a);
  root.style.removeProperty("--tm-font-ui");
  root.style.removeProperty("--font-sans");
});

function openApp() {
  return render(<SettingsDialog client={fakeSettings()} hosts={HOSTS} onClose={() => undefined} />);
}

it("opens the group list first on a phone and returns to the chosen group button", async () => {
  try {
    await page.viewport(390, 844);
    const view = await openApp();
    const dialog = view.getByRole("dialog", { name: "Settings" });
    const groups = dialog.getByRole("navigation", { name: "Settings groups" });
    const theme = groups.getByRole("button", { name: "Appearance & preferences" });
    await expect.element(theme).toBeVisible();
    await expect
      .element(dialog.getByRole("heading", { name: "Appearance & preferences" }))
      .not.toBeInTheDocument();
    await theme.click();
    await expect
      .element(dialog.getByRole("heading", { name: "Appearance & preferences" }))
      .toBeVisible();
    await dialog.getByRole("button", { name: "Back", exact: true }).click();
    await expect.element(theme).toHaveFocus();
  } finally {
    await page.viewport(1280, 900);
  }
});

function openHostable(client = fakeSettings()) {
  return render(<SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />);
}

async function value(client: ReturnType<typeof fakeSettings>, id: string, host?: string) {
  const view = (await client.list(host)).find((v) => v.id === id);
  return view ? settingFromSpec(view.value) : undefined;
}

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

function dialogs(): number {
  return document.querySelectorAll('[role="dialog"]').length;
}

it("changes the interface language and restores it in a new settings client", async () => {
  const client = fakeSettings(sessionStorage);
  const screen = await render(
    <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
  );
  try {
    await screen.getByRole("button", { name: "Interface language" }).click();
    await screen.getByRole("option", { name: /Tiếng Việt/ }).click();
    await expect.element(screen.getByRole("dialog", { name: "Cài đặt" })).toBeVisible();
    await expect.element(screen.getByRole("heading", { name: "Giao diện" })).toBeVisible();
    await screen.getByRole("searchbox", { name: "Tìm trong tất cả cài đặt" }).fill("ngôn ngữ");
    await expect.element(screen.getByRole("button", { name: "Ngôn ngữ giao diện" })).toBeVisible();
    await expect.poll(() => value(client, "appearance.language")).toBe("vi");
    await screen.unmount();

    document.documentElement.lang = "en";
    const newClient = fakeSettings(sessionStorage);
    const hub = new SettingsHub(newClient, document.documentElement, () => {});
    await hub.load();
    expect(document.documentElement.lang).toBe("vi");
    const reopened = await render(
      <SettingsDialog client={newClient} hosts={HOSTS} onClose={() => undefined} />,
    );
    await expect.element(reopened.getByRole("dialog", { name: "Cài đặt" })).toBeVisible();
    expect(document.documentElement.lang).toBe("vi");
    await reopened.getByRole("button", { name: "Ngôn ngữ giao diện" }).click();
    await reopened.getByRole("option", { name: "English" }).click();
    await expect
      .element(reopened.getByRole("heading", { name: "Appearance & preferences" }))
      .toBeVisible();
    expect(document.documentElement.lang).toBe("en");
  } finally {
    await client.resetGroup("appearance");
    document.documentElement.lang = "en";
  }
});

/** A dialog that goes away when closed, over a store that logs the id of each write. */
async function closable(group?: "history" | "files") {
  const client = fakeSettings();
  const writes: string[] = [];
  const watched = {
    ...client,
    set: (id: string, next: Parameters<typeof client.set>[1]) => {
      writes.push(id);
      return client.set(id, next);
    },
  };
  function Closing() {
    const [open, setOpen] = useState(true);
    return open ? (
      <SettingsDialog client={watched} hosts={HOSTS} group={group} onClose={() => setOpen(false)} />
    ) : null;
  }
  const screen = await render(<Closing />);
  return { client, writes, screen };
}

/** Dismisses the dialog with Escape or with a press on the scrim. */
async function dismiss(how: "Escape" | "a press outside") {
  if (how === "Escape") {
    await userEvent.keyboard("{Escape}");
    return;
  }
  const scrim = document.body.querySelector<HTMLElement>(".tm-scrim");
  if (!scrim) throw new Error("no scrim");
  // The dialog can cover the whole test frame: press the scrim directly.
  scrim.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
}

/** Stages a change that waits for Apply, so the dialog asks before it closes. */
async function stagePending(screen: Awaited<ReturnType<typeof render>>) {
  await screen.getByRole("button", { name: "Workspace & navigation" }).click();
  await screen.getByRole("button", { name: "On launch" }).click();
  await screen.getByRole("option", { name: "New local terminal" }).click();
  await expect.element(screen.getByText("Not applied yet")).toBeVisible();
}

/** Runs `body` as on a webview whose elements have no checkVisibility, as WebKitGTK 2.40. */
async function withoutCheckVisibility(body: () => Promise<void>) {
  const own = Object.getOwnPropertyDescriptor(Element.prototype, "checkVisibility");
  Reflect.deleteProperty(Element.prototype, "checkVisibility");
  try {
    expect("checkVisibility" in document.body).toBe(false);
    await body();
  } finally {
    if (own) Object.defineProperty(Element.prototype, "checkVisibility", own);
  }
}

describe("SettingsDialog structure", () => {
  it("saves literal agent arguments for just the selected host after a valid edit", async () => {
    const client = fakeSettings();
    const screen = await render(
      <SettingsDialog
        client={client}
        hosts={HOSTS}
        host="h1"
        group="agents"
        onClose={() => undefined}
      />,
    );
    const label = "Codex launch arguments";
    const field = screen.getByRole("textbox", { name: label });
    await screen.getByText("Custom command and launch arguments").click();
    await expect.element(field).toBeEnabled();
    await field.fill("[1]");
    await expect.element(field).toHaveAttribute("aria-invalid", "true");
    expect(await value(client, "agents.codexArgs", "h1")).toBe("");
    const args = '["--model","my model",""]';
    await field.fill(args);
    await screen.getByRole("button", { name: "Apply", exact: true }).click();
    await expect.poll(() => value(client, "agents.codexArgs", "h1")).toBe(args);
    expect(await value(client, "agents.codexArgs", "h2")).toBe("");
    expect(await value(client, "agents.codexArgs")).toBe("");
  });

  it("lists the twelve groups in the fixed order and names the milestone of an empty one", async () => {
    const screen = await render(
      <SettingsDialog client={fakeSettings()} hosts={HOSTS} onClose={() => undefined} />,
    );
    const names = [...document.querySelectorAll('nav[aria-label="Settings groups"] button')].map(
      (b) => b.textContent,
    );
    expect(names).toEqual([
      "Appearance & preferences",
      "Workspace & navigation",
      "Terminal",
      "Connections & hosts",
      "Agents & sessions",
      "Files & transfers",
      "Notifications",
      "Keyboard shortcuts",
      "Security, vault & sync",
      "History & recordings",
      "Updates & dependencies",
      "About & diagnostics",
    ]);
    await expect
      .element(screen.getByRole("button", { name: "Appearance & preferences" }))
      .toHaveAttribute("aria-current", "page");
    await screen.getByRole("button", { name: "Notifications" }).click();
    await expect.element(screen.getByRole("switch", { name: "Needs input" })).toBeChecked();
    await expect.element(screen.getByRole("switch", { name: "Quiet mode" })).not.toBeChecked();
    await expect
      .element(screen.getByRole("switch", { name: "Mute this host" }))
      .not.toBeInTheDocument();
    await expect.element(screen.getByText("Language")).not.toBeInTheDocument();
  });

  it("shows where each value comes from, whether it syncs, and when it applies", async () => {
    const screen = await render(
      <SettingsDialog client={fakeSettings()} hosts={HOSTS} onClose={() => undefined} />,
    );
    const theme = screen.getByText("Theme").element().closest(".tm-set-row");
    // App scope names no source, and an instant setting says nothing about when it applies.
    expect(theme?.textContent).not.toContain("Default");
    expect(theme?.querySelector("label")?.dataset["tip"]).toBe("Syncs");
    expect(theme?.querySelector(".tm-set-meta")?.textContent).toBe("");
    expect(theme?.textContent).not.toContain("Applies");
    const font = screen.getByText("Interface font").element().closest(".tm-set-row");
    expect(font?.querySelector("label")?.dataset["tip"]).toBe("This device only");
    expect(font?.querySelector(".tm-set-meta")?.textContent).toBe("");
    await screen.getByRole("button", { name: "Workspace & navigation" }).click();
    const launch = screen.getByText("On launch").element().closest(".tm-set-row");
    expect(launch?.textContent).toContain("Applies after restarting Tauminus");
  });

  it("opens on the group and host it was asked for", async () => {
    const screen = await render(
      <SettingsDialog
        client={fakeSettings()}
        hosts={HOSTS}
        group="terminal"
        host="h1"
        onClose={() => undefined}
      />,
    );
    await expect.element(screen.getByRole("heading", { name: "Terminal" })).toBeVisible();
    await expect
      .element(screen.getByText("Edits apply only to dev-box.", { exact: false }))
      .toBeVisible();
  });
});

describe("one instance", () => {
  it("opens from every entry point into a single dialog", async () => {
    const controller = new SettingsController();
    await render(<SettingsMount controller={controller} client={fakeSettings()} hosts={HOSTS} />);
    expect(dialogs()).toBe(0);
    controller.open();
    controller.open({ group: "workspace" });
    controller.open({ host: "h1" });
    await expect.poll(dialogs).toBe(1);
    controller.close();
    await expect.poll(dialogs).toBe(0);
    controller.open();
    controller.open();
    await expect.poll(dialogs).toBe(1);
  });

  it("moves an open dialog to the group it is asked for", async () => {
    const controller = new SettingsController();
    const screen = await render(
      <SettingsMount controller={controller} client={fakeSettings()} hosts={HOSTS} />,
    );
    controller.open();
    await expect
      .element(screen.getByRole("heading", { name: "Appearance & preferences" }))
      .toBeVisible();
    controller.open({ group: "workspace" });
    await expect
      .element(screen.getByRole("heading", { name: "Workspace & navigation" }))
      .toBeVisible();
    expect(dialogs()).toBe(1);
  });
});

describe("search", () => {
  it("matches the label, the description, a keyword and the group name", async () => {
    const screen = await openApp();
    const search = screen.getByRole("searchbox", { name: "Search all settings" });
    await search.fill("Density");
    await expect
      .element(screen.getByText("Row and control height", { exact: false }))
      .toBeVisible();
    await search.fill("menus panels");
    await expect.element(screen.getByText("Interface font size")).toBeVisible();
    await search.fill("typeface");
    await expect.element(screen.getByText("Interface font")).toBeVisible();
    await search.fill("workspace");
    await expect.element(screen.getByText("Minimize button")).toBeVisible();
    await expect.element(screen.getByText("Theme")).not.toBeInTheDocument();
    await expect.element(screen.getByText(/\d+ settings match/)).toBeInTheDocument();
  });

  it("suggests terms when nothing matches", async () => {
    const screen = await openApp();
    await screen.getByRole("searchbox", { name: "Search all settings" }).fill("zzzz");
    await expect
      .element(
        screen.getByText("No setting matches “zzzz”. Try “font”, “theme”, “density”, “launch”."),
      )
      .toBeVisible();
  });

  it("goes to a group from its heading in the results and clears the search", async () => {
    const screen = await openApp();
    const search = screen.getByRole("searchbox", { name: "Search all settings" });
    await search.fill("rail");
    await screen.getByRole("button", { name: "Workspace & navigation" }).nth(1).click();
    await expect.element(search).toHaveValue("");
    await expect
      .element(screen.getByRole("heading", { name: "Workspace & navigation" }))
      .toBeVisible();
  });
});

describe("when a change takes effect", () => {
  it("applies an instant setting at once and writes it to the store", async () => {
    const client = fakeSettings();
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Theme" }).click();
    await screen.getByRole("option", { name: "Dark" }).click();
    await expect.poll(() => value(client, "appearance.theme")).toBe("dark");
    expect(document.documentElement.classList.contains("dark")).toBe(true);
    expect(document.body.textContent).not.toContain("not applied");
  });

  it("offers two startup choices only, Restore last workspace first", async () => {
    const screen = await render(
      <SettingsDialog client={fakeSettings()} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Workspace & navigation" }).click();
    await screen.getByRole("button", { name: "On launch" }).click();
    const options = screen.getByRole("option");
    await expect.element(options.first()).toBeVisible();
    expect(options.elements().map((o) => o.textContent?.trim())).toEqual([
      "Restore last workspace",
      "New local terminal",
    ]);
  });

  it("holds an Apply setting, shows Not applied yet and the count, then writes it on Apply", async () => {
    const client = fakeSettings();
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Workspace & navigation" }).click();
    await screen.getByRole("button", { name: "On launch" }).click();
    await screen.getByRole("option", { name: "New local terminal" }).click();
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    await expect
      .element(screen.getByText("1 change not applied. Applies after restarting Tauminus"))
      .toBeVisible();
    expect(await value(client, "workspace.onLaunch")).toBe("restore");
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.poll(() => value(client, "workspace.onLaunch")).toBe("terminal");
    await expect
      .element(screen.getByText("Applied 1 setting. Takes effect after you restart Tauminus."))
      .toBeVisible();
    await expect.element(screen.getByText("Not applied yet")).not.toBeInTheDocument();
  });

  it("Discard drops pending changes", async () => {
    const client = fakeSettings();
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Workspace & navigation" }).click();
    await screen.getByRole("button", { name: "On launch" }).click();
    await screen.getByRole("option", { name: "New local terminal" }).click();
    await screen.getByRole("button", { name: "Discard" }).click();
    await expect.element(screen.getByText("Not applied yet")).not.toBeInTheDocument();
    expect(await value(client, "workspace.onLaunch")).toBe("restore");
  });

  it("asks to keep or drop pending changes when it is closed", async () => {
    let closed = 0;
    const screen = await render(
      <SettingsDialog client={fakeSettings()} hosts={HOSTS} onClose={() => (closed += 1)} />,
    );
    // Nothing pending: Close leaves at once.
    await screen.getByRole("button", { name: "Workspace & navigation" }).click();
    await screen.getByRole("button", { name: "On launch" }).click();
    await screen.getByRole("option", { name: "New local terminal" }).click();
    await screen.getByRole("button", { name: "Close" }).click();
    await expect.element(screen.getByText("Discard unsaved input?")).toBeVisible();
    expect(closed).toBe(0);
    await screen.getByRole("button", { name: "Keep editing" }).click();
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    await screen.getByRole("button", { name: "Close" }).click();
    await screen.getByRole("button", { name: "Discard", exact: true }).last().click();
    expect(closed).toBe(1);
  });

  it("rolls an instant change back and says why when the store refuses it", async () => {
    const client = fakeSettings();
    const failing = {
      ...client,
      set: () => Promise.reject(new Error("the file is read only")),
    };
    const screen = await render(
      <SettingsDialog client={failing} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Theme" }).click();
    await screen.getByRole("option", { name: "Dark" }).click();
    await expect.element(screen.getByText("Not saved. the file is read only")).toBeVisible();
    expect(document.documentElement.classList.contains("dark")).toBe(false);
  });

  it("saves an instant number once the edit is done, never a half-typed one", async () => {
    const client = fakeSettings();
    const writes: [string, unknown][] = [];
    const watched = {
      ...client,
      set: (id: string, next: Parameters<typeof client.set>[1]) => {
        writes.push([id, next]);
        return client.set(id, next);
      },
    };
    const screen = await render(
      <SettingsDialog client={watched} hosts={HOSTS} group="history" onClose={() => undefined} />,
    );
    const field = screen.getByRole("textbox", { name: "Retention" });
    await expect.element(field).toHaveValue("365");
    await userEvent.click(field);
    // 365 to 30 passes through 36 and 3; each would prune the history at once.
    await userEvent.keyboard("{End}{Backspace}{Backspace}0");
    await expect.element(field).toHaveValue("30");
    expect(writes).toEqual([]);
    await userEvent.keyboard("{Tab}");
    await expect.poll(() => value(client, "history.retentionDays")).toBe(30);
    expect(writes).toEqual([["history.retentionDays", 30]]);
    // Enter finishes an edit too, and keeps the field focused.
    await userEvent.click(field);
    await userEvent.keyboard("{End}{Backspace}{Backspace}90{Enter}");
    await expect.poll(() => value(client, "history.retentionDays")).toBe(90);
    await expect.element(field).toHaveFocus();
    // A value left invalid or unchanged writes nothing.
    await userEvent.keyboard("{End}{Backspace}{Backspace}x{Tab}");
    await expect.element(field).toHaveValue("90");
    await userEvent.click(field);
    await userEvent.keyboard("{End}{Backspace}0{Tab}");
    expect(writes).toEqual([
      ["history.retentionDays", 30],
      ["history.retentionDays", 90],
    ]);
  });

  it("writes on an ordinary Enter, not on the Enter that confirms an input method candidate", async () => {
    const client = fakeSettings();
    const writes: [string, unknown][] = [];
    const watched = {
      ...client,
      set: (id: string, next: Parameters<typeof client.set>[1]) => {
        writes.push([id, next]);
        return client.set(id, next);
      },
    };
    const screen = await render(
      <SettingsDialog client={watched} hosts={HOSTS} group="history" onClose={() => undefined} />,
    );
    const field = screen.getByRole("textbox", { name: "Retention" });
    await expect.element(field).toHaveValue("365");
    await userEvent.click(field);
    // 365 on the way to 30 stops at 3.
    await userEvent.keyboard("{End}{Backspace}{Backspace}");
    await expect.element(field).toHaveValue("3");
    // An input method can confirm a candidate with either signal on the Enter.
    const input = field.element();
    for (const init of [{ isComposing: true }, { keyCode: 229 }]) {
      input.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...init }),
      );
    }
    await expect.element(field).toHaveValue("3");
    expect(writes).toEqual([]);
    expect(await value(client, "history.retentionDays")).toBe(365);
    await userEvent.keyboard("0{Enter}");
    await expect.poll(() => value(client, "history.retentionDays")).toBe(30);
    expect(writes).toEqual([["history.retentionDays", 30]]);
  });

  const halfTyped = [
    {
      group: "history",
      groupLabel: "History & recordings",
      label: "Retention",
      id: "history.retentionDays",
      // 365 on the way to 30.
      keys: "{Backspace}{Backspace}",
      shows: "3",
      stored: 365,
    },
    {
      group: "files",
      groupLabel: "Files & transfers",
      label: "Queue history",
      id: "files.historyKeep",
      // 200 on the way to 50.
      keys: "{Backspace}{Backspace}{Backspace}5",
      shows: "5",
      stored: 200,
    },
  ] as const;

  for (const edit of halfTyped) {
    for (const how of ["Escape", "a press outside"] as const) {
      it(`drops a half-typed ${edit.label} when ${how} closes the dialog`, async () => {
        const { client, writes, screen } = await closable(edit.group);
        const field = screen.getByRole("textbox", { name: edit.label });
        await expect.element(field).toHaveValue(String(edit.stored));
        await userEvent.click(field);
        await userEvent.keyboard(`{End}${edit.keys}`);
        await expect.element(field).toHaveValue(edit.shows);
        await dismiss(how);
        await expect
          .element(screen.getByRole("dialog", { name: "Settings" }))
          .not.toBeInTheDocument();
        expect(writes).toEqual([]);
        expect(await value(client, edit.id)).toBe(edit.stored);
      });

      it(`writes no half-typed ${edit.label} when ${how} asks to discard first`, async () => {
        const { client, writes, screen } = await closable();
        await stagePending(screen);
        await screen.getByRole("button", { name: edit.groupLabel }).click();
        const field = screen.getByRole("textbox", { name: edit.label });
        await userEvent.click(field);
        await userEvent.keyboard(`{End}${edit.keys}`);
        await expect.element(field).toHaveValue(edit.shows);
        // The question takes focus from the field, which hides: that is no finished edit.
        await dismiss(how);
        await expect.element(screen.getByText("Discard unsaved input?")).toBeVisible();
        expect(writes).toEqual([]);
        // Keep editing returns to the edit as it was, still not written.
        await screen.getByRole("button", { name: "Keep editing" }).click();
        await expect.element(field).toHaveValue(edit.shows);
        await expect.element(field).toHaveFocus();
        expect(writes).toEqual([]);
        await dismiss(how);
        await screen.getByRole("button", { name: "Discard", exact: true }).last().click();
        await expect
          .element(screen.getByRole("dialog", { name: "Settings" }))
          .not.toBeInTheDocument();
        expect(writes).toEqual([]);
        expect(await value(client, edit.id)).toBe(edit.stored);
      });
    }

    it(`writes no half-typed ${edit.label} when Escape goes back on a phone`, async () => {
      try {
        await page.viewport(390, 844);
        const { client, writes, screen } = await closable(edit.group);
        const field = screen.getByRole("textbox", { name: edit.label });
        await userEvent.click(field);
        await userEvent.keyboard(`{End}${edit.keys}`);
        await expect.element(field).toHaveValue(edit.shows);
        // Back hides the group and moves focus to its button in the list.
        await userEvent.keyboard("{Escape}");
        await expect.element(screen.getByRole("button", { name: edit.groupLabel })).toHaveFocus();
        expect(writes).toEqual([]);
        await userEvent.keyboard("{Escape}");
        await expect
          .element(screen.getByRole("dialog", { name: "Settings" }))
          .not.toBeInTheDocument();
        expect(writes).toEqual([]);
        expect(await value(client, edit.id)).toBe(edit.stored);
      } finally {
        await page.viewport(1280, 900);
      }
    });

    it(`writes no half-typed ${edit.label} when Close is clicked`, async () => {
      const { client, writes, screen } = await closable(edit.group);
      const field = screen.getByRole("textbox", { name: edit.label });
      await userEvent.click(field);
      await userEvent.keyboard(`{End}${edit.keys}`);
      await expect.element(field).toHaveValue(edit.shows);
      // A real press: the button must not take focus from the field before the click.
      await screen.getByRole("button", { name: "Close", exact: true }).click();
      await expect
        .element(screen.getByRole("dialog", { name: "Settings" }))
        .not.toBeInTheDocument();
      expect(writes).toEqual([]);
      expect(await value(client, edit.id)).toBe(edit.stored);
    });

    it(`writes no half-typed ${edit.label} when Close asks to discard first`, async () => {
      const { client, writes, screen } = await closable();
      await stagePending(screen);
      await screen.getByRole("button", { name: edit.groupLabel }).click();
      const field = screen.getByRole("textbox", { name: edit.label });
      await userEvent.click(field);
      await userEvent.keyboard(`{End}${edit.keys}`);
      await expect.element(field).toHaveValue(edit.shows);
      await screen.getByRole("button", { name: "Close", exact: true }).click();
      await expect.element(screen.getByText("Discard unsaved input?")).toBeVisible();
      expect(writes).toEqual([]);
      await screen.getByRole("button", { name: "Discard", exact: true }).last().click();
      await expect
        .element(screen.getByRole("dialog", { name: "Settings" }))
        .not.toBeInTheDocument();
      expect(writes).toEqual([]);
      expect(await value(client, edit.id)).toBe(edit.stored);
    });

    it(`writes no half-typed ${edit.label} when Back is clicked on a phone`, async () => {
      try {
        await page.viewport(390, 844);
        const { client, writes, screen } = await closable(edit.group);
        const field = screen.getByRole("textbox", { name: edit.label });
        await userEvent.click(field);
        await userEvent.keyboard(`{End}${edit.keys}`);
        await expect.element(field).toHaveValue(edit.shows);
        await screen.getByRole("button", { name: "Back", exact: true }).click();
        await expect.element(screen.getByRole("button", { name: edit.groupLabel })).toHaveFocus();
        expect(writes).toEqual([]);
        // A phone hides Close; Back on the group list closes the dialog.
        await screen.getByRole("button", { name: "Back", exact: true }).click();
        await expect
          .element(screen.getByRole("dialog", { name: "Settings" }))
          .not.toBeInTheDocument();
        expect(writes).toEqual([]);
        expect(await value(client, edit.id)).toBe(edit.stored);
      } finally {
        await page.viewport(1280, 900);
      }
    });

    it(`writes ${edit.label} once on Tab after Keep editing, without checkVisibility`, async () => {
      await withoutCheckVisibility(async () => {
        const { client, writes, screen } = await closable();
        await stagePending(screen);
        await screen.getByRole("button", { name: edit.groupLabel }).click();
        const field = screen.getByRole("textbox", { name: edit.label });
        await userEvent.click(field);
        await userEvent.keyboard(`{End}${edit.keys}`);
        await expect.element(field).toHaveValue(edit.shows);
        // The question hides the field and takes focus: no write, and no error.
        await userEvent.keyboard("{Escape}");
        await expect.element(screen.getByRole("button", { name: "Keep editing" })).toHaveFocus();
        expect(writes).toEqual([]);
        await screen.getByRole("button", { name: "Keep editing" }).click();
        await expect.element(field).toHaveFocus();
        await userEvent.keyboard("0{Tab}");
        await expect.poll(() => value(client, edit.id)).toBe(Number(`${edit.shows}0`));
        expect(writes).toEqual([edit.id]);
      });
    });
  }

  it("shows an unavailable choice with its reason and does not pick it", async () => {
    const client = fakeSettings();
    await client.set("workspace.closeButton", "quit");
    const screen = await render(
      <SettingsDialog
        client={client}
        hosts={HOSTS}
        group="workspace"
        trayAvailable={false}
        onClose={() => undefined}
      />,
    );
    await screen.getByRole("button", { name: "Close button" }).click();
    const tray = screen.getByRole("option", { name: /Close to tray/ });
    await expect.element(tray).toHaveAttribute("aria-disabled", "true");
    expect(tray.element().textContent).toContain("No system tray is available on this desktop");
    const el = tray.element();
    if (!(el instanceof HTMLElement)) throw new Error("expected an HTMLElement");
    el.click();
    expect(await value(client, "workspace.closeButton")).toBe("quit");
  });
});

describe("scope", () => {
  it("falls back to Terminal with six host groups and restores the previous App group", async () => {
    const screen = await openHostable();
    const select = screen.getByRole("button", { name: "Settings scope" });
    await select.click();
    await screen.getByRole("option", { name: "Host: dev-box" }).click();
    await expect.element(screen.getByText("Scrollback lines")).toBeVisible();
    const nav = screen.getByRole("navigation", { name: "Settings groups" });
    expect(nav.getByRole("button").elements()).toHaveLength(6);
    expect(nav.getByRole("button", { name: "Dependencies", exact: true }).query()).not.toBeNull();
    await select.click();
    await screen
      .getByRole("option", { name: "App: This computer and synced devices", exact: true })
      .click();
    await expect.element(screen.getByText("Interface font")).toBeVisible();
    expect(nav.getByRole("button").elements()).toHaveLength(12);
  });

  it("overrides for a host without touching the App value, and Use app value brings it back", async () => {
    const client = fakeSettings();
    const screen = await openHostable(client);
    await client.set("terminal.scrollback", 20000);
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: "Host: dev-box" }).click();
    await screen.getByRole("button", { name: "Terminal" }).click();
    const row = () => screen.getByText("Scrollback lines").element().closest(".tm-set-row");
    expect(row()?.textContent).toContain("Inherited from App");
    rowButton("Scrollback lines", "Pin value").click();
    await expect.element(screen.getByText("Custom")).toBeVisible();
    expect(await value(client, "terminal.scrollback", "h1")).toBe(20000);
    const input = row()?.querySelector("input");
    expect(input).not.toBeNull();
    await screen.getByRole("button", { name: "Increase Scrollback lines" }).click();
    await expect
      .element(screen.getByRole("textbox", { name: "Scrollback lines" }))
      .toHaveValue("21000");
    await screen.getByRole("textbox", { name: "Scrollback lines" }).fill("30001");
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.poll(() => value(client, "terminal.scrollback", "h1")).toBe(30001);
    expect(await value(client, "terminal.scrollback")).toBe(20000);
    rowButton("Scrollback lines", "Use app value").click();
    await expect.poll(() => value(client, "terminal.scrollback", "h1")).toBe(20000);
    await expect.poll(() => row()?.textContent).toContain("Inherited from App");
  });

  it("edits inherited controls directly, and checks a number's range", async () => {
    const screen = await openHostable();
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: "Host: dev-box" }).click();
    await screen.getByRole("button", { name: "Terminal" }).click();
    await expect.element(screen.getByRole("textbox", { name: "Scrollback lines" })).toBeEnabled();
    await screen.getByRole("textbox", { name: "Scrollback lines" }).fill("5");
    await expect
      .element(screen.getByText("Enter a whole number from 1000 to 100000."))
      .toBeVisible();
    await expect.element(screen.getByText("Not applied yet")).not.toBeInTheDocument();
  });

  it("search in Host scope hides app-wide matches and says so", async () => {
    const screen = await openHostable();
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: "Host: dev-box" }).click();
    await screen.getByRole("searchbox", { name: "Search all settings" }).fill("font");
    await expect
      .element(screen.getByText(/^\d+ matches are app-wide and hidden in Host scope\.$/u))
      .toBeVisible();
  });
});

describe("reset", () => {
  afterEach(async () => {
    await page.viewport(1280, 900);
  });

  it.each([1280, 360])(
    "keeps Appearance reset actions together and usable at %i px",
    async (width) => {
      await page.viewport(width, 900);
      const client = fakeSettings();
      await client.set("appearance.theme", "dark");
      await client.set("workspace.railLabels", false);
      const screen = await render(
        <SettingsDialog
          group="appearance"
          client={client}
          hosts={HOSTS}
          onClose={() => undefined}
        />,
      );
      await expect.element(screen.getByRole("button", { name: "Reset group" })).toBeVisible();
      await screen.getByRole("button", { name: "Reset group" }).click();
      await expect
        .element(screen.getByRole("group", { name: /Reset 1 App setting in Appearance/ }))
        .toBeVisible();
      const cancel = screen.getByRole("button", { name: "Cancel" });
      const reset = screen.getByRole("button", { name: "Reset", exact: true });
      const cancelRect = cancel.element().getBoundingClientRect();
      const resetRect = reset.element().getBoundingClientRect();
      expect(resetRect.top).toBeCloseTo(cancelRect.top);
      expect(resetRect.left).toBeGreaterThanOrEqual(cancelRect.right);
      await expect.element(cancel).toHaveFocus();
      await userEvent.keyboard("{Escape}");
      await expect.element(screen.getByRole("button", { name: "Reset group" })).toHaveFocus();
      await screen.getByRole("button", { name: "Reset group" }).click();
      await cancel.click();
      expect(await value(client, "appearance.theme")).toBe("dark");
      await screen.getByRole("button", { name: "Reset group" }).click();
      await screen.getByRole("button", { name: "Reset", exact: true }).click();
      await expect.poll(() => value(client, "appearance.theme")).toBe("system");
      expect(await value(client, "workspace.railLabels")).toBe(false);
      await expect
        .element(
          screen.getByText("Appearance & preferences reset to defaults. Host overrides kept."),
        )
        .toBeVisible();
    },
  );

  it("keeps both reset actions visible beside each other when a long host name wraps", async () => {
    await page.viewport(360, 740);
    const host = { id: "long-host", name: "development-".repeat(10) };
    const client = fakeSettings();
    await client.override(host.id, "terminal.scrollback", 30000);
    const view = await render(
      <SettingsDialog
        client={client}
        hosts={[host]}
        host={host.id}
        group="terminal"
        onClose={() => undefined}
      />,
    );
    await view.getByRole("button", { name: "Reset overrides" }).click();
    const group = view.getByRole("group", { name: /Remove 1 development-/ });
    const cancel = group.getByRole("button", { name: "Cancel" });
    const reset = group.getByRole("button", { name: "Reset", exact: true });
    await expect.element(cancel).toHaveFocus();
    const cancelButton = cancel.element();
    const resetButton = reset.element();
    // Exercise longer translations in the real layout without changing the product copy.
    const labels = ["Änderungen vorerst beibehalten", "Standardeinstellungen wiederherstellen"];
    [cancelButton, resetButton].forEach((button, index) => {
      const text = button.querySelector<HTMLElement>(".tm-btn-text")!;
      text.textContent = labels[index]!;
      expect(text.scrollWidth).toBeLessThanOrEqual(text.clientWidth + 1);
      expect(text.scrollHeight).toBeLessThanOrEqual(text.clientHeight + 1);
    });
    const cancelRect = cancelButton.getBoundingClientRect();
    const resetRect = resetButton.getBoundingClientRect();
    expect(resetRect.top).toBeCloseTo(cancelRect.top);
    expect(resetRect.left).toBeGreaterThanOrEqual(cancelRect.right);
    expect(cancelRect.left).toBeGreaterThanOrEqual(0);
    expect(resetRect.right).toBeLessThanOrEqual(innerWidth);
    expect(group.element().scrollWidth).toBeLessThanOrEqual(group.element().clientWidth + 1);
    await userEvent.keyboard("{Tab}{Enter}");
    await expect.poll(() => value(client, "terminal.scrollback", host.id)).not.toBe(30000);
  });

  it("counts label and colour overrides without counting App values or other hosts", async () => {
    const client = fakeSettings();
    await client.override("h1", "connections.tag", "lab");
    await client.override("h1", "connections.tagColor", "blue");
    await client.override("h2", "connections.tag", "other");
    await client.set("connections.timeout", 25);
    const screen = await render(
      <SettingsDialog
        group="connections"
        host="h1"
        client={client}
        hosts={HOSTS}
        onClose={() => undefined}
      />,
    );
    await screen.getByRole("button", { name: "Reset overrides" }).click();
    const confirm = screen.getByRole("group", { name: /Remove 2 dev-box overrides/ });
    await confirm.getByRole("button", { name: "Reset", exact: true }).click();
    await expect.poll(() => value(client, "connections.tag", "h1")).toBe("");
    expect(await value(client, "connections.tagColor", "h1")).toBe("neutral");
    expect(await value(client, "connections.tag", "h2")).toBe("other");
    expect(await value(client, "connections.timeout")).toBe(25);
  });

  it("counts file choices saved outside Settings in the reset confirmation", async () => {
    const client = fakeSettings();
    await client.set("files.confirmDuplicate", false);
    await client.set("files.tabSize", "4");
    const screen = await render(
      <SettingsDialog group="files" client={client} hosts={HOSTS} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Reset group" }).click();
    const confirm = screen.getByRole("group", { name: /Reset 2 App settings in Files/ });
    await confirm.getByRole("button", { name: "Cancel" }).click();
    expect(await value(client, "files.confirmDuplicate")).toBe(false);
  });

  it("hides Reset when nothing changed", async () => {
    const screen = await render(
      <SettingsDialog client={fakeSettings()} hosts={HOSTS} onClose={() => undefined} />,
    );
    await expect
      .element(screen.getByRole("button", { name: "Reset group" }))
      .not.toBeInTheDocument();
  });
});

describe("keyboard and screen reader", () => {
  it("names the dialog, the scope, the search and the groups, and focuses the search", async () => {
    const screen = await render(
      <SettingsDialog client={fakeSettings()} hosts={HOSTS} onClose={() => undefined} />,
    );
    await expect.element(screen.getByRole("dialog", { name: "Settings" })).toBeVisible();
    await expect.element(screen.getByRole("navigation", { name: "Settings groups" })).toBeVisible();
    await expect.element(screen.getByRole("button", { name: "Settings scope" })).toBeVisible();
    await expect
      .element(screen.getByRole("searchbox", { name: "Search all settings" }))
      .toHaveFocus();
  });

  it("reaches a row's control through its label and toggles a switch by keyboard", async () => {
    const client = fakeSettings();
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} group="workspace" onClose={() => undefined} />,
    );
    const rail = screen.getByRole("switch", { name: "Host names under rail icons" });
    await expect.element(rail).toHaveAttribute("aria-checked", "true");
    const el = rail.element();
    if (!(el instanceof HTMLElement)) throw new Error("expected an HTMLElement");
    el.focus();
    await userEvent.keyboard(" ");
    await expect.poll(() => value(client, "workspace.railLabels")).toBe(false);
    await expect.element(rail).toHaveAttribute("aria-checked", "false");
  });

  it("closes on Escape when nothing is pending", async () => {
    let closed = 0;
    await render(
      <SettingsDialog client={fakeSettings()} hosts={HOSTS} onClose={() => (closed += 1)} />,
    );
    await userEvent.keyboard("{Escape}");
    expect(closed).toBe(1);
  });
});

it("says why found tools are left out of YOLO, with the master off and in review", async () => {
  const agents = new FakeAgents();
  agents.policy = {
    ...agents.policy,
    available: [],
    excluded: [
      { id: "codex", name: "Codex", version: "0.181.0", reason: "unverifiedVersion" },
      { id: "opencode", name: "OpenCode", version: "2.6.3", reason: "noApprovalMode" },
      { id: "claude-code", name: "Claude Code", version: "2.1.355", reason: "unknownTarget" },
    ],
  };
  const preflight = new FakeInventory();
  await preflight.run(null);
  const view = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      group="agents"
      preflight={preflight}
      agents={async () => agents}
      onClose={() => {}}
    />,
  );
  const master = view.getByRole("switch", { name: "YOLO", exact: true });
  await expect.element(master).toBeDisabled();
  const why = view.getByRole("list", { name: "Not available for YOLO" });
  await expect.element(why.getByText("Codex: 0.181.0 not verified for YOLO")).toBeVisible();
  await expect.element(why.getByText("OpenCode: No approval-free mode")).toBeVisible();
  await expect
    .element(why.getByText("Claude Code: The program it starts could not be checked"))
    .toBeVisible();
  await expect
    .element(view.getByRole("switch", { name: "YOLO for Codex" }))
    .not.toBeInTheDocument();

  // One verified tool: the review lists it with its switch and the rest with why.
  agents.policy = {
    ...agents.policy,
    available: [
      {
        id: "codex",
        flags: ["--dangerously-bypass-approvals-and-sandbox"],
        path: "/usr/bin/codex",
        version: "codex 1.0",
      },
    ],
    excluded: [{ id: "opencode", name: "OpenCode", version: "1.0", reason: "noApprovalMode" }],
  };
  await view.getByRole("button", { name: "Rescan" }).click();
  await expect.element(master).toBeEnabled();
  await master.click();
  await expect.element(view.getByRole("switch", { name: "YOLO for Codex" })).toBeChecked();
  await expect.element(view.getByText("No approval-free mode")).toBeVisible();
  await expect
    .element(view.getByRole("switch", { name: "YOLO for OpenCode" }))
    .not.toBeInTheDocument();
  // Each row's arguments or reason sit on their own line below its name.
  for (const text of ["--dangerously-bypass-approvals-and-sandbox", "No approval-free mode"]) {
    const below = view.getByText(text).element();
    const label = below.closest(".tm-set-text")?.querySelector(".tm-set-label");
    if (!label) throw new Error("no name beside " + text);
    // Each tool is named with its icon, as the list above it.
    expect(label.parentElement?.querySelector("svg, img")).toBeTruthy();
    expect(below.getBoundingClientRect().top).toBeGreaterThanOrEqual(
      label.getBoundingClientRect().bottom - 1,
    );
  }
  await view.getByRole("button", { name: "Cancel", exact: true }).click();
  expect(agents.policy.enabled).toBe(false);
});

it("reviews local tools before granting YOLO, and keeps cancellation safe", async () => {
  const agents = new FakeAgents();
  const preflight = new FakeInventory();
  await preflight.run(null);
  const view = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      group="agents"
      preflight={preflight}
      agents={async () => agents}
      onClose={() => {}}
    />,
  );
  const master = view.getByRole("switch", { name: "YOLO", exact: true });
  await expect.element(master).toBeEnabled();
  const clis = view.getByRole("region", { name: "Agent CLIs" });
  await expect
    .element(clis.getByRole("heading", { name: /Agent CLIs.*This computer/ }))
    .toBeVisible();
  const path = clis.getByText("/usr/bin/codex");
  await expect.element(path).not.toBeVisible();
  await clis.getByText("Codex", { exact: true }).click();
  await expect.element(path).toBeVisible();
  await expect.element(clis.getByText("Signed in", { exact: true })).toBeVisible();
  await clis.getByText("OpenCode", { exact: true }).click();
  await expect.element(clis.getByText("Sign-in unknown", { exact: true })).toBeVisible();
  await expect
    .element(
      view
        .getByRole("region", { name: "Launch permissions" })
        .getByRole("switch", { name: "YOLO", exact: true }),
    )
    .toBeVisible();
  await master.click();
  const codex = view.getByRole("switch", { name: "YOLO for Codex" });
  await expect.element(codex).toBeChecked();
  expect(agents.policy.enabled).toBe(false);
  await view.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect.element(codex).not.toBeInTheDocument();
  agents.confirmYolo = () => false;
  await master.click();
  await view.getByRole("button", { name: "Enable YOLO" }).click();
  await expect.element(view.getByText("YOLO was not confirmed.")).toBeVisible();
  agents.confirmYolo = () => true;
  await view.getByRole("button", { name: "Enable YOLO" }).click();
  await expect.element(view.getByRole("button", { name: "Enable YOLO" })).not.toBeInTheDocument();
  await expect.element(master).toBeChecked();
  await codex.click();
  await expect.element(master).not.toBeChecked();
});

it("lists one row per installed catalog product and folds the products not found", async () => {
  const agents = new FakeAgents();
  const preflight = new FakeInventory();
  await preflight.run("h1");
  const view = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      host="h1"
      group="agents"
      preflight={preflight}
      agents={async () => agents}
      onClose={() => {}}
    />,
  );
  const clis = view.getByRole("region", { name: "Agent CLIs" });
  // A detection-only product with an install gets its own row, by its catalog name.
  const qwen = clis.getByText("Qwen Code", { exact: true });
  await expect.element(qwen).toBeVisible();
  await qwen.click();
  const qwenRow = clis.getByRole("listitem").filter({ hasText: "Qwen Code" });
  // What Tauminus reads from it is text in the row, not only a tooltip.
  await expect
    .element(qwenRow.getByText("Status from process presence. Not measured for this agent yet."))
    .toBeVisible();
  // One installation reached by two PATH entries stays one row, with both.
  await expect.element(clis.getByText("/usr/bin/qwen", { exact: true })).toBeVisible();
  await expect.element(clis.getByText("/usr/local/bin/qwen", { exact: true })).toBeVisible();
  await expect
    .element(clis.getByText("Version 0.31.0 · npm @qwen-code/qwen-code", { exact: true }))
    .toBeVisible();
  await expect
    .element(qwenRow.getByText("Identified by the file its package or installer puts in place."))
    .toBeVisible();
  await expect.element(qwenRow.getByText(/^Checked /u)).toBeVisible();
  await expect
    .element(clis.getByText("Detected only. Tauminus does not start or control it."))
    .toBeVisible();
  // Only a command name matched: no product is claimed.
  const goose = clis.getByText("goose", { exact: true });
  await expect.element(goose).toBeVisible();
  await expect.element(clis.getByText("Unconfirmed", { exact: true })).toBeVisible();
  // Two installs of one unconfirmed name are one row with both.
  expect(clis.getByText("goose", { exact: true }).all()).toHaveLength(1);
  await goose.click();
  await expect
    .element(clis.getByText("Matched by its name only. It could be Goose, or another program."))
    .toBeVisible();
  await expect.element(clis.getByText("/home/dev/.local/bin/goose", { exact: true })).toBeVisible();
  // An unconfirmed copy at the path OpenCode's own check runs is that row's,
  // not a second row named by its command.
  expect(clis.getByText("opencode", { exact: true }).query()).toBeNull();
  await clis.getByText("OpenCode", { exact: true }).click();
  await expect
    .element(clis.getByText("Matched by its name only, at the path its version check runs."))
    .toBeVisible();
  // The launchable products keep their rows; the others not found are folded.
  await expect.element(clis.getByText("Gemini CLI", { exact: true })).toBeVisible();
  expect(clis.getByText("Hermes Agent", { exact: true }).query()).toBeNull();
  // Goose may be the unconfirmed `goose`, so it is not listed as not found.
  await clis.getByText("12 more not found").click();
  const absent = clis.getByText(/^Hermes Agent, Pi, Oh My Pi/u);
  await expect.element(absent).toBeVisible();
  expect(absent.element().textContent).not.toContain("Goose");
  // Nothing in the list runs past its column at the narrow widths.
  const fits = async (width: number) => {
    await page.viewport(width, 800);
    const list = clis.element().querySelector(".tm-set-agents");
    if (!(list instanceof HTMLElement)) throw new Error("no agent list");
    expect(list.scrollWidth, `width ${width}`).toBeLessThanOrEqual(list.clientWidth + 1);
  };
  await fits(320);
  await fits(390);
  await fits(680);
  await fits(820);
  // A failed rescan keeps the last installs, marked stale, and says why.
  preflight.failChecksWith = "timed out";
  await view.getByRole("button", { name: "Rescan" }).click();
  await expect
    .element(clis.getByText(/^Could not list the agent CLIs here: Timed out\. Showing what/u))
    .toBeVisible();
  // An unconfirmed row that the last check did not see is stale too.
  await expect.element(clis.getByText("Stale", { exact: true }).first()).toBeVisible();
  expect(clis.getByText("Unconfirmed", { exact: true }).query()).toBeNull();
  await expect
    .element(
      clis
        .getByRole("listitem")
        .filter({ hasText: "/home/dev/.local/bin/goose" })
        .getByText("Not seen by the last check, which failed: Timed out.")
        .first(),
    )
    .toBeVisible();
});

/** Presses Tab until `target` has focus, at most `left` times. */
async function tabTo(target: Element, left = 80): Promise<void> {
  if (document.activeElement === target) return;
  if (left === 0) throw new Error("never reached " + (target.textContent ?? ""));
  await userEvent.keyboard("{Tab}");
  await tabTo(target, left - 1);
}

it("opens unconfirmed, stale and failed rows from the keyboard alone", async () => {
  const preflight = new FakeInventory();
  await preflight.run("h1");
  const view = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      host="h1"
      group="agents"
      preflight={preflight}
      onClose={() => {}}
    />,
  );
  const clis = view.getByRole("region", { name: "Agent CLIs" });
  const summaryOf = (name: string) => {
    const summary = clis.getByText(name, { exact: true }).element().closest("summary");
    if (!summary) throw new Error("no summary for " + name);
    return summary;
  };
  await tabTo(summaryOf("goose"));
  await userEvent.keyboard("{Enter}");
  await expect
    .element(clis.getByText("Matched by its name only. It could be Goose, or another program."))
    .toBeVisible();
  // A failed check keeps the rows, each with its reason and when it was last seen.
  preflight.failChecksWith = "timed out";
  await view.getByRole("button", { name: "Rescan" }).click();
  await expect.element(clis.getByText("Check failed", { exact: true }).first()).toBeVisible();
  const row = (name: string) => clis.getByRole("listitem").filter({ hasText: name });
  await tabTo(summaryOf("Codex"));
  await userEvent.keyboard("{Enter}");
  await expect.element(row("Codex").getByText("Version check failed: Timed out.")).toBeVisible();
  await expect.element(row("Codex").getByText(/^Checked .* · last seen /u)).toBeVisible();
  await tabTo(summaryOf("Qwen Code"));
  await userEvent.keyboard(" ");
  await expect
    .element(row("Qwen Code").getByText("Not seen by the last check, which failed: Timed out."))
    .toBeVisible();
});

it("says why the first agent read failed or is not run", async () => {
  const preflight = new FakeInventory();
  preflight.failChecksWith = "permission denied";
  await preflight.run("h1");
  const view = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      host="h1"
      group="agents"
      preflight={preflight}
      onClose={() => {}}
    />,
  );
  const clis = view.getByRole("region", { name: "Agent CLIs" });
  await expect
    .element(clis.getByText("Could not list the agent CLIs here: Permission denied."))
    .toBeVisible();
  // Nothing is said to be missing when nothing could be read.
  expect(clis.getByText(/more not found/u).query()).toBeNull();
  // A row whose check failed opens on its reason even with no install.
  await clis.getByText("Codex", { exact: true }).click();
  await expect
    .element(
      clis
        .getByRole("listitem")
        .filter({ hasText: "Codex" })
        .getByText("Version check failed: Permission denied."),
    )
    .toBeVisible();

  const unsupported = {
    probes: [],
    defaultShell: null,
    agents: {
      status: "unsupported",
      reason: "SSH execution on a Windows login shell is not supported",
      checkedMs: 1,
      observedMs: null,
      installs: [],
    },
    products: fakeAgentProducts("windows"),
  } satisfies Awaited<ReturnType<PreflightClient["get"]>>;
  const other = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      host="h1"
      group="agents"
      preflight={{
        get: async () => unsupported,
        run: async () => unsupported,
        setDefaultShell: async () => unsupported,
      }}
      onClose={() => {}}
    />,
  );
  await expect
    .element(
      other.getByText(
        "Agent CLIs are not listed on this host: SSH execution on a Windows login shell is not supported.",
      ),
    )
    .toBeVisible();
});

type Inventory = Awaited<ReturnType<PreflightClient["get"]>>;
type Install = NonNullable<Inventory["agents"]>["installs"][number];

/** An install only its command name ties to `candidate`. */
const byNameOnly = (path: string, candidate = "opencode"): Install => ({
  product: null,
  evidence: null,
  candidates: [candidate],
  paths: [path],
  target: path,
  state: "itself",
  source: null,
  version: null,
  versionFrom: null,
  stale: false,
});

/** A host whose OpenCode check found `checked`, and the inventory's `installs` and a goose. */
const spelled = (system: "linux" | "windows", checked: string, installs: Install[]): Inventory => ({
  probes: [
    {
      group: "opencode",
      status: "found",
      reason: null,
      checkedMs: 1,
      observedMs: 1,
      data: [
        {
          name: "opencode",
          path: checked,
          version: "1.0",
          signedIn: "unknown",
          login: false,
          args: [],
          observedMs: 1,
        },
      ],
    },
  ],
  defaultShell: null,
  // An unconfirmed name of no product's check keeps its own row.
  agents: {
    status: "found",
    reason: null,
    checkedMs: 1,
    observedMs: 1,
    installs: [...installs, byNameOnly("/usr/local/bin/goose", "goose")],
  },
  products: fakeAgentProducts(system),
});

const fixed = (inventory: Inventory): PreflightClient => ({
  get: async () => inventory,
  run: async () => inventory,
  setDefaultShell: async () => inventory,
});

it.each([
  // A POSIX shell joins a PATH entry that ends in `/` with the name.
  [
    "a repeated separator",
    spelled("linux", "/usr/bin//opencode", [byNameOnly("/usr/bin/opencode")]),
    false,
  ],
  // A drive path with `/` in its PATH entry, and in either case.
  [
    "mixed separators",
    spelled("windows", "C:/tools\\opencode.cmd", [byNameOnly("c:\\TOOLS\\opencode.cmd")]),
    false,
  ],
  // POSIX names that differ only in case are two files.
  [
    "a POSIX case difference",
    spelled("linux", "/usr/bin/OpenCode", [byNameOnly("/usr/bin/opencode")]),
    true,
  ],
] as const)("keeps one row for one copy its checks spell with %s", async (_name, read, two) => {
  const view = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      host="h1"
      group="agents"
      preflight={fixed(read)}
      onClose={() => {}}
    />,
  );
  const clis = view.getByRole("region", { name: "Agent CLIs" });
  await expect.element(clis.getByText("OpenCode", { exact: true })).toBeVisible();
  await expect.element(clis.getByText("goose", { exact: true })).toBeVisible();
  expect(clis.getByText("opencode", { exact: true }).query() !== null).toBe(two);
});

const WINDOWS_SSH = "SSH execution on a Windows login shell is not supported";
const GROUPS = ["os", "access", "shells", "claude", "codex", "opencode", "gemini"];

/** A probe as a check stores it; a failed `os` check keeps the Windows name it read. */
const stored = (group: string, status: string, reason: string) => ({
  group,
  status,
  reason,
  checkedMs: 2,
  observedMs: null,
  data:
    group === "os" && status === "failed"
      ? [
          {
            name: "Windows",
            path: "AMD64",
            version: "10.0.26100",
            signedIn: "unknown",
            login: false,
            args: [],
            observedMs: 1,
          },
        ]
      : [],
});

const listed = (status: string, reason: string) => ({
  status,
  reason,
  checkedMs: 2,
  observedMs: null,
  installs: [],
});

it.each([
  // A Windows SSH host as a check records it: every group unsupported.
  [
    "a Windows SSH host",
    GROUPS.map((group) => stored(group, "unsupported", WINDOWS_SSH)),
    listed("unsupported", WINDOWS_SSH),
  ],
  // The same host after a check that could not reach it keeps its system.
  [
    "a Windows SSH host after a failed check",
    GROUPS.map((group) =>
      group === "os"
        ? stored(group, "unsupported", WINDOWS_SSH)
        : stored(group, "failed", "connect failed"),
    ),
    listed("failed", "connect failed"),
  ],
  // This computer on Windows, whose last OS check failed with the name kept.
  [
    "a Windows computer after a failed OS check",
    GROUPS.map((group) => stored(group, "failed", "probe exceeded 15 s")),
    listed("failed", "probe exceeded 15 s"),
  ],
])("names no hook source for Claude Code on %s", async (_name, probes, agentsView) => {
  const agents = new FakeAgents();
  const unavailable = { state: "unavailable" as const, reason: "fixture" };
  // The capability list for an unknown system names hooks; the host's products do not.
  agents.capabilityRows = [
    {
      id: "claude-code",
      name: "Claude Code",
      launch: { state: "available" },
      status: "hook",
      statusNote: null,
      structured: unavailable,
      resume: unavailable,
      preToolHook: unavailable,
    },
  ];
  const inventory = {
    probes,
    defaultShell: null,
    agents: agentsView,
    products: fakeAgentProducts("windows"),
  } satisfies Inventory;
  const view = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      host="h1"
      group="agents"
      preflight={fixed(inventory)}
      agents={async () => agents}
      onClose={() => {}}
    />,
  );
  const row = view
    .getByRole("region", { name: "Agent CLIs" })
    .getByRole("listitem")
    .filter({ hasText: "Claude Code" });
  await row.getByText("Claude Code", { exact: true }).click();
  await expect
    .element(row.getByText(/hooks on a Windows host are not measured yet/iu))
    .toBeVisible();
  expect(row.getByText(/hook events/u).query()).toBeNull();
});

it("shows a failed version check beside an install the inventory found", async () => {
  const preflight = new FakeInventory();
  await preflight.run("h1");
  const found = await preflight.get("h1");
  const codex = found.probes.find((probe) => probe.group === "codex");
  if (!codex) throw new Error("no codex probe");
  codex.status = "failed";
  codex.reason = "codex --version exited with 1";
  const view = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      host="h1"
      group="agents"
      preflight={{
        get: async () => found,
        run: async () => found,
        setDefaultShell: async () => found,
      }}
      onClose={() => {}}
    />,
  );
  const clis = view.getByRole("region", { name: "Agent CLIs" });
  const row = clis.getByRole("listitem").filter({ hasText: "Codex" });
  await expect.element(row.getByText("Check failed", { exact: true })).toBeVisible();
  await row.getByText("Codex", { exact: true }).click();
  await expect
    .element(row.getByText("Version check failed: Codex --version exited with 1."))
    .toBeVisible();
  await expect.element(row.getByText("/usr/bin/codex", { exact: true })).toBeVisible();
});

it("keeps unchecked offline agents separate from local launch authority", async () => {
  const agents = new FakeAgents();
  const policy = vi.spyOn(agents, "hostMode");
  const preflight = new FakeInventory();
  vi.spyOn(preflight, "get").mockRejectedValue(new Error("No inventory available"));
  const view = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={[{ id: "h1", name: "Lab", ssh: true, online: false }]}
      host="h1"
      group="agents"
      preflight={preflight}
      agents={async () => agents}
      onClose={() => {}}
    />,
  );
  await expect
    .element(view.getByText("Connect to Lab to check installed agent CLIs."))
    .toBeVisible();
  await expect.element(view.getByRole("button", { name: "Rescan" })).toBeDisabled();
  expect(view.getByRole("region", { name: "Launch permissions" }).query()).toBeNull();
  expect(policy).not.toHaveBeenCalled();
  expect(view.getByText(/No inventory available/).query()).toBeNull();
});

it("keeps a failed online inventory read actionable", async () => {
  const preflight = new FakeInventory();
  vi.spyOn(preflight, "get").mockRejectedValue(new Error("Could not load inventory"));
  const view = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      host="h1"
      group="agents"
      preflight={preflight}
      onClose={() => {}}
    />,
  );
  await expect.element(view.getByText("Could not load inventory")).toBeVisible();
  const retry = view.getByRole("button", { name: "Rescan" });
  await retry.click();
  await expect.element(view.getByText("Could not load inventory")).not.toBeInTheDocument();
  await expect
    .element(view.getByRole("region", { name: "Agent CLIs" }).getByText("Codex", { exact: true }))
    .toBeVisible();
});

it("reads the host agent inventory and rescans only when requested", async () => {
  const inventory = {
    probes: [],
    defaultShell: null,
    agents: null,
    products: fakeAgentProducts("notKnown"),
  };
  const preflight = {
    get: vi.fn<PreflightClient["get"]>(async () => inventory),
    run: vi.fn<PreflightClient["run"]>(async () => ({
      ...inventory,
      probes: ["codex", "opencode"].map((group) => ({
        group,
        status: "notFound",
        reason: null,
        checkedMs: null,
        observedMs: null,
        data: [],
      })),
    })),
    setDefaultShell: vi.fn<PreflightClient["setDefaultShell"]>(async () => inventory),
  };
  const agents = new FakeAgents();
  const unavailable = { state: "unavailable" as const, reason: "fixture" };
  agents.capabilityRows = [
    {
      id: "custom",
      name: "Custom command",
      launch: { state: "available" },
      status: "process",
      statusNote: "fixture status note",
      structured: unavailable,
      resume: unavailable,
      preToolHook: unavailable,
    },
    {
      id: "codex",
      name: "Codex",
      launch: { state: "available" },
      status: "screen",
      statusNote: null,
      structured: unavailable,
      resume: unavailable,
      preToolHook: unavailable,
    },
    {
      id: "claude",
      name: "Claude Code",
      launch: { state: "available" },
      status: "hook",
      statusNote: null,
      structured: unavailable,
      resume: unavailable,
      preToolHook: unavailable,
    },
  ];
  const screen = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      group="agents"
      host="h1"
      onClose={() => {}}
      preflight={preflight}
      agents={async () => agents}
    />,
  );
  await expect.element(screen.getByText(/^Not checked yet\./u)).toBeVisible();
  // A custom command has no check, so its status source shows before any.
  const clis = screen.getByRole("region", { name: "Agent CLIs" });
  await clis.getByText("Custom command", { exact: true }).click();
  await expect
    .element(clis.getByText("Status from process presence. Fixture status note."))
    .toBeVisible();
  // Each row says its own source when opened, and only then.
  await expect.element(clis.getByText("Status from hook events.")).not.toBeVisible();
  await expect.element(clis.getByText("Status from the terminal screen.")).not.toBeVisible();
  await expect.element(screen.getByRole("switch", { name: "YOLO" })).not.toBeInTheDocument();
  // Nothing to say about restore or hooks: no empty sections.
  expect(screen.getByRole("region", { name: "Attach and restore" }).query()).toBeNull();
  expect(screen.getByRole("region", { name: "Hook entries" }).query()).toBeNull();
  expect(preflight.get).toHaveBeenCalledWith("h1");
  expect(preflight.run).not.toHaveBeenCalled();
  await screen.getByRole("button", { name: "Rescan" }).click();
  expect(preflight.run).toHaveBeenCalledExactlyOnceWith("h1");
  await expect.element(clis.getByText("Not installed", { exact: true }).nth(1)).toBeVisible();
  // A scan that finds nothing leaves the source the agent is known to have.
  await clis.getByText("Codex", { exact: true }).click();
  // The row's product names the sources this host's system allows.
  await expect
    .element(
      clis
        .getByRole("listitem")
        .filter({ hasText: "Codex" })
        .getByText(
          "Status from the terminal screen, OSC 7501 marks. Codex runs per-run hooks only with a flag that needs your yes for this host and folder.",
        ),
    )
    .toBeVisible();
});

it("requires a separate confirmation to remove the selected host's recorded hook", async () => {
  const agents = new FakeAgents();
  const list = vi.spyOn(agents, "hookEntries").mockResolvedValue([
    {
      id: "receipt-1",
      confirmed: true,
      agent: "Gemini CLI",
      file: "/fixture/hooks",
      line: "on_status = test",
    },
  ]);
  const remove = vi.spyOn(agents, "removeHook").mockResolvedValue();
  const screen = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      group="agents"
      host="h1"
      onClose={() => {}}
      agents={async () => agents}
    />,
  );
  const region = screen.getByRole("region", { name: "Hook entries" });
  await expect.element(region.getByText("on_status = test")).toBeVisible();
  expect(list).toHaveBeenCalledWith("h1");
  await region.getByRole("button", { name: "Remove", exact: true }).click();
  await region.getByRole("button", { name: "Cancel" }).click();
  expect(remove).not.toHaveBeenCalled();
  await region.getByRole("button", { name: "Remove", exact: true }).click();
  await region.getByRole("button", { name: "Confirm removal" }).click();
  expect(remove).toHaveBeenCalledWith("h1", "receipt-1");
  // The last entry gone, the section confirms it rather than vanishing.
  await expect.element(region.getByText("Entry removed.")).toBeVisible();
  expect(region.getByRole("listitem").query()).toBeNull();
});

it("shows the file to inspect when a hook write was never acknowledged", async () => {
  const agents = new FakeAgents();
  vi.spyOn(agents, "hookEntries").mockResolvedValue([
    {
      id: "uncertain",
      confirmed: false,
      agent: "Gemini CLI",
      file: "/fixture/hooks",
      line: "pending hook",
    },
  ]);
  const screen = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      group="agents"
      host="h1"
      onClose={() => {}}
      agents={async () => agents}
    />,
  );
  const region = screen.getByRole("region", { name: "Hook entries" });
  await expect.element(region.getByText("pending hook")).toBeVisible();
  const unconfirmed = region.getByText("Unconfirmed", { exact: true });
  await expect.element(unconfirmed).toBeVisible();
  expect(unconfirmed.element().getAttribute("data-tip")).toMatch(/Ownership is unconfirmed/);
  expect(region.getByText("hooks", { exact: true }).element().getAttribute("data-tip")).toBe(
    "/fixture/hooks",
  );
  await expect
    .element(region.getByRole("button", { name: "Remove", exact: true }))
    .not.toBeInTheDocument();
});
