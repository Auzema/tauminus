// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { commands } from "./bindings.ts";
import { tauriVault } from "./vault.ts";

it("returns each password-manager reference to its own editor slot", async () => {
  const password = { manager: "bitwarden", item: "test-record" } as const;
  const privateKey = { manager: "onePassword", reference: "op://Test/Identity/key" } as const;
  const passphrase = {
    manager: "vault",
    address: "https://vault.test",
    mount: "team",
    path: "test",
    field: "phrase",
  } as const;
  const identity = {
    id: "demo",
    name: "Demo",
    user: null,
    hasPassword: false,
    hasKey: false,
    publicKey: null,
    certificateValidity: null,
    sync: false,
    deviceOnly: false,
  };
  using listed = vi.spyOn(commands, "identitiesList").mockResolvedValue({
    status: "ok",
    data: [
      {
        ...identity,
        references: { passwordRef: password, privateKeyRef: privateKey, passphraseRef: passphrase },
      },
    ],
  });
  expect(await tauriVault.identities()).toEqual([
    { ...identity, references: { password, privateKey, passphrase } },
  ]);
  expect(listed).toHaveBeenCalledOnce();
});

it("passes the file import preview token to the native identity lookup", async () => {
  using listed = vi.spyOn(commands, "identitiesList").mockResolvedValue({ status: "ok", data: [] });
  await tauriVault.identities(41);
  expect(listed).toHaveBeenCalledWith(41);
});
