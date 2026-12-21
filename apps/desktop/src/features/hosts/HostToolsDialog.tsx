// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useId, useRef, useState, useSyncExternalStore } from "react";

import type { Workbench } from "@/app/workbench.ts";
import type { SnippetTarget } from "@/app/window-state.ts";
import { SftpPage } from "@/features/files/SftpPage.tsx";
import { HistoryPanel } from "@/features/history/HistoryPanel.tsx";
import { SessionLogsPanel } from "@/features/recording/SessionLogsPanel.tsx";
import { SnippetsPage } from "@/features/snippets/SnippetsPage.tsx";
import { TunnelsPage } from "@/features/forwards/TunnelsPage.tsx";
import { AgentTokenCopy } from "@/features/vault/AgentTokenCopy.tsx";
import { KeysPage } from "@/features/vault/KeysPage.tsx";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";
import type {
  AnswerSpec,
  FullOutputSpec,
  HostLinkClient,
  HostView,
  LinkView,
  PromptKind,
} from "@/ipc/index.ts";
import { IconButton } from "@/design/Button.tsx";
import { Menu, useMenu, type MenuEntry } from "@/design/Menu.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { HostSelect } from "./HostSelect.tsx";
import { Select, type SelectOption } from "@/design/Select.tsx";
import {
  FolderOpen,
  Funnel,
  KeyMark,
  Layers,
  More,
  Pencil,
  Plus,
  Refresh,
  ScrollMark,
  Server,
  Star,
  TerminalMark,
  Trash,
  TunnelMark,
} from "@/design/icons.tsx";
import type { InventoryView, PreflightClient } from "@/ipc/preflight.ts";
import { factText } from "./probe-text.ts";

import { AddHostDialog } from "./AddHostDialog.tsx";
import { GuardHelperSection, loginWatch } from "./GuardHelper.tsx";
import { useEditorRun } from "./editor-run.ts";
import { GroupForm, HostForm } from "./HostEditForm.tsx";
import { inheritedConnection } from "./host-edit.ts";
import { useHostSessions } from "./use-host-sessions.ts";
import { InfoTip } from "@/features/settings-dialog/parts.tsx";

import { hostPort } from "./add-host.ts";
import { connectionState, hostAxes } from "./host-axes.ts";
import { connectionOf, knownText, observedAt, runtimeFix } from "./host-status.ts";
import { groupPaths } from "./host-edit.ts";
import { isProd } from "./hosts-store.ts";
import { rescanReason } from "./inventory-store.ts";

import "./host-tools.css";

const noSubscribe = () => () => {};

/** The runtime axis's fix of a saved SSH host's link, if its runtime has one. */
const runtimeFixOf = (link: LinkView | undefined) =>
  link?.kind === "status" ? runtimeFix(link.runtime) : undefined;

function HostEnvironment({
  client,
  host,
}: {
  client: PreflightClient | undefined;
  host: string | null;
}) {
  const [inventory, setInventory] = useState<InventoryView>();
  const [failure, setFailure] = useState<string>();
  useEffect(() => {
    let current = true;
    void client?.get(host).then(
      (view) => {
        if (current) setInventory(view);
      },
      (error: unknown) => {
        if (current) setFailure(error instanceof Error ? error.message : String(error));
      },
    );
    return () => {
      current = false;
    };
  }, [client, host]);
  // Only tells today's times from older ones; the dialog's mount time is enough.
  const [nowMs] = useState(Date.now);
  return (
    <dl>
      {(["runtimes", "shells"] as const).map((group) => (
        <div key={group}>
          <dt>{group === "shells" ? "Shells" : "Runtimes found"}</dt>
          <dd>
            {probeText(
              inventory?.probes.find((item) => item.group === group),
              failure,
              nowMs,
            )}
          </dd>
        </div>
      ))}
    </dl>
  );
}

/**
 * A probe's facts with the time they were read. A failed check keeps the facts
 * of the check before, so those say when they were seen and that the newest
 * check failed.
 */
function probeText(
  probe: InventoryView["probes"][number] | undefined,
  failure: string | undefined,
  nowMs: number,
): string {
  if (!probe) return failure ?? "Not checked";
  const facts = probe.data.map(factText).join(", ");
  const failed = probe.status === "failed";
  if (facts) {
    const seen =
      probe.observedMs === null ? "" : `, seen at ${observedAt(probe.observedMs, nowMs)}`;
    const note = failed ? `. Latest check failed: ${probe.reason ?? "no reason given"}` : "";
    return `${facts}${seen}${note}`;
  }
  if (failed) return probe.reason ?? "Check failed";
  if (probe.status === "found" || probe.status === "notFound")
    return probe.checkedMs === null
      ? "None found"
      : `None found, checked at ${observedAt(probe.checkedMs, nowMs)}`;
  return probe.reason ?? "Not checked";
}

function ReconnectHost({
  client,
  host,
  disabled,
  report,
}: {
  client: HostLinkClient | undefined;
  host: string;
  disabled: boolean;
  report: (message: string) => void;
}) {
  const attempt = useRef<AbortController | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  const [question, setQuestion] = useState<{
    prompt: PromptKind;
    answer: (value: AnswerSpec) => void;
  }>();
  useEffect(() => () => attempt.current?.abort(), []);
  const reconnect = async () => {
    if (!client || busy) return;
    attempt.current?.abort();
    setQuestion(undefined);
    const current = new AbortController();
    attempt.current = current;
    setBusy(true);
    try {
      await client.reconnect(
        host,
        (prompt, withdrawn) =>
          new Promise<AnswerSpec>((resolve) => {
            const signal = withdrawn
              ? AbortSignal.any([withdrawn, current.signal])
              : current.signal;
            if (signal.aborted) {
              resolve({ kind: "cancel" });
              return;
            }
            const cancel = () => answer({ kind: "cancel" });
            const answer = (value: AnswerSpec) => {
              signal.removeEventListener("abort", cancel);
              if (!current.signal.aborted) setQuestion(undefined);
              resolve(value);
            };
            signal.addEventListener("abort", cancel, { once: true });
            setQuestion({ prompt, answer });
          }),
      );
    } catch (failure) {
      if (!current.signal.aborted)
        report(failure instanceof Error ? failure.message : String(failure));
    } finally {
      // Reconnect acknowledges dispatch; authentication can ask later. Keep its
      // signal until this view leaves or the user starts a different attempt.
      if (!current.signal.aborted) setBusy(false);
    }
  };
  return (
    <>
      <button
        type="button"
        className="tm-btn"
        disabled={!client || disabled || busy}
        onClick={() => void reconnect()}
      >
        Reconnect
      </button>
      {question && <PromptDialog prompt={question.prompt} onAnswer={question.answer} />}
    </>
  );
}

const sections = ["Hosts", "Groups", "SFTP", "Keys & vaults", "Tunnels", "Terminal tools"] as const;
/** Each section's mark in the nav, as in the reference. */
const sectionIcon = {
  Hosts: Server,
  Groups: Layers,
  SFTP: FolderOpen,
  "Keys & vaults": KeyMark,
  Tunnels: TunnelMark,
  "Terminal tools": ScrollMark,
} as const;
type Section = (typeof sections)[number];
export function HostToolsDialog({
  backToMore,
  shell,
  initialHost,
  initialSection,
  initialQueueOpen = false,
  initialEdit = false,
  initialGroup,
  initialTerminalTab,
  initialVaultTab,
  initialSnippet,
  tunnelProject,
  onClose,
  onShowWorkspace,
}: {
  shell: Workbench;
  initialHost: string | null;
  initialSection?: Section | undefined;
  initialQueueOpen?: boolean | undefined;
  initialEdit?: boolean;
  initialTerminalTab?: "History" | "Session logs" | undefined;
  initialVaultTab?: "Identities" | "Known hosts" | undefined;
  initialSnippet?: { id: string; target: SnippetTarget } | undefined;
  tunnelProject?: string | undefined;
  /** Opens the group form: a group's id, or `null` for a new group. */
  initialGroup?: string | null | undefined;
  onClose: () => void;
  onShowWorkspace?: () => void;
  backToMore?: boolean;
}) {
  const { view, status, error, pendingDeletes } = useSyncExternalStore(
    shell.hosts.subscribe,
    shell.hosts.getSnapshot,
  );
  const { projects } = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const { hostLinks, lastLive } = useSyncExternalStore(shell.subscribe, shell.getState);
  const [target, setTarget] = useState(initialHost ?? "");
  const [allRecords, setAllRecords] = useState(false);
  const [paletteSnippet, setPaletteSnippet] = useState(initialSnippet);
  const selected = useRef(target);
  const [dirty, setDirty] = useState(false);
  const [tunnelEditing, setTunnelEditing] = useState(false);
  const [snippetEditing, setSnippetEditing] = useState(false);
  const [snippetSaving, setSnippetSaving] = useState(false);
  const [savingTunnel, setSavingTunnel] = useState(false);
  const leave = useRef<((then: () => void) => void) | null>(null);
  const [editing, setEditing] = useState<"add" | "edit" | "group" | undefined>(
    initialGroup !== undefined
      ? "group"
      : initialEdit && !pendingDeletes.has(target)
        ? "edit"
        : undefined,
  );
  // The group the group form edits; null makes a new one.
  const [groupId, setGroupId] = useState(initialGroup ?? null);
  const titleId = useId();
  const vault = useSyncExternalStore(shell.vault.subscribe, shell.vault.getSnapshot);
  const snippets = useSyncExternalStore(shell.snippets?.subscribe ?? noSubscribe, () =>
    shell.snippets?.getSnapshot(),
  );
  const triggers = useSyncExternalStore(shell.triggers?.subscribe ?? noSubscribe, () =>
    shell.triggers?.getSnapshot(),
  );
  const [onlyFavourites, setOnlyFavourites] = useState(false);
  // Only tells today's times from older ones; the dialog's mount time is enough.
  const [openedMs] = useState(Date.now);
  const [savingFavourite, setSavingFavourite] = useState<string>();
  const [compact, setCompact] = useState(false);
  const [sftpFooter, setSftpFooter] = useState<HTMLDivElement | null>(null);
  const [level, setLevel] = useState<"sections" | "page">(
    initialSection || initialHost || initialEdit || initialGroup !== undefined
      ? "page"
      : "sections",
  );
  // The host whose delete question this dialog opened: when it leaves the
  // list the picker comes back, as it did after a delete made here.
  const [asked, setAsked] = useState<string>();
  const deleting = pendingDeletes.has(target);
  const [tag, setTag] = useState("");
  const [terminalTab, setTerminalTab] = useState<"Snippets" | "History" | "Session logs">(
    initialTerminalTab ?? "Snippets",
  );
  const [inputTarget] = useState(() => {
    const pane = shell.workspace.activeTab?.focused;
    return { pane, session: pane ? shell.workspace.terminal(pane)?.sessionId : undefined };
  });
  const [historySession, setHistorySession] = useState<string | null>(null);
  useEffect(() => {
    const pane = inputTarget.pane;
    if (
      !pane ||
      terminalTab !== "History" ||
      shell.workspace.terminal(pane)?.sessionId !== inputTarget.session
    )
      return undefined;
    let current = true;
    void shell.terminalTools.historySession(pane).then((id) => {
      if (current) setHistorySession(id);
    });
    return () => {
      current = false;
    };
  }, [shell, inputTarget, terminalTab]);
  const hostMenu = useMenu();
  const [section, setSection] = useState<Section>(
    initialGroup !== undefined ? "Groups" : (initialSection ?? "Hosts"),
  );
  const context =
    section === "Groups" ? "All hosts" : section === "Keys & vaults" ? "This computer" : undefined;
  const [newTunnelProject, setNewTunnelProject] = useState(tunnelProject);
  const [message, setMessage] = useState("");
  const host = view.hosts.find((item) => item.id === target);
  const group = groupId === null ? undefined : view.groups.find((item) => item.id === groupId);
  if (editing === "group" && groupId !== null && !group) {
    // Deleted, here or on another device: back to the sections.
    setEditing(undefined);
    setDirty(false);
  }
  // The host form edits the target it opened on, and the target changes only
  // through changeTarget, which closes it. When that host leaves the list,
  // deleted, or gone in a list read after a failed delete, the form closes
  // and the picker works again. A list still loading holds no host yet.
  if (editing === "edit" && !host && status === "ready") {
    setEditing(undefined);
    setDirty(false);
  }
  const targetPending = target === savingFavourite || deleting;
  const identity = host?.settings.identity
    ? (vault.identities.find((item) => item.id === host.settings.identity)?.name ??
      "Saved identity")
    : inheritedConnection(view.groups, host?.group ?? "", vault.identities).identity;
  const missing = Boolean(target) && !host;
  const listed = shell.hosts
    .orderedHosts()
    .filter((item) => (!tag || item.tags.includes(tag)) && (!onlyFavourites || item.favourite));
  const tags = [...new Set(view.hosts.flatMap((item) => item.tags))].toSorted();
  const targetOptions: SelectOption[] = [
    { value: "", label: "This computer" },
    ...(missing
      ? [{ value: target, label: "Saved host unavailable", disabled: true, reason: "Removed" }]
      : []),
    ...(host && !listed.some((item) => item.id === target) ? [hostOption(host)] : []),
    ...listed.map(hostOption),
  ];
  const link = host ? hostLinks.get(host.id) : undefined;
  const hostDisabled = connectionOf(link)?.kind === "disabled";
  const hostInventory = useSyncExternalStore(shell.inventory?.subscribe ?? noSubscribe, () =>
    host ? shell.inventory?.state(host.id) : undefined,
  );
  const sessions = useHostSessions(shell, host);
  const scanning = hostInventory?.scanning ?? false;
  const scanReason =
    shell.inventory && host?.protocol === "ssh"
      ? rescanReason(link, scanning)
      : "Available for saved SSH hosts";
  const axes = missing
    ? undefined
    : hostAxes({
        protocol: host?.protocol ?? null,
        link,
        lastLive: host ? lastLive.get(host.id) : undefined,
        inventory: hostInventory,
        sessions,
        nowMs: openedMs,
      });
  const connection = axes?.connection ?? "Saved host unavailable";
  const nav = useRef<HTMLElement>(null);
  const page = useRef<HTMLElement>(null);
  const itemBack = useRef<(() => void) | null>(null);
  const editor = useEditorRun();
  const editGroup = (id: string | null) => {
    setGroupId(id);
    startEditing("group");
  };
  const startEditing = (kind: "add" | "edit" | "group") => {
    editor.next();
    setEditing(kind);
  };
  const finishEditing = () => {
    editor.next();
    setEditing(undefined);
    setDirty(false);
  };
  /** Closes the editor run `started` opened, if it is still on screen. */
  const finishRun = (started: number) => () => {
    if (editor.current(started)) finishEditing();
  };
  const changeTarget = (id: string) => {
    setAllRecords(false);
    if (id !== selected.current) setPaletteSnippet(undefined);
    selected.current = id;
    setTarget(id);
    finishEditing();
    setMessage("");
  };
  const openTerminal = async () => {
    const result = host ? shell.tabs.connectHost(host) : await shell.tabs.newLocalTerminal();
    if (result.ok) onClose();
    else setMessage(result.reason);
  };
  const browse = () => {
    setSection("SFTP");
    setLevel("page");
  };
  const toggleFavourite = async () => {
    if (!host || savingFavourite) return;
    setSavingFavourite(host.id);
    try {
      await shell.hosts.setFavourite(host.id, !host.favourite);
      if (selected.current === host.id && onlyFavourites && host.favourite) changeTarget("");
    } catch (failure) {
      if (selected.current === host.id)
        setMessage(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setSavingFavourite(undefined);
    }
  };

  const askDelete = (id: string) => {
    setAsked(id);
    shell.hostActions.askDeleteHost(id);
  };
  useEffect(() => {
    if (asked !== undefined && asked === selected.current && !host && status === "ready") {
      changeTarget("");
      setAsked(undefined);
    }
    // oxlint-disable-next-line react-hooks-js/exhaustive-deps, react/exhaustive-effect-dependencies -- `changeTarget` only sets state and a ref; it runs when the asked host leaves the list
  }, [asked, host, status]);

  const hostOptions: MenuEntry[] = [];
  if (host) {
    hostOptions.push(
      {
        label: "Edit host",
        icon: <Pencil />,
        ...(targetPending ? { reason: "Host is busy" } : { run: () => startEditing("edit") }),
      },
      {
        label: "Rescan sessions",
        icon: <Refresh />,
        ...(scanReason !== undefined
          ? { reason: scanReason }
          : { run: () => void shell.inventory?.scan(host.id, { label: host.label }) }),
      },
    );
  }
  hostOptions.push({
    label: "Add host",
    icon: <Plus />,
    ...(targetPending ? { reason: "Host is busy" } : { run: () => startEditing("add") }),
  });
  if (host) {
    hostOptions.push("sep", {
      label: "Delete host\u2026",
      icon: <Trash />,
      danger: true,
      ...(deleting ? { reason: "Deleting host" } : { run: () => askDelete(host.id) }),
    });
  }
  if (editing === "add") {
    return (
      <AddHostDialog
        shell={shell}
        identities={vault.identities}
        inHostTools
        onClose={finishEditing}
        onOpened={() => {
          onClose();
          onShowWorkspace?.();
        }}
        onSaved={(id) => {
          setTag("");
          setOnlyFavourites(false);
          changeTarget(id);
        }}
      />
    );
  }
  return (
    <Dialog
      size="lg"
      title={compact && level === "page" ? section : "Host tools"}
      label="Host tools"
      backLabel={backToMore && !editing && level !== "page" ? "Back to More" : "Back"}
      className="tm-host-tools"
      dirty={dirty && !savingTunnel && !snippetSaving}
      dismissBlocked={
        snippetSaving ? "Saving snippet…" : savingTunnel ? "Saving tunnel…" : undefined
      }
      leaveRef={leave}
      onClose={onClose}
      onCompactChange={setCompact}
      footer={
        compact && section === "SFTP" && level === "page" && shell.files ? (
          <div className="sftp-step-foot" ref={setSftpFooter} />
        ) : undefined
      }
      onBack={
        editing || level === "page"
          ? () => {
              if (editing) leave.current?.(finishEditing);
              else if (itemBack.current) itemBack.current();
              else
                leave.current?.(() => {
                  setLevel("sections");
                  requestAnimationFrame(() =>
                    nav.current?.querySelector<HTMLElement>('[aria-current="page"]')?.focus(),
                  );
                });
            }
          : undefined
      }
    >
      <div className="tm-host-tools-target">
        {context && <span className="tm-ht-context">{context}</span>}
        <div className="tm-host-tools-pick">
          <span id={`${titleId}-target`}>Target host</span>
          <HostSelect
            context="target"
            aria-labelledby={`${titleId}-target`}
            disabled={Boolean(editing) || tunnelEditing || snippetEditing}
            value={target}
            options={targetOptions}
            onChange={changeTarget}
          />
        </div>
        {host && !editing && (
          <button
            className="tm-host-tools-icon"
            type="button"
            aria-label="Favourite"
            data-tip={host.favourite ? "Remove from favourites" : "Add to favourites"}
            aria-pressed={host.favourite}
            disabled={Boolean(savingFavourite)}
            onClick={() => void toggleFavourite()}
          >
            <Star weight={host.favourite ? "fill" : "regular"} />
          </button>
        )}
        <HostFilter
          disabled={Boolean(editing) || tunnelEditing || snippetEditing || Boolean(savingFavourite)}
          tagLabelId={`${titleId}-tag`}
          tag={tag}
          tags={tags}
          onlyFavourites={onlyFavourites}
          onTag={(value) => {
            setTag(value);
            if (host && value && !host.tags.includes(value)) changeTarget("");
          }}
          onFavourites={(only) => {
            setOnlyFavourites(only);
            if (only && host && !host.favourite) changeTarget("");
          }}
        />
        <output
          className="tm-host-tools-state"
          data-state={stateTone(connection)}
          data-tip={
            (section === "Tunnels" && host
              ? host.protocol === "ssh"
                ? "Supervised SSH link: "
                : "Terminal connection: "
              : "") + connection
          }
        >
          <span className="tm-host-tools-dot" aria-hidden="true" />
          {host
            ? `${hostAddress(host)}, ${stateWord(connection)}`
            : missing
              ? "Saved host unavailable"
              : `Local, ${shell.localOs}`}
        </output>
        {host && isProd(host) && <span className="tm-host-tools-prod">Production</span>}
      </div>
      {editing === "group" && (groupId === null || group) ? (
        <GroupForm
          store={shell.hosts}
          group={group}
          identities={vault.identities}
          highlightSets={triggers?.loaded ? triggers.sets : undefined}
          titleId={titleId}
          onDone={finishRun(editor.run)}
          onDirtyChange={setDirty}
          onCancel={() => leave.current?.(finishEditing)}
          // A list read after a failed delete can drop the group and close
          // the form; the failure then shows on the page it returns to.
          onDeleteFailed={setMessage}
        />
      ) : editing === "edit" && host ? (
        <HostForm
          store={shell.hosts}
          host={host}
          identities={vault.identities}
          snippets={snippets?.loaded ? snippets.snippets : undefined}
          highlightSets={triggers?.loaded ? triggers.sets : undefined}
          titleId={titleId}
          onDone={finishRun(editor.run)}
          onDirtyChange={setDirty}
          onCancel={() => leave.current?.(finishEditing)}
          onAskDelete={() => askDelete(host.id)}
        />
      ) : (
        <div className="tm-host-tools-layout" data-level={level}>
          <nav ref={nav} aria-label="Host tools sections" className="tm-ht-nav">
            {sections.map((item) => {
              const Mark = sectionIcon[item];
              return (
                <button
                  type="button"
                  aria-current={section === item ? "page" : undefined}
                  disabled={(tunnelEditing || snippetEditing) && section !== item}
                  key={item}
                  onClick={() => {
                    if (item !== section) setNewTunnelProject(undefined);
                    setSection(item);
                    setLevel("page");
                    if (compact) {
                      requestAnimationFrame(() => page.current?.focus());
                    }
                    setMessage("");
                  }}
                >
                  <Mark aria-hidden="true" />
                  {item}
                </button>
              );
            })}
          </nav>
          {(!compact || level === "page") && (
            <section ref={page} tabIndex={-1} className="tm-ht-page" aria-label={section}>
              {section === "Groups" && (
                <>
                  <div className="tm-ht-head">
                    <h3>Groups</h3>
                    <button type="button" className="tm-btn" onClick={() => editGroup(null)}>
                      <Plus aria-hidden="true" /> New group
                    </button>
                  </div>
                  {view.groups.length === 0 && status === "ready" && <p>No groups yet.</p>}
                  {groupPaths(view.groups).map(({ id, path }) => (
                    <button
                      key={id}
                      type="button"
                      className="tm-ht-group"
                      aria-label={`Edit group ${path}`}
                      onClick={() => editGroup(id)}
                    >
                      <Layers aria-hidden="true" />
                      <span>{path}</span>
                      <Pencil aria-hidden="true" />
                    </button>
                  ))}
                </>
              )}
              {section === "Hosts" && (
                <>
                  <div className="tm-ht-head">
                    <h3>{host?.label ?? (missing ? "Saved host unavailable" : "This computer")}</h3>
                    <IconButton label="Host actions" icon={<More />} {...hostMenu.buttonProps} />
                    {hostMenu.at && (
                      <Menu
                        label="Host actions"
                        items={hostOptions}
                        x={hostMenu.at.x}
                        y={hostMenu.at.y}
                        opener={hostMenu.at.opener}
                        onClose={hostMenu.close}
                      />
                    )}
                  </div>
                  <div className="tm-ht-actions">
                    {!missing && (
                      <button
                        className="tm-btn tm-btn-primary"
                        type="button"
                        disabled={hostDisabled}
                        onClick={() => void openTerminal()}
                      >
                        <TerminalMark aria-hidden="true" />
                        Open terminal
                      </button>
                    )}
                    {!missing && (
                      <button
                        type="button"
                        className="tm-btn"
                        disabled={host?.protocol === "telnet" || !shell.files}
                        onClick={browse}
                      >
                        <FolderOpen aria-hidden="true" />
                        Browse files
                      </button>
                    )}
                    {host &&
                      (host.protocol === "ssh" ? (
                        // As the reference: an SSH host that is up has nothing to reconnect.
                        stateTone(connection) !== "on" && (
                          <ReconnectHost
                            key={host.id}
                            client={shell.hostLinks}
                            host={host.id}
                            disabled={hostDisabled}
                            report={setMessage}
                          />
                        )
                      ) : (
                        // Telnet and Mosh keep no host link: each failed pane
                        // opens again through its own protocol, and live panes
                        // stay as they are.
                        <button
                          type="button"
                          className="tm-btn"
                          disabled={!sessions?.retryable}
                          title={
                            sessions?.retryable
                              ? undefined
                              : "No terminal of this host failed or lost its connection"
                          }
                          onClick={() => {
                            if (
                              host.protocol === "ssh" ||
                              shell.hostActions.retryFailedPanes(host.id, host.protocol) === 0
                            )
                              setMessage("No terminal of this host could be opened again.");
                          }}
                        >
                          Reconnect
                        </button>
                      ))}
                    {host && runtimeFixOf(link) && (
                      // The runtime axis's fix (spec 2.4-R3): Updates and
                      // dependencies installs and updates tmux and Herdr Core.
                      <button
                        type="button"
                        className="tm-btn"
                        onClick={() => {
                          onClose();
                          shell.settings.open({ group: "updates", host: host.id });
                        }}
                      >
                        {runtimeFixOf(link)?.label}
                      </button>
                    )}
                  </div>
                  {!missing && <h4>{host ? "Connection" : "This device"}</h4>}
                  {host && (
                    <dl>
                      <dt>Address</dt>
                      <dd className="tm-ht-mono">
                        {host.protocol === "ssh" && host.target
                          ? hostPort(hostAddress(host), host.target.destination.port)
                          : hostAddress(host)}
                      </dd>
                      {host.protocol !== "ssh" && (
                        <>
                          <dt>Protocol</dt>
                          <dd>{host.protocol.toUpperCase()}</dd>
                        </>
                      )}
                      {host.notes && (
                        <>
                          <dt>Notes</dt>
                          <dd className="whitespace-pre-wrap break-words">{host.notes}</dd>
                        </>
                      )}
                    </dl>
                  )}
                  {axes && (
                    <dl aria-label="Status">
                      <dt>Status</dt>
                      <dd>
                        {axes.connection}
                        {link?.kind === "status" && (
                          // What a session survives, as a tip that the
                          // keyboard reaches too.
                          <InfoTip
                            text={`Survives logout: ${knownText(link.survivesLogout)}. Survives reboot: ${knownText(link.survivesReboot)}.`}
                          />
                        )}
                      </dd>
                      <dt>Runtime</dt>
                      <dd>{axes.runtime}</dd>
                      <dt>Freshness</dt>
                      <dd>{axes.freshness}</dd>
                      {axes.state !== undefined && (
                        <>
                          <dt>Host state</dt>
                          <dd>{axes.state}</dd>
                        </>
                      )}
                      {host && host.protocol !== "telnet" && (
                        <>
                          <dt>Identity</dt>
                          <dd>{identity ?? "Host defaults"}</dd>
                        </>
                      )}
                    </dl>
                  )}
                  {!missing && (
                    <>
                      <HostEnvironment
                        key={target}
                        client={shell.preflight}
                        host={host?.id ?? null}
                      />
                      <dl>
                        <dt>Projects</dt>
                        <dd>
                          {projects
                            .filter((p) => p.host === (host?.id ?? null))
                            .map((p) => p.name)
                            .join(", ") || "None yet"}
                        </dd>
                      </dl>
                    </>
                  )}
                  {!missing && (!host || host.protocol === "ssh") && <h4>Access</h4>}
                  {!missing && host?.protocol === "ssh" ? (
                    <GuardHelperSection
                      key={`guard-helper-${host.id}`}
                      client={shell.guard}
                      hostId={host.id}
                      label={host.label}
                      watch={loginWatch(host, link, vault.identities)}
                    />
                  ) : null}
                  {!missing && (!host || host.protocol === "ssh") && (
                    <AgentTokenCopy
                      key={`agent-token-${host?.id ?? "local"}`}
                      client={shell.vault}
                      host={host?.id ?? null}
                      identities={vault.identities}
                      unlocked={vault.status?.unlocked === true}
                      unlock={() => shell.hostActions.unlockVaultThen(() => undefined)}
                    />
                  )}
                </>
              )}
              {section === "SFTP" && shell.files && (
                <SftpPage
                  key={target}
                  client={shell.files}
                  initialQueueOpen={initialQueueOpen}
                  shell={shell}
                  target={target}
                  hosts={view.hosts}
                  links={hostLinks}
                  backRef={itemBack}
                  footer={sftpFooter}
                  compact={compact}
                />
              )}
              {section === "Keys & vaults" && (
                <KeysPage
                  compact={compact}
                  backRef={itemBack}
                  shell={shell}
                  host={host}
                  initialTab={initialVaultTab}
                />
              )}
              {section === "Tunnels" &&
                (shell.forwards ? (
                  <TunnelsPage
                    initialProject={newTunnelProject}
                    key={target}
                    shell={shell}
                    store={shell.forwards}
                    host={host}
                    allHosts={!target}
                    backRef={itemBack}
                    onEditing={setTunnelEditing}
                    onSaving={setSavingTunnel}
                    links={hostLinks}
                    nowMs={openedMs}
                    onDirty={setDirty}
                    leave={(done) => leave.current?.(done)}
                    hosts={view.hosts}
                    projects={projects}
                  />
                ) : (
                  <p>Port forwarding is unavailable.</p>
                ))}
              {section === "Terminal tools" && (
                <>
                  <div className="tm-tt-head">
                    <div role="tablist" aria-label="Terminal tools" className="tm-ht-tabs">
                      {(["Snippets", "Session logs", "History"] as const).map((tab) => (
                        <button
                          key={tab}
                          type="button"
                          role="tab"
                          aria-selected={terminalTab === tab}
                          disabled={snippetEditing && tab !== terminalTab}
                          onClick={() => setTerminalTab(tab)}
                        >
                          {tab}
                        </button>
                      ))}
                    </div>
                    {(terminalTab === "Session logs" || terminalTab === "History") && (
                      <label
                        className="tm-tt-check"
                        data-tip="Include all hosts, including removed hosts"
                      >
                        <input
                          type="checkbox"
                          className="tm-checkbox"
                          aria-label="Include all hosts, including removed hosts"
                          checked={allRecords}
                          onChange={(event) => setAllRecords(event.target.checked)}
                        />
                        All hosts
                      </label>
                    )}
                  </div>
                  {terminalTab === "Session logs" &&
                    (shell.recordings ? (
                      <SessionLogsPanel
                        key={JSON.stringify([target, allRecords, vault.status?.unlocked])}
                        client={shell.recordings}
                        host={target || null}
                        allHosts={allRecords}
                        hosts={view.hosts}
                        locked={vault.status?.unlocked === false}
                        projects={projects.filter(
                          (project) => allRecords || project.host === (target || null),
                        )}
                        onUnlock={() =>
                          shell.hostActions.unlockVaultThen(() =>
                            shell.hostActions.openTerminalTools("Session logs", target || null),
                          )
                        }
                      />
                    ) : (
                      <p>Session logs unavailable for this target.</p>
                    ))}
                  {terminalTab === "History" &&
                    (shell.terminalTools.history ? (
                      <HistoryPanel
                        key={JSON.stringify([target, allRecords, vault.status?.unlocked])}
                        client={shell.terminalTools.history}
                        host={allRecords ? null : target}
                        savedHosts={view.hosts}
                        projects={projects
                          .filter((project) => allRecords || project.host === (target || null))
                          .map((project) => ({ id: project.id, name: project.name }))}
                        currentSession={historySession}
                        onUnlock={() =>
                          shell.hostActions.unlockVaultThen(() =>
                            shell.hostActions.openTerminalTools("History", target || null),
                          )
                        }
                        onCopy={(text) => shell.terminalTools.copyText(text)}
                        {...(shell.terminalTools.outputsClient
                          ? {
                              onOpenOutput: (output: FullOutputSpec, command: string) =>
                                shell.terminalTools.openOutput(output, command),
                            }
                          : {})}
                        onInsert={(text) => {
                          onClose();
                          shell.terminalTools.putHistoryOnInput(
                            inputTarget.pane,
                            inputTarget.session,
                            text,
                          );
                        }}
                      />
                    ) : (
                      <p>History unavailable for this target.</p>
                    ))}
                  {terminalTab === "Snippets" &&
                    (shell.snippets && !missing ? (
                      <SnippetsPage
                        key={target}
                        shell={shell}
                        store={shell.snippets}
                        host={host}
                        initial={paletteSnippet}
                        onOpen={openTerminal}
                        backRef={itemBack}
                        onEditing={setSnippetEditing}
                        onSaving={setSnippetSaving}
                        leave={(then) => leave.current?.(then)}
                        onDirty={setDirty}
                      />
                    ) : (
                      <p>Snippets unavailable for this target.</p>
                    ))}
                </>
              )}
              <output aria-live="polite">{message || (status === "failed" ? error : "")}</output>
            </section>
          )}
        </div>
      )}
    </Dialog>
  );
}

const hostOption = (item: HostView): SelectOption => ({
  value: item.id,
  label: item.label + (isProd(item) ? " (production)" : ""),
});

/** The host's address as `ssh` would show it: `user@host`, or the host alone. */
function hostAddress(host: HostView): string {
  // Only SSH resolves a user here; Telnet and Mosh show the address alone.
  const user = host.protocol === "ssh" ? host.target?.destination.user : undefined;
  return user ? `${user}@${host.address}` : host.address;
}

/** One short word for the header from the connection sentence; the sentence stays in the tooltip. */
function stateWord(connection: string): string {
  return connectionState(connection).word;
}

function stateTone(connection: string): string {
  return connectionState(connection).tone;
}

/** Tag and favourite filters for the target list, behind one icon button. */
function HostFilter({
  disabled,
  tagLabelId,
  tag,
  tags,
  onlyFavourites,
  onTag,
  onFavourites,
}: {
  disabled: boolean;
  tagLabelId: string;
  tag: string;
  tags: readonly string[];
  onlyFavourites: boolean;
  onTag: (tag: string) => void;
  onFavourites: (only: boolean) => void;
}) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const away = (event: PointerEvent) => {
      const target = event.target;
      if (!open || !(target instanceof Node)) return;
      // The tag list renders in a portal; a pick there is not a click away.
      if (
        box.current?.contains(target) ||
        (target instanceof Element && target.closest('[role="listbox"]'))
      )
        return;
      setOpen(false);
    };
    // Escape closes the panel unless a control inside used it (an open list).
    const escape = (event: KeyboardEvent) => {
      if (!open || event.key !== "Escape" || event.defaultPrevented) return;
      if (!(event.target instanceof Node) || !box.current?.contains(event.target)) return;
      event.stopPropagation();
      setOpen(false);
      // The panel goes away with focus in it: focus goes back to its button.
      box.current?.querySelector<HTMLButtonElement>(".tm-host-tools-icon")?.focus();
    };
    document.addEventListener("pointerdown", away);
    box.current?.addEventListener("keydown", escape);
    const node = box.current;
    return () => {
      document.removeEventListener("pointerdown", away);
      node?.removeEventListener("keydown", escape);
    };
  }, [open]);
  const active = tag !== "" || onlyFavourites;
  return (
    <span className="tm-host-tools-filter" ref={box}>
      <button
        className="tm-host-tools-icon"
        type="button"
        aria-label="Filter hosts"
        data-tip="Filter hosts"
        aria-expanded={open}
        data-active={active || undefined}
        onClick={() => setOpen(!open)}
      >
        <Funnel />
      </button>
      {open && (
        <fieldset className="tm-host-tools-filter-panel">
          <legend className="sr-only">Filter hosts</legend>
          <span id={tagLabelId}>Filter by tag</span>
          <Select
            aria-labelledby={tagLabelId}
            disabled={disabled}
            value={tag}
            options={[
              { value: "", label: "All tags" },
              ...tags.map((item) => ({ value: item, label: item })),
            ]}
            onChange={onTag}
          />
          <label className="tm-choice">
            <input
              type="checkbox"
              className="tm-checkbox"
              checked={onlyFavourites}
              disabled={disabled}
              onChange={(event) => onFavourites(event.target.checked)}
            />{" "}
            Favourites only
          </label>
        </fieldset>
      )}
    </span>
  );
}
