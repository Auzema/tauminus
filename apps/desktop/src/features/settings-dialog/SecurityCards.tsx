// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useSyncExternalStore } from "react";

import { KeyMark, Locked, Server } from "@/design/icons.tsx";
import { Button } from "@/design/index.ts";
import type { VaultStore } from "@/features/vault/vault-store.ts";

import { Pill } from "@/design/Pill.tsx";
import { Card } from "./parts.tsx";

/** The vault's state and the way into it, then where secrets come from. */
export function SecurityCards({
  vault,
  openVault,
  openKnownHosts,
}: {
  vault: VaultStore | undefined;
  openVault: () => void;
  openKnownHosts: () => void;
}) {
  const subscribe = vault?.subscribe ?? NO_SUBSCRIBE;
  const status = useSyncExternalStore(subscribe, () => vault?.getSnapshot().status);
  useEffect(() => {
    void vault?.refresh().catch((error: unknown) => console.warn("vault status failed", error));
  }, [vault]);
  const pill = !status ? (
    <Pill>Unknown</Pill>
  ) : !status.exists ? (
    <Pill>Not created</Pill>
  ) : status.unlocked ? (
    <Pill tone="ok">Unlocked</Pill>
  ) : (
    <Pill tone="warn">Locked</Pill>
  );
  return (
    <section aria-label="Vault tools" className="tm-set-cards">
      <Card
        icon={<Locked />}
        title="Vault"
        tip="Keys, passwords and the sync key are kept encrypted in the vault on this device."
        status={pill}
      >
        <Button size="sm" variant="primary" onClick={openVault}>
          {status && !status.exists ? "Create vault" : status?.unlocked ? "Open vault" : "Unlock"}
        </Button>
      </Card>
      <Card
        icon={<KeyMark />}
        title="Secret sources"
        tip="Identities can store secrets in the local vault or refer to a password manager."
      >
        <Button size="sm" icon={<KeyMark />} onClick={openVault}>
          Keys &amp; vaults
        </Button>
        <Button size="sm" icon={<Server />} onClick={openKnownHosts}>
          Known hosts
        </Button>
      </Card>
    </section>
  );
}

const NO_SUBSCRIBE = () => () => undefined;
