// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The agent CLI catalog as the backend reports it in a host inventory, for the
// fake clients. The rows come from `agent-products-fixture.ts`, which a Rust
// test writes from `catalog_support`, so they cannot drift from the backend.

import { AGENT_PRODUCTS } from "./agent-products-fixture.ts";
import type { AgentProductView } from "./bindings.ts";

/** A host's system as its checks know it: not known yet, one the catalog names, or another. */
type FakeSystem = keyof typeof AGENT_PRODUCTS;

/** One row per catalog product, in catalog order, for a host running `system`. */
export function fakeAgentProducts(system: FakeSystem): AgentProductView[] {
  return structuredClone([...AGENT_PRODUCTS[system]]);
}
