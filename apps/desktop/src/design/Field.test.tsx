// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, test } from "vitest";
import { cdp, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Field, Textarea, TextInput } from "./Field.tsx";
import { useFieldFocus } from "./focus.ts";
import { Select } from "./Select.tsx";
import { resetTheme, setTheme, THEMES } from "./test-support.tsx";

afterEach(resetTheme);

function Fields() {
  useFieldFocus();
  return (
    <>
      <div className="tm-dialog-toolbar">
        <TextInput aria-label="Search" type="search" />
      </div>
      <Field label="Name">{(control) => <TextInput {...control} defaultValue="example" />}</Field>
      <TextInput type="password" aria-label="Password" />
      <Textarea aria-label="Notes" />
      <Select
        aria-label="Theme"
        value="system"
        options={[{ value: "system", label: "System" }]}
        onChange={() => {}}
      />
      <TextInput aria-label="Search snippets" type="search" />
    </>
  );
}

function paint(field: Element) {
  const style = getComputedStyle(field);
  return {
    background: style.backgroundColor,
    border: style.borderColor,
    radius: style.borderRadius,
    bounds: field.getBoundingClientRect().toJSON(),
  };
}

test.each(THEMES)("fields keep their surface and dimensions in %s", async (theme) => {
  setTheme(theme);
  const screen = await render(<Fields />);
  const search = screen.getByRole("searchbox", { name: "Search", exact: true });
  const name = screen.getByRole("textbox", { name: "Name" });
  const select = screen.getByRole("button", { name: "Theme" });
  const field = name.element();
  const initial = paint(field);
  expect(initial.bounds.height).toBe(34);
  expect(initial.radius).toBe("7px");
  expect(initial.border).toBe("rgba(0, 0, 0, 0)");
  expect(initial.background).toBe(
    theme === "dark" ? "oklab(0.2673 0 0)" : "oklab(0.9532 -0.000307818 -0.000845723)",
  );
  for (const other of [screen.getByLabelText("Password"), screen.getByLabelText("Notes"), select]) {
    expect(paint(other.element()).background).toBe(initial.background);
  }
  expect(
    paint(screen.getByRole("searchbox", { name: "Search snippets" }).element()).background,
  ).toBe(initial.background);
  expect(paint(search.element()).background).toBe(
    theme === "dark" ? "oklch(0.225 0 0)" : "oklch(1 0 0)",
  );
  await name.click();
  expect(getComputedStyle(field).outlineStyle).toBe("none");
  expect(getComputedStyle(field).caretColor).toBe(getComputedStyle(field).color);
  expect(paint(field)).toEqual(initial);
  await search.click();
  await userEvent.keyboard("{Tab}");
  expect(document.activeElement).toBe(field);
  expect(getComputedStyle(field).outlineStyle).toBe("solid");
  if (!(field instanceof HTMLInputElement)) throw new Error("Expected an input");
  field.select();
  expect(getComputedStyle(field, "::selection").backgroundColor).not.toBe(initial.background);
  expect(paint(field)).toEqual(initial);
  const trigger = paint(select.element());
  await select.click();
  await expect.element(select).toHaveAttribute("aria-expanded", "true");
  expect(paint(select.element())).toEqual(trigger);
  await userEvent.keyboard("{Escape}");
});

test("forced colors keep the field edge and keyboard cue visible", async () => {
  const browser = cdp();
  await browser.send("Emulation.setEmulatedMedia", {
    features: [{ name: "forced-colors", value: "active" }],
  });
  try {
    const screen = await render(<Fields />);
    await screen.getByRole("searchbox", { name: "Search", exact: true }).click();
    await userEvent.keyboard("{Tab}");
    const field = screen.getByRole("textbox", { name: "Name" }).element();
    const style = getComputedStyle(field);
    expect(matchMedia("(forced-colors: active)").matches).toBe(true);
    expect(style.outlineStyle).toBe("solid");
    expect(style.borderColor).not.toBe(style.backgroundColor);
    const selected = getComputedStyle(field, "::selection");
    expect(selected.color).not.toBe(selected.backgroundColor);
  } finally {
    await browser.send("Emulation.setEmulatedMedia", { features: [] });
  }
});
