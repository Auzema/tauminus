// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  createContext,
  lazy,
  type ReactNode,
  Suspense,
  useContext,
  useEffect,
  useState,
  useSyncExternalStore,
} from "react";
import { Button } from "@/design/Button.tsx";
import { paneAgent } from "@/features/agents/pane-agent.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import type { PaneId } from "@/features/workspace/layout.ts";
import type { Workbench } from "./workbench.ts";

export const AgentPaneContext = createContext<Workbench | undefined>(undefined);

const Choice = lazy(async () => ({
  default: (await import("@/features/agents/chat/AgentChat.tsx")).AgentViewChoice,
}));
const Chat = lazy(async () => ({
  default: (await import("@/features/agents/chat/AgentChat.tsx")).AgentChat,
}));
const noSubscribe = () => () => {};

interface Props {
  paneId: PaneId;
  controller: TerminalController;
  children: ReactNode;
}

/** Ordinary terminals and standalone pane trees have no agent view controls. */
export function AgentPaneView(props: Props) {
  const shell = useContext(AgentPaneContext);
  return shell ? <WorkspacePane {...props} shell={shell} /> : props.children;
}

function WorkspacePane({ shell, paneId, controller, children }: Props & { shell: Workbench }) {
  const spec = useSyncExternalStore(controller.subscribe, () => controller.spec);
  const runtime = spec.kind === "runtime";
  const known = useSyncExternalStore(
    runtime ? (shell.agentSessions?.subscribe ?? noSubscribe) : noSubscribe,
    () => runtime && (!!spec.conversation || !!paneAgent(shell, paneId, "target")),
  );
  const agent = spec.kind === "plain-agent" || known;
  const state = useSyncExternalStore(agent ? shell.chat.subscribe : noSubscribe, () =>
    agent ? shell.chat.snapshot(paneId) : undefined,
  );
  return (
    <>
      {agent && <AgentPane shell={shell} paneId={paneId} controller={controller} state={state} />}
      {/* Keep the terminal mounted when discovery adds the agent controls to a running pane. */}
      {state?.view !== "chat" && children}
    </>
  );
}

function AgentPane({
  shell,
  paneId,
  controller,
  state,
}: Omit<Props, "children"> & {
  shell: Workbench;
  state: ReturnType<Workbench["chat"]["snapshot"]>;
}) {
  const spec = useSyncExternalStore(controller.subscribe, () => controller.spec);
  const status = useSyncExternalStore(controller.subscribe, () => controller.getStatus().kind);
  const [checked, setChecked] = useState<{
    spec: typeof spec;
    status: typeof status;
    refresh: number;
    reason: string | null;
    retryable?: boolean;
  }>();
  const [refresh, setRefresh] = useState(0);
  const view = state?.view ?? "cli";
  useEffect(() => {
    if (view === "chat") return undefined;
    let active = true;
    const request = { spec, status, refresh };
    void shell.chat.availability(controller).then(
      (result) => {
        if (active)
          setChecked({
            ...request,
            reason: result.available ? null : result.reason || "Structured resume is unavailable.",
            retryable: result.retryable === true,
          });
      },
      () => {
        if (active)
          setChecked({
            ...request,
            reason: "Could not verify structured resume for this session.",
          });
      },
    );
    return () => {
      active = false;
    };
  }, [controller, shell, spec, status, view, refresh]);
  const capability =
    checked?.spec === spec && checked.status === status && checked.refresh === refresh
      ? checked
      : undefined;
  const pending = state?.pending ?? false;
  return (
    <>
      <Suspense fallback={null}>
        {capability || view === "chat" ? (
          <Choice
            view={view}
            pending={pending}
            cliOnlyReason={view === "cli" ? (capability?.reason ?? undefined) : undefined}
            onChange={(next) => {
              if (next === "chat") void shell.chat.open(paneId);
              else void shell.chat.raw(paneId);
            }}
          />
        ) : (
          <output>Checking chat availability…</output>
        )}
      </Suspense>
      {view === "cli" && capability?.retryable && (
        <Button size="sm" onClick={() => setRefresh((count) => count + 1)}>
          Check chat availability
        </Button>
      )}
      {state?.view === "chat" ? (
        <div className="flex min-h-0 flex-1 flex-col">
          <p className="px-3 pt-2 text-xs text-muted">
            Text-only chat. Use the raw CLI for interactive tools.
          </p>
          <Suspense fallback={<output>Loading chat…</output>}>
            <Chat
              conversationKey={state.identity}
              status={pending ? "pending" : state.status}
              error={state.error}
              events={state.events}
              draft={state.draft}
              previousDraft={
                state.draftOrigin
                  ? {
                      origin: state.draftOrigin,
                      use: () => shell.chat.resolvePreviousDraft(paneId, state.identity, true),
                      discard: () => shell.chat.resolvePreviousDraft(paneId, state.identity, false),
                    }
                  : undefined
              }
              onDraftChange={(value) => shell.chat.draft(paneId, value)}
              onRetry={() => void shell.chat.retry(paneId)}
              onSend={(text) => shell.chat.submit(paneId, text)}
              onOpenLink={(url) => {
                if (!shell.preview.links) throw new Error("External links are unavailable.");
                return shell.preview.links.open(url);
              }}
            />
          </Suspense>
        </div>
      ) : (
        state?.status === "failed" && (
          <div>
            <p role="alert">{state.error || "Could not switch agent views."}</p>
            <Button size="sm" disabled={pending} onClick={() => void shell.chat.retry(paneId)}>
              Retry chat
            </Button>
          </div>
        )
      )}
    </>
  );
}
