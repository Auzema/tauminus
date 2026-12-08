// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import { ToastProvider, useToast } from "@/design/Toast.tsx";
import { PhoneFrame, type PhoneTab } from "./PhoneFrame.tsx";

function Notice() {
  const toast = useToast();
  return <button onClick={() => toast("Saved")}>Show notice</button>;
}

it("announces the Needs input count and keeps a toast above the navigation", async () => {
  const pick = vi.fn<(tab: PhoneTab) => void>();
  const frame = (count: number | undefined) => (
    <ToastProvider>
      <PhoneFrame active="Terminal" header="Terminal" needsInput={count} onNavigate={pick}>
        <Notice />
      </PhoneFrame>
    </ToastProvider>
  );
  const view = await render(frame(2));
  const agents = view.getByRole("button", { name: "Agents, 2 need input" });
  expect(agents.element().querySelector(".tm-phone-count")?.textContent).toBe("2");
  await agents.click();
  expect(pick).toHaveBeenCalledWith("Agents");
  await view.getByRole("button", { name: "Show notice" }).click();
  await expect.element(view.getByText("Saved", { exact: true })).toBeVisible();
  expect(document.querySelector(".tm-toasts")!.getBoundingClientRect().bottom).toBeLessThan(
    document.querySelector(".tm-phone-nav")!.getBoundingClientRect().top,
  );
  await view.rerender(frame(0));
  await expect
    .element(view.getByRole("button", { name: "Agents", exact: true }))
    .toHaveTextContent("Agents");
  expect(document.querySelector(".tm-phone-count")).toBeNull();
});
