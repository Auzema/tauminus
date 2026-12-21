// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import { Dialog } from "@/design/Dialog.tsx";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSnippets } from "@/ipc/fake-snippets.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";

import { Root } from "./Root.tsx";
import { Workbench } from "@/app/workbench.ts";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

function shell(): Workbench {
  const made = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    snippets: fakeSnippets(() => []),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(made);
  return made;
}

const chord = () =>
  new KeyboardEvent("keydown", {
    key: "t",
    ctrlKey: true,
    bubbles: true,
    cancelable: true,
  });

describe("global shortcuts and the design layers", () => {
  it("reach the shell when no layer is open", async () => {
    const app = shell();
    const handled = vi.spyOn(app, "handleKey");
    await render(<Root shell={app} />);
    document.body.dispatchEvent(chord());
    expect(handled).toHaveBeenCalled();
  });

  it("do not reach the shell while a Dialog is open", async () => {
    const app = shell();
    const handled = vi.spyOn(app, "handleKey");
    await render(
      <>
        <Root shell={app} />
        <Dialog title="Rename" onClose={() => undefined}>
          <input aria-label="Name" />
        </Dialog>
      </>,
    );
    const event = chord();
    document.activeElement?.dispatchEvent(event);
    expect(handled).not.toHaveBeenCalled();
    expect(event.defaultPrevented).toBe(false);
    for (const [key, code] of [
      ["+", "Equal"],
      ["-", "Minus"],
      ["0", "Digit0"],
      ["^", "Equal"],
      ["?", "Minus"],
      ["@", "Digit0"],
    ] as const) {
      const zoom = new KeyboardEvent("keydown", {
        key,
        code,
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      });
      document.activeElement?.dispatchEvent(zoom);
      expect(zoom.defaultPrevented).toBe(true);
    }
    expect(handled).not.toHaveBeenCalled();
  });
});
