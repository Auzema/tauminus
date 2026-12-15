// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it } from "vitest";
import { render } from "vitest-browser-react";

import "@/design/tokens.css";
import "@/design/primitives.css";
import { fakeSettings } from "@/ipc/fake-settings.ts";

import {
  type Appearance,
  applyAppearance,
  fontInstalled,
  fontStack,
  readAppearance,
} from "./appearance.ts";
import { SettingsDialog } from "./SettingsDialog.tsx";

const root = document.documentElement;
const BASE: Appearance = {
  language: "en",
  theme: "system",
  uiFont: "Geist",
  uiSize: "default",
  density: "default",
  motion: "system",
};
const token = (name: string) => getComputedStyle(root).getPropertyValue(name).trim();

afterEach(() => {
  root.classList.remove("light", "dark");
  for (const a of ["data-ui-size", "data-density", "data-motion"]) root.removeAttribute(a);
  root.style.removeProperty("--tm-font-ui");
  root.style.removeProperty("--font-sans");
});

describe("applyAppearance", () => {
  it("theme System leaves the OS to decide, and Dark and Light override it", () => {
    applyAppearance(root, { ...BASE, theme: "dark" }, false);
    expect([root.classList.contains("dark"), root.classList.contains("light")]).toEqual([
      true,
      false,
    ]);
    applyAppearance(root, { ...BASE, theme: "light" }, false);
    expect([root.classList.contains("dark"), root.classList.contains("light")]).toEqual([
      false,
      true,
    ]);
    applyAppearance(root, { ...BASE, theme: "system" }, false);
    expect([root.classList.contains("dark"), root.classList.contains("light")]).toEqual([
      false,
      false,
    ]);
  });

  it("interface size changes the font tokens", () => {
    const md = (size: Appearance["uiSize"]) => {
      applyAppearance(root, { ...BASE, uiSize: size }, false);
      return token("--tm-fs-md");
    };
    expect([md("small"), md("large")]).toEqual(["12px", "14px"]);
    expect(root.getAttribute("data-ui-size")).toBe("large");
    applyAppearance(root, BASE, false);
    expect(root.hasAttribute("data-ui-size")).toBe(false);
    expect(token("--tm-fs-md")).not.toBe("14px");
  });

  it("density changes the control height", () => {
    applyAppearance(root, { ...BASE, density: "compact" }, false);
    expect(token("--tm-ctl-h")).toBe("26px");
    applyAppearance(root, { ...BASE, density: "comfortable" }, false);
    expect(token("--tm-ctl-h")).toBe("34px");
    applyAppearance(root, BASE, false);
    expect(root.hasAttribute("data-density")).toBe(false);
  });

  it("reduced motion shortens the durations; System follows the OS and Full motion ignores it", () => {
    applyAppearance(root, { ...BASE, motion: "reduce" }, false);
    expect(token("--tm-dur")).toBe("1ms");
    applyAppearance(root, { ...BASE, motion: "system" }, true);
    expect(root.getAttribute("data-motion")).toBe("reduced");
    applyAppearance(root, { ...BASE, motion: "system" }, false);
    expect(root.hasAttribute("data-motion")).toBe(false);
    applyAppearance(root, { ...BASE, motion: "full" }, true);
    expect(root.hasAttribute("data-motion")).toBe(false);
    expect(token("--tm-dur")).not.toBe("1ms");
  });

  it("the interface font token names the family and falls back to Geist", () => {
    applyAppearance(root, { ...BASE, uiFont: "IBM Plex Sans" }, false);
    expect(root.style.getPropertyValue("--tm-font-ui")).toBe(fontStack("IBM Plex Sans"));
    expect(fontStack("IBM Plex Sans")).toBe(
      '"IBM Plex Sans", "Geist Variable", system-ui, sans-serif',
    );
    applyAppearance(root, BASE, false);
    expect(root.style.getPropertyValue("--tm-font-ui")).toBe("");
  });
});

describe("readAppearance", () => {
  it("reads the store and uses defaults for a missing or unknown value", async () => {
    const client = fakeSettings();
    await client.set("appearance.theme", "dark");
    await client.set("appearance.density", "compact");
    expect(readAppearance(await client.list())).toEqual({
      ...BASE,
      theme: "dark",
      density: "compact",
    });
    expect(readAppearance([])).toEqual(BASE);
  });
});

describe("fontInstalled", () => {
  it("counts the bundled and platform fonts as installed and a made-up one as missing", () => {
    expect(fontInstalled("Geist")).toBe(true);
    expect(fontInstalled("system-ui")).toBe(true);
    expect(fontInstalled("No Such Family 7f3a")).toBe(false);
  });
});

describe("the dialog and the root element", () => {
  it("writes the appearance tokens when the settings change", async () => {
    const screen = await render(
      <SettingsDialog client={fakeSettings()} hosts={[]} onClose={() => undefined} />,
    );
    await screen.getByRole("button", { name: "Density" }).click();
    await screen.getByRole("option", { name: "Compact" }).click();
    await expect.poll(() => root.getAttribute("data-density")).toBe("compact");
    await screen.getByRole("button", { name: "Interface text size" }).click();
    await screen.getByRole("option", { name: "Large" }).click();
    await expect.poll(() => root.getAttribute("data-ui-size")).toBe("large");
    await screen.getByRole("button", { name: "Reduce motion" }).click();
    await screen.getByRole("option", { name: "Reduce" }).click();
    await expect.poll(() => root.getAttribute("data-motion")).toBe("reduced");
  });

  it("a font that is not installed shows its fallback note", async () => {
    const screen = await render(
      <SettingsDialog
        client={fakeSettings()}
        hosts={[]}
        fontAvailable={(f) => f !== "Atkinson Hyperlegible"}
        onClose={() => undefined}
      />,
    );
    await expect.element(screen.getByText("Not installed on this device.")).not.toBeInTheDocument();
    await screen.getByRole("button", { name: "Interface font" }).click();
    await expect
      .element(screen.getByRole("option", { name: "Atkinson Hyperlegible (not installed)" }))
      .toBeVisible();
    await screen.getByRole("option", { name: "Atkinson Hyperlegible (not installed)" }).click();
    await expect
      .element(screen.getByText("Not installed on this device. Showing Geist."))
      .toBeVisible();
  });
});

describe("the stylesheet's font rules", () => {
  it("body and buttons take the chosen interface font", async () => {
    await import("@/app/styles.css");
    const button = document.createElement("button");
    button.textContent = "x";
    document.body.append(button);
    applyAppearance(root, { ...BASE, uiFont: "IBM Plex Sans" }, false);
    expect(getComputedStyle(document.body).fontFamily).toContain("IBM Plex Sans");
    expect(getComputedStyle(button).fontFamily).toContain("IBM Plex Sans");
    applyAppearance(root, BASE, false);
    expect(getComputedStyle(document.body).fontFamily).not.toContain("IBM Plex Sans");
    button.remove();
  });
});
