// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import { certificateValidity } from "./IdentityDetails.tsx";

const NO_END = "18446744073709551615";
const at = (seconds: number) => new Date(seconds * 1000).toLocaleString();

it("reads a certificate with no start and no end as valid forever", () => {
  expect(certificateValidity(["0", NO_END])).toBe("Forever");
});

it("reads a certificate with no start as valid until its end", () => {
  expect(certificateValidity(["0", "1767225600"])).toBe("Until " + at(1767225600));
});

it("reads a certificate with no end as valid from its start", () => {
  expect(certificateValidity(["1735689600", NO_END])).toBe("From " + at(1735689600));
});

it("reads a bounded certificate as its start to its end", () => {
  expect(certificateValidity(["1735689600", "1767225600"])).toBe(
    at(1735689600) + " to " + at(1767225600),
  );
});
