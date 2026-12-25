// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import { ProductIcon } from "@/design/BrandMark.tsx";
import { AgentMark } from "@/design/icons.tsx";
import { Button, Switch } from "@/design/index.ts";
import type { AgentsClient, YoloExcludedView, YoloPolicyView } from "@/ipc/agents.ts";
import type { AgentInventoryCheck } from "./use-agent-inventory.ts";

const pending = new WeakMap<AgentsClient, Promise<YoloPolicyView>>();

/** Why native policy left a found tool out of YOLO, in a few words. */
const EXCLUSION: Record<YoloExcludedView["reason"], (version: string | null) => string> = {
  noApprovalMode: () => "No approval-free mode",
  unknownVersion: () => "Version unknown",
  unverifiedVersion: (version) => (version ?? "This version") + " not verified for YOLO",
  unknownTarget: () => "The program it starts could not be checked",
};

function exclusion(tool: YoloExcludedView): string {
  return EXCLUSION[tool.reason](tool.version);
}

export function useLocalModes(
  agents: (() => Promise<AgentsClient>) | undefined,
  check: AgentInventoryCheck,
) {
  const { inventory, error, busy } = check;
  const [saved, setSaved] = useState<YoloPolicyView>();
  const [draft, setDraft] = useState<string[]>();
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState<string>();
  useEffect(() => {
    let active = true;
    if (agents && !busy && (inventory || error))
      void agents()
        .then(async (client) => {
          await pending.get(client)?.catch(() => undefined);
          return client.hostMode();
        })
        .then(
          (policy) => {
            if (active) {
              setSaved(policy);
              setDraft(undefined);
              setFailure(undefined);
            }
          },
          () => {
            if (active) {
              setSaved(undefined);
              setDraft(undefined);
              setFailure("Could not read launch settings. Rescan to retry.");
            }
          },
        );
    return () => {
      active = false;
    };
  }, [agents, inventory, busy, error]);
  if (!agents) return undefined;
  const available =
    saved?.available.filter(
      (tool) =>
        !busy &&
        !error &&
        inventory?.probes.some(
          (probe) =>
            probe.group === tool.id.split("-")[0] &&
            probe.status === "found" &&
            probe.data[0]?.path === tool.path &&
            probe.data[0]?.version === tool.version,
        ),
    ) ?? [];
  const excluded = busy || error ? [] : (saved?.excluded ?? []);
  const enabled = saved?.enabled === true;
  const selected = draft ?? saved?.selected ?? [];
  const choices = available.map((tool) => tool.id);
  async function save(next: string[]) {
    if (!agents || !saved || saving) return;
    setSaving(true);
    setFailure(undefined);
    try {
      const client = await agents();
      const operation = client
        .setHostMode(saved.revision, next.length > 0, next)
        .finally(() => pending.delete(client));
      pending.set(client, operation);
      setSaved(await operation);
      setDraft(undefined);
    } catch (e) {
      setFailure(e instanceof Error ? e.message : "YOLO change failed. Rescan and try again.");
    } finally {
      setSaving(false);
    }
  }
  const blocked = !saved || saving || busy || (!enabled && !choices.length);
  return {
    header: (
      <>
        <div className="tm-set-row">
          <div className="tm-set-text">
            <label htmlFor="local-yolo" className="tm-set-label">
              YOLO
            </label>
            <p className="tm-set-desc">
              {enabled || draft
                ? "Skip approvals for selected tools in new local sessions."
                : "Normal uses each CLI's permissions for new local sessions."}
            </p>
          </div>
          <div className="tm-set-ctl">
            <Switch
              id="local-yolo"
              aria-label="YOLO"
              checked={enabled || !!draft}
              disabled={blocked}
              {...(blocked
                ? {
                    reason: saving
                      ? "Saving changes"
                      : excluded.length
                        ? "No found tool is verified for YOLO"
                        : "Rescan to find supported tools",
                  }
                : {})}
              onChange={() => {
                if (enabled) void save([]);
                else
                  setDraft(
                    draft
                      ? undefined
                      : choices.filter(
                          (id) => !saved?.selected.length || saved.selected.includes(id),
                        ),
                  );
              }}
            />
          </div>
        </div>
      </>
    ),
    footer: (
      <>
        {draft && (
          <div className="tm-set-subhead">
            <span>Review tools that can run without approval.</span>
            <Button
              size="sm"
              disabled={saving}
              onClick={() => {
                setDraft(undefined);
                setFailure(undefined);
              }}
            >
              Cancel
            </Button>
            <Button
              size="sm"
              variant="primary"
              busy={saving}
              disabled={!draft.length || busy || !!error}
              {...(!draft.length ? { reason: "Select at least one tool" } : {})}
              onClick={() => void save(draft)}
            >
              Enable YOLO
            </Button>
          </div>
        )}
        {(enabled || draft) && selected.includes("codex") && (
          <p className="tm-set-desc">
            Codex bypasses approvals and sandboxing. Use only inside an isolated environment.
          </p>
        )}
        {!enabled && !draft && !choices.length && excluded.length > 0 && (
          <ul className="tm-set-desc m-0 list-none p-0" aria-label="Not available for YOLO">
            {excluded.map((tool) => (
              <li key={tool.id}>
                {tool.name}: {exclusion(tool)}
              </li>
            ))}
          </ul>
        )}
        {failure && (
          <p role="alert" className="tm-set-error">
            {failure}
          </p>
        )}
        {enabled && !selected.length && (
          <p className="tm-set-desc">
            No approved installation matches this scan. Review a tool before launching or turn off
            YOLO.
          </p>
        )}
        {saved && !failure && (
          <output className="sr-only">
            {enabled ? "YOLO enabled for " + saved.selected.join(", ") : "YOLO off"}
          </output>
        )}
      </>
    ),
    row: (group: string, name: string, product?: string) => {
      const label = (
        <span className="tm-set-agent-name">
          <ProductIcon product={product} fallback={<AgentMark />} />
          <span className="tm-set-label">{name}</span>
        </span>
      );
      if (!draft && !enabled) return null;
      const tool = available.find((item) => item.id.split("-")[0] === group);
      if (!tool) {
        const left = excluded.find((item) => item.id.split("-")[0] === group);
        if (!left) return null;
        return (
          <div key={left.id} className="tm-set-row">
            <div className="tm-set-text">
              {label}
              <p className="tm-set-desc">{exclusion(left)}</p>
            </div>
          </div>
        );
      }
      const checked = selected.includes(tool.id);
      const flags = tool.flags.join(" ");
      return (
        <div key={tool.id} className="tm-set-row">
          <div className="tm-set-text">
            {label}
            <p className="tm-set-desc">
              <code className="wrap-anywhere">{checked ? flags : <s>{flags}</s>}</code>
            </p>
          </div>
          <Switch
            aria-label={"YOLO for " + name}
            checked={checked}
            disabled={saving}
            onChange={(on) => {
              const next = choices.filter((id) => (id === tool.id ? on : selected.includes(id)));
              if (draft) setDraft(next);
              else void save(next);
            }}
          />
        </div>
      );
    },
  };
}
