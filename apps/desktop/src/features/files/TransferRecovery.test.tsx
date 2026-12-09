// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { MAX_SHOWN } from "@/features/terminal/visible-text.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { FilesStore } from "./files-store.ts";
import { TransferRecovery } from "./TransferRecovery.tsx";

const HOSTILE = '<script>window.recXss=1</script><img src=x onerror="window.recXss=2">';
const CONTROLS = "\u0007\u0085\u202e\u206a\u0600";
const ESCAPED_CONTROLS = "^G<U+0085><U+202E><U+206A><U+0600>";
const TAIL = "p".repeat(MAX_SHOWN + 40);

it("escapes and bounds all five recovery record variants without HTML injection", async () => {
  const client = fakeFiles();
  vi.spyOn(client, "transferRecovery").mockResolvedValue([
    {
      kind: "local",
      record: `/state/${HOSTILE}${CONTROLS}${TAIL}`,
      destination: `/home/me/${HOSTILE}${CONTROLS}${TAIL}`,
      original: `/home/me/.orig/${HOSTILE}${CONTROLS}${TAIL}`,
      published: false,
    },
    {
      kind: "remote",
      host: "h1",
      record: `/state/rem-${CONTROLS}`,
      destination: `/srv/rem-${HOSTILE}`,
      original: `/srv/rem.orig-${CONTROLS}`,
      published: true,
    },
    {
      kind: "unavailableHost",
      host: `old-${HOSTILE}${CONTROLS}${TAIL}`,
      record: `/state/unavail-${CONTROLS}`,
      destination: `/srv/unavail-${HOSTILE}${CONTROLS}${TAIL}`,
      original: `/srv/unavail.orig-${CONTROLS}`,
      published: false,
    },
    {
      kind: "unreadable",
      record: `/state/bad-${HOSTILE}${CONTROLS}${TAIL}`,
    },
    {
      kind: "more",
      directory: `/state/more-${HOSTILE}${CONTROLS}${TAIL}`,
    },
  ]);
  const store = new FilesStore(client, "h1", () => {});
  const hostNames = new Map([["h1", `Build ${HOSTILE}${CONTROLS}${TAIL}`]]);

  const view = await render(
    <TransferRecovery store={store} hostNames={hostNames} queueState="ready" />,
  );
  const region = view.getByRole("region", { name: "Interrupted replacements" });
  await expect.element(region).toBeVisible();

  const root = region.element();
  expect(root.querySelectorAll("script, img, iframe, b")).toHaveLength(0);
  expect(Reflect.get(window, "recXss")).toBeUndefined();

  const items = root.querySelectorAll("li");
  expect(items).toHaveLength(5);

  const localText = items[0]!.textContent ?? "";
  expect(localText).toContain("This computer");
  expect(localText).toContain(`${HOSTILE}${ESCAPED_CONTROLS}`);
  expect(localText).toMatch(/… \d+ more characters/);

  const remoteText = items[1]!.textContent ?? "";
  expect(remoteText).toContain(`Build ${HOSTILE}${ESCAPED_CONTROLS}`);
  expect(remoteText).toContain(`/srv/rem-${HOSTILE}`);
  expect(remoteText).toContain(`/srv/rem.orig-${ESCAPED_CONTROLS}`);
  expect(remoteText).toContain(`/state/rem-${ESCAPED_CONTROLS}`);
  expect(remoteText).toMatch(/… \d+ more characters/);

  const unavailableText = items[2]!.textContent ?? "";
  expect(unavailableText).toContain(`old-${HOSTILE}${ESCAPED_CONTROLS}`);
  expect(unavailableText).toContain(`/srv/unavail-${HOSTILE}${ESCAPED_CONTROLS}`);
  expect(unavailableText).toMatch(/… \d+ more characters/);

  const unreadableText = items[3]!.textContent ?? "";
  expect(unreadableText).toContain(`/state/bad-${HOSTILE}${ESCAPED_CONTROLS}`);
  expect(unreadableText).toMatch(/… \d+ more characters\.$/);

  const moreText = items[4]!.textContent ?? "";
  expect(moreText).toContain(`/state/more-${HOSTILE}${ESCAPED_CONTROLS}`);
  expect(moreText).toMatch(/… \d+ more characters\.$/);

  await view.unmount();
});

it("escapes and bounds recovery fetch errors without HTML injection", async () => {
  const client = fakeFiles();
  vi.spyOn(client, "transferRecovery").mockRejectedValue(
    new Error(`${HOSTILE}${CONTROLS}${"e".repeat(MAX_SHOWN + 50)}`),
  );
  const store = new FilesStore(client, "h1", () => {});

  const view = await render(
    <TransferRecovery store={store} hostNames={new Map()} queueState="ready" />,
  );
  const alert = view.getByRole("alert");
  await expect.element(alert).toBeVisible();
  const el = alert.element();
  expect(el.querySelectorAll("script, img, iframe")).toHaveLength(0);
  expect(el.textContent).toContain(`${HOSTILE}${ESCAPED_CONTROLS}`);
  expect(el.textContent).toMatch(/… \d+ more characters$/);
  expect((el.textContent ?? "").length).toBeLessThan(MAX_SHOWN + 150);
  await view.unmount();
});
