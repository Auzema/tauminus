// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import { diagnostics } from "./AboutDiagnostics.tsx";

it("reports host counts while excluding all free-form fields from its typed input", () => {
  const host = {
    protocol: "ssh" as const,
    address: "db.private.example",
    label: "token-private-999",
    settings: { user: "secret-user", identityFiles: ["/home/private-owner/.ssh/private-key"] },
  };
  const report = diagnostics("1.2.3", "Linux", [host], 2);
  expect(report).toContain("Hosts: 1 (1 SSH)");
  expect(report).toContain("Identities: 2");
  for (const value of [
    host.address,
    host.label,
    host.settings.user,
    ...host.settings.identityFiles,
  ]) {
    expect(report).not.toContain(value);
  }
});
