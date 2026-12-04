// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

interface ProbeSummary {
  group: string;
  status: string;
  reason: string | null;
  data: { name: string; version: string | null }[];
}
/** Honest summary for the explicit Host tools action, including partial checks. */
export function environmentSummary(label: string, probes: readonly ProbeSummary[]): string {
  const attention = probes.filter(
    (probe) => probe.status === "failed" || probe.status === "unsupported",
  );
  if (attention.length) {
    const outcome = attention.some((probe) => probe.status === "failed")
      ? "Check failed"
      : "Unsupported";
    return `${label}: ${outcome}: ${attention.map((probe) => `${probe.group}: ${probe.reason ?? "no check available"}`).join("; ")}`;
  }
  const found = probes.filter((probe) => probe.status === "found");
  return `${label}: ${found.map((probe) => `${probe.group}: ${probe.data.map((fact) => (fact.version ? `${fact.name} (${fact.version})` : fact.name)).join(", ")}`).join("; ") || "No optional tools installed"}`;
}
