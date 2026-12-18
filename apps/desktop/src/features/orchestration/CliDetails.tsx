// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useId, useRef, useState } from "react";
import { Button, Field, Select, TextInput } from "@/design/index.ts";
import { ChevronDown, ChevronRight, Refresh } from "@/design/icons.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { inspectCli, checkCliModel, type CliInfo, type ModelCheck } from "@/ipc/cli-catalog.ts";
import type { CatalogState } from "./Catalog.tsx";
import { OpenCodeModels, ProviderEndpoints } from "./OpenCode.tsx";
import type { Agent } from "./plan.ts";

type DetailsProps = {
  state: CatalogState;
  agent: Agent;
  online: boolean;
};

export function CliDetails(props: DetailsProps) {
  const { online, state, agent } = props;
  const reason = !online
    ? "Connect the host first."
    : state.scan?.busy
      ? "Wait for the CLI scan to finish."
      : agent.status !== "found"
        ? "Scan to find this CLI first."
        : "";
  // Remounting closes the panel and discards any key on disconnect or rescan.
  return <Disclosure key={reason} {...props} reason={reason} />;
}

type Inspection = { busy: true } | { info: CliInfo } | { error: string };

function Disclosure({ state, agent, reason }: DetailsProps & { reason: string }) {
  const id = useId();
  const [inspection, setInspection] = useState<Inspection>();
  const request = useRef<Promise<CliInfo> | undefined>(undefined);
  const [selected, update] = useState("");

  // Inspect only on an explicit open or refresh. A late response must not
  // reopen the panel or overwrite a newer inspection.
  function inspect() {
    setInspection({ busy: true });
    const pending = inspectCli(state.host, agent.command);
    request.current = pending;
    void pending.then(
      (info) => {
        if (request.current === pending) setInspection({ info });
      },
      (error: unknown) => {
        if (request.current === pending) setInspection({ error: messageOf(error) });
      },
    );
  }

  function toggle() {
    if (!inspection) {
      inspect();
      return;
    }
    request.current = undefined;
    setInspection(undefined);
    update("");
  }

  return (
    <>
      <Button
        className="self-start"
        size="sm"
        aria-label={"Details for " + agent.name}
        icon={inspection ? <ChevronDown /> : <ChevronRight />}
        aria-expanded={!!inspection}
        aria-controls={inspection ? id : undefined}
        disabled={!!reason}
        reason={reason}
        onClick={toggle}
      >
        Details
      </Button>
      {inspection && (
        <section className="orchestra-details" id={id} aria-label={agent.name + " details"}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <strong aria-live="polite">
              {"busy" in inspection ? "Checking " + agent.name + "…" : agent.name}
            </strong>
            <Button
              size="sm"
              variant="ghost"
              busy={"busy" in inspection}
              icon={<Refresh />}
              onClick={inspect}
            >
              Refresh details
            </Button>
          </div>
          {"error" in inspection && (
            <p role="alert" className="orchestra-error">
              {inspection.error}
            </p>
          )}
          {"info" in inspection && (
            <>
              <AccountFacts info={inspection.info} agent={agent} />
              <CliModels
                state={state}
                agent={agent}
                info={inspection.info}
                selected={selected}
                update={update}
              />
            </>
          )}
          {agent.cli === "opencode" && (
            <ProviderEndpoints
              host={state.host}
              storage={state.storage}
              selected={selected}
              update={update}
            />
          )}
        </section>
      )}
    </>
  );
}

function AccountFacts({ info, agent }: { info: CliInfo; agent: Agent }) {
  const signIn =
    info.signedIn === "signedIn"
      ? "Signed in"
      : info.signedIn === "signedOut"
        ? "Signed out"
        : undefined;
  const fields = [
    ["Sign-in", signIn],
    ["Account", info.account],
    ["Plan", info.plan],
    [agent.cli === "opencode" ? "Local cost" : "Usage", info.usage],
    ["Balance", info.balance],
  ] as const;
  const facts = fields.filter(([, value]) => value?.trim());
  return (
    <>
      {facts.length > 0 && (
        <dl className="flex flex-wrap gap-x-6 gap-y-2">
          {facts.map(([label, value]) => (
            <div className="min-w-0" key={label}>
              <dt className="text-muted">{label}</dt>
              <dd>{value}</dd>
            </div>
          ))}
        </dl>
      )}
      {!signIn &&
        !info.account?.trim() &&
        (agent.command === "agy" || agent.command === "codex") && (
          <p className="orchestra-hint">
            {agent.name} did not report a sign-in status. Check the active account in the CLI.
          </p>
        )}
      {info.note.trim() && <p className="orchestra-hint">{info.note}</p>}
    </>
  );
}

function CliModels({
  state,
  agent,
  info,
  selected,
  update,
}: Pick<DetailsProps, "state" | "agent"> & {
  info: CliInfo;
  selected: string;
  update: (model: string) => void;
}) {
  const isOpenCode = agent.cli === "opencode";
  const model = selected.trim();
  const [busy, setBusy] = useState<"catalog" | "inference">();
  const [check, setCheck] = useState<{ model: string; result: ModelCheck }>();
  const reason = !model
    ? "Enter a model first."
    : isOpenCode && !/^[^/]+\/.+$/u.test(model)
      ? "Use provider/model for OpenCode."
      : busy
        ? "Wait for the current check to finish."
        : "";
  const warning = useId();

  async function run(inference: boolean) {
    if (reason) return;
    setBusy(inference ? "inference" : "catalog");
    setCheck(undefined);
    try {
      const result = await checkCliModel(state.host, agent.command, model, inference);
      setCheck({ model, result });
    } catch (error) {
      setCheck({ model, result: { status: "unknown", note: messageOf(error) } });
    } finally {
      setBusy(undefined);
    }
  }

  return (
    <section className="orchestra-models" aria-label={agent.name + " catalog"}>
      {agent.command === "codex" && info.astraPersistentFast && (
        <p className="orchestra-hint">
          <strong>Astra Persistent Fast</strong> is available for Codex workers on this host. Ask
          your coordinator to use <code>astra-persistent-fast</code>. Fast service may cost more.
        </p>
      )}
      {isOpenCode ? (
        <OpenCodeModels key={model} models={info.models} selected={model} update={update} />
      ) : (
        info.models.length > 0 && (
          <Field label="Reported models">
            {(p) => (
              <Select
                {...p}
                describeValue
                options={info.models.map((m) => ({ value: m, label: m }))}
                value={model}
                onChange={update}
                placeholder={"Choose from " + info.models.length + " models"}
              />
            )}
          </Field>
        )
      )}
      <Field label="Model to check">
        {(p) => (
          <TextInput
            {...p}
            value={selected}
            onChange={(e) => update(e.currentTarget.value)}
            placeholder={isOpenCode ? "provider/model" : "Model ID"}
            autoComplete="off"
            spellCheck={false}
          />
        )}
      </Field>
      <div className="flex flex-wrap items-center gap-2">
        <Button
          size="sm"
          disabled={!!reason}
          reason={reason}
          busy={busy === "catalog"}
          onClick={() => void run(false)}
        >
          Check catalog
        </Button>
        {info.canCheck && (
          <Button
            size="sm"
            aria-describedby={warning}
            busy={busy === "inference"}
            disabled={!!reason}
            reason={reason}
            onClick={() => void run(true)}
          >
            Send one test request
          </Button>
        )}
      </div>
      {info.canCheck && (
        <p className="orchestra-hint" id={warning}>
          A test request sends a small prompt through {agent.name}
          {model && (
            <>
              {" "}
              to <code>{model}</code>
            </>
          )}{" "}
          and may cost money.
        </p>
      )}
      {check?.model === model && (
        <p aria-live="polite">
          <strong className="capitalize">{check.result.status}</strong> {check.result.note}
        </p>
      )}
    </section>
  );
}
