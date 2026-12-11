// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import "@/app/styles.css";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { type SettingView, type SettingsClient, settingFromSpec } from "@/ipc/index.ts";

import { SettingsDialog } from "./SettingsDialog.tsx";

const HOSTS = [
  { id: "web", name: "web", ssh: true, prod: true },
  { id: "db", name: "db", ssh: true, prod: false },
];

function open(client: SettingsClient, host: string, onChange?: (views: SettingView[]) => void) {
  return render(
    <SettingsDialog
      client={client}
      hosts={HOSTS}
      group="connections"
      host={host}
      onChange={(views) => onChange?.([...views])}
      onClose={() => undefined}
    />,
  );
}

async function own(client: SettingsClient, host: string, id: string) {
  const view = (await client.list(host)).find((v) => v.id === id);
  return view?.source === "host" ? settingFromSpec(view.value) : undefined;
}

const text = () => page.getByRole("textbox", { name: "Tag text" });
const swatch = (name: string) =>
  page.getByRole("radiogroup", { name: "Tag colour" }).getByRole("radio", { name });

it("starts a production host at prod, neutral, saves a valid text and colour, and resets", async () => {
  const client = fakeSettings();
  const changed = vi.fn<(views: SettingView[]) => void>();
  await open(client, "web", changed);
  const section = page.getByRole("region", { name: "Tag", exact: true });
  await expect.element(section).toBeVisible();
  expect(section.element().textContent).toContain(
    "Shown after web in the sidebar. The prod guard follows the host's environment, never its tag.",
  );
  await expect.element(text()).toHaveValue("prod");
  await expect.element(swatch("Neutral")).toBeChecked();
  await expect.element(section.getByRole("button", { name: "Reset" })).not.toBeInTheDocument();

  await userEvent.clear(text());
  await userEvent.type(text(), "live");
  await swatch("Purple").click();
  await expect.poll(() => own(client, "web", "connections.tag")).toBe("live");
  await expect.poll(() => own(client, "web", "connections.tagColor")).toBe("purple");
  await expect.element(swatch("Purple")).toBeChecked();
  expect(changed).toHaveBeenCalled();

  await section.getByRole("button", { name: "Reset" }).click();
  await expect.poll(() => own(client, "web", "connections.tag")).toBeUndefined();
  await expect.poll(() => own(client, "web", "connections.tagColor")).toBeUndefined();
  await expect.element(text()).toHaveValue("prod");
});

it("refuses a tag that is too long or holds a space, and an empty one removes the tag", async () => {
  const client = fakeSettings();
  await open(client, "db");
  await expect.element(text()).toHaveValue("");
  await expect.element(swatch("Red")).toBeDisabled();
  await userEvent.type(text(), "abcdefghijklm");
  await expect.element(page.getByRole("alert")).toHaveTextContent("Use 12 characters or fewer");
  await expect.element(text()).toHaveAttribute("aria-invalid", "true");
  await expect.element(swatch("Red")).toBeDisabled();
  expect(await own(client, "db", "connections.tag")).toBe("abcdefghijkl");

  await userEvent.clear(text());
  await userEvent.type(text(), "a b");
  await expect
    .element(page.getByRole("alert"))
    .toHaveTextContent("Use letters, digits, dots, dashes or underscores");
  expect(await own(client, "db", "connections.tag")).toBe("a");

  await userEvent.clear(text());
  await expect.poll(() => own(client, "db", "connections.tag")).toBe("");
  await expect.element(page.getByRole("alert")).not.toBeInTheDocument();
});

it("draws the settings buttons and the tag field 28 px tall with 13 px button text", async () => {
  const client = fakeSettings();
  await client.override("web", "connections.tag", "edge");
  await open(client, "web");
  const reset = page
    .getByRole("region", { name: "Tag", exact: true })
    .getByRole("button", { name: "Reset" });
  await expect.element(reset).toBeVisible();
  const style = getComputedStyle(reset.element());
  expect([style.height, style.fontSize]).toEqual(["28px", "13px"]);
  expect(getComputedStyle(text().element()).height).toBe("28px");
});
