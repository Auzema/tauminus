// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Dialog } from "./Dialog.tsx";
import { Field } from "./Field.tsx";
import { Select, type SelectOption } from "./Select.tsx";
import { TYPEAHEAD_RESET_MS } from "./typeahead.ts";
import { across, html, resetTheme, setTheme, THEMES } from "./test-support.tsx";

afterEach(resetTheme);

const OPTIONS: SelectOption[] = [
  { value: "viewer", label: "Viewer" },
  { value: "editor", label: "Editor" },
  { value: "owner", label: "Owner", disabled: true, reason: "Only the host owner" },
  { value: "admin", label: "Admin" },
  { value: "guest", label: "Guest" },
];

function Harness({ initial = "viewer", log }: { initial?: string; log?: string[] }) {
  const [value, setValue] = useState(initial);
  return (
    <Select
      aria-label="Role"
      value={value}
      options={OPTIONS}
      onChange={(v) => {
        log?.push(v);
        setValue(v);
      }}
    />
  );
}

const highlighted = () =>
  document.body.querySelector(".tm-hi")?.textContent?.replace(/Only the host owner/, "") ?? "";
const list = () => document.body.querySelector('[role="listbox"]');

async function open(log?: string[], initial?: string) {
  const screen = await render(
    <Harness {...(log ? { log } : {})} {...(initial ? { initial } : {})} />,
  );
  const trigger = screen.getByRole("button", { name: "Role" });
  await trigger.click();
  expect(list()).not.toBeNull();
  return { screen, trigger };
}

describe("Select", () => {
  it("shows decorative marks without changing option names or selection", async () => {
    const screen = await render(
      <Select
        aria-label="Role"
        value="editor"
        options={OPTIONS.map((o) => ({ ...o, icon: <span>mark</span> }))}
        onChange={vi.fn<(value: string) => void>()}
      />,
    );
    const trigger = screen.getByRole("button", { name: "Role" });
    expect(trigger.element().querySelector('[aria-hidden="true"]')?.textContent).toBe("mark");
    await trigger.click();
    const selected = screen.getByRole("option", { name: "Editor", exact: true });
    expect(selected.element().getAttribute("aria-selected")).toBe("true");
    expect(selected.element().querySelector(".tm-select-icon")?.textContent).toBe("mark");
    await userEvent.keyboard("{Escape}");
    expect(list()).toBeNull();
  });
  it("is an app-drawn listbox with the roles and states a screen reader needs", async () => {
    const { trigger } = await open();
    const t = trigger.element();
    expect(t.getAttribute("aria-haspopup")).toBe("listbox");
    expect(t.getAttribute("aria-expanded")).toBe("true");
    const box = list();
    expect(box?.getAttribute("aria-activedescendant")).toBe(
      document.body.querySelector(".tm-hi")?.id,
    );
    const options = [...document.body.querySelectorAll('[role="option"]')];
    expect(options).toHaveLength(5);
    expect(options.find((o) => o.getAttribute("aria-selected") === "true")?.textContent).toBe(
      "Viewer",
    );
    expect(options[2]?.getAttribute("aria-disabled")).toBe("true");
  });

  it("moves with Down, Up, Home and End and skips the disabled option", async () => {
    await open();
    expect(highlighted()).toBe("Viewer");
    await userEvent.keyboard("{ArrowDown}");
    expect(highlighted()).toBe("Editor");
    await userEvent.keyboard("{ArrowDown}");
    expect(highlighted()).toBe("Admin");
    await userEvent.keyboard("{End}");
    expect(highlighted()).toBe("Guest");
    await userEvent.keyboard("{ArrowUp}{ArrowUp}");
    expect(highlighted()).toBe("Editor");
    await userEvent.keyboard("{Home}");
    expect(highlighted()).toBe("Viewer");
    await userEvent.keyboard("{ArrowUp}");
    expect(highlighted()).toBe("Guest");
  });

  it("picks with Enter and with Space, then closes and returns focus", async () => {
    const log: string[] = [];
    const { screen, trigger } = await open(log);
    await userEvent.keyboard("{ArrowDown}{Enter}");
    expect(log).toEqual(["editor"]);
    expect(list()).toBeNull();
    expect(document.activeElement).toBe(trigger.element());
    await expect.element(screen.getByText("Editor")).toBeVisible();
    await userEvent.keyboard("{ArrowDown}");
    expect(list()).not.toBeNull();
    await userEvent.keyboard("{ArrowDown}{ }");
    expect(log).toEqual(["editor", "admin"]);
  });

  it("closes on Escape without a change", async () => {
    const log: string[] = [];
    const { trigger } = await open(log);
    await userEvent.keyboard("{ArrowDown}{Escape}");
    expect(list()).toBeNull();
    expect(log).toEqual([]);
    expect(trigger.element().textContent).toContain("Viewer");
    expect(document.activeElement).toBe(trigger.element());
  });

  it("does not pick a disabled option by click", async () => {
    const log: string[] = [];
    await open(log);
    html(document.body.querySelectorAll('[role="option"]')[2]).click();
    expect(log).toEqual([]);
    expect(list()).not.toBeNull();
  });

  it("jumps to a match as the user types, and a letter repeats through the matches", async () => {
    await open();
    await userEvent.keyboard("gu");
    expect(highlighted()).toBe("Guest");
    await userEvent.keyboard("{Home}");
    await new Promise((resolve) => setTimeout(resolve, TYPEAHEAD_RESET_MS + 50));
    await userEvent.keyboard("a");
    expect(highlighted()).toBe("Admin");
  });

  it("opens from the closed trigger with Down", async () => {
    const screen = await render(<Harness />);
    const trigger = screen.getByRole("button", { name: "Role" });
    html(trigger.element()).focus();
    await userEvent.keyboard("{ArrowDown}");
    expect(list()).not.toBeNull();
  });

  it("stays 8 px inside the window", async () => {
    await open();
    await Promise.all((list()?.getAnimations() ?? []).map((a) => a.finished));
    const r = list()?.getBoundingClientRect();
    if (!r) throw new Error("no list");
    expect(r.left).toBeGreaterThanOrEqual(8);
    expect(r.top).toBeGreaterThanOrEqual(8);
    expect(r.right).toBeLessThanOrEqual(window.innerWidth - 8);
    expect(r.bottom).toBeLessThanOrEqual(window.innerHeight - 8);
  });
});

describe("Select in both themes", () => {
  for (const theme of THEMES) {
    it(`mounts with the ${theme} class`, async () => {
      setTheme(theme);
      const { trigger } = await open();
      expect(trigger.element().getAttribute("aria-expanded")).toBe("true");
      expect(getComputedStyle(html(list())).backgroundColor).not.toBe("rgba(0, 0, 0, 0)");
      const painted = across(() => getComputedStyle(html(list())).backgroundColor);
      expect(painted.light).not.toBe(painted.dark);
    });
  }
});

describe("Select edge cases", () => {
  it("resets type-ahead after a pause", async () => {
    await open();
    await userEvent.keyboard("g");
    expect(highlighted()).toBe("Guest");
    await new Promise((resolve) => setTimeout(resolve, TYPEAHEAD_RESET_MS + 50));
    // Fresh word "e", not "ge": Editor matches.
    await userEvent.keyboard("e");
    expect(highlighted()).toBe("Editor");
  });

  it("closes only the listbox on Escape inside a dirty Dialog", async () => {
    const screen = await render(
      <Dialog title="Share" dirty onClose={() => undefined}>
        <Harness />
      </Dialog>,
    );
    await screen.getByRole("button", { name: "Role" }).click();
    expect(list()).not.toBeNull();
    await userEvent.keyboard("{Escape}");
    expect(list()).toBeNull();
    expect(document.body.querySelector(".tm-dialog-confirm:not([hidden])")).toBeNull();
    expect(screen.getByRole("dialog").element()).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Role" }).element());
  });

  it("moves on from the trigger with Tab inside a Dialog", async () => {
    const screen = await render(
      <Dialog title="Share" onClose={() => undefined} footer={<button type="button">Save</button>}>
        <Harness />
      </Dialog>,
    );
    await screen.getByRole("button", { name: "Role" }).click();
    await userEvent.keyboard("{Tab}");
    expect(list()).toBeNull();
    expect(document.activeElement?.textContent).toBe("Save");
  });

  it("does not open with no options", async () => {
    const screen = await render(
      <Select aria-label="Empty" value="" options={[]} onChange={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Empty" }).click();
    expect(list()).toBeNull();
  });

  it("opens with every option disabled, has no active descendant, and Enter changes nothing", async () => {
    const log: string[] = [];
    const screen = await render(
      <Select
        aria-label="Locked"
        value="a"
        options={[
          { value: "a", label: "A", disabled: true, reason: "Managed" },
          { value: "b", label: "B", disabled: true },
        ]}
        onChange={(v) => log.push(v)}
      />,
    );
    await screen.getByRole("button", { name: "Locked" }).click();
    expect(list()).not.toBeNull();
    expect(list()?.hasAttribute("aria-activedescendant")).toBe(false);
    await userEvent.keyboard("{Enter}");
    expect(log).toEqual([]);
    await userEvent.keyboard("{Escape}");
    expect(list()).toBeNull();
  });

  it("stays focusable and gives its reason when disabled", async () => {
    const screen = await render(
      <Select
        aria-label="Role"
        value="viewer"
        options={OPTIONS}
        onChange={() => undefined}
        disabled
        reason="Managed by your team"
      />,
    );
    const trigger = screen.getByRole("button", { name: "Role" });
    html(trigger.element()).focus();
    expect(document.activeElement).toBe(trigger.element());
    await userEvent.keyboard("{ArrowDown}");
    expect(list()).toBeNull();
    await expect.element(trigger).toHaveAttribute("aria-disabled", "true");
    expect(trigger.element().hasAttribute("disabled")).toBe(false);
    const described = document.getElementById(
      trigger.element().getAttribute("aria-describedby") ?? "",
    );
    expect(described?.textContent).toBe("Managed by your team");
  });

  it("ignores Escape while an input method is composing", async () => {
    await open();
    list()?.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Escape",
        isComposing: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    expect(list()).not.toBeNull();
  });

  it("accepts options that share a value without a duplicate key warning", async () => {
    const error = vi.spyOn(console, "error").mockImplementation(() => undefined);
    const screen = await render(
      <Select
        aria-label="Dup"
        value="x"
        options={[
          { value: "x", label: "One" },
          { value: "x", label: "Two" },
        ]}
        onChange={() => undefined}
      />,
    );
    await screen.getByRole("button", { name: "Dup" }).click();
    expect(error.mock.calls.flat().join(" ")).not.toContain("same key");
    error.mockRestore();
  });
});

describe("Select name from a Field", () => {
  it("names the trigger and the popup by the Field's label and passes hint and error on", async () => {
    const screen = await render(
      <Field label="Role" hint="Who can edit" error="Pick one">
        {(control) => (
          <Select {...control} value="viewer" onChange={() => undefined} options={OPTIONS} />
        )}
      </Field>,
    );
    const trigger = screen.getByRole("button", { name: "Role" });
    expect(trigger.element().getAttribute("aria-invalid")).toBe("true");
    expect(trigger.element().getAttribute("data-invalid")).toBe("true");
    const described = (trigger.element().getAttribute("aria-describedby") ?? "").split(" ");
    expect(described.map((id) => document.getElementById(id)?.textContent)).toEqual([
      "Who can edit",
      "Pick one",
    ]);
    await trigger.click();
    await expect.element(screen.getByRole("listbox", { name: "Role" })).toBeVisible();
  });
});
