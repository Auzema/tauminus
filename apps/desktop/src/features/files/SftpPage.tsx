// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { createPortal } from "react-dom";
import { Button } from "@/design/Button.tsx";
import { useDialogBack, type DialogBackRef } from "@/design/dialog-back.ts";
import { useEffect, useEffectEvent, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { connectionOf } from "@/features/hosts/host-status.ts";
import type { FilesClient, HostView } from "@/ipc/index.ts";
import type { LinkView } from "@/ipc/index.ts";
import { FilesStore } from "./files-store.ts";
import { FilePane } from "./SftpPane.tsx";
import {
  copyRoots,
  copySelection,
  copyRegistry,
  restartGroup,
  type CopyRoot,
  type CopySource,
  type CopyGroup,
  type Location,
} from "./sftp-copy.ts";
import { Transfers } from "./TransferQueue.tsx";
import { sharedQueue } from "./shared-queue.ts";
import { transferDestination } from "./transfer-text.ts";
import type { TransferView } from "@/ipc/index.ts";
import "./sftp.css";

export type PaneName = "Source" | "Destination";
const steps = ["Source", "Destination", "Files", "Review"] as const;
function useLocation(
  client: FilesClient,
  shell: { hostActions: Pick<Workbench["hostActions"], "unlockVaultThen"> },
  host: string,
  link: LinkView | undefined,
  queue: FilesStore,
  initialFolder?: string,
) {
  const store = useMemo(
    () => new FilesStore(client, host, (retry) => shell.hostActions.unlockVaultThen(retry)),
    [client, host, shell],
  );
  useEffect(() => store.followQueue(queue, host ? "remote" : "local"), [store, queue, host]);
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const connection = connectionOf(link)?.kind;
  const connected = connection === "connected";
  const openLocal = useEffectEvent(() => store.openLocal(initialFolder));
  useEffect(() => {
    if (!host) void openLocal();
    else if (connected) void store.open();
    return () => store.close();
  }, [store, host, connected]);
  const which = host ? "remote" : "local";
  const side = snapshot[which];
  return {
    host,
    store,
    snapshot,
    which,
    side,
    ready: snapshot.status === "open" && Boolean(side.path),
    location: { host, session: store.session, path: side.path },
    connect: () => {
      void store.open();
    },
    connection: !host
      ? "This computer"
      : snapshot.status === "open"
        ? "Connected"
        : connection && !connected
          ? connection
          : "Not connected",
  } as const;
}
export type PaneModel = ReturnType<typeof useLocation>;

function useReplaceConfirmation() {
  const [target, setTarget] = useState<string>();
  const pending = useRef<((allow: boolean) => void) | undefined>(undefined);
  useEffect(() => () => pending.current?.(false), []);

  const request = (location: string) =>
    new Promise<boolean>((resolve) => {
      pending.current = resolve;
      setTarget(location);
    });
  const answer = (allow: boolean) => {
    pending.current?.(allow);
    pending.current = undefined;
    setTarget(undefined);
  };
  return { target, request, answer };
}

function destinationOf(row: TransferView) {
  const { host, path } = transferDestination(row);
  const windows = /^[A-Za-z]:[\\/]|^\\\\/u.test(path);
  const at = windows
    ? Math.max(path.lastIndexOf("\\"), path.lastIndexOf("/"))
    : path.lastIndexOf("/");
  if (at < 0 || at === path.length - 1) return undefined;
  const folder = path.slice(0, at === 0 || (windows && at === 2) ? at + 1 : at);
  return { host, folder, name: path.slice(at + 1) };
}

export function SftpPage({
  initialReveal,
  client,
  shell,
  target,
  hosts,
  links,
  compact,
  backRef,
  initialQueueOpen = false,
  footer,
}: {
  client: FilesClient;
  shell: { hostActions: Pick<Workbench["hostActions"], "unlockVaultThen"> } & Partial<
    Pick<Workbench, "settings">
  >;
  target: string;
  hosts: readonly Pick<HostView, "id" | "label" | "protocol">[];
  links: ReadonlyMap<string, LinkView>;
  compact: boolean;
  backRef?: DialogBackRef;
  initialQueueOpen?: boolean;
  footer?: HTMLDivElement | null;
  initialReveal?: TransferView | undefined;
}) {
  const queue = useMemo(
    () => sharedQueue(client, (retry) => shell.hostActions.unlockVaultThen(retry)),
    [client, shell],
  );
  const [sourceHost, setSourceHost] = useState("");
  const [requested] = useState(() => initialReveal && destinationOf(initialReveal));
  const [destinationHost, setDestinationHost] = useState(requested?.host ?? target);
  const source = useLocation(
    client,
    shell,
    sourceHost,
    links.get(sourceHost),
    queue,
    shell.settings?.fileSettings.destination,
  );
  const destination = useLocation(
    client,
    shell,
    destinationHost,
    links.get(destinationHost),
    queue,
    shell.settings?.fileSettings.destination,
  );
  const [step, setStep] = useState<(typeof steps)[number]>(requested ? "Destination" : "Source");
  const {
    target: confirmTarget,
    request: askReplace,
    answer: answerReplace,
  } = useReplaceConfirmation();
  const previous = steps[steps.indexOf(step) - 1];
  const back = confirmTarget
    ? () => answerReplace(false)
    : previous
      ? () => setStep(previous)
      : undefined;
  useDialogBack(backRef, compact ? back : undefined);
  const [replace, setReplace] = useState(false);
  const registry = copyRegistry(client);
  const { groups, errors, working } = useSyncExternalStore(
    registry.subscribe,
    registry.getSnapshot,
  );
  const [restart, setRestart] = useState<CopyGroup>();
  const [newFolder, setNewFolder] = useState("");
  const {
    transfers: transferRows,
    prompt: queuePrompt,
    queueRead,
  } = useSyncExternalStore(queue.subscribe, queue.getSnapshot);
  const [expanded, setExpanded] = useState(initialQueueOpen);
  useEffect(() => {
    const stop = queue.watchQueue(false);
    return () => {
      queue.dismissPrompts();
      stop();
    };
  }, [queue]);
  useEffect(() => (expanded ? queue.watchQueue(true) : undefined), [queue, expanded]);
  const hostNames = useMemo(() => new Map(hosts.map((host) => [host.id, host.label])), [hosts]);
  const [reveal, setReveal] = useState(requested);
  const showDestination = (row: TransferView) => {
    const place = destinationOf(row);
    if (!place) return;
    const { host } = place;
    setDestinationHost(host);
    setStep("Destination");
    setReveal(place);
  };
  useEffect(() => {
    if (reveal && reveal.host === destination.host && destination.ready) {
      void destination.store.reveal(destination.which, reveal.folder, reveal.name).then(() => {
        setReveal((pending) => (pending === reveal ? undefined : pending));
      });
    }
  }, [reveal, destination.host, destination.ready, destination.store, destination.which]);
  useEffect(() => {
    if (groups.length) void queue.refreshQueue();
  }, [queue, groups]);

  const perform = async (
    name: PaneName,
    run: (to: Location, ids: number[], created: () => void) => Promise<void>,
    roots: CopyRoot[],
    sourcePanes: readonly PaneModel[] = [],
    groupPath?: string,
    mayReplace = false,
  ) => {
    const to = name === "Source" ? source : destination;
    if (!to.ready || !registry.begin(name)) return false;
    const current = to.store.currentFolder(to.which);
    const ids: number[] = [];
    let created = false;
    to.store.setPaneError(to.which, undefined);
    const releases: (() => void)[] = [];
    try {
      for (const pane of new Set([to, ...sourcePanes])) {
        if (pane.host) releases.push(pane.store.retainSession(pane.location.session));
      }
      if (mayReplace && replace && shell.settings?.fileSettings.confirmDuplicate !== false) {
        const label = hosts.find((host) => host.id === to.host)?.label ?? "This computer";
        const allowed = await askReplace(label + " · " + to.side.path);
        if (!allowed || !current()) return false;
      }
      await run(to.location, ids, () => {
        created = true;
      });
      return true;
    } catch (error) {
      registry.report(name, { host: to.host, path: to.side.path, message: messageOf(error) });
      return false;
    } finally {
      for (const release of releases) release();
      // A detached queue store stops reading. Prune group history only from a live backend read.
      const listed = ids.length
        ? await client.transfers().then(
            (rows) => new Set(rows.map((row) => row.id)),
            () => undefined,
          )
        : undefined;
      registry.finish(
        { ids, name, host: to.host, path: groupPath ?? to.side.path, roots: [...roots] },
        listed,
      );
      if ((ids.length || created) && current()) {
        if (to.host) void to.store.goRemote(to.side.path);
        else void to.store.goLocal(to.side.path);
      }
      void queue.refreshQueue();
    }
  };
  const copy = (name: PaneName, names?: readonly string[]) => {
    const from = name === "Destination" ? source : destination;
    if (!from.ready) return Promise.resolve(false);
    const selected = names ? new Set(names) : from.side.selected;
    const entries = from.side.entries.filter((entry) => selected.has(entry.name));
    return perform(
      name,
      (to, ids, created) =>
        copySelection(client, from.location, to, entries, replace, ids, created),
      entries.map((entry) => ({
        host: from.host,
        parent: from.side.path,
        name: entry.name,
        kind: entry.kind,
      })),
      [from],
      undefined,
      true,
    );
  };
  const upload = (name: PaneName, paths: readonly string[]) => {
    const roots: CopyRoot[] = [];
    return !paths.length
      ? Promise.resolve()
      : perform(
          name,
          async (to, ids, created) => {
            const sources: CopySource[] = [];
            for (const path of paths) {
              const at = /^[A-Za-z]:|^\\\\/.test(path)
                ? Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"))
                : path.lastIndexOf("/");
              if (at < 0) throw new Error("The file picker returned an invalid path.");
              const parent =
                at === 0 || (at === 2 && path[1] === ":")
                  ? path.slice(0, at + 1)
                  : path.slice(0, at);
              // oxlint-disable-next-line no-await-in-loop -- inspect and queue in picker order.
              const entry = await client.localEntry(path);
              roots.push({ host: "", parent, name: entry.name, kind: entry.kind });
              sources.push({ source: { host: "", path: parent }, entry });
            }
            await copyRoots(client, sources, to, replace, ids, created);
          },
          roots,
          [],
          undefined,
          true,
        );
  };
  const drop = useEffectEvent(
    async (name: PaneName, paths: readonly string[], error?: string | null) => {
      if (compact) return;
      const model = name === "Source" ? source : destination;
      await upload(name, paths);
      if (error) registry.report(name, { host: model.host, path: model.side.path, message: error });
    },
  );

  useEffect(() => {
    void client.onDrop(({ paths, x, y, error }) => {
      if (x === null || y === null) return;
      const pane = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-sftp-pane]")
        ?.dataset["sftpPane"];
      if (pane === "Source" || pane === "Destination") void drop(pane, paths, error);
    });
    return () => {
      void client.onDrop(() => {});
    };
  }, [client]);
  const pane = (name: PaneName, model: PaneModel, setHost: (id: string) => void) => {
    const operation = errors[name];
    const failure = groups
      .filter(
        (group) =>
          group.name === name && group.host === model.host && group.path === model.side.path,
      )
      .flatMap((group) => group.ids)
      .map((id) => transferRows.find((row) => row.id === id)?.status)
      .find((status) => status?.kind === "failed");
    return (
      <FilePane
        key={JSON.stringify([name, model.host, model.location.session])}
        name={name}
        model={model}
        compact={compact}
        choosingFiles={compact && step === "Files"}
        hosts={hosts}
        links={links}
        setHost={setHost}
        client={client}
        failure={[
          operation?.host === model.host && operation.path === model.side.path
            ? operation.message
            : undefined,
          failure?.kind === "failed" ? failure.reason : undefined,
        ]
          .filter(Boolean)
          .join(" ")}
        onCopy={(names) => void copy(name, names)}
        onPick={async (folder) => {
          try {
            const current = model.store.currentFolder(model.which);
            const paths = await client.pick(folder);
            if (current() && paths.length) await upload(name, paths);
          } catch (error) {
            model.store.setPaneError(model.which, messageOf(error));
          }
        }}
      />
    );
  };
  const sourceReason = source.ready ? undefined : "Connect the source to continue";
  const destinationReason =
    sourceReason ??
    (!destination.ready
      ? "Connect the destination to continue"
      : source.host === destination.host && source.side.path === destination.side.path
        ? "Choose a destination other than the source folder"
        : undefined);
  const selected = source.side.entries.filter((entry) => source.side.selected.has(entry.name));
  const transferReason = working
    ? "A transfer is starting"
    : (destinationReason ?? (selected.length ? undefined : "Select files to transfer"));
  const setDestination = (id: string) => {
    setReveal(undefined);
    setDestinationHost(id);
  };
  const locationText = (model: PaneModel) =>
    (model.host ? (hostNames.get(model.host) ?? model.host) : "This computer") +
    ":" +
    model.side.path;
  const startTransfer = async () => {
    const current = source.store.currentFolder(source.which);
    if ((await copy("Destination")) && current()) {
      source.store.setSelection(source.which, new Set());
      setStep("Source");
    }
  };
  const continueButton =
    step === "Review" ? (
      <Button
        variant="primary"
        disabled={Boolean(transferReason)}
        {...(transferReason && { reason: transferReason })}
        onClick={() => void startTransfer()}
      >
        Start transfer
      </Button>
    ) : step === "Files" ? (
      <Button
        variant="primary"
        disabled={Boolean(transferReason)}
        {...(transferReason && { reason: transferReason })}
        onClick={() => setStep("Review")}
      >
        Next: review
      </Button>
    ) : step === "Destination" ? (
      <Button
        variant="primary"
        disabled={Boolean(destinationReason)}
        {...(destinationReason && { reason: destinationReason })}
        onClick={() => setStep("Files")}
      >
        Next: files
      </Button>
    ) : (
      <Button
        variant="primary"
        disabled={Boolean(sourceReason)}
        {...(sourceReason && { reason: sourceReason })}
        onClick={() => setStep("Destination")}
      >
        Next: destination
      </Button>
    );
  const replacement = (
    <label>
      <input
        type="checkbox"
        checked={replace}
        disabled={!sourceHost && !destinationHost}
        onChange={(event) => setReplace(event.target.checked)}
      />{" "}
      Replace files of the same name
    </label>
  );
  return (
    <div className="sftp-page">
      {compact ? (
        <>
          <ol className="sftp-steps" aria-label="Transfer steps">
            {steps.map((item) => (
              <li key={item} aria-current={item === step ? "step" : undefined}>
                {item}
              </li>
            ))}
          </ol>
          {(step === "Source" || step === "Files") && pane("Source", source, setSourceHost)}
          {step === "Destination" && pane("Destination", destination, setDestination)}
          {step === "Review" && (
            <>
              <dl>
                <dt>From</dt>
                <dd>{locationText(source)}</dd>
                <dt>To</dt>
                <dd>{locationText(destination)}</dd>
                <dt>Files</dt>
                <dd>{selected.map((entry) => entry.name).join(", ")}</dd>
              </dl>
              {replacement}
              {errors.Destination?.host === destination.host &&
                errors.Destination.path === destination.side.path && (
                  <p role="alert">{errors.Destination.message}</p>
                )}
            </>
          )}
          {footer ? createPortal(continueButton, footer) : continueButton}
        </>
      ) : (
        <>
          <div className="sftp-panes">
            {pane("Source", source, setSourceHost)}
            <div className="sftp-arrows">
              <button
                className="tm-btn"
                type="button"
                aria-label="Copy selected to Destination"
                disabled={
                  !source.ready || !destination.ready || !source.side.selected.size || working
                }
                onClick={() => void copy("Destination")}
              >
                →
              </button>
              <button
                className="tm-btn"
                type="button"
                aria-label="Copy selected to Source"
                disabled={
                  !source.ready || !destination.ready || !destination.side.selected.size || working
                }
                onClick={() => void copy("Source")}
              >
                ←
              </button>
            </div>
            {pane("Destination", destination, setDestination)}
          </div>
          {replacement}
        </>
      )}
      {confirmTarget && (
        <fieldset aria-label="Confirm file replacement">
          <legend>Allow this transfer to replace files of the same name in {confirmTarget}?</legend>
          <button type="button" className="tm-btn" onClick={() => answerReplace(false)}>
            Cancel
          </button>
          <button type="button" className="tm-btn" onClick={() => answerReplace(true)}>
            Allow replacement
          </button>
        </fieldset>
      )}
      {expanded &&
        groups
          .filter((group) =>
            group.ids.some((id) =>
              transferRows.some(
                (row) => row.id === id && (group.ids.length > 1 || row.status.kind === "failed"),
              ),
            ),
          )
          .map((group) => (
            <div key={group.ids[0]} className="sftp-actions">
              <span>
                {group.ids.length} items → {group.path}
              </span>
              {group.roots.length > 0 &&
                group.ids.some((id) =>
                  transferRows.some((row) => row.id === id && row.status.kind === "failed"),
                ) && (
                  <button
                    type="button"
                    className="tm-btn"
                    disabled={working}
                    onClick={() => {
                      setRestart(group);
                      setNewFolder("");
                    }}
                  >
                    Restart group in a new folder
                  </button>
                )}
              <button
                className="tm-btn"
                type="button"
                onClick={() => void queue.cancelGroup(group.ids)}
              >
                Cancel group
              </button>
            </div>
          ))}
      {expanded && restart && (
        <form
          aria-label="Restart transfer group"
          className="grid gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            const group = restart;
            if (!newFolder.trim() || working) return;
            const to = group.name === "Source" ? source : destination;
            if (to.host !== group.host || !to.ready) return;
            const sourceHosts = new Set(group.roots.map((root) => root.host));
            const sourcePanes = new Map<string, PaneModel>();
            for (const model of [source, destination]) {
              if (model.ready && sourceHosts.has(model.host) && !sourcePanes.has(model.host))
                sourcePanes.set(model.host, model);
            }
            void perform(
              group.name,
              async (location, ids, created) => {
                await restartGroup(
                  client,
                  group,
                  newFolder,
                  location,
                  (host) =>
                    host === "" ? { host: "", path: "" } : sourcePanes.get(host)?.location,
                  ids,
                  created,
                );
                await queue.cancelGroup(group.ids);
                setRestart(undefined);
              },
              group.roots,
              [...sourcePanes.values()],
              group.path,
            );
          }}
        >
          <p>
            Copy the original selection again into a new folder under {restart.path}. The previous
            destination stays in place.
          </p>
          <label>
            New folder name
            <input
              className="tm-input"
              value={newFolder}
              onChange={(e) => setNewFolder(e.target.value)}
              required
              disabled={working}
            />
          </label>
          {((restart.name === "Source" ? source : destination).host !== restart.host ||
            !(restart.name === "Source" ? source : destination).ready) && (
            <p>
              Connect the {restart.name.toLowerCase()} pane to {restart.host || "This computer"} to
              restart.
            </p>
          )}
          <div>
            <button
              type="button"
              className="tm-btn"
              disabled={working}
              onClick={() => setRestart(undefined)}
            >
              Back
            </button>
            <button
              type="submit"
              className="tm-btn"
              disabled={
                working ||
                !newFolder.trim() ||
                (restart.name === "Source" ? source : destination).host !== restart.host ||
                !(restart.name === "Source" ? source : destination).ready
              }
            >
              Restart copy
            </button>
          </div>
        </form>
      )}
      <Transfers
        transfers={transferRows}
        queueRead={queueRead}
        store={queue}
        expanded={expanded}
        toggle={() => setExpanded(!expanded)}
        reveal={showDestination}
        hostNames={hostNames}
      />
      {queuePrompt && (
        <PromptDialog
          key={queuePrompt.instance}
          prompt={queuePrompt.prompt}
          onAnswer={queuePrompt.answer}
        />
      )}
      {[source, destination].map(
        (model) =>
          model.snapshot.prompt && (
            <PromptDialog
              key={model.snapshot.prompt.instance}
              prompt={model.snapshot.prompt.prompt}
              onAnswer={model.snapshot.prompt.answer}
            />
          ),
      )}
    </div>
  );
}
