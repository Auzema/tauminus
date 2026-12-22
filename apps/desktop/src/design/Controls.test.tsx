// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cdp, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Button, IconButton } from "./Button.tsx";
import { Checkbox, Radio, RadioGroup, Switch } from "./Controls.tsx";
import { Field, TextInput } from "./Field.tsx";
import { Pill } from "./Pill.tsx";
import { Sheet } from "./Sheet.tsx";
import { across, html, resetTheme, setTheme, THEMES } from "./test-support.tsx";
import { More } from "./icons.tsx";
import { TOAST_MAX_CHARS, ToastProvider, useToast } from "./Toast.tsx";
import { TooltipLayer, tooltipText } from "./Tooltip.tsx";

afterEach(resetTheme);

function Toggle({ reason, disabled }: { reason?: string; disabled?: boolean }) {
  const [on, setOn] = useState(false);
  return (
    <Switch
      checked={on}
      onChange={setOn}
      label="Reconnect on start"
      {...(reason ? { reason } : {})}
      {...(disabled ? { disabled } : {})}
    />
  );
}

function Timed() {
  const toast = useToast();
  return (
    <>
      <button type="button" onClick={() => toast("Retry sync.", { kind: "error", duration: 500 })}>
        Timed error
      </button>
      <button type="button" onClick={() => toast("First", { duration: 500 })}>
        Push first
      </button>
      <button type="button" onClick={() => toast("Second", { duration: 5000 })}>
        Push second
      </button>
      {/* Long enough for the hover to land under a loaded test run. */}
      <button type="button" onClick={() => toast("Held", { duration: 1500 })}>
        Push held
      </button>
      <button type="button" onClick={() => toast("w".repeat(600))}>
        Push long
      </button>
      <p data-testid="away" style={{ marginTop: 200 }}>
        Away
      </p>
    </>
  );
}

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

describe("Field", () => {
  it("ties label, hint and error to the control", async () => {
    const screen = await render(
      <Field label="Host name" hint="Shown in the sidebar" error="Name is required">
        {(control) => <TextInput {...control} />}
      </Field>,
    );
    const input = screen.getByLabelText("Host name");
    await expect.element(input).toHaveAttribute("aria-invalid", "true");
    const described = (input.element().getAttribute("aria-describedby") ?? "").split(" ");
    expect(described.map((id) => document.getElementById(id)?.textContent)).toEqual([
      "Shown in the sidebar",
      "Name is required",
    ]);
    await expect.element(screen.getByRole("alert")).toHaveTextContent("Name is required");
  });

  it("marks nothing invalid without an error", async () => {
    const screen = await render(
      <Field label="Host name">{(control) => <TextInput {...control} />}</Field>,
    );
    expect(screen.getByLabelText("Host name").element().hasAttribute("aria-invalid")).toBe(false);
  });
});

describe("Switch", () => {
  it("is a switch that Space and Enter toggle", async () => {
    const screen = await render(<Toggle />);
    const sw = screen.getByRole("switch", { name: "Reconnect on start" });
    expect(sw.element().getBoundingClientRect()).toMatchObject({ width: 38, height: 22 });
    expect(sw.element().querySelector("span")!.getBoundingClientRect()).toMatchObject({
      width: 18,
      height: 18,
    });
    await expect.element(sw).toHaveAttribute("aria-checked", "false");
    const track = getComputedStyle(sw.element());
    expect(track.borderTopColor).toBe(track.backgroundColor);
    expect(getComputedStyle(sw.element().querySelector("span")!).backgroundColor).not.toBe(
      track.backgroundColor,
    );
    html(sw.element()).focus();
    await userEvent.keyboard("{ }");
    await expect.element(sw).toHaveAttribute("aria-checked", "true");
    await userEvent.keyboard("{Enter}");
    await expect.element(sw).toHaveAttribute("aria-checked", "false");
  });

  it("stays focusable and unchanged when unavailable, and keeps its reason", async () => {
    const screen = await render(<Toggle disabled reason="Managed by your team" />);
    const sw = screen.getByRole("switch");
    html(sw.element()).focus();
    await userEvent.keyboard("{ }");
    await expect.element(sw).toHaveAttribute("aria-checked", "false");
    await expect.element(sw).toHaveAttribute("aria-disabled", "true");
    expect(sw.element().getAttribute("data-reason")).toBe("Managed by your team");
    expect(document.activeElement).toBe(sw.element());
  });
});

describe("Checkbox and Radio", () => {
  it("keeps disabled choices out of change handlers for clicks, Space and arrow keys", async () => {
    const changed: string[] = [];
    const screen = await render(
      <form onChange={() => changed.push("form")}>
        <Checkbox label="Sync" disabled onChange={() => changed.push("box")} />
        <RadioGroup label="Runtime">
          <Radio name="runtime" label="Plain" defaultChecked />
          <Radio name="runtime" label="Other" disabled onChange={() => changed.push("radio")} />
        </RadioGroup>
      </form>,
    );
    const box = screen.getByRole("checkbox");
    const plain = screen.getByRole("radio", { name: "Plain" });
    const other = screen.getByRole("radio", { name: "Other" });
    for (const choice of [box, other]) {
      html(choice.element()).click();
      html(choice.element()).focus();
      // oxlint-disable-next-line no-await-in-loop -- each input takes focus in turn
      await userEvent.keyboard("{ }");
    }
    html(plain.element()).focus();
    await userEvent.keyboard("{ArrowRight}");
    expect(changed).toEqual([]);
    await expect.element(box).not.toBeChecked();
    await expect.element(plain).toBeChecked();
    await expect.element(other).not.toBeChecked();
  });

  it("toggles a checkbox and shows the indeterminate state", async () => {
    const screen = await render(
      <>
        <Checkbox label="Remember" />
        <Checkbox label="All" indeterminate />
      </>,
    );
    const box = screen.getByRole("checkbox", { name: "Remember" });
    await box.click();
    await expect.element(box).toBeChecked();
    const all = html(screen.getByRole("checkbox", { name: "All" }).element());
    expect(all instanceof HTMLInputElement && all.indeterminate).toBe(true);
    for (const theme of THEMES) {
      setTheme(theme);
      for (const control of [box.element(), all]) {
        const style = getComputedStyle(control);
        expect(style.width).toBe("18px");
        const token = theme === "dark" ? "--tm-text" : "--tm-primary";
        expect(style.getPropertyValue("--tm-check-fill")).toBe(style.getPropertyValue(token));
      }
    }
  });

  it("uses native mixed and unchecked checkboxes in forced colors", async () => {
    const browser = cdp();
    await browser.send("Emulation.setEmulatedMedia", {
      features: [{ name: "forced-colors", value: "active" }],
    });
    try {
      const screen = await render(
        <>
          <Checkbox label="Group" indeterminate />
          <Checkbox label="File" />
        </>,
      );
      for (const name of ["Group", "File"]) {
        const box = html(screen.getByRole("checkbox", { name }).element());
        expect(box instanceof HTMLInputElement && box.indeterminate).toBe(name === "Group");
        expect(getComputedStyle(box).appearance).toBe("auto");
        expect(getComputedStyle(box, "::after").display).toBe("none");
      }
    } finally {
      await browser.send("Emulation.setEmulatedMedia", { features: [] });
    }
  });

  it("moves a radio group with the arrow keys", async () => {
    const screen = await render(
      <RadioGroup label="Authentication">
        <Radio name="auth" value="key" label="Key" defaultChecked />
        <Radio name="auth" value="password" label="Password" />
        <Radio name="auth" value="agent" label="Agent" />
      </RadioGroup>,
    );
    await expect.element(screen.getByRole("radiogroup", { name: "Authentication" })).toBeVisible();
    html(screen.getByRole("radio", { name: "Key" }).element()).focus();
    await userEvent.keyboard("{ArrowDown}");
    await expect.element(screen.getByRole("radio", { name: "Password" })).toBeChecked();
    await userEvent.keyboard("{ArrowDown}{ArrowDown}");
    await expect.element(screen.getByRole("radio", { name: "Key" })).toBeChecked();
  });
});

describe("Pill", () => {
  it("states the status in text and shows the busy mark with it", async () => {
    const screen = await render(
      <>
        <Pill tone="ok" tip="Saved locally">
          Saved
        </Pill>
        <Pill tone="busy">Saving</Pill>
      </>,
    );
    await expect.element(screen.getByText("Saved")).toBeVisible();
    const saved = screen.getByText("Saved").element();
    expect(saved.getAttribute("data-tip")).toBe("Saved locally");
    expect(saved.getBoundingClientRect().height).toBe(18);
    expect(getComputedStyle(saved).paddingInlineStart).toBe("6px");
    const busy = screen.getByText("Saving").element();
    expect(busy.querySelector(".tm-spinner")).not.toBeNull();
    expect(busy.querySelector(".tm-spinner")?.getBoundingClientRect().width).toBeLessThanOrEqual(
      16,
    );
  });
});

const noop = () => undefined;
function Notifier({ undo = noop }: { undo?: () => void }) {
  const toast = useToast();
  return (
    <>
      <button type="button" onClick={() => toast("Copied host name")}>
        Copy
      </button>
      <button type="button" onClick={() => toast("Could not connect", { kind: "error" })}>
        Fail
      </button>
      <button
        type="button"
        onClick={() => toast("Host removed", { action: { label: "Undo", run: undo } })}
      >
        Remove
      </button>
    </>
  );
}

describe("Toast", () => {
  it("announces a message politely and an error as an alert, and dismisses", async () => {
    const screen = await render(
      <ToastProvider>
        <Notifier />
      </ToastProvider>,
    );
    await screen.getByRole("button", { name: "Copy" }).click();
    await expect.element(screen.getByRole("status")).toHaveTextContent("Copied host name");
    await screen.getByRole("button", { name: "Fail" }).click();
    await expect.element(screen.getByRole("alert")).toHaveTextContent("Could not connect");
    await screen.getByRole("button", { name: "Dismiss" }).first().click();
    await expect.element(screen.getByText("Copied host name")).not.toBeInTheDocument();
    await expect.element(screen.getByRole("region", { name: "Notifications" })).toBeVisible();
  });

  it("runs an action and closes", async () => {
    const undo = vi.fn<() => void>();
    const screen = await render(
      <ToastProvider>
        <Notifier undo={undo} />
      </ToastProvider>,
    );
    await screen.getByRole("button", { name: "Remove" }).click();
    await screen.getByRole("button", { name: "Undo" }).click();
    expect(undo).toHaveBeenCalledTimes(1);
    await expect.element(screen.getByText("Host removed")).not.toBeInTheDocument();
  });
});

function SheetHarness() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>
        Hosts
      </button>
      {open ? (
        <Sheet label="Hosts" onClose={() => setOpen(false)}>
          <button type="button">dev-box</button>
        </Sheet>
      ) : null}
    </>
  );
}

describe("Sheet", () => {
  it("takes focus, wraps Tab, closes on Escape and the scrim, and returns focus", async () => {
    const screen = await render(<SheetHarness />);
    const opener = screen.getByRole("button", { name: "Hosts" });
    await opener.click();
    const sheet = screen.getByRole("dialog", { name: "Hosts" });
    await expect.element(sheet).toBeVisible();
    expect(sheet.element().contains(document.activeElement)).toBe(true);
    await userEvent.keyboard("{Tab}{Tab}{Tab}");
    expect(sheet.element().contains(document.activeElement)).toBe(true);
    await userEvent.keyboard("{Escape}");
    await expect.element(screen.getByRole("dialog")).not.toBeInTheDocument();
    expect(document.activeElement).toBe(opener.element());
    await opener.click();
    const scrim = document.body.querySelector<HTMLElement>(".tm-sheet-scrim");
    scrim?.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    await expect.element(screen.getByRole("dialog")).not.toBeInTheDocument();
  });
});

describe("control primitives in both themes", () => {
  for (const theme of THEMES) {
    it(`mount with the ${theme} class and expose their roles and states`, async () => {
      setTheme(theme);
      const screen = await render(
        <ToastProvider>
          <Field label="Name" error="Required">
            {(control) => <TextInput {...control} />}
          </Field>
          <Switch checked label="Sync" onChange={() => undefined} />
          <Checkbox label="Remember" defaultChecked />
          <RadioGroup label="Auth">
            <Radio name="a" value="1" label="Key" defaultChecked />
          </RadioGroup>
          <Pill tone="warn">Unsaved</Pill>
          <Notifier />
        </ToastProvider>,
      );
      await screen.getByRole("button", { name: "Copy" }).click();
      await expect.element(screen.getByLabelText("Name")).toHaveAttribute("aria-invalid", "true");
      await expect
        .element(screen.getByRole("switch", { name: "Sync" }))
        .toHaveAttribute("aria-checked", "true");
      await expect.element(screen.getByRole("checkbox", { name: "Remember" })).toBeChecked();
      await expect.element(screen.getByRole("radio", { name: "Key" })).toBeChecked();
      await expect.element(screen.getByText("Unsaved")).toBeVisible();
      await expect.element(screen.getByRole("status")).toBeVisible();
      const root = getComputedStyle(document.documentElement);
      expect(root.colorScheme).toBe(theme);
      const on = getComputedStyle(screen.getByRole("switch").element()).backgroundColor;
      expect(on).not.toBe("rgba(0, 0, 0, 0)");
      const pill = html(screen.getByText("Unsaved").element());
      const painted = across(
        () =>
          `${getComputedStyle(pill).color}|${getComputedStyle(html(screen.getByRole("status").element())).backgroundColor}`,
      );
      expect(painted.light).not.toBe(painted.dark);
    });
  }

  for (const theme of THEMES) {
    it(`Sheet mounts with the ${theme} class`, async () => {
      setTheme(theme);
      const screen = await render(
        <Sheet label="Hosts" onClose={() => undefined}>
          <button type="button">dev-box</button>
        </Sheet>,
      );
      await expect.element(screen.getByRole("dialog", { name: "Hosts" })).toBeVisible();
    });
  }
});

describe("unavailable controls keep their reason", () => {
  it("Switch with a label and a reason has tooltip text and a description", async () => {
    const screen = await render(
      <>
        <TooltipLayer />
        <Switch
          checked={false}
          onChange={() => undefined}
          label="Sync"
          disabled
          reason="Sign in first"
        />
      </>,
    );
    const sw = html(screen.getByRole("switch", { name: "Sync" }).element());
    expect(tooltipText(sw)).toBe("Sync. Sign in first");
    const described = document.getElementById(sw.getAttribute("aria-describedby") ?? "");
    expect(described?.textContent).toBe("Sign in first");
    // The reason is not part of the accessible name.
    await expect.element(screen.getByRole("switch", { name: "Sync", exact: true })).toBeVisible();
  });

  it("IconButton describes itself by its reason", async () => {
    const screen = await render(
      <IconButton
        label="Open terminal"
        icon={<More />}
        disabled
        reason="dev-box is disconnected"
      />,
    );
    const button = html(
      screen.getByRole("button", { name: "Open terminal", exact: true }).element(),
    );
    const described = document.getElementById(button.getAttribute("aria-describedby") ?? "");
    expect(described?.textContent).toBe("dev-box is disconnected");
    expect(tooltipText(button)).toBe("Open terminal. dev-box is disconnected");
  });

  it("Button keeps the reason out of its accessible name", async () => {
    const screen = await render(
      <Button disabled reason="Connect the host first">
        Upload
      </Button>,
    );
    await expect.element(screen.getByRole("button", { name: "Upload", exact: true })).toBeVisible();
    expect(tooltipText(html(screen.getByRole("button").element()))).toBe(
      "Upload. Connect the host first",
    );
  });

  it("Checkbox and Radio stay focusable, keep their value and give a reason", async () => {
    const screen = await render(
      <>
        <TooltipLayer />
        <Checkbox label="Sync keys" disabled reason="Managed by your team" />
        <RadioGroup label="Auth">
          <Radio name="auth" value="key" label="Key" defaultChecked />
          <Radio name="auth" value="agent" label="Agent" disabled reason="No agent running" />
        </RadioGroup>
      </>,
    );
    const box = screen.getByRole("checkbox", { name: "Sync keys", exact: true });
    html(box.element()).focus();
    expect(document.activeElement).toBe(box.element());
    await userEvent.keyboard("{ }");
    await expect.element(box).not.toBeChecked();
    await expect.element(box).toHaveAttribute("aria-disabled", "true");
    expect(
      document.getElementById(box.element().getAttribute("aria-describedby") ?? "")?.textContent,
    ).toBe("Managed by your team");
    expect(tooltipText(html(box.element()))).toBe("Sync keys. Managed by your team");
    const agent = html(screen.getByRole("radio", { name: "Agent", exact: true }).element());
    expect(tooltipText(agent)).toBe("Agent. No agent running");
    // Hovering the label text, where a pointer user rests, shows the same text.
    await userEvent.hover(screen.getByText("Sync keys"));
    await expect
      .poll(() => document.body.querySelector('[role="tooltip"]')?.textContent, { timeout: 2000 })
      .toBe("Sync keys. Managed by your team");
    html(screen.getByRole("radio", { name: "Agent", exact: true }).element()).click();
    await expect.element(screen.getByRole("radio", { name: "Key" })).toBeChecked();
    await expect.element(screen.getByRole("radio", { name: "Agent" })).not.toBeChecked();
  });
});

describe("Toast timing", () => {
  it("does not restart a toast's timer when another is pushed", async () => {
    const screen = await render(
      <ToastProvider>
        <Timed />
      </ToastProvider>,
    );
    await screen.getByRole("button", { name: "Push first" }).click();
    await sleep(300);
    await screen.getByRole("button", { name: "Push second" }).click();
    // First was due at 500 ms. A restart at 300 ms would keep it until 800 ms.
    await sleep(350);
    await expect.element(screen.getByText("First")).not.toBeInTheDocument();
    await expect.element(screen.getByText("Second")).toBeVisible();
  });

  it("pauses while the pointer is over a toast and resumes after", async () => {
    const screen = await render(
      <ToastProvider>
        <Timed />
      </ToastProvider>,
    );
    await screen.getByRole("button", { name: "Push held" }).click();
    await userEvent.hover(screen.getByText("Held"));
    // Longer than its duration: only the pause keeps it.
    await sleep(1800);
    await expect.element(screen.getByText("Held")).toBeVisible();
    await userEvent.hover(screen.getByTestId("away"));
    await expect.element(screen.getByText("Held")).not.toBeInTheDocument();
  });

  it("expires only the error with an explicit timeout", async () => {
    const screen = await render(
      <ToastProvider>
        <Notifier />
        <Timed />
      </ToastProvider>,
    );
    await screen.getByRole("button", { name: "Fail" }).click();
    await screen.getByRole("button", { name: "Timed error" }).click();
    await expect.element(screen.getByText("Retry sync.")).toBeVisible();
    await expect.element(screen.getByText("Retry sync.")).not.toBeInTheDocument();
    await sleep(4800);
    await expect.element(screen.getByRole("alert")).toHaveTextContent("Could not connect");
  });

  it("keeps keyboard focus paused after the pointer leaves", async () => {
    const screen = await render(
      <ToastProvider>
        <Timed />
      </ToastProvider>,
    );
    await screen.getByRole("button", { name: "Push held" }).click();
    const dismiss = screen.getByRole("button", { name: "Dismiss" });
    await userEvent.hover(screen.getByText("Held"));
    html(screen.getByRole("button", { name: "Push long" }).element()).focus();
    await userEvent.keyboard("{Tab}");
    await expect.element(dismiss).toHaveFocus();
    await userEvent.hover(screen.getByTestId("away"));
    await sleep(1800);
    await expect.element(dismiss).toHaveFocus();
    await userEvent.keyboard("{Shift>}{Tab}{/Shift}");
    await expect.element(screen.getByText("Held")).not.toBeInTheDocument();
  });

  it("caps a long message and wraps it", async () => {
    const screen = await render(
      <ToastProvider>
        <Timed />
      </ToastProvider>,
    );
    await screen.getByRole("button", { name: "Push long" }).click();
    const text = html(document.body.querySelector(".tm-toast-text"));
    expect(text.textContent?.length).toBe(TOAST_MAX_CHARS);
    expect(getComputedStyle(text).overflowWrap).toBe("anywhere");
    const box = html(document.body.querySelector(".tm-toast")).getBoundingClientRect();
    expect(box.right).toBeLessThanOrEqual(window.innerWidth);
  });
});
