// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The mock hosts and projects of the UI reference (src/tau/data.ts lines
// 44-75), so a screenshot sits beside the live prototype. This computer is
// the reference's first host and is always there; the nine others are saved
// hosts. Only names, addresses, groups and the production marker are copied;
// the reference's runtime and agent fields have no counterpart yet.

import type { Seed } from "../../src/ipc/fake-seed.ts";

/** This computer's home folder in the reference. */
export const HOME = "C:\\Users\\vinh";

type SeedHost = Seed["hosts"][number];

export const GROUPS = [
  { id: "development", name: "Development" },
  { id: "production", name: "Production" },
  { id: "edge", name: "Edge" },
  { id: "home-lab", name: "Home lab" },
] as const;

/** `user` is the reference's login; `prod` marks the reference's production env. */
const host = (
  id: string,
  address: string,
  user: string,
  group: (typeof GROUPS)[number]["id"],
  prod = false,
): SeedHost => ({
  id,
  label: id,
  address,
  group,
  tags: prod ? ["prod"] : [],
  settings: { user },
});

/** The reference's nine saved hosts. */
export const HOSTS: readonly SeedHost[] = [
  host("dev-box", "10.24.0.8", "vinh", "development"),
  host("gpu-lab", "gpu.internal", "vinh", "development"),
  host("prod-web", "prod-web-1.internal", "deploy", "production", true),
  host("ci-runner-02", "10.24.3.12", "ci", "development"),
  host("db-replica", "db-replica-1.internal", "postgres", "production", true),
  host("edge-ams-1", "edge-ams-1.cdn.example.net", "ops", "edge"),
  host("build-mac", "build-mac.local", "ci", "development"),
  host("pi-lab", "192.168.1.42", "pi", "home-lab"),
  host("staging", "staging.internal", "deploy", "production"),
];

type SeedProject = Seed["projects"][number];
const on = (hostId: string | null, name: string, path: string): SeedProject => ({
  host: hostId,
  name,
  path,
});

/**
 * The reference's projects except Home, which the fake always lists first
 * (17 with it). `~` is written out, because a project path is absolute.
 */
export const PROJECTS: readonly SeedProject[] = [
  on(null, "tauminus", "C:\\work\\tauminus"),
  on(null, "dotfiles", "C:\\Users\\vinh\\dotfiles"),
  on(null, "Synapse", "C:\\work\\synapse"),
  on("dev-box", "Synapse", "/home/vinh/synapse"),
  on("dev-box", "cloudops-copilot", "/home/vinh/cloudops-copilot"),
  on("gpu-lab", "NLP", "/home/vinh/NLP"),
  on("prod-web", "storefront", "/srv/storefront"),
  on("ci-runner-02", "pipelines", "/home/ci/pipelines"),
  on(
    "ci-runner-02",
    "customer-portal-billing-migration",
    "/home/ci/customer-portal-billing-migration",
  ),
  on("db-replica", "replication", "/var/lib/postgresql/replication"),
  on("edge-ams-1", "edge-config", "/home/ops/edge-config"),
  on("edge-ams-1", "logs", "/var/log/nginx"),
  on("pi-lab", "home-assistant", "/home/pi/home-assistant"),
  on("pi-lab", "sensors", "/home/pi/sensors"),
  on("pi-lab", "backup-scripts", "/home/pi/backup-scripts"),
  on("staging", "api", "/srv/api"),
];

/** Nothing saved except This computer's home project. */
export const LOCAL_ONLY: Seed = { groups: [], hosts: [], projects: [], home: HOME };

/** The reference's ten hosts (This computer and nine saved) and its projects. */
export const TEN_HOSTS: Seed = {
  groups: GROUPS,
  hosts: HOSTS,
  projects: PROJECTS,
  home: HOME,
};
