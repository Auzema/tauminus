// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  commands,
  type BaselineView,
  type BranchSnapshot,
  type InspectorAction,
  type ListeningService,
  type InspectorReadScope,
  type SearchPageView,
  type SearchVersion,
  type InspectorSaveView,
} from "./bindings.ts";
export type {
  ListeningService,
  BaselineView,
  BranchSnapshot,
  InspectorReadScope,
  InspectorSaveView,
} from "./bindings.ts";
export type RangeVersion = Omit<SearchVersion, "encoding">;
import {
  createByteCollector,
  writeInspectorFile,
  type FsReadResult,
  type FsRangeResult,
  type FsListingView,
  type LineEndingSpec,
} from "./project-files.ts";
import { SessionCommandError } from "./sessions.ts";

export interface Change {
  readonly path: string;
  readonly status: string;
}
/**
 * What a save expects at its path (ADR 0041): a file that still matches a
 * baseline, or nothing, for Recreate.
 */
export type InspectorExpected =
  | ({ readonly kind: "baseline" } & BaselineView)
  | { readonly kind: "missing" };

/** How a save encodes text, as the file was read, and what the backend checks first. */
interface InspectorWriteOptions {
  readonly encoding: string | null;
  readonly bom: boolean;
  readonly lineEnding: LineEndingSpec | null;
  /** An automatic save, which the host's policy may refuse. */
  readonly auto: boolean;
  /** What the file must still be. Null for Save as, which never replaces a file. */
  readonly expected: InspectorExpected | null;
}

export interface InspectorClient {
  scanPorts?(project: string): Promise<ListeningService[]>;
  mutate(
    this: void,
    project: string,
    scope: InspectorReadScope,
    action: InspectorAction,
  ): Promise<number>;
  context(this: void, project: string): Promise<string>;
  list(this: void, project: string, path: string): Promise<FsListingView>;
  read(this: void, project: string, path: string, scope: InspectorReadScope): Promise<FsReadResult>;
  readRange(
    this: void,
    project: string,
    path: string,
    offset: number,
    length: number,
    scope: InspectorReadScope,
  ): Promise<FsRangeResult>;
  preparePager?(project: string, scope: InspectorReadScope): Promise<string | null>;
  download?(project: string, path: string, scope: InspectorReadScope): Promise<number | null>;
  searchRange?(
    project: string,
    path: string,
    offset: number,
    query: string,
    scope: InspectorReadScope,
    encoding: string,
    version: RangeVersion,
  ): Promise<SearchPageView>;
  /**
   * Saves text in the scope the file was read in; refused once that scope
   * changed. A file that differs from `expected`, or is gone, is an answer.
   */
  write(
    this: void,
    project: string,
    scope: InspectorReadScope,
    path: string,
    text: string,
    options: InspectorWriteOptions,
  ): Promise<InspectorSaveView>;
  status(
    this: void,
    project: string,
  ): Promise<{
    readonly changes: readonly Change[];
    readonly branch: string | null;
    readonly skipped: number;
  }>;
  diff(this: void, project: string, path: string, staged: boolean): Promise<Uint8Array>;
  branches(this: void, project: string, root: string, context: string): Promise<BranchSnapshot>;
  saveBranches(
    this: void,
    project: string,
    paths: readonly string[],
    root: string,
    context: string,
  ): Promise<void>;
  linkTarget(
    this: void,
    project: string,
    path: string,
  ): Promise<{ readonly path: string; readonly directory: boolean }>;
  reveal(this: void, project: string, path: string): Promise<void>;
  /**
   * The project's root with its links resolved, as a shell in it reports
   * it; rejected while the host cannot resolve it (not connected yet).
   */
  projectRoot?(this: void, project: string): Promise<string>;
  /**
   * `scope.root`, a shell folder the project's roots do not contain as
   * text, with its links resolved and in the disk's letter case, so the
   * project's own folder spelled another way is told apart from a folder
   * really outside. Refused as `folder` refuses it.
   */
  resolveFolder?(this: void, project: string, scope: InspectorReadScope): Promise<string>;
  /**
   * The same project's connection aimed at `scope.root`, a folder outside
   * the project on its host, read-only; refused once the host or connection
   * context in `scope` changed. Absent where a client cannot browse one.
   */
  folder?(this: void, scope: InspectorReadScope): InspectorClient;
}

/** What a folder outside the project refuses: it is shown, never changed. */
export const FOLDER_READ_ONLY = "This folder is outside the project, so it is read-only here.";

const refuse = () => Promise.reject(new Error(FOLDER_READ_ONLY));

/**
 * A read-only client for a folder outside the project. Lists, reads and
 * links (confined to the folder) go to `browse`; everything that writes,
 * runs Git or uses project paths is refused, and the open folders are not
 * saved.
 */
export function readOnlyFolder(
  base: Pick<InspectorClient, "context">,
  browse: Pick<InspectorClient, "list" | "read" | "readRange" | "linkTarget">,
): InspectorClient {
  return {
    context: base.context,
    list: browse.list,
    read: browse.read,
    readRange: browse.readRange,
    mutate: refuse,
    write: refuse,
    status: () => Promise.reject(new Error("Git is shown for projects only.")),
    diff: refuse,
    linkTarget: browse.linkTarget,
    reveal: refuse,
    // Each folder tree gets its own client and reads its open folders once,
    // at its start, so there is nothing to keep.
    branches: async () => ({
      paths: [],
      maxCount: 512,
      maxPathBytes: 4096,
      maxPathsBytes: 512 * 4096,
    }),
    saveBranches: async () => {},
  };
}

async function unwrap<T>(
  call: Promise<
    | { status: "ok"; data: T }
    | { status: "error"; error: ConstructorParameters<typeof SessionCommandError>[0] }
  >,
): Promise<T> {
  const out = await call;
  if (out.status === "error") throw new SessionCommandError(out.error);
  return out.data;
}

// Native whole-file reads may return previews up to 100 MiB. Range reads and Git
// diffs use the smaller limits from project_files.rs and project_git.rs.
const WHOLE_FILE_BYTES = 100 * 1024 * 1024;
const RANGE_BYTES = 1024 * 1024;
const DIFF_BYTES = 2 * 1024 * 1024;

export const tauriInspector: InspectorClient = {
  scanPorts: (project) => unwrap(commands.inspectorScanPorts(project)),
  preparePager: (project, scope) => unwrap(commands.inspectorPreparePager(project, scope)),
  mutate: (project, scope, action) => unwrap(commands.inspectorMutate(project, scope, action)),
  context: (project) => unwrap(commands.inspectorContext(project)),
  list: (project, path) => unwrap(commands.fsList(project, path, true)),
  read: async (project, path, scope) => {
    const collector = createByteCollector(WHOLE_FILE_BYTES);
    try {
      const meta = await unwrap(commands.inspectorRead(project, scope, path, collector.channel));
      return meta.kind === "text" || meta.kind === "image" || meta.kind === "pdf"
        ? { ...meta, bytes: await collector.collect(meta.byteLength) }
        : meta;
    } finally {
      collector.dispose();
    }
  },
  readRange: async (project, path, offset, length, scope) => {
    const collector = createByteCollector(Math.min(RANGE_BYTES, length));
    try {
      const meta = await unwrap(
        commands.inspectorReadRange(project, scope, path, { offset, length }, collector.channel),
      );
      return { ...meta, bytes: await collector.collect(meta.length) };
    } finally {
      collector.dispose();
    }
  },
  download: (project, path, scope) => unwrap(commands.inspectorDownload(project, scope, path)),
  searchRange: (project, path, offset, query, scope, encoding, version) =>
    unwrap(
      commands.inspectorSearchRange(project, scope, path, offset, query, { ...version, encoding }),
    ),
  write: (project, scope, path, text, options) =>
    writeInspectorFile({ projectId: project, scope, path, ...options }, text),
  status: (project) => unwrap(commands.inspectorGitStatus(project)),
  diff: async (project, path, staged) => {
    const collector = createByteCollector(DIFF_BYTES);
    try {
      const length = await unwrap(
        commands.inspectorGitDiff(project, path, staged, collector.channel),
      );
      return await collector.collect(length);
    } finally {
      collector.dispose();
    }
  },
  branches: (project, root, context) =>
    unwrap(commands.inspectorBranchesGet(project, root, context)),
  saveBranches: async (project, paths, root, context) => {
    await unwrap(commands.inspectorBranchesSet(project, [...paths], root, context));
  },
  linkTarget: (project, path) => unwrap(commands.inspectorLinkTarget(project, path)),
  reveal: async (project, path) => {
    await unwrap(commands.inspectorReveal(project, path));
  },
  projectRoot: (project) => unwrap(commands.inspectorProjectRoot(project)),
  resolveFolder: (project, scope) => unwrap(commands.inspectorFolderResolve(project, scope)),
  folder: (scope) =>
    readOnlyFolder(tauriInspector, {
      list: (project, path) => unwrap(commands.inspectorFolderList(project, scope, path)),
      linkTarget: (project, path) =>
        unwrap(commands.inspectorFolderLinkTarget(project, scope, path)),
      read: async (project, path) => {
        const collector = createByteCollector(WHOLE_FILE_BYTES);
        try {
          const meta = await unwrap(
            commands.inspectorFolderRead(project, scope, path, collector.channel),
          );
          return meta.kind === "text" || meta.kind === "image" || meta.kind === "pdf"
            ? { ...meta, bytes: await collector.collect(meta.byteLength) }
            : meta;
        } finally {
          collector.dispose();
        }
      },
      readRange: async (project, path, offset, length) => {
        const collector = createByteCollector(Math.min(RANGE_BYTES, length));
        try {
          const meta = await unwrap(
            commands.inspectorFolderReadRange(
              project,
              scope,
              path,
              { offset, length },
              collector.channel,
            ),
          );
          return { ...meta, bytes: await collector.collect(meta.length) };
        } finally {
          collector.dispose();
        }
      },
    }),
};
