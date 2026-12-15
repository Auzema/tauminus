// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import "@/design/tokens.css";
import "@/design/primitives.css";
import { settingFromSpec } from "@/ipc/index.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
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
  for (const a of ["data-ui-size", "data-density", "data-motion"]) root.removeAttribute(a);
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
    await expect.element(field).toBeDisabled();
    await userEvent.click(rowButton(label, "Override"));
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
    await expect.element(screen.getByRole("switch", { name: "Mute this host" })).toBeDisabled();
    await expect.element(screen.getByText("Language")).not.toBeInTheDocument();
  });

  it("shows where each value comes from, whether it syncs, and when it applies", async () => {
    const screen = await render(
      <SettingsDialog client={fakeSettings()} hosts={HOSTS} onClose={() => undefined} />,
    );
    const theme = screen.getByText("Theme").element().closest(".tm-set-row");
    // App scope names no source, and an instant setting says nothing about when it applies.
    expect(theme?.textContent).not.toContain("Default");
    expect(theme?.textContent).toContain("Syncs");
    expect(theme?.textContent).not.toContain("Applies");
    const font = screen.getByText("Interface font").element().closest(".tm-set-row");
    expect(font?.textContent).toContain("This device only");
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
      .element(screen.getByText("Host scope for dev-box.", { exact: false }))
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
    await search.fill("scales interface text");
    await expect.element(screen.getByText("Interface text size")).toBeVisible();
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
  it("lists only host-scopable settings in Host scope and offers Switch to App for an app-wide group", async () => {
    const screen = await openHostable();
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: "Host: dev-box" }).click();
    await expect
      .element(
        screen.getByText(
          "Appearance & preferences settings are app-wide. Switch to App scope to change them.",
        ),
      )
      .toBeVisible();
    await expect.element(screen.getByText("Interface font")).not.toBeInTheDocument();
    await screen.getByRole("button", { name: "Terminal" }).click();
    await expect.element(screen.getByText("Scrollback lines")).toBeVisible();
    await screen.getByRole("button", { name: "Appearance & preferences" }).click();
    await screen.getByRole("button", { name: "Switch to App" }).click();
    await expect.element(screen.getByText("Interface font")).toBeVisible();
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
    rowButton("Scrollback lines", "Override for dev-box").click();
    await expect.element(screen.getByText("Overridden for dev-box")).toBeVisible();
    expect(await value(client, "terminal.scrollback", "h1")).toBe(20000);
    const input = row()?.querySelector("input");
    expect(input).not.toBeNull();
    await screen.getByRole("textbox", { name: "Scrollback lines" }).fill("30000");
    await expect.element(screen.getByText("Not applied yet")).toBeVisible();
    await screen.getByRole("button", { name: "Apply" }).click();
    await expect.poll(() => value(client, "terminal.scrollback", "h1")).toBe(30000);
    expect(await value(client, "terminal.scrollback")).toBe(20000);
    rowButton("Scrollback lines", "Use app value").click();
    await expect.poll(() => value(client, "terminal.scrollback", "h1")).toBe(20000);
    await expect.poll(() => row()?.textContent).toContain("Inherited from App");
  });

  it("disables an inherited control with its reason, and checks a number's range", async () => {
    const screen = await openHostable();
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: "Host: dev-box" }).click();
    await screen.getByRole("button", { name: "Terminal" }).click();
    await expect.element(screen.getByRole("textbox", { name: "Scrollback lines" })).toBeDisabled();
    rowButton("Scrollback lines", "Override for dev-box").click();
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
        .element(screen.getByText("Reset Appearance & preferences to defaults?"))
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
    const group = view.getByRole("group", { name: "Confirm reset" });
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

  it("disables Reset with its reason when nothing changed", async () => {
    const screen = await render(
      <SettingsDialog client={fakeSettings()} hosts={HOSTS} onClose={() => undefined} />,
    );
    await expect
      .element(screen.getByRole("button", { name: "Reset group" }))
      .toHaveAttribute("aria-disabled", "true");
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

function openAgentSettings(agents: FakeAgents) {
  return render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      group="agents"
      agents={async () => agents}
      onClose={() => {}}
    />,
  );
}

it("records Full access after consent for This computer and can return to Supervised", async () => {
  const agents = new FakeAgents();
  const confirm = vi.fn<NonNullable<FakeAgents["confirmFullAccess"]>>(() => true);
  agents.confirmFullAccess = confirm;
  const first = await openAgentSettings(agents);
  const local = first.getByRole("region", { name: "Local agent launch default" });
  await local.getByRole("button", { name: "Request Full access…" }).click();
  await expect.element(local.getByText("Full access", { exact: true })).toBeVisible();
  expect(confirm).toHaveBeenCalledExactlyOnceWith(null);
  expect(await agents.hostMode("h1")).toBe("supervised");
  await first.getByRole("button", { name: "Settings scope" }).click();
  await first.getByRole("option", { name: "Host: dev-box" }).click();
  await expect.element(local).not.toBeInTheDocument();
  await first.unmount();

  const screen = await openAgentSettings(agents);
  const region = screen.getByRole("region", { name: "Local agent launch default" });
  await expect.element(region.getByText("Full access", { exact: true })).toBeVisible();
  // In App scope, beside the local setting: how long a local agent lives.
  await expect
    .element(region.getByText(/Closing an agent's terminal ends its process\.$/u))
    .toBeVisible();
  await region.getByRole("button", { name: "Use Supervised by default" }).click();
  await expect.element(region.getByText("Supervised", { exact: true })).toBeVisible();
  expect(await agents.hostMode(null)).toBe("supervised");
  expect(confirm).toHaveBeenCalledTimes(1);
});

it("keeps Supervised while local consent is pending and after cancellation", async () => {
  const agents = new FakeAgents();
  let answer!: (allowed: boolean) => void;
  agents.confirmFullAccess = () =>
    new Promise<boolean>((resolve) => {
      answer = resolve;
    });
  const screen = await openAgentSettings(agents);
  const region = screen.getByRole("region", { name: "Local agent launch default" });
  const request = region.getByRole("button", { name: "Request Full access…" });
  await request.click();
  await expect.element(request).toHaveAttribute("aria-disabled", "true");
  await expect.element(region.getByText("Supervised", { exact: true })).toBeVisible();
  answer(false);
  await expect.element(request).not.toHaveAttribute("aria-disabled");
  await expect.element(region.getByText("Supervised", { exact: true })).toBeVisible();
  await expect.element(region.getByRole("alert")).not.toBeInTheDocument();
  expect(await agents.hostMode(null)).toBe("supervised");
});

it("shows the returned default when a request leaves the saved mode Supervised", async () => {
  const agents = new FakeAgents();
  vi.spyOn(agents, "setHostMode").mockResolvedValueOnce("supervised");
  const screen = await openAgentSettings(agents);
  const region = screen.getByRole("region", { name: "Local agent launch default" });
  await region.getByRole("button", { name: "Request Full access…" }).click();
  await expect
    .element(region.getByRole("alert"))
    .toHaveTextContent("The launch default is still Supervised.");
  await expect.element(region.getByText("Supervised", { exact: true })).toBeVisible();
});

it("waits for outstanding local consent when Settings reopens", async () => {
  const agents = new FakeAgents();
  let answer!: (allowed: boolean) => void;
  agents.confirmFullAccess = () =>
    new Promise<boolean>((resolve) => {
      answer = resolve;
    });
  const first = await openAgentSettings(agents);
  await first.getByRole("button", { name: "Request Full access…" }).click();
  await first.unmount();
  const reopened = await openAgentSettings(agents);
  const local = reopened.getByRole("region", { name: "Local agent launch default" });
  await expect.element(local.getByText("Reading the launch default…")).toBeVisible();
  await expect.element(local.getByRole("button")).not.toBeInTheDocument();
  answer(true);
  await expect.element(local.getByText("Full access", { exact: true })).toBeVisible();
  await expect
    .element(local.getByRole("button", { name: "Use Supervised by default" }))
    .toBeEnabled();
});

it("shows the complete local launch description next to the consent action", async () => {
  try {
    await page.viewport(1200, 820);
    const screen = await openAgentSettings(new FakeAgents());
    const local = screen.getByRole("region", { name: "Local agent launch default" });
    await expect.element(local.getByRole("button", { name: "Request Full access…" })).toBeVisible();
    const description = local
      .getByText(/Closing an agent's terminal ends its process\.$/u)
      .element();
    expect(description.scrollWidth).toBeLessThanOrEqual(description.clientWidth);
  } finally {
    await page.viewport(1280, 900);
  }
});

it.each([
  ["supervised", "Request Full access…", "Full access"],
  ["fullAccess", "Use Supervised by default", "Supervised"],
] as const)(
  "reads back the local default after changing %s when the save reply is lost",
  async (initial, action, saved) => {
    const agents = new FakeAgents();
    await agents.setHostMode(null, initial);
    const save = agents.setHostMode.bind(agents);
    const change = vi.spyOn(agents, "setHostMode").mockImplementationOnce(async (host, mode) => {
      await save(host, mode);
      throw new Error("reply lost");
    });
    const screen = await openAgentSettings(agents);
    const region = screen.getByRole("region", { name: "Local agent launch default" });
    await region.getByRole("button", { name: action }).click();
    await expect
      .element(region.getByRole("alert"))
      .toHaveTextContent("Could not confirm the saved launch default.");
    await expect.element(region.getByText(/^(Supervised|Full access)$/u)).not.toBeInTheDocument();
    const retry = region.getByRole("button", { name: "Retry" });
    await expect.element(retry).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await expect.element(region.getByText(saved, { exact: true })).toBeVisible();
    await expect.element(region.getByRole("button")).toHaveFocus();
    expect(change).toHaveBeenCalledTimes(1);
  },
);

it("keeps the local default unknown until a failed read is retried", async () => {
  const agents = new FakeAgents();
  await agents.setHostMode(null, "fullAccess");
  vi.spyOn(agents, "hostMode").mockRejectedValueOnce(new Error("store unavailable"));
  const change = vi.spyOn(agents, "setHostMode");
  const screen = await openAgentSettings(agents);
  const region = screen.getByRole("region", { name: "Local agent launch default" });
  await expect.element(region.getByRole("alert")).toBeVisible();
  await expect.element(region.getByText("Supervised", { exact: true })).not.toBeInTheDocument();
  await region.getByRole("button", { name: "Retry" }).click();
  await expect.element(region.getByText("Full access", { exact: true })).toBeVisible();
  expect(change).not.toHaveBeenCalled();
});

it("reads the host agent inventory and rescans only when requested", async () => {
  const inventory = {
    probes: [],
    defaultShell: null,
    tmuxControl: { enabled: false, needsUpdate: false, reason: "none" },
    herdrBackgroundSessions: { enabled: false, needsUpdate: false, reason: "none" },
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
  await expect
    .element(screen.getByText(/^Tauminus starts an agent only when you choose it in New tab\./u))
    .toBeVisible();
  await expect.element(screen.getByText(/^Not checked yet\./u)).toBeVisible();
  // A custom command has no check, so its status source shows before any.
  const clis = screen.getByRole("region", { name: "Agent CLIs" });
  const custom = clis.getByText("Status from process presence");
  await expect.element(custom).toBeVisible();
  // The long reason sits in the source's tooltip.
  expect(custom.element().getAttribute("data-tip")).toBe("fixture status note");
  // So has a built-in agent the host has not been checked for.
  await expect.element(clis.getByText("Status from hook events")).toBeVisible();
  await expect.element(clis.getByText("Status from the terminal screen")).toBeVisible();
  await expect
    .element(screen.getByText(/^Restore attaches only to the original session\./u))
    .toBeVisible();
  await expect
    .element(screen.getByRole("region", { name: "Local agent launch default" }))
    .not.toBeInTheDocument();
  // Nothing to say about restore or hooks: no empty sections.
  expect(screen.getByRole("region", { name: "Attach and restore" }).query()).toBeNull();
  expect(screen.getByRole("region", { name: "Hook entries" }).query()).toBeNull();
  expect(preflight.get).toHaveBeenCalledWith("h1");
  expect(preflight.run).not.toHaveBeenCalled();
  await screen.getByRole("button", { name: "Rescan" }).click();
  expect(preflight.run).toHaveBeenCalledExactlyOnceWith("h1");
  await expect.element(clis.getByText("Not installed", { exact: true }).nth(1)).toBeVisible();
  // A scan that finds nothing leaves the source the agent is known to have.
  await expect.element(clis.getByText("Status from the terminal screen")).toBeVisible();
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
