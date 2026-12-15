// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";

import { ToastProvider, useToast } from "@/design/Toast.tsx";
import { PhoneFrame, type PhoneTab } from "./PhoneFrame.tsx";

function Notice() {
  const toast = useToast();
  return <button onClick={() => toast("Save failed", { kind: "error" })}>Show notice</button>;
}

it("announces the Needs input count and keeps a toast above a growing status bar", async ({
  onTestFinished,
}) => {
  const { innerWidth, innerHeight } = window;
  onTestFinished(() => page.viewport(innerWidth, innerHeight));
  await page.viewport(390, 844);
  const pick = vi.fn<(tab: PhoneTab) => void>();
  const frame = (count: number, actions: string[]) => (
    <ToastProvider>
      <PhoneFrame
        active="Terminal"
        header="Terminal"
        needsInput={count}
        onNavigate={pick}
        status={actions.map((label) => (
          <button key={label} style={{ flexBasis: "100%" }}>
            {label}
          </button>
        ))}
      >
        <Notice />
      </PhoneFrame>
    </ToastProvider>
  );
  const view = await render(frame(2, ["First action"]));
  const agents = view.getByRole("button", { name: "Agents, 2 need input" });
  expect(agents.element().querySelector(".tm-phone-count")?.textContent).toBe("2");
  await agents.click();
  expect(pick).toHaveBeenCalledWith("Agents");
  await view.rerender(frame(1, ["First action"]));
  await expect
    .element(view.getByRole("button", { name: "Agents, 1 needs input" }))
    .toBeInTheDocument();
  await view.getByRole("button", { name: "Show notice" }).click();
  await expect.element(view.getByText("Save failed", { exact: true })).toBeVisible();
  const footer = view.getByRole("contentinfo", { name: "Status bar" }).element();
  const notices = view.getByRole("region", { name: "Notifications" }).element();
  const fits = () => notices.getBoundingClientRect().bottom < footer.getBoundingClientRect().top;
  await expect.poll(fits).toBe(true);
  const firstHeight = footer.getBoundingClientRect().height;
  await view.rerender(frame(0, ["First action", "Second action"]));
  expect(footer.getBoundingClientRect().height).toBeGreaterThan(firstHeight);
  await expect.poll(fits).toBe(true);
  await view.getByRole("button", { name: "Dismiss", exact: true }).click();
  await expect.element(view.getByText("Save failed", { exact: true })).not.toBeInTheDocument();
  await expect
    .element(view.getByRole("button", { name: "Agents", exact: true }))
    .toHaveTextContent("Agents");
  expect(document.querySelector(".tm-phone-count")).toBeNull();
  const touchTarget = () =>
    getComputedStyle(footer.ownerDocument.documentElement)
      .getPropertyValue("--tm-touch-target")
      .trim();
  expect(touchTarget()).toBe("44px");
  await page.viewport(760, 844);
  expect(touchTarget()).toBe("40px");
});
