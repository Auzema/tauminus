// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ReactNode,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type { Workbench } from "@/app/workbench.ts";
import { Button, IconButton } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { ArrowLeft, Copy, Refresh, WarningCircle, WebPage } from "@/design/icons.tsx";
import { layerOpen } from "@/design/focus.ts";
import { ruleKey } from "@/features/forwards/forwards-store.ts";
import { previewService } from "./preview-controller.ts";
import { isProd, messageOf } from "@/features/hosts/hosts-store.ts";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";
import type { Tab } from "@/features/workspace/workspace.ts";
import type { PreviewClient, PreviewEventSpec, PreviewOpenedSpec } from "@/ipc/preview.ts";
import { SessionCommandError } from "@/ipc/index.ts";

const noSubscribe = () => () => {};
const hiddenBounds = { x: 0, y: 0, width: 0, height: 0 };
const reasons = {
  dnsError: "DNS error",
  tlsError: "TLS error",
  tunnelNotRunning: "Tunnel not running",
  serviceNotResponding: "Service not responding",
  remoteUnknown: "Remote connection failed",
};

function PreviewState({
  icon,
  title,
  children,
}: {
  icon: ReactNode;
  title: string;
  children?: ReactNode;
}) {
  return (
    <div className="m-auto grid max-w-md justify-items-center gap-2 px-4 text-center">
      <span className="text-muted">{icon}</span>
      <strong>{title}</strong>
      {children}
    </div>
  );
}

function PickElement({
  client,
  viewId,
  project,
  shell,
}: {
  client: PreviewClient;
  viewId: string;
  project: string;
  shell: Workbench;
}) {
  const [picking, setPicking] = useState(false);
  const lifetime = useRef<AbortController | null>(null);
  useEffect(() => {
    const current = new AbortController();
    lifetime.current = current;
    return () => current.abort();
  }, []);
  const pick = async () => {
    const active = lifetime.current;
    if (!active || active.signal.aborted || picking) return;
    setPicking(true);
    try {
      const context = await client.pickElement(viewId);
      if (context && !active.signal.aborted) {
        shell.agentContext.showAgentContext(
          project,
          "Send selected element to agent",
          "Untrusted page content (Design Mode):\n" + context,
        );
      }
    } catch (error) {
      if (!active.signal.aborted) shell.toast(messageOf(error));
    } finally {
      if (!active.signal.aborted) setPicking(false);
    }
  };
  return (
    <>
      <Button type="button" size="sm" disabled={picking} onClick={() => void pick()}>
        Pick element
      </Button>
      {picking && <output>Click an element in the preview. Press Escape to cancel.</output>}
    </>
  );
}

function WebService({
  shell,
  tab,
  rule,
  visible,
  running,
  cause,
  projectName,
  hostName,
  destination,
  prod,
  external,
  start,
  add,
  starting,
  forwardError,
}: {
  shell: Workbench;
  tab: Tab;
  rule: string | undefined;
  visible: boolean;
  running: boolean;
  cause: string | undefined;
  projectName: string;
  hostName: string;
  destination: string;
  prod: boolean;
  external: string | undefined;
  start: () => void;
  add: () => void;
  starting: boolean;
  forwardError: string | undefined;
}) {
  const client = shell.preview.client;
  const area = useRef<HTMLDivElement>(null);
  const [view, setView] = useState<PreviewOpenedSpec>();
  const [begun, setBegun] = useState(visible);
  if (visible && !begun) setBegun(true);
  const [availability, setAvailability] = useState<string>();
  const [failure, setFailure] = useState<string>();
  const [blocked, setBlocked] = useState<string>();
  const [needsConsent, setNeedsConsent] = useState(false);
  const [consent, setConsent] = useState({
    confirmProd: prod && shell.preview.hasConsent(tab.host, destination),
    allowWrites: false,
  });
  const [typing, setTyping] = useState(false);
  const [typedHost, setTypedHost] = useState("");
  const [loading, setLoading] = useState(true);
  const [address, setAddress] = useState("");
  const [history, setHistory] = useState<{ pages: string[]; at: number }>({ pages: [], at: -1 });
  const travel = useRef<number | undefined>(undefined);
  useEffect(() => {
    if (!client || !rule || !running || !begun) return undefined;
    let disposed = false;
    let opened: PreviewOpenedSpec | undefined;
    const event = (value: PreviewEventSpec) => {
      if (disposed) return;
      if (value.kind === "failed") {
        setFailure(
          reasons[value.class] +
            (value.message !== reasons[value.class] ? ` (${value.message})` : ""),
        );
        setLoading(false);
      } else if (value.kind === "blocked") {
        setBlocked(value.url);
        setLoading(false);
      } else {
        const url = value.address;
        if (!opened || (url !== null && !url.startsWith(opened.origin + "/"))) return;
        setLoading(value.loading);
        if (value.loading) return;
        setAddress(url ?? "");
        const target = travel.current;
        travel.current = undefined;
        setHistory((previous) => {
          if (url === null) {
            const pages = previous.pages.slice(0, previous.at + 1);
            return { pages, at: pages.length };
          }
          if (target !== undefined && previous.pages[target] === url)
            return { ...previous, at: target };
          if (previous.pages[previous.at] === url) return previous;
          const pages = [...previous.pages.slice(0, previous.at + 1), url].slice(-100);
          return { pages, at: pages.length - 1 };
        });
      }
    };
    void shell.preview
      .inOrder(tab.project, async () => {
        if (disposed) return;
        setFailure(undefined);
        setBlocked(undefined);
        setAvailability(undefined);
        setLoading(true);
        setView(undefined);
        setAddress("");
        setHistory({ pages: [], at: -1 });
        travel.current = undefined;
        const support = await client.availability();
        if (disposed) return;
        if (!support.available) {
          setAvailability(support.reason ?? "Web preview is unavailable on this platform.");
          return;
        }
        opened = await client.open(
          {
            project: tab.project,
            rule,
            bounds: hiddenBounds,
            ...consent,
          },
          event,
        );
        if (disposed) return;
        if (prod && consent.confirmProd) shell.preview.confirm(tab.host, destination);
        setView(opened);
        setAddress(opened.origin + "/");
        // The native child starts at about:blank. Load only its checked listener.
        await client.navigate(opened.id, "/");
      })
      .catch((error: unknown) => {
        if (disposed) return;
        if (error instanceof SessionCommandError && error.code === "needs_confirmation")
          setNeedsConsent(true);
        else setFailure(messageOf(error));
        setLoading(false);
      });
    return () => {
      disposed = true;
      void shell.preview
        .inOrder(tab.project, async () => {
          if (opened) await client.close(opened.id);
        })
        .catch((error: unknown) => shell.toast(messageOf(error)));
    };
  }, [client, rule, running, begun, tab.project, consent, shell, prod, tab.host, destination]);

  const problem = failure ?? cause;
  useLayoutEffect(() => {
    if (!client || !view || !area.current) return undefined;
    const node = area.current;
    let last = "";
    let queued = false;
    let current = true;
    const place = () => {
      queued = false;
      if (!current) return;
      const rect = node.getBoundingClientRect();
      const bounds =
        visible &&
        running &&
        !problem &&
        !loading &&
        !layerOpen() &&
        !document.querySelector("dialog[open]")
          ? { x: rect.x, y: rect.y, width: rect.width, height: rect.height }
          : hiddenBounds;
      const signature = JSON.stringify(bounds);
      if (last === signature) return;
      last = signature;
      void client.place(view.id, bounds).catch((error: unknown) => {
        if (current) setFailure(messageOf(error));
      });
    };
    place();
    if (!visible || !running || problem || loading)
      return () => {
        current = false;
      };
    const schedule = () => {
      if (!queued) {
        queued = true;
        queueMicrotask(place);
      }
    };
    const size = new ResizeObserver(schedule);
    size.observe(node);
    const overlays = new MutationObserver(schedule);
    overlays.observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["open", "hidden", "inert"],
    });
    window.addEventListener("resize", schedule);
    window.addEventListener("scroll", schedule, true);
    return () => {
      current = false;
      size.disconnect();
      overlays.disconnect();
      window.removeEventListener("resize", schedule);
      window.removeEventListener("scroll", schedule, true);
    };
  }, [client, view, visible, running, problem, loading]);

  const currentAddress = view
    ? history.pages[history.at]
    : running && (availability || !client)
      ? external
      : undefined;
  const navigate = (text: string, target?: number) => {
    if (!view || !client || !running) return;
    travel.current = target;
    setFailure(undefined);
    setBlocked(undefined);
    void client.navigate(view.id, text).catch((error: unknown) => {
      travel.current = undefined;
      setAddress(currentAddress ?? "");
      shell.toast(messageOf(error));
    });
  };
  const retry = () => {
    if (tab.host && rule && cause)
      void shell.forwards
        ?.check(tab.host, rule)
        .catch((error: unknown) => shell.toast(messageOf(error)));
    if (client && view && running) {
      setFailure(undefined);
      setLoading(true);
      void client.reload(view.id).catch((error: unknown) => {
        setFailure(messageOf(error));
        setLoading(false);
      });
    } else setConsent((same) => ({ ...same }));
  };
  const openExternal = (url: string) => {
    void shell.preview.links?.open(url).catch((error: unknown) => shell.toast(messageOf(error)));
  };
  const dismissConsent = () => {
    if (typing) {
      setTyping(false);
      setTypedHost("");
    } else shell.tabs.requestCloseTab(tab.id);
  };
  return (
    <section
      aria-label={"Web preview for " + projectName}
      className="flex h-full min-h-0 flex-col gap-2 bg-surface-1 text-[13px] text-foreground"
    >
      {running && (
        <form
          aria-label="Preview toolbar"
          className="flex flex-wrap items-center gap-1 border-b border-line px-2 py-1.5"
          onSubmit={(e) => {
            e.preventDefault();
            navigate(address);
          }}
        >
          <IconButton
            label="Back"
            size="sm"
            icon={<ArrowLeft />}
            disabled={!view || history.at <= 0}
            onClick={() => navigate(history.pages[history.at - 1]!, history.at - 1)}
          />
          <IconButton
            label="Forward"
            size="sm"
            icon={<ArrowLeft className="rotate-180" />}
            disabled={!view || history.at >= history.pages.length - 1}
            onClick={() => navigate(history.pages[history.at + 1]!, history.at + 1)}
          />
          <input
            aria-label="Preview address"
            className="tm-input min-w-32 flex-1 font-mono"
            value={view ? address : (currentAddress ?? "")}
            disabled={!running || !view}
            onChange={(e) => setAddress(e.target.value)}
          />
          <IconButton
            label="Copy address"
            title={view ? "This address works while the preview tab is open." : undefined}
            size="sm"
            icon={<Copy />}
            disabled={!currentAddress}
            onClick={() => {
              if (currentAddress)
                void shell.terminalTools
                  .writeClipboardText(currentAddress)
                  .catch((e: unknown) => shell.toast(messageOf(e)));
            }}
          />
          {view && client && visible && running && !loading && !problem && (
            <PickElement
              key={view.id}
              client={client}
              viewId={view.id}
              project={tab.project}
              shell={shell}
            />
          )}
          <IconButton
            label="Reload preview"
            size="sm"
            icon={<Refresh />}
            disabled={!view}
            onClick={retry}
          />
          <Button
            type="button"
            size="sm"
            disabled={!currentAddress || !shell.preview.links}
            onClick={() => {
              if (currentAddress) openExternal(currentAddress);
            }}
          >
            Open in external browser
          </Button>
        </form>
      )}
      {prod && (
        <div className="flex items-center gap-2 text-prod">
          <span>Production host {hostName}</span>
          {view && (
            <Button size="sm" disabled={consent.allowWrites} onClick={() => setTyping(true)}>
              {consent.allowWrites ? "Writes allowed" : "Allow writes"}
            </Button>
          )}
        </div>
      )}
      {blocked && (
        <div>
          <output>Blocked navigation to {blocked}</output>{" "}
          {/^https?:\/\//iu.test(blocked) && (
            <Button size="sm" onClick={() => openExternal(blocked)}>
              Open blocked address in external browser
            </Button>
          )}
        </div>
      )}
      {!rule ? (
        <PreviewState icon={<WebPage />} title={"No web service for " + projectName}>
          <p className="text-muted">Declare a service or forward a port to open a preview.</p>
          <Button variant="primary" onClick={add}>
            Add forward
          </Button>
        </PreviewState>
      ) : !running && starting ? (
        <PreviewState icon={<Refresh />} title="Starting forward…" />
      ) : !running ? (
        <PreviewState icon={<WebPage />} title="Tunnel not running">
          <p className="text-muted">
            The forward to {destination} is stopped. The dev server may still be running on{" "}
            {hostName}.
          </p>
          {forwardError && <p role="alert">{forwardError}</p>}
          <Button
            variant="primary"
            disabled={!shell.forwards}
            reason="Forwarding is unavailable in this window."
            onClick={start}
          >
            Start forward
          </Button>
        </PreviewState>
      ) : problem ? (
        <PreviewState icon={<WarningCircle />} title="Preview unavailable">
          <p role="alert">{problem}</p>
          <Button onClick={retry}>Retry</Button>
        </PreviewState>
      ) : availability || !client ? (
        <PreviewState icon={<WebPage />} title="Web preview unavailable">
          <output>{availability ?? "Web preview is unavailable in this window."}</output>
        </PreviewState>
      ) : loading && !needsConsent ? (
        <PreviewState icon={<Refresh />} title="Loading preview…">
          <p className="text-muted">Waiting for {destination}.</p>
        </PreviewState>
      ) : null}
      <div
        ref={area}
        aria-label="Isolated preview view"
        hidden={!view || !!problem || loading}
        className="min-h-0 flex-1"
      />
      {(needsConsent || typing) && visible && (
        <Dialog
          destructive
          title={typing ? "Allow writes to this service?" : "Open production preview?"}
          onClose={dismissConsent}
          footer={
            <>
              <Button data-autofocus onClick={dismissConsent}>
                Cancel
              </Button>
              <Button
                variant="danger"
                disabled={typing && typedHost !== hostName}
                onClick={() => {
                  setConsent({ confirmProd: true, allowWrites: typing });
                  setTyping(false);
                  setNeedsConsent(false);
                }}
              >
                {typing ? "Allow writes" : "Open preview"}
              </Button>
            </>
          }
        >
          <p>
            {projectName} on {hostName}. This page can send requests to {destination}.
          </p>
          {typing && (
            <label>
              Type {hostName} to confirm
              <input
                className="tm-input"
                value={typedHost}
                onChange={(e) => setTypedHost(e.target.value)}
              />
            </label>
          )}
        </Dialog>
      )}
    </section>
  );
}

export function WebPreview({
  shell,
  tab,
  visible,
}: {
  shell: Workbench;
  tab: Tab;
  visible: boolean;
}) {
  const { view, status } = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const { projects } = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const store = shell.forwards;
  const [startingHere, setStartingHere] = useState(false);
  const state = useSyncExternalStore(store?.subscribe ?? noSubscribe, () => store?.getSnapshot());
  useEffect(() => store?.watch(), [store]);
  const host = view.hosts.find((h) => h.id === tab.host);
  const project = projects.find((p) => p.id === tab.project && p.host === tab.host);
  const rules =
    host?.forwards.filter(
      (r) =>
        r.project === tab.project &&
        r.id &&
        (state?.running.get(ruleKey(host.id, r.id))?.running?.kind ?? r.kind) === "local",
    ) ?? [];
  const rule =
    rules.find((r) => r.id === tab.previewRule) ??
    rules.find(
      (r) => !!host && !!r.id && state?.running.get(ruleKey(host.id, r.id))?.phase === "active",
    ) ??
    rules[0];
  const id = rule?.id ?? undefined;
  useEffect(() => {
    if (status === "ready" && tab.previewRule !== id) shell.workspace.setPreviewRule(tab.id, id);
  }, [shell, tab.id, tab.previewRule, id, status]);
  const key = host && id ? ruleKey(host.id, id) : "";
  const row = state?.running.get(key);
  const service = rule && previewService(rule, row);
  const running = !!(project && service?.local && service.running);
  const cause =
    row?.service.state === "notResponding"
      ? "Service not responding" + (row.service.cause ? ` (${row.service.cause})` : "")
      : undefined;
  const destination = service?.destination ?? "";
  return (
    <div hidden={!visible} className="h-full">
      <WebService
        key={JSON.stringify([tab.id, id, destination, host && isProd(host), running, row?.port])}
        shell={shell}
        tab={tab}
        rule={id}
        visible={visible}
        running={running}
        cause={cause}
        projectName={project?.name ?? tab.project}
        hostName={host?.label ?? "This computer"}
        destination={destination}
        prod={!!host && isProd(host)}
        external={running ? service?.address : undefined}
        start={() => {
          if (host && id && store) {
            setStartingHere(true);
            void store.start(host.id, id).finally(() => setStartingHere(false));
          }
        }}
        add={() => shell.hostActions.openHostTools(tab.host, false, "Tunnels", tab.project)}
        starting={!!host && !!id && !!store?.isStarting(host.id, id)}
        forwardError={state?.errors.get(key) ?? row?.failure?.message}
      />
      {visible && startingHere && state?.prompt && (
        <PromptDialog prompt={state.prompt.prompt} onAnswer={state.prompt.answer} />
      )}
    </div>
  );
}
