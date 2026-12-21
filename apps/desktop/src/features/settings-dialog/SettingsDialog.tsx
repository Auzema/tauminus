// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { settingsQueue } from "./settings-queue.ts";
import { LanguageContext, uiText } from "@/design/language.ts";
import { translatedCatalog } from "./catalog-language.ts";
import { useContext, useLayoutEffect } from "react";
import { ManagedServiceSettings } from "./ManagedServiceSettings.tsx";
import { AboutDiagnostics } from "./AboutDiagnostics.tsx";
import { AppearancePreview } from "./AppearancePreview.tsx";
import {
  HighlightSettings,
  type HighlightDraft,
  hasHighlightEdits,
} from "@/features/triggers/HighlightSettings.tsx";
import { HistoryStorage } from "./HistoryStorage.tsx";
import { SyncSettings } from "@/features/sync/SyncSettings.tsx";
import type { Workbench } from "@/app/workbench.ts";
import { HookEntries } from "./HookEntries.tsx";
import type { AgentsClient } from "@/ipc/agents.ts";
import { type KeyboardEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";

import { Button, Dialog, IconButton, Select, TextInput } from "@/design/index.ts";
import { FieldControl } from "@/design/Field.tsx";
import {
  Search,
  Undo,
  Close,
  Preferences,
  PaneLayout,
  TerminalMark,
  Server,
  AgentMark,
  Folder,
  BroadcastIcon,
  CommandKey,
  Locked,
  History,
  Refresh,
  Info,
  Monitor,
} from "@/design/icons.tsx";
import {
  type IdentityView,
  type InstallClient,
  type PreflightClient,
  type SettingValue,
  type SettingView,
  type SettingsClient,
  settingFromSpec,
  settingToSpec,
} from "@/ipc/index.ts";

import {
  applyAppearance,
  fontInstalled,
  osPrefersReducedMotion,
  readAppearance,
} from "./appearance.ts";
import { changedCount } from "@/features/keymap/editing.ts";
import type { HostDependenciesClient } from "@/ipc/index.ts";
import type { QuitImpact } from "@/features/lifecycle/quit-impact.ts";
import { HostDependenciesSection } from "@/features/updates/HostDependenciesSection.tsx";
import { AppUpdateSection } from "@/features/updates/AppUpdateSection.tsx";
import type { UpdatesStore } from "@/features/updates/updates-store.ts";
import { ConnectionActions } from "./ConnectionActions.tsx";
import { AgentInventory } from "./AgentInventory.tsx";
import { tmuxUnavailable, useAgentInventory } from "./use-agent-inventory.ts";
import { NextSshConnection } from "./NextSshConnection.tsx";
import { TerminalSettings, useTerminalFonts } from "./TerminalSettings.tsx";
import { EnvironmentPanel } from "./EnvironmentPanel.tsx";

import { SecurityCards } from "./SecurityCards.tsx";
import {
  secondary as secondaryRows,
  CATALOG,
  catalogForTray,
  type Entry,
  GROUPS,
  type GroupId,
} from "./catalog.ts";

import { readKeymap } from "./readers.ts";
import { groupLabel, searchEntries, SUGGESTIONS } from "./search.ts";
import { SettingRow } from "./SettingRow.tsx";
import { AgentRuntimeSetting } from "./AgentRuntimeSetting.tsx";
import { type ShortcutsSetup, ShortcutsPage } from "./ShortcutsPage.tsx";
import { isStale, runSettled } from "./write.ts";
import { TAG_COLOR_SETTING, TAG_SETTING } from "@/features/hosts/host-tag.ts";
import { isProd } from "@/features/hosts/hosts-store.ts";
import { TagEditor } from "./TagEditor.tsx";
import "./settings-dialog.css";

const HOST_GROUPS = new Set<GroupId>([
  "terminal",
  "connections",
  "agents",
  "notifications",
  "history",
  "updates",
]);
const GROUP_ICONS = {
  appearance: Preferences,
  workspace: PaneLayout,
  terminal: TerminalMark,
  connections: Server,
  agents: AgentMark,
  files: Folder,
  notifications: BroadcastIcon,
  shortcuts: CommandKey,
  security: Locked,
  history: History,
  updates: Refresh,
  about: Info,
} satisfies Record<GroupId, typeof Preferences>;

export interface HostChoice {
  id: string;
  name: string;
  /** Whether a shell check applies: SSH hosts only. */
  ssh?: boolean;
  online?: boolean;
  endpoint?: string;
  /** A production host: its tag defaults to `prod`. */
  prod?: boolean;
}

interface SettingsDialogProps {
  backToMore?: boolean | undefined;
  client: SettingsClient;
  /** The hosts the Scope picker offers. */
  hosts: readonly HostChoice[];
  identities?: readonly IdentityView[] | undefined;
  /** Where to open: a group, and a host for Host scope. */
  group?: GroupId | undefined;
  host?: string | undefined;
  onClose: () => void;
  /** Called with the scope's list after a change reached the store. */
  onChange?: (views: readonly SettingView[], host: string | undefined) => void;
  /** The settings the dialog shows. */
  catalog?: readonly Entry[];
  /** Whether a font family renders on this device. */
  fontAvailable?: (family: string) => boolean;
  /** The element that carries the theme class and the appearance attributes. */
  root?: HTMLElement;
  /** What the Keyboard shortcuts group needs; without it the group is empty. */
  shortcuts?: ShortcutsSetup | undefined;
  /** Reads and changes the per-host inventory; without it the Terminal group has no shell choice. */
  historyShell?: Workbench | undefined;
  preflight?: PreflightClient | undefined;
  agents?: (() => Promise<AgentsClient>) | undefined;
  /** Inventory and explicit checks for the selected host. */
  dependencies?: HostDependenciesClient | undefined;
  installs?: InstallClient | undefined;
  /** Open in Host tools, for the host in Host scope; without it the button says why it waits. */
  onOpenHostTools?: ((host: string) => void) | undefined;
  /** Tells the person what a saved choice did, as a toast. */
  notify?: ((text: string) => void) | undefined;
  /** Whether the OS provides a system tray. False on Linux without a tray host. */
  trayAvailable?: boolean;
  /** Two-step application updater shown in the Updates & dependencies group. */
  updates?: UpdatesStore | undefined;
  /** Live impact on this device and remote hosts when restarting into an update. */
  restartImpact?: QuitImpact | undefined;
  /** Starts refreshing live forwards and transfers while the restart impact list is visible. */
  onWatchRestartImpact?: (() => () => void) | undefined;
}

interface Pend {
  host: string | undefined;
  id: string;
  value: SettingValue;
}

/** The setting that holds the keyboard shortcuts. */
const KEYMAP = "input.keymap";
/** How often a keymap save reads, plans and writes again after another save landed first. */
const KEYMAP_ATTEMPTS = 3;

const pendKey = (host: string | undefined, id: string) => `${host ?? ""}\u0000${id}`;

/** The value of `id` in `list`, or `undefined`. */
function stored(list: readonly SettingView[], id: string): SettingValue | undefined {
  const view = list.find((v) => v.id === id);
  return view ? settingFromSpec(view.value) : undefined;
}

/** The list with the unconfirmed instant edits laid over it, so a late answer never undoes one. */
function lay(
  edits: ReadonlyMap<string, { value: SettingValue }>,
  list: SettingView[],
  host: string | undefined,
): SettingView[] {
  return list.map((v) => {
    const edit = edits.get(pendKey(host, v.id));
    return edit ? shown(v, edit.value, host) : v;
  });
}

/** Group reset also clears settings edited outside the catalog, such as display labels. */
function resetCount(list: readonly SettingView[], group: string, host: string | undefined): number {
  return list.filter(
    (v) =>
      v.group === group &&
      (host === undefined ? v.source !== "default" : v.host && v.source === "host"),
  ).length;
}

/** `view` showing `value` as an edit of its scope would leave it. */
function shown(view: SettingView, value: SettingValue, host: string | undefined): SettingView {
  const source: SettingView["source"] =
    host !== undefined ? view.source : view.device ? "device" : "app";
  return Object.assign({}, view, { value: settingToSpec(value), source });
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * The one Settings dialog (spec 22). A Scope picker (App, or one host), a
 * search over every setting, the twelve groups in a fixed order, and a footer
 * that collects the changes that need Apply. A setting that takes effect now
 * is written when it changes; every other one waits in the footer.
 */
export function SettingsDialog({
  backToMore,
  client,
  hosts,
  identities,
  group: initialGroup,
  host: initialHost,
  onClose,
  onChange,
  catalog: baseCatalog = CATALOG,
  fontAvailable = fontInstalled,
  root,
  shortcuts,
  historyShell,
  preflight,
  agents,
  installs,
  dependencies,
  onOpenHostTools,
  notify,
  trayAvailable = true,
  updates,
  restartImpact,
  onWatchRestartImpact,
}: SettingsDialogProps) {
  const [compact, setCompact] = useState(false);
  const [showGroup, setShowGroup] = useState(initialGroup !== undefined);
  const groupNav = useRef<HTMLElement>(null);
  const groupContent = useRef<HTMLDivElement>(null);
  const [requestedGroup, setGroup] = useState<GroupId>(initialGroup ?? "appearance");
  const [hostId, setHostId] = useState<string | undefined>(initialHost);
  const group =
    hostId !== undefined && !HOST_GROUPS.has(requestedGroup) ? "terminal" : requestedGroup;
  const [query, setQuery] = useState("");
  const [highlightDraft, setHighlightDraft] = useState<HighlightDraft>();
  const highlightDirty = hasHighlightEdits(highlightDraft);
  const [loaded, setLoaded] = useState<{ host: string | undefined; list: SettingView[] }>();
  const [failed, setFailed] = useState<{ host: string | undefined; why: string }>();
  const [pending, setPending] = useState<Record<string, Pend>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [status, setStatus] = useState("");
  const [askingFor, setAskingFor] = useState<string>();
  const [applying, setApplying] = useState(false);
  /** The dialog's one way out: asks about unsaved changes before it leaves for another surface. */
  const leave = useRef<((then: () => void) => void) | null>(null);
  // The list on screen is the one read for the scope on screen; a late answer for another scope is ignored.
  const views = loaded && loaded.host === hostId ? loaded.list : undefined;
  const inheritedLanguage = useContext(LanguageContext);
  const language = views ? readAppearance(views).language : inheritedLanguage;
  const t = (label: string) => uiText(language, label);
  const title = (g: GroupId) =>
    hostId !== undefined && g === "updates" ? "Dependencies" : t(groupLabel(g));
  const catalog = useMemo(() => {
    return catalogForTray(translatedCatalog(baseCatalog, language), trayAvailable);
  }, [baseCatalog, trayAvailable, language]);
  const loadError = failed && failed.host === hostId ? failed.why : undefined;
  const askKey = `${hostId ?? ""}\u0000${group}`;
  if (askingFor && askingFor !== askKey) setAskingFor(undefined);
  const asking = askingFor === askKey;
  const setAsking = (on: boolean) => setAskingFor(on ? askKey : undefined);
  const cancelResetOnEscape = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      setAsking(false);
    }
  };
  const cancelReset = useRef<HTMLButtonElement>(null);
  const resetButton = useRef<HTMLButtonElement>(null);
  const previousReset = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (asking) cancelReset.current?.focus();
    else if (previousReset.current === askKey) resetButton.current?.focus();
    previousReset.current = asking ? askKey : undefined;
  }, [asking, askKey]);

  // Opening Settings again while it is open moves to the group and host asked for.
  const [seen, setSeen] = useState({ group: initialGroup, host: initialHost });
  if (seen.group !== initialGroup || seen.host !== initialHost) {
    setSeen({ group: initialGroup, host: initialHost });
    if (initialGroup) {
      setShowGroup(true);
      setGroup(initialGroup);
      setQuery("");
    }
    setHostId(initialHost);
  }

  // A host that is not saved (any more) cannot be a scope: fall back to App and say so.
  const [gone, setGone] = useState<string>();
  if (hostId !== undefined && !hosts.some((h) => h.id === hostId)) {
    setGone(hostId);
    setHostId(undefined);
    setAsking(false);
  }
  const available = (p: Pend) => p.host === undefined || hosts.some((h) => h.id === p.host);
  if (Object.values(pending).some((p) => !available(p))) {
    setPending(Object.fromEntries(Object.entries(pending).filter(([, p]) => available(p))));
    setStatus("Drafts for a removed host were discarded.");
  }
  const currentHosts = useRef(hosts);
  useLayoutEffect(() => {
    currentHosts.current = hosts;
  }, [hosts]);
  const requireTarget = (id: string | undefined) => {
    if (id !== undefined && !currentHosts.current.some((h) => h.id === id))
      throw new Error("This host is no longer saved.");
  };

  // What handlers need to read without waiting for a render: the list on
  // screen, the instant edits not yet confirmed, the write queue and the
  // number of the newest read.
  const live = useRef<{ host: string | undefined; list: SettingView[] } | undefined>(undefined);
  const inflight = useRef(new Map<string, { value: SettingValue; host: string | undefined }>());
  const localQueue = useMemo(() => settingsQueue(), []);
  const enqueue = historyShell?.settings.enqueue ?? localQueue;
  const newest = useRef<object | undefined>(undefined);
  /** Per scope, how many answers from the store were taken in. A read that started before one is stale. */
  const revisions = useRef(new Map<string, number>());
  /** The drafts an Apply is writing right now, by key: the value each will leave in the store. */
  const saving = useRef(new Map<string, SettingValue>());
  const lastAppWrite = useRef<readonly SettingView[] | undefined>(undefined);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    const hub = historyShell?.settings;
    if (!hub) return undefined;
    return hub.subscribeApp(() => {
      // Our own accepted App list is already on screen. External changes (including sync)
      // need a fresh read, with the same stale-read and draft handling as a scope switch.
      if (hostId !== undefined || lastAppWrite.current !== hub.getViews()) {
        setAttempt((n) => n + 1);
      }
    });
  }, [historyShell, hostId]);

  const setList = (next: { host: string | undefined; list: SettingView[] }) => {
    live.current = next;
    setLoaded(next);
  };

  const withInflight = (list: SettingView[], forHost: string | undefined) =>
    lay(inflight.current, list, forHost);

  const showAppearance = useCallback(
    (list: readonly SettingView[]) =>
      applyAppearance(
        root ?? document.documentElement,
        readAppearance(list),
        osPrefersReducedMotion(),
      ),
    [root],
  );

  /** Takes a list the store answered with. A scope that is not on screen only reports it. */
  const accept = (list: SettingView[], forHost: string | undefined) => {
    const scopeKey = forHost ?? "";
    revisions.current.set(scopeKey, (revisions.current.get(scopeKey) ?? 0) + 1);
    if (live.current?.host === forHost) {
      const next = withInflight(list, forHost);
      setList({ host: forHost, list: next });
      if (forHost === undefined) showAppearance(next);
    }
    if (forHost === undefined) lastAppWrite.current = list;
    onChange?.(list, forHost);
  };

  /** One write or reset through the queue, settled when the store answers Busy, then taken in. */
  const send = (forHost: string | undefined, op: () => Promise<SettingView[]>) =>
    enqueue(async () => {
      requireTarget(forHost);
      const list = await runSettled(client, forHost, op);
      accept(list, forHost);
      return list;
    });

  // A read of a scope, again after Try again. Only the newest read counts, so
  // a late answer, a retry left behind or a read of the scope the person left
  // is dropped.
  useEffect(() => {
    const mine = { host: hostId, attempt };
    newest.current = mine;
    const show = (list: SettingView[]) => {
      setFailed(undefined);
      const next = lay(inflight.current, list, hostId);
      live.current = { host: hostId, list: next };
      setLoaded({ host: hostId, list: next });
    };
    const startedAt = revisions.current.get(hostId ?? "") ?? 0;
    client.list(hostId).then(
      (list) => {
        if (newest.current !== mine) return;
        if ((revisions.current.get(hostId ?? "") ?? 0) === startedAt) {
          show(list);
          return;
        }
        // A write was taken in since this read began, so the list may be older than the store.
        // Read again behind the writes still queued, which cannot overlap it.
        enqueue(() => client.list(hostId)).then(
          (fresh) => {
            if (newest.current === mine) show(fresh);
          },
          (error: unknown) => {
            if (newest.current === mine) setFailed({ host: hostId, why: message(error) });
          },
        );
      },
      (error: unknown) => {
        if (newest.current === mine) setFailed({ host: hostId, why: message(error) });
      },
    );
    return () => {
      newest.current = undefined;
    };
  }, [client, hostId, attempt, inflight, live, newest, revisions, enqueue]);

  const host = hostId === undefined ? undefined : hosts.find((h) => h.id === hostId);
  const hostScope = host && hostId !== undefined ? { id: hostId, name: host.name } : undefined;
  const byId = useMemo(() => new Map((views ?? []).map((v) => [v.id, v])), [views]);

  /** Whether the entry can take a value in this scope. */
  const scopable = (entry: Entry): boolean => {
    if (hostId === undefined) return true;
    return HOST_GROUPS.has(entry.group) && byId.get(entry.id)?.host === true;
  };

  const fail = (key: string, error: unknown) =>
    setErrors((e) => ({ ...e, [key]: `Not saved. ${message(error)}` }));
  const clearError = (key: string) =>
    setErrors((e) => {
      const { [key]: _gone, ...rest } = e;
      return rest;
    });
  const dropPending = (key: string) =>
    setPending((p) => {
      const { [key]: _gone, ...rest } = p;
      return rest;
    });

  const write = (id: string, value: SettingValue, forHost: string | undefined) =>
    forHost === undefined ? client.set(id, value) : client.override(forHost, id, value);

  const change = (entry: Entry, value: SettingValue) => {
    const view = byId.get(entry.id);
    if (!view) return;
    const key = pendKey(hostId, entry.id);
    clearError(key);
    setStatus("");
    if (view.apply !== "now") {
      // Compared with what the store will hold: while an Apply writes a value, going back
      // to the old one is a new change, not a return to nothing.
      const baseline = saving.current.has(key)
        ? saving.current.get(key)
        : settingFromSpec(view.value);
      if (value === baseline) dropPending(key);
      else setPending((p) => ({ ...p, [key]: { host: hostId, id: entry.id, value } }));
      return;
    }
    // Instant: preview at once. The write waits its turn; when it fails only
    // this setting goes back, never the others changed meanwhile.
    const forHost = hostId;
    const edit = { value, host: forHost };
    inflight.current.set(key, edit);
    const cur = live.current;
    if (cur && cur.host === forHost) {
      const next = withInflight(cur.list, forHost);
      setList({ host: forHost, list: next });
      if (forHost === undefined) showAppearance(next);
    }
    const settle = () => {
      if (inflight.current.get(key) === edit) inflight.current.delete(key);
    };
    send(forHost, () => write(entry.id, value, forHost)).then(
      (list) => {
        settle();
        if (
          stored(list, entry.id) === value &&
          (forHost === undefined || list.find((v) => v.id === entry.id)?.source === "host")
        )
          return;
        // Busy, and the store did not take it in the end.
        const back = withInflight(list, forHost);
        if (live.current?.host === forHost) setList({ host: forHost, list: back });
        if (forHost === undefined) showAppearance(back);
        fail(key, new Error("the store was busy and did not take the change"));
      },
      (error: unknown) => {
        settle();
        fail(key, error);
        // Ask what the store holds for this scope; fall back to the value before the edit.
        enqueue(() => client.list(forHost)).then(
          (list) => accept(list, forHost),
          () => {
            const here = live.current;
            if (!here || here.host !== forHost) return;
            const back = withInflight(
              here.list.map((v) => (v.id === view.id ? view : v)),
              forHost,
            );
            setList({ host: forHost, list: back });
            if (forHost === undefined) showAppearance(back);
          },
        );
      },
    );
  };

  const override = (entry: Entry, initial?: SettingValue) => {
    const view = byId.get(entry.id);
    if (!view || hostId === undefined) return;
    const key = pendKey(hostId, entry.id);
    clearError(key);
    const forHost = hostId;
    send(forHost, () =>
      client.override(forHost, entry.id, initial ?? settingFromSpec(view.value)),
    ).then(
      (list) => {
        if (list.find((v) => v.id === entry.id)?.source !== "host") {
          fail(key, new Error("the store was busy and did not take the change"));
        }
      },
      (error: unknown) => fail(key, error),
    );
  };

  const clearHostOverride = (entry: Entry) => {
    if (hostId === undefined) return;
    const key = pendKey(hostId, entry.id);
    clearError(key);
    const draft = pending[key];
    const forHost = hostId;
    send(forHost, () => client.clearOverride(forHost, entry.id)).then(
      (list) => {
        if (list.find((v) => v.id === entry.id)?.source !== "host") {
          if (draft)
            setPending((now) => {
              if (now[key] !== draft) return now;
              const next = { ...now };
              delete next[key];
              return next;
            });
        } else {
          fail(key, new Error("the store was busy and did not take the change"));
        }
      },
      (error: unknown) => fail(key, error),
    );
  };

  /** The host's own value of `id`, or `undefined` when it holds none. */
  const ownValue = (id: string): string | undefined => {
    const view = byId.get(id);
    const value = view?.source === "host" ? settingFromSpec(view.value) : undefined;
    return typeof value === "string" ? value : undefined;
  };
  /** Writes the host's tag text and colour, in turn; a refusal shows under the Tag. */
  const saveTag = (forHost: string, text: string, color: string) => {
    const key = pendKey(forHost, TAG_SETTING);
    clearError(key);
    void send(forHost, () => client.override(forHost, TAG_SETTING, text))
      .then(() =>
        ownValue(TAG_COLOR_SETTING) === color
          ? undefined
          : send(forHost, () => client.override(forHost, TAG_COLOR_SETTING, color)),
      )
      .catch((error: unknown) => fail(key, error));
  };
  const resetTag = (forHost: string) => {
    const key = pendKey(forHost, TAG_SETTING);
    clearError(key);
    void send(forHost, () => client.clearOverride(forHost, TAG_SETTING))
      .then(() => send(forHost, () => client.clearOverride(forHost, TAG_COLOR_SETTING)))
      .catch((error: unknown) => fail(key, error));
  };
  const hostProd = (id: string): boolean => {
    if (host?.prod !== undefined) return host.prod;
    const saved = historyShell?.hosts.getSnapshot().view.hosts.find((h) => h.id === id);
    return saved !== undefined && isProd(saved);
  };

  const entriesOf = (g: GroupId) => catalog.filter((e) => e.group === g);
  const keymapText = views && hostId === undefined ? readKeymap(views) : undefined;
  /** Changed shortcuts count in App scope only: they have no host overrides. */
  const changedIn = (g: GroupId): number =>
    g === "shortcuts" ? shortcutsChanged() : resetCount(views ?? [], g, hostId);
  const shortcutsChanged = () =>
    shortcuts && views && hostId === undefined ? changedCount(keymapText, shortcuts.platform) : 0;

  const pendingList = Object.values(pending);
  const scopeName = (id: string | undefined) =>
    id === undefined ? "App" : (hosts.find((h) => h.id === id)?.name ?? "Removed host");
  const draftScopes = [...new Set(pendingList.map((p) => scopeName(p.host)))];
  const dirty = pendingList.length > 0;
  const needs = [
    ...new Set(
      pendingList.flatMap((p) => {
        const e = catalog.find((c) => c.id === p.id);
        const view = e && p.host === hostId ? byId.get(e.id) : undefined;
        if (!view) return [];
        if (view.apply === "restart") return ["Applies after restarting Tauminus"];
        if (view.apply === "reconnect") return ["Applies after reconnecting"];
        if (view.apply === "newSessions") return ["Applies in new sessions"];
        return [];
      }),
    ),
  ];

  const applyAll = async () => {
    setApplying(true);
    setStatus("");
    // The batch is the drafts as they are now. A draft staged while it runs is
    // not part of it and stays; so does one whose save failed.
    const batch = Object.entries(pending);
    for (const [key, p] of batch) saving.current.set(key, p.value);
    const notes = new Set<string>();
    const results = await Promise.all(
      batch.map(async ([key, p]) => {
        try {
          const list = await send(p.host, async () => {
            if (p.host !== undefined && p.id === "agents.defaultRuntime" && p.value === "tmux") {
              const reason = tmuxUnavailable(
                await agentInventory.preflight?.readRuntimeInventory(p.host),
              );
              if (reason) throw new Error(reason);
            }
            requireTarget(p.host);
            return write(p.id, p.value, p.host);
          });
          if (
            stored(list, p.id) !== p.value ||
            (p.host !== undefined && list.find((v) => v.id === p.id)?.source !== "host")
          ) {
            throw new Error("the store was busy and did not take the change");
          }
          clearError(key);
          const view = list.find((v) => v.id === p.id);
          if (view?.apply === "restart") notes.add("restart Tauminus");
          if (view?.apply === "reconnect") notes.add("reconnect");
          if (view?.apply === "newSessions") notes.add("open a new session");
          return { key, p, ok: true };
        } catch (error) {
          fail(key, error);
          return { key, p, ok: false };
        }
      }),
    );
    for (const [key] of batch) saving.current.delete(key);
    const saved = results.filter((r) => r.ok);
    setPending((now) => {
      const next = { ...now };
      for (const { key, p } of saved) {
        // Only the draft object the batch consumed: a newer one, even with the same value, stays.
        if (next[key] === p) delete next[key];
      }
      return next;
    });
    setApplying(false);
    const left = results.length - saved.length;
    const after = notes.size > 0 ? ` Takes effect after you ${[...notes].join(" and ")}.` : "";
    setStatus(
      left > 0
        ? `Applied ${saved.length} of ${results.length} settings. ${left} could not be saved. ${results
            .filter((r) => !r.ok)
            .map(
              ({ p }) =>
                scopeName(p.host) + " · " + (catalog.find((e) => e.id === p.id)?.label ?? p.id),
            )
            .join(", ")}`
        : `Applied ${saved.length} ${saved.length === 1 ? "setting" : "settings"}.${after}`,
    );
  };

  /**
   * Saves the keyboard shortcuts through the write queue. `next` gets the
   * text the store holds when the write runs, and the write is a
   * compare-and-set on that text, so a change saved meanwhile by any writer
   * is kept: when one lands between the read and the write, `next` runs again
   * on the new text, up to `KEYMAP_ATTEMPTS` times. Rejects when the store did
   * not take it, or when `next` throws on the new text.
   */
  const updateKeymap = async (next: (text: string | undefined) => string | undefined) => {
    let wrote: string | undefined;
    const save = async (left: number): Promise<SettingView[]> => {
      const now = await client.list();
      const read = now.find((v) => v.id === KEYMAP);
      if (!read) throw new Error("the store has no keyboard shortcuts setting");
      wrote = next(readKeymap(now));
      try {
        return await client.setIf(KEYMAP, settingFromSpec(read.value), wrote);
      } catch (error) {
        if (!isStale(error)) throw error;
        if (left <= 1) {
          throw new Error("The shortcuts kept changing while this was saved. Try again.", {
            cause: error,
          });
        }
        return save(left - 1);
      }
    };
    const list = await send(undefined, () => save(KEYMAP_ATTEMPTS));
    const view = list.find((v) => v.id === KEYMAP);
    const took = wrote === undefined ? view?.source === "default" : stored(list, KEYMAP) === wrote;
    if (!took) throw new Error("the store was busy and did not take the change");
  };

  const resetGroup = (g: GroupId) => {
    const forHost = hostId;
    setAsking(false);
    // The drafts this reset is meant to clear are the ones there when it was asked for.
    const meant = Object.entries(pending).filter(
      ([, v]) => v.host === forHost && catalog.some((e) => e.id === v.id && e.group === g),
    );
    send(forHost, () => client.resetGroup(g, forHost)).then(
      (list) => {
        if (resetCount(list, g, forHost) !== 0) {
          // The store answered Busy and did not take it: report what it holds, keep the drafts.
          setStatus(
            `Could not reset ${t(groupLabel(g))}. The store was busy and did not apply it.`,
          );
          return;
        }
        setPending((now) => {
          const next = { ...now };
          // Only the draft that existed at the click; one made or re-made since stays.
          for (const [key, v] of meant) if (next[key] === v) delete next[key];
          return next;
        });
        setStatus(
          forHost === undefined
            ? `${t(groupLabel(g))} reset to defaults. Host overrides kept.`
            : `${t(groupLabel(g))} on ${host?.name ?? "this host"} uses the App values again.`,
        );
      },
      (error: unknown) => setStatus(`Could not reset ${t(groupLabel(g))}. ${message(error)}`),
    );
  };

  const searching = query.trim() !== "";
  const fontView = useTerminalFonts(client, group === "terminal" || searching);
  const [defaults, setDefaults] = useState<SettingView[]>([]);
  useEffect(() => {
    if (hostId === undefined || !views?.some((v) => v.source === "host")) return undefined;
    let active = true;
    client.list().then(
      (list) => {
        if (active) setDefaults(list);
      },
      () => {
        if (active) setDefaults([]);
      },
    );
    return () => {
      active = false;
    };
  }, [client, hostId, views]);
  const matches = useMemo(() => searchEntries(catalog, query), [catalog, query]);
  const shownMatches = matches.filter(scopable);
  const hiddenMatches = matches.length - shownMatches.length;
  const showsAgentInventory = searching
    ? hostScope !== undefined &&
      host?.ssh !== false &&
      shownMatches.some((entry) => entry.id === "agents.defaultRuntime")
    : group === "agents" && host?.ssh !== false;
  const agentInventory = useAgentInventory(
    preflight,
    hostId ?? null,
    Boolean(!gone && views && showsAgentInventory),
  );

  const row = (entry: Entry) => {
    const key = pendKey(hostId, entry.id);
    const props = {
      entry,
      view: fontView(byId.get(entry.id)),
      offline: host?.online === false,
      appValue: stored(defaults, entry.id),
      host: hostScope,
      pending: pending[key]?.value,
      error: errors[key],
      fontAvailable,
      onChange: (v: SettingValue, direction?: -1 | 1) => {
        if (entry.id === "appearance.zoom" && historyShell && direction) {
          clearError(key);
          void historyShell.settings
            .zoomApplication(direction)
            .catch((error: unknown) => fail(key, error));
        } else change(entry, v);
      },
      onOverride: () => override(entry),
      onUseApp: () => clearHostOverride(entry),
    };
    if (entry.id === "agents.defaultRuntime") {
      return (
        <AgentRuntimeSetting
          key={key}
          {...props}
          ssh={host?.ssh}
          check={agentInventory}
          overridePlain={() => override(entry, "plain")}
        />
      );
    }
    return <SettingRow key={key} {...props} identities={identities} />;
  };

  const focusSetting = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (!views || searching || !focusSetting.current) return;
    const field = Array.from(
      groupContent.current?.querySelectorAll<HTMLElement>("[data-setting]") ?? [],
    ).find((el) => el.dataset["setting"] === focusSetting.current);
    const details = field?.closest("details");
    if (details) details.open = true;
    field?.querySelector("label")?.control?.focus();
    focusSetting.current = undefined;
  }, [views, searching]);
  const goto = (g: GroupId, setting?: string) => {
    focusSetting.current = setting;
    setAsking(false);
    if (groupContent.current) groupContent.current.scrollTop = 0;
    setGone(undefined);
    setShowGroup(true);
    if (compact && !setting) requestAnimationFrame(() => groupContent.current?.focus());
    setGroup(g);
    setQuery("");
  };

  const switchToApp = (
    <Button size="sm" onClick={() => setHostId(undefined)}>
      Switch to App
    </Button>
  );

  const page = () => {
    if (loadError) {
      return (
        <div className="tm-set-note" role="alert">
          <p>Could not read the settings. {loadError}</p>
          <Button
            size="sm"
            onClick={() => {
              setFailed(undefined);
              setAttempt((n) => n + 1);
            }}
          >
            Try again
          </Button>
        </div>
      );
    }
    if (!views) return <output className="tm-set-note">Loading settings</output>;
    if (!searching && group === "shortcuts" && shortcuts) {
      return (
        <ShortcutsPage
          platform={shortcuts.platform}
          labelOf={shortcuts.labelOf}
          text={keymapText}
          update={updateKeymap}
        />
      );
    }
    if (searching) {
      if (matches.length === 0) {
        return (
          <p className="tm-set-empty">
            No setting matches “{query.trim()}”. Try {SUGGESTIONS.map((s) => `“${s}”`).join(", ")}.
          </p>
        );
      }
      const groups = [...new Set(shownMatches.map((e) => e.group))];
      return (
        <div className="tm-set-results">
          {groups.map((g) => (
            <section key={g} aria-label={t(groupLabel(g))}>
              <h3 className="tm-set-gh">
                <button
                  type="button"
                  className="tm-set-link"
                  onClick={() => goto(g, shownMatches.find((e) => e.group === g)?.id)}
                >
                  {t(groupLabel(g))}
                </button>
              </h3>
              <div className="tm-set-rows">
                {shownMatches
                  .filter((e) => e.group === g)
                  .map((e) =>
                    !hostScope && e.id === "notify.mute" ? (
                      <p key={e.id} className="tm-set-note">
                        Select a host in Scope to mute its notifications.
                      </p>
                    ) : (
                      row(e)
                    ),
                  )}
              </div>
            </section>
          ))}
          {hiddenMatches > 0 ? (
            <div className="tm-set-note">
              <p>
                {hiddenMatches} {hiddenMatches === 1 ? "match is" : "matches are"} app-wide and
                hidden in Host scope.
              </p>
              {matches.some((e) => e.id === "terminal.font") ? (
                <Button
                  size="sm"
                  onClick={() => {
                    setHostId(undefined);
                    goto("terminal", "terminal.font");
                  }}
                >
                  App → Font
                </Button>
              ) : (
                switchToApp
              )}
            </div>
          ) : null}
        </div>
      );
    }
    const meta = GROUPS.find((g) => g.id === group);
    const all = entriesOf(group);
    const listed = all.filter((e) => scopable(e) && (hostScope || e.id !== "notify.mute"));
    const section = secondaryRows[group];
    const more = listed.filter((e) => section?.[1].includes(e.id));
    const primary = listed.filter((e) => !more.includes(e));
    const block = (heading: string, ids: string[]) => {
      const rows = ids.flatMap((id) => primary.filter((entry) => entry.id === id));
      if (!rows.length) return null;
      return (
        <>
          <h3 className="tm-set-gh">{t(heading)}</h3>
          <div className="tm-set-rows">{rows.map(row)}</div>
        </>
      );
    };
    const fold = section && more.length > 0 && (
      <details
        key={askKey}
        className="tm-set-fold"
        ref={(el) => {
          if (
            el &&
            (more.some((e) => pending[pendKey(hostId, e.id)] || errors[pendKey(hostId, e.id)]) ||
              (group === "history" && stored(views, "history.keepFullOutput") === true))
          )
            el.open = true;
        }}
      >
        <summary>{t(section[0])}</summary>
        <div className="tm-set-rows">{more.map(row)}</div>
      </details>
    );
    const showHighlights = group === "notifications" && Boolean(historyShell?.triggers);
    const n = changedIn(group);
    const what = hostScope
      ? `Remove ${n} ${hostScope.name} ${n === 1 ? "override" : "overrides"} in ${title(group)}`
      : `Reset ${n} App ${n === 1 ? "setting" : "settings"} in ${title(group)} to defaults`;
    return (
      <div className="tm-set-page">
        <div className="tm-set-head">
          <div>
            <h2>{title(group)}</h2>
            {hostScope && (
              <p>Unchanged settings follow App. Edits apply only to {hostScope.name}.</p>
            )}
          </div>
          {n > 0 ? (
            asking ? (
              <fieldset className="tm-set-confirm" aria-label={what}>
                <span className="tm-set-wide">{what}?</span>
                <span className="tm-set-small">Reset ({n})?</span>
                <Button
                  size="sm"
                  ref={cancelReset}
                  onKeyDown={cancelResetOnEscape}
                  onClick={() => setAsking(false)}
                >
                  {t("Cancel")}
                </Button>
                <Button
                  size="sm"
                  variant="danger"
                  onKeyDown={cancelResetOnEscape}
                  onClick={() => resetGroup(group)}
                >
                  {t("Reset")}
                </Button>
              </fieldset>
            ) : (
              <Button
                size="sm"
                variant="ghost"
                ref={resetButton}
                icon={<Undo />}
                onClick={() => setAsking(true)}
              >
                {t(hostId === undefined ? "Reset group" : "Reset overrides")}
              </Button>
            )
          ) : null}
        </div>
        {group === "about" && historyShell && <AboutDiagnostics shell={historyShell} />}
        {group === "updates" && !gone && !hostScope && updates ? (
          <AppUpdateSection
            store={updates}
            impact={restartImpact}
            onWatchImpact={onWatchRestartImpact}
            notify={notify}
          />
        ) : null}
        {group === "updates" && !gone && dependencies ? (
          <HostDependenciesSection
            key={hostId ?? ""}
            client={dependencies}
            installs={installs}
            hosts={hosts}
            scope={hostId}
          />
        ) : null}
        {all.length === 0 &&
        group !== "agents" &&
        !(group === "about" && historyShell) &&
        !showHighlights &&
        !(group === "terminal" && preflight) &&
        !(group === "updates" && (updates || dependencies)) ? (
          <p className="tm-set-note">
            {meta?.fills
              ? `${t(groupLabel(group))} settings arrive with milestone ${meta.fills}.`
              : "Nothing to set here yet."}
          </p>
        ) : group === "terminal" ? (
          <TerminalSettings
            reveal={(id) =>
              pending[pendKey(hostId, id)] !== undefined || Boolean(errors[pendKey(hostId, id)])
            }
            key={hostId ?? ""}
            entries={listed}
            views={views}
            row={row}
            host={Boolean(hostScope)}
          >
            {(secondary) =>
              agentInventory.preflight && !gone ? (
                hostScope && host?.ssh === false ? (
                  <p className="tm-set-note">
                    Shell checks cover This computer and SSH hosts. {hostScope.name} is not an SSH
                    host.
                  </p>
                ) : (
                  <EnvironmentPanel
                    online={host?.online !== false}
                    secondary={secondary}
                    key={hostId ?? ""}
                    client={agentInventory.preflight}
                    installs={installs}
                    host={hostScope ? hostScope.id : null}
                    label={hostScope ? hostScope.name : "This computer"}
                    notify={notify}
                  />
                )
              ) : (
                secondary
              )
            }
          </TerminalSettings>
        ) : all.length === 0 || (hostScope && group === "history") ? null : listed.length === 0 ? (
          <div className="tm-set-note">
            <p>
              {showHighlights
                ? "Other Notifications settings are app-wide."
                : `${t(groupLabel(group))} settings are app-wide.`}{" "}
              Switch to App scope to change them.
            </p>
            {switchToApp}
          </div>
        ) : (
          <>
            {group === "appearance" ? (
              <>
                {block("General", ["appearance.theme", "appearance.language"])}
                {block("Size and fonts", [
                  "appearance.zoom",
                  "appearance.uiFont",
                  "appearance.uiSize",
                ])}
                <AppearancePreview />
                {block("Layout and motion", [
                  "appearance.density",
                  "appearance.avatars",
                  "appearance.motion",
                ])}
              </>
            ) : group === "workspace" ? (
              <>
                {block("Startup", ["workspace.onLaunch"])}
                {block("Sidebar", ["workspace.railLabels", "workspace.agentsRegion"])}
                {block("Window", ["workspace.closeButton", "workspace.minimizeButton"])}
              </>
            ) : group === "files" ? (
              <>
                {block("File behavior", ["files.open", "files.preview", "files.hidden"])}
                {block("Editor", ["files.autoSave", "files.wrap", "files.tabSize"])}
                {block("Transfers", ["files.destination", "files.concurrent", "files.historyKeep"])}
              </>
            ) : group === "notifications" ? (
              <>
                {block(hostScope ? "Delivery on this host" : "Delivery", [
                  "notify.os",
                  "notify.quiet",
                  "notify.mute",
                ])}
                {block("Agent activity", [
                  "notify.input",
                  "notify.failed",
                  "notify.interrupted",
                  "notify.completed",
                ])}
              </>
            ) : group === "agents" ? (
              block(
                "Session behavior",
                primary.map((e) => e.id),
              )
            ) : (
              <div className="tm-set-rows">{primary.map(row)}</div>
            )}
            {group !== "agents" && fold}
          </>
        )}
        {/* As the reference: the settings first, then the vault, keys and sync. */}
        {group === "security" && historyShell && (
          <SecurityCards
            vault={historyShell.vault}
            openVault={() => leave.current?.(() => historyShell.hostActions.openVault())}
            openKnownHosts={() =>
              leave.current?.(() => historyShell.hostActions.openVault("Known hosts"))
            }
          />
        )}
        {group === "security" && historyShell?.sync && (
          <SyncSettings
            store={historyShell.sync}
            shell={historyShell}
            onOpenVault={() => leave.current?.(() => historyShell.hostActions.openVault())}
            onReviewed={(ids) => historyShell.hostActions.syncReviewed(ids)}
          />
        )}
        {group === "agents" && !gone && (
          <>
            {host?.ssh !== false && (
              <HookEntries
                key={hostId ?? ""}
                agents={agents}
                host={hostId ?? null}
                label={hostScope?.name ?? "This computer"}
              />
            )}
            {preflight && host?.ssh !== false && (
              <AgentInventory
                label={hostScope?.name ?? "This computer"}
                local={hostId === undefined}
                key={`inventory-${hostId ?? ""}`}
                check={agentInventory}
                agents={agents}
                online={host?.online !== false}
              />
            )}
          </>
        )}
        {group === "agents" && listed.length > 0 && fold}
        {group === "notifications" && historyShell?.triggers && (
          <details className="tm-set-fold" key={askKey} open={highlightDirty || undefined}>
            <summary>Highlights</summary>
            <HighlightSettings
              key={hostId ?? ""}
              store={historyShell.triggers}
              hosts={historyShell.hosts}
              hostId={hostId}
              draft={highlightDraft}
              setDraft={setHighlightDraft}
              leaveEditor={(then) => {
                if (highlightDirty) leave.current?.(then);
                else then();
              }}
            />
          </details>
        )}
        {/* After the settings, as the reference orders them: location, export, deletion. */}
        {group === "history" && !gone && historyShell && (
          <HistoryStorage key={hostId ?? ""} shell={historyShell} hostId={hostId} />
        )}
        {group === "connections" && !hostScope && (
          <details className="tm-set-fold">
            <summary>Managed VMs</summary>
            <ManagedServiceSettings />
          </details>
        )}
        {group === "connections" ? (
          hostScope ? (
            <>
              {historyShell && host?.ssh !== false && (
                <NextSshConnection
                  views={views}
                  key={"ssh:" + hostScope.id}
                  shell={historyShell}
                  host={hostScope.id}
                />
              )}
              <h3 className="tm-set-gh">{t("Host identity")}</h3>
              <TagEditor
                key={hostScope.id}
                hostName={hostScope.name}
                prod={hostProd(hostScope.id)}
                own={{ text: ownValue(TAG_SETTING), color: ownValue(TAG_COLOR_SETTING) }}
                onSave={(text, color) => saveTag(hostScope.id, text, color)}
                onReset={() => resetTag(hostScope.id)}
              />
              {errors[pendKey(hostScope.id, TAG_SETTING)] && (
                <p className="tm-set-error" role="alert">
                  {errors[pendKey(hostScope.id, TAG_SETTING)]}
                </p>
              )}
              <h3 className="tm-set-gh">{t("Host actions")}</h3>
              <ConnectionActions
                host={hostScope.id}
                label={hostScope.name}
                preflight={agentInventory.preflight}
                checkReason={
                  host?.ssh === false
                    ? `${hostScope.name} is not an SSH host, so there is nothing to check.`
                    : undefined
                }
                onOpenHostTools={
                  onOpenHostTools ? (id) => leave.current?.(() => onOpenHostTools(id)) : undefined
                }
              />
            </>
          ) : (
            <p className="tm-set-desc tm-set-block">
              Select a host in Scope to change its connection settings.
            </p>
          )
        ) : null}
      </div>
    );
  };

  const dialog = (
    <Dialog
      size="lg"
      bare={!compact}
      title={t("Settings")}
      backLabel={t(backToMore && !showGroup && !searching ? "Back to More" : "Back")}
      className="tm-settings"
      dirty={dirty || highlightDirty}
      leaveRef={leave}
      onClose={onClose}
      onCompactChange={setCompact}
      onBack={
        showGroup || searching
          ? () => {
              setShowGroup(false);
              setQuery("");
              requestAnimationFrame(() =>
                groupNav.current?.querySelector<HTMLElement>('[aria-current="page"]')?.focus(),
              );
            }
          : undefined
      }
      footer={
        dirty || status ? (
          <>
            <output className="tm-set-foot">
              {status ? <span className="tm-set-status">{status}</span> : null}
              {dirty ? (
                <span className="tm-set-pending">
                  {`${pendingList.length} ${pendingList.length === 1 ? "change" : "changes"} not applied${draftScopes.length > 1 || pendingList.some((p) => p.host !== hostId) ? " (" + draftScopes.join(", ") + ")" : ""}${needs.length > 0 ? `. ${needs.join(", ")}` : ""}`}
                </span>
              ) : null}
            </output>
            {dirty ? (
              <>
                <Button
                  disabled={applying}
                  onClick={() => {
                    // The messages belong to the drafts; they go with them.
                    setErrors((e) => {
                      const rest = { ...e };
                      for (const key of Object.keys(pending)) delete rest[key];
                      return rest;
                    });
                    setStatus("");
                    setPending({});
                  }}
                >
                  {t("Discard")}
                </Button>
                <Button variant="primary" busy={applying} onClick={() => void applyAll()}>
                  {t("Apply")}
                </Button>
              </>
            ) : null}
          </>
        ) : undefined
      }
    >
      <div className="tm-set" data-page={showGroup || searching}>
        <div className="tm-set-top tm-dialog-toolbar">
          {!compact && <h2>{t("Settings")}</h2>}
          <div
            className="tm-set-scope"
            data-tip={
              hostId === undefined
                ? t("App scope. Hosts inherit these values unless they override them.")
                : "Edit a value to change it for this host only."
            }
          >
            <span>{t("Scope")}</span>
            <Select
              aria-label={t("Settings scope")}
              value={hostId ?? ""}
              onChange={(v) => {
                setGone(undefined);
                setAsking(false);
                if (groupContent.current) groupContent.current.scrollTop = 0;
                if (v && !HOST_GROUPS.has(group))
                  requestAnimationFrame(() => groupContent.current?.focus());
                setHostId(v === "" ? undefined : v);
              }}
              options={[
                {
                  value: "",
                  label: t("App: This computer and synced devices"),
                  icon: <Monitor />,
                },
                ...hosts.map((h) => ({ value: h.id, label: `Host: ${h.name}`, icon: <Server /> })),
              ]}
            />
          </div>
          <FieldControl icon={<Search />}>
            <TextInput
              type="search"
              aria-label={t("Search all settings")}
              placeholder={t("Search settings") + "…"}
              data-autofocus
              value={query}
              onChange={(e) => setQuery(e.currentTarget.value)}
            />
          </FieldControl>
          {!compact && (
            <IconButton
              label={t("Close")}
              icon={<Close />}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => leave.current?.(onClose)}
            />
          )}
        </div>
        <nav ref={groupNav} className="tm-set-nav" aria-label={t("Settings groups")}>
          {GROUPS.filter((g) => !hostId || HOST_GROUPS.has(g.id)).map((g) => {
            const here = !searching && group === g.id;
            const Icon = GROUP_ICONS[g.id];
            return (
              <button
                key={g.id}
                type="button"
                aria-current={here ? "page" : undefined}
                data-on={here || undefined}
                onClick={() => goto(g.id)}
              >
                <Icon />
                <span className="tm-set-trunc">{title(g.id)}</span>
              </button>
            );
          })}
        </nav>
        <div ref={groupContent} tabIndex={-1} className="tm-set-main">
          {searching && views ? (
            <output className="tm-sr">
              {shownMatches.length}{" "}
              {shownMatches.length === 1 ? "setting matches" : "settings match"}
            </output>
          ) : null}
          {gone ? (
            <output className="tm-set-note">
              The host you asked for is no longer saved. Showing App settings.
            </output>
          ) : null}
          {page()}
        </div>
      </div>
    </Dialog>
  );
  return <LanguageContext value={language}>{dialog}</LanguageContext>;
}
