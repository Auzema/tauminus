// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useEffectEvent, useRef, useState } from "react";
import type { HostLinkClient } from "@/ipc/host-links.ts";
import type { InspectorClient } from "@/ipc/inspector.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import { belowRoots } from "./git-root.ts";
import type { ProjectTree } from "./inspector-store.ts";

/** The last root found per client and project, for the connection context it was found in. */
const found = new WeakMap<InspectorClient, Map<string, { key: string; root: string }>>();

/**
 * Shell folders resolved per client, by project, host, context and folder.
 * `failed` marks an answer whose last lookup failed: it is asked again, and
 * a folder with one is not settled until the host answers.
 */
const resolved = new WeakMap<InspectorClient, Map<string, { folder: string; failed: boolean }>>();

function remembered(client: InspectorClient, project: string, key: string): string | undefined {
  const entry = found.get(client)?.get(project);
  return entry?.key === key ? entry.root : undefined;
}

/**
 * The roots a shell folder inside `project` can start with: the stored root
 * and, when it differs, the root with its links resolved. A project added
 * through a link (`~/work` to `/data/work`) has a shell that reports the
 * physical path. `roots` is `undefined` while the host is first asked, once
 * per project and connection context. A failed lookup (the host is not
 * connected yet) gives the stored root alone and is not remembered:
 * `askAgain` asks once more, as when the host comes back. An answer that
 * arrives after the project or context changed is dropped.
 */
export function useProjectRoots(
  client: InspectorClient,
  project: ProjectView | undefined,
  context: string | undefined,
): { roots: readonly string[] | undefined; askAgain: () => void } {
  const lookup = client.projectRoot;
  const id = project?.id;
  const stored = project?.path;
  const key =
    id !== undefined && context !== undefined
      ? JSON.stringify([id, project?.host, stored, context])
      : undefined;
  const cached = id !== undefined && key !== undefined ? remembered(client, id, key) : undefined;
  const [answer, setAnswer] = useState<{ key: string; root: string }>();
  // The key on screen, so a late answer for another project is dropped.
  const shown = useRef(key);
  useEffect(() => {
    shown.current = key;
  }, [key]);
  // Asks the host unless it already answered for `key`; `current` says
  // whether the answer still belongs on screen.
  const ask = useCallback(
    (current: () => boolean) => {
      if (!lookup || id === undefined || stored === undefined || key === undefined) return;
      if (remembered(client, id, key) !== undefined) return;
      lookup(id).then(
        (root) => {
          let roots = found.get(client);
          if (!roots) found.set(client, (roots = new Map()));
          roots.set(id, { key, root });
          if (current()) setAnswer({ key, root });
        },
        () => {
          if (current()) setAnswer({ key, root: stored });
        },
      );
    },
    [client, lookup, id, stored, key],
  );
  useEffect(() => {
    let current = true;
    ask(() => current);
    return () => {
      current = false;
    };
  }, [ask]);
  const askAgain = useCallback(() => ask(() => shown.current === key), [ask, key]);
  if (stored === undefined) return { roots: undefined, askAgain };
  if (!lookup) return { roots: [stored], askAgain };
  const root = cached ?? (answer && answer.key === key ? answer.root : undefined);
  if (root === undefined) return { roots: undefined, askAgain };
  return { roots: root === stored ? [stored] : [stored, root], askAgain };
}

/**
 * Calls `back` when the project's host comes back: its link turns
 * connected, or a shown tree's listings stop failing for want of a
 * connection (Reconnect in the project's tree or in a folder outside it).
 * A lookup that failed while the host was down is worth asking again then.
 */
export function useHostBack(
  links: HostLinkClient | undefined,
  host: string | null | undefined,
  trees: { project: ProjectTree | undefined; folder: ProjectTree | undefined },
  back: () => void,
): void {
  // `back` changes with each folder asked about. Subscribing again for it
  // would report a connected host as back, and ask for the folder twice.
  const onBack = useEffectEvent(back);
  useEffect(() => {
    if (!links || !host) return undefined;
    let up = false;
    return links.subscribe(
      host,
      (status) => {
        const now = status.kind === "status" && status.connection.kind === "connected";
        if (now && !up) onBack();
        up = now;
      },
      () => {},
    );
  }, [links, host]);
  useTreeBack(trees.project, back);
  useTreeBack(trees.folder, back);
}

/** Calls `back` when `tree`'s listings stop failing for want of a connection. */
function useTreeBack(tree: ProjectTree | undefined, back: () => void): void {
  const onBack = useEffectEvent(back);
  useEffect(() => {
    if (!tree) return undefined;
    const offline = () => [...tree.getSnapshot().folders.values()].some((f) => f.offline);
    let down = offline();
    const unsubscribe = tree.subscribe(() => {
      const now = offline();
      if (down && !now) onBack();
      down = now;
    });
    return () => {
      unsubscribe();
    };
  }, [tree]);
}

/**
 * The shell's `folder` as the Inspector should place it. A folder inside
 * `roots` as text is itself. One that is not is asked of the host each
 * time the shell moves to it, with its links resolved and in the disk's
 * letter case: the project's own folder spelled another way (a second
 * link, `~/Work` for `~/work` on a case-insensitive disk) comes back inside
 * the resolved root and is placed there, keeping the writable tree. A folder
 * really outside, or one the host refuses or cannot resolve, stays as the
 * shell spelled it; a failure is not remembered, and `askAgain` asks once
 * more for a folder without an answer, as when the host comes back. While
 * the host is asked, the last folder placed for the same project, host and
 * connection context holds, so the tree does not jump; `settled` is false
 * until the answer is in. An answer from an earlier cd never settles the
 * folder, since its link may have moved: a lookup that fails for a folder
 * answered before keeps the last placed folder until the host answers.
 */
export function useFollowedFolder(
  client: InspectorClient,
  project: ProjectView | undefined,
  context: string | undefined,
  roots: readonly string[] | undefined,
  folder: string | undefined,
): { folder: string | undefined; settled: boolean; askAgain: () => void } {
  const resolve = client.resolveFolder;
  const id = project?.id;
  const host = project?.host ?? null;
  const scope = JSON.stringify([id, host, project?.path, context]);
  // Inside as text, or nothing to ask with: the folder is itself.
  const plain =
    folder === undefined ||
    !resolve ||
    (roots !== undefined && belowRoots(folder, roots) !== undefined);
  const key =
    !plain && roots !== undefined && id !== undefined && context !== undefined
      ? JSON.stringify([id, host, context, folder])
      : undefined;
  // Only an answer to this cd counts: one left from an earlier cd into the
  // same folder is dropped as the shell moves.
  const [answer, setAnswer] = useState<{ key: string; folder: string }>();
  if (answer !== undefined && answer.key !== key) setAnswer(undefined);
  // The key on screen, so a late answer for another folder is dropped.
  const shown = useRef(key);
  useEffect(() => {
    shown.current = key;
  }, [key]);
  // Asks the host unless it already answered for `key`; `current` says
  // whether the answer still belongs on screen.
  const ask = useCallback(
    (current: () => boolean, fresh: boolean) => {
      if (!resolve || key === undefined || id === undefined || folder === undefined) return;
      if (context === undefined) return;
      if (!fresh && resolved.get(client)?.get(key)?.failed === false) return;
      resolve(id, { host, root: folder, context }).then(
        (real) => {
          let folders = resolved.get(client);
          if (!folders) resolved.set(client, (folders = new Map()));
          folders.set(key, { folder: real, failed: false });
          if (current()) setAnswer({ key, folder: real });
        },
        () => {
          // `askAgain` asks once more when the host is back. A folder never
          // answered stays as the shell spelled it. One answered before may
          // lead elsewhere now, so it is not settled on that answer or on
          // its spelling: the last placed folder holds.
          const earlier = resolved.get(client)?.get(key);
          if (earlier) earlier.failed = true;
          else if (current()) setAnswer({ key, folder });
        },
      );
    },
    [client, resolve, id, host, context, folder, key],
  );
  // Each cd asks again: a link may have been moved since the last answer.
  useEffect(() => {
    let current = true;
    ask(() => current, true);
    return () => {
      current = false;
    };
  }, [ask]);
  const askAgain = useCallback(() => ask(() => shown.current === key, false), [ask, key]);
  const real = key !== undefined && answer?.key === key ? answer.folder : undefined;
  // Settled once the roots are known and, for a folder asked about, the
  // host answered; until then the last settled folder of this scope holds.
  const settled = plain ? roots !== undefined || folder === undefined : real !== undefined;
  const decided =
    plain || real === undefined || !roots || belowRoots(real, roots) === undefined ? folder : real;
  const [last, setLast] = useState<{ scope: string; folder: string | undefined }>();
  if (settled && (last?.scope !== scope || last.folder !== decided))
    setLast({ scope, folder: decided });
  if (settled) return { folder: decided, settled, askAgain };
  return { folder: last?.scope === scope ? last.folder : undefined, settled, askAgain };
}
