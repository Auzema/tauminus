// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useId, useRef, useState } from "react";
import { Button, Field, IconButton, Select, TextInput } from "@/design/index.ts";
import { Pencil, Plus, Trash } from "@/design/icons.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { checkOpenCodeProvider, type ProviderCheck } from "@/ipc/cli-catalog.ts";
import type { Host } from "./plan.ts";

type ModelChoice = { selected: string; update: (model: string) => void };

// A provider may proxy another catalog. Only the first slash belongs to OpenCode.
function splitModel(id: string) {
  const slash = id.indexOf("/");
  return slash > 0 ? ([id.slice(0, slash), id.slice(slash + 1)] as const) : (["", ""] as const);
}

export function OpenCodeModels({ models, selected, update }: ModelChoice & { models: string[] }) {
  const groups = new Map<string, string[]>();
  for (const id of models) {
    const [provider, model] = splitModel(id);
    if (!provider || !model) continue;
    const group = groups.get(provider);
    if (group) group.push(model);
    else groups.set(provider, [model]);
  }
  // Browsing another provider must not change a team member's launch model.
  const [prefix, name] = splitModel(selected);
  const [filter, setFilter] = useState(groups.has(prefix) ? prefix : "");
  const providers = [...groups.keys()];
  const visible = filter ? [filter] : providers;
  if (!providers.length)
    return (
      <p className="orchestra-hint">
        OpenCode returned no provider/model IDs. You can enter one manually.
      </p>
    );
  return (
    <>
      <Field label="Provider" hint="These models come from the installed OpenCode CLI.">
        {(p) => (
          <Select
            {...p}
            describeValue
            options={[
              { value: "", label: "All providers (" + providers.length + ")" },
              ...providers.map((id) => ({ value: id, label: id })),
            ]}
            value={filter}
            onChange={setFilter}
          />
        )}
      </Field>
      <div className="orchestra-provider-list">
        {visible.map((provider) => {
          const available = groups.get(provider)!;
          return (
            <section
              key={provider}
              className="orchestra-provider"
              aria-label={provider + " in OpenCode"}
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <strong>{provider}</strong>
                <span className="orchestra-hint">
                  {available.length} {available.length === 1 ? "model" : "models"}
                </span>
              </div>
              <Field label="Reported models">
                {(p) => (
                  <Select
                    {...p}
                    describeValue
                    options={available.map((id) => ({ value: id, label: id }))}
                    value={provider === prefix ? name : ""}
                    placeholder="Choose model"
                    onChange={(id) => update(provider + "/" + id)}
                  />
                )}
              </Field>
            </section>
          );
        })}
      </div>
    </>
  );
}

type Endpoint = { id: string; baseUrl: string };

function endpointIssue({ id, baseUrl }: Endpoint) {
  if (!/^[a-z0-9][a-z0-9._:+@-]*$/iu.test(id) || id.includes("..") || id.length > 178)
    return "Use the OpenCode provider ID without spaces or slashes.";
  if (baseUrl.length > 1500 || /[\s\\@?#]/u.test(baseUrl) || !/^https?:\/\//iu.test(baseUrl))
    return "Use a base URL without credentials, spaces, a query or a fragment.";
  try {
    const url = new URL(baseUrl);
    const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
    if (url.protocol !== "https:" && !loopback)
      return "Use HTTPS. HTTP is only available on localhost.";
  } catch {
    return "Enter a valid API base URL.";
  }
  return undefined;
}

function readEndpoints(storage: Storage | undefined, key: string): Endpoint[] {
  const endpoints = new Map<string, Endpoint>();
  try {
    const data: unknown = JSON.parse(storage?.getItem(key) ?? "[]");
    if (!Array.isArray(data)) return [];
    for (const entry of data) {
      if (typeof entry?.id !== "string" || typeof entry?.baseUrl !== "string") continue;
      const endpoint = { id: entry.id, baseUrl: entry.baseUrl };
      if (!endpointIssue(endpoint)) endpoints.set(endpoint.id.toLowerCase(), endpoint);
    }
  } catch {
    return [];
  }
  return [...endpoints.values()];
}

export function ProviderEndpoints({
  host,
  storage,
  selected,
  update,
}: ModelChoice & {
  host: Host;
  storage: Storage | undefined;
}) {
  const key = "tauminus.orchestration.opencode.v1." + JSON.stringify(host);
  const [entries, setEntries] = useState(() => readEndpoints(storage, key));
  const [editing, setEditing] = useState<string>();
  const [error, setError] = useState("");

  function save(next: Endpoint[]) {
    try {
      // Persist only the two public fields. Keys and test results belong to
      // the mounted endpoint card and never enter the team plan.
      storage?.setItem(key, JSON.stringify(next.map(({ id, baseUrl }) => ({ id, baseUrl }))));
      setError(storage ? "" : "Storage is unavailable. Changes last until you close Details.");
    } catch {
      setError("Could not save provider changes on this device. Try again.");
      return;
    }
    setEntries(next);
    setEditing(undefined);
  }

  return (
    <section aria-label="Provider endpoints" className="orchestra-endpoints">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <strong>Provider endpoints</strong>
        <Button
          size="sm"
          icon={<Plus />}
          disabled={editing !== undefined}
          reason="Finish editing the current provider first."
          onClick={() => setEditing("")}
        >
          Add provider
        </Button>
      </div>
      <p className="orchestra-hint">
        Test OpenAI-compatible endpoints separately. For runs, configure the matching provider ID,
        URL and credentials in OpenCode. Studio passes only provider/model.
      </p>
      {host !== null && (
        <p className="orchestra-note">
          API and model tests for saved endpoints are only available on This computer.
        </p>
      )}
      {error && (
        <p role="alert" className="orchestra-error">
          {error}
        </p>
      )}
      {editing !== undefined && (
        <EndpointEditor
          entries={entries}
          editing={editing}
          cancel={() => setEditing(undefined)}
          save={save}
        />
      )}
      {entries.map(
        (entry) =>
          editing !== entry.id && (
            <section
              key={JSON.stringify([entry.id, entry.baseUrl])}
              className="orchestra-provider"
              aria-label={entry.id + " endpoint"}
            >
              <div className="flex items-center gap-1">
                <strong className="min-w-0 flex-1">{entry.id}</strong>
                <IconButton
                  size="sm"
                  icon={<Pencil />}
                  label={"Edit " + entry.id}
                  disabled={editing !== undefined}
                  reason="Finish editing the current provider first."
                  onClick={() => setEditing(entry.id)}
                />
                <IconButton
                  size="sm"
                  icon={<Trash />}
                  label={"Remove " + entry.id}
                  disabled={editing !== undefined}
                  reason="Finish editing the current provider first."
                  onClick={() => save(entries.filter((item) => item.id !== entry.id))}
                />
              </div>
              <p className="orchestra-path">{entry.baseUrl}</p>
              {host === null && <EndpointTests entry={entry} selected={selected} update={update} />}
            </section>
          ),
      )}
    </section>
  );
}

function EndpointEditor({
  entries,
  editing,
  cancel,
  save,
}: {
  entries: Endpoint[];
  editing: string;
  cancel: () => void;
  save: (entries: Endpoint[]) => void;
}) {
  const [id, setId] = useState(editing);
  const [url, setUrl] = useState(entries.find((entry) => entry.id === editing)?.baseUrl ?? "");
  const draft = { id: id.trim(), baseUrl: url.trim() };
  const duplicate = entries.some(
    (entry) => entry.id !== editing && entry.id.toLowerCase() === draft.id.toLowerCase(),
  );
  const issue = duplicate ? "This host already has a provider with that ID." : endpointIssue(draft);
  return (
    <div className="orchestra-provider">
      <div className="orchestra-pair">
        <Field label="Provider ID">
          {(p) => (
            <TextInput
              {...p}
              value={id}
              placeholder="my-provider"
              autoComplete="off"
              spellCheck={false}
              onChange={(event) => setId(event.currentTarget.value)}
            />
          )}
        </Field>
        <Field label="Base URL">
          {(p) => (
            <TextInput
              {...p}
              type="url"
              value={url}
              placeholder="https://api.example.com/v1"
              autoComplete="off"
              spellCheck={false}
              onChange={(event) => setUrl(event.currentTarget.value)}
            />
          )}
        </Field>
      </div>
      <p className="orchestra-hint">
        Include the API path, such as /v1. Keep credentials out of both fields.
      </p>
      {issue && (duplicate || (id && url)) && (
        <p className="orchestra-error" role="alert">
          {issue}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        <Button
          variant="primary"
          size="sm"
          disabled={!!issue}
          reason={issue ?? ""}
          onClick={() =>
            save(
              editing
                ? entries.map((entry) => (entry.id === editing ? draft : entry))
                : [...entries, draft],
            )
          }
        >
          Save provider
        </Button>
        <Button size="sm" variant="ghost" onClick={cancel}>
          Cancel
        </Button>
      </div>
    </div>
  );
}

function EndpointTests({ entry, selected, update }: ModelChoice & { entry: Endpoint }) {
  const keyInput = useRef<HTMLInputElement>(null);
  const [model, setModel] = useState("");
  const [listing, setListing] = useState<ProviderCheck>();
  const [result, setResult] = useState<ProviderCheck>();
  const [busy, setBusy] = useState<"list" | "model">();
  const [error, setError] = useState("");
  const warning = useId();
  const id = model.trim();
  const launch = entry.id + "/" + id;

  function choose(value: string) {
    setModel(value);
    setResult(undefined);
    setError("");
  }

  async function test(kind: "list" | "model") {
    if (busy || (kind === "model" && !id)) return;
    const apiKey = keyInput.current?.value.trim();
    setBusy(kind);
    setError("");
    setResult(undefined);
    if (kind === "list") setListing(undefined);
    try {
      const reply = await checkOpenCodeProvider({
        baseUrl: entry.baseUrl,
        ...(apiKey && { apiKey }),
        ...(kind === "model" && { model: id }),
      });
      if (kind === "list") setListing(reply);
      else setResult(reply);
    } catch (e) {
      setError(messageOf(e));
    } finally {
      setBusy(undefined);
    }
  }

  return (
    <>
      <div className="orchestra-provider-test">
        <Field label="API key (optional)">
          {(p) => (
            <TextInput
              {...p}
              ref={keyInput}
              type="password"
              autoComplete="off"
              spellCheck={false}
              disabled={!!busy}
              placeholder="For this check only"
              onChange={() => {
                setListing(undefined);
                choose("");
              }}
            />
          )}
        </Field>
        <Button
          size="sm"
          busy={busy === "list"}
          disabled={!!busy}
          onClick={() => void test("list")}
        >
          Test API
        </Button>
      </div>
      <p className="orchestra-hint">
        Test API requests the model list. The key is never saved and clears when you close Details
        or edit this provider.
      </p>
      {listing && (
        <output>
          <strong className="capitalize">{listing.status}</strong> {listing.note}
        </output>
      )}
      <div className={listing?.models.length ? "orchestra-pair" : ""}>
        {!!listing?.models.length && (
          <Field label="API models">
            {(p) => (
              <Select
                {...p}
                describeValue
                value={id}
                disabled={!!busy}
                placeholder={"Choose model (" + listing.models.length + ")"}
                options={listing.models.map((item) => ({ value: item, label: item }))}
                onChange={choose}
              />
            )}
          </Field>
        )}
        <Field label="Model ID">
          {(p) => (
            <TextInput
              {...p}
              value={model}
              autoComplete="off"
              spellCheck={false}
              placeholder="Model at this endpoint"
              disabled={!!busy}
              onChange={(event) => choose(event.currentTarget.value)}
            />
          )}
        </Field>
      </div>
      <div className="flex flex-wrap gap-2">
        <Button
          size="sm"
          aria-describedby={warning}
          busy={busy === "model"}
          disabled={!id || !!busy}
          reason={busy ? "Wait for the current check to finish." : "Enter a model ID first."}
          onClick={() => void test("model")}
        >
          Test model
        </Button>
        <Button
          size="sm"
          disabled={!id || selected === launch || launch.length > 180}
          reason={
            !id
              ? "Enter a model ID first."
              : launch.length > 180
                ? "Use up to 180 characters for provider/model."
                : "Already selected."
          }
          onClick={() => update(launch)}
        >
          {id && selected === launch ? "Selected" : "Use model"}
        </Button>
      </div>
      <p className="orchestra-hint" id={warning}>
        Test model sends a small chat request directly to this endpoint and may cost money.
      </p>
      {result && (
        <output>
          <strong className="capitalize">{result.status}</strong> {result.note}
        </output>
      )}
      {error && (
        <p className="orchestra-error" role="alert">
          {error}
        </p>
      )}
    </>
  );
}
