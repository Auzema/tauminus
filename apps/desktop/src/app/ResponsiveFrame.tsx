// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { createPortal } from "react-dom";
import { type ReactNode, useLayoutEffect, useState, useSyncExternalStore } from "react";

import { Sheet } from "@/design/Sheet.tsx";
import { Button } from "@/design/Button.tsx";
import type { GitClient } from "@/ipc/git.ts";
import { PhoneScreenHeader } from "@/features/mobile/PhoneScreen.tsx";
import { PhoneTerminalHeader, PhoneTerminalBody } from "@/features/mobile/PhoneTerminal.tsx";
import { Launcher } from "@/features/workspace/Launcher.tsx";
import { AgentsList, useOpenRow } from "@/features/agents/AgentsRegion.tsx";
import { Frame, FrameContext, Mount, slotHost, type FrameProps } from "./Frame.tsx";
import { PhoneFrame, type PhoneTab } from "./PhoneFrame.tsx";
import { phoneLayout, watchPhoneLayout } from "./phone-layout.ts";
import type { Workbench } from "./workbench.ts";

interface ResponsiveFrameProps extends FrameProps {
  git?: GitClient | undefined;
  shell: Workbench;
}

export function ResponsiveFrame({ shell, git, ...desktop }: ResponsiveFrameProps) {
  const phone = useSyncExternalStore(watchPhoneLayout, phoneLayout);
  const [hostSlot] = useState(slotHost);
  const hostView = (
    <Mount
      host={hostSlot}
      className={phone ? "flex w-full flex-col" : "flex h-full min-h-0 w-full flex-1 flex-col"}
    />
  );
  const dismissHosts = () => {
    desktop.onNavSheetChange(false);
    desktop.onDismiss?.();
  };
  return (
    <>
      {phone ? (
        <PhoneWorkspace
          git={git}
          shell={shell}
          hosts={hostView}
          hostSlot={hostSlot}
          frame={desktop}
        />
      ) : (
        <Frame {...desktop} sidebar={hostView} />
      )}
      {createPortal(
        <FrameContext
          value={{
            mode: phone ? "narrow" : shell.getState().frameMode,
            phone,
            dismiss: dismissHosts,
          }}
        >
          {desktop.sidebar}
        </FrameContext>,
        hostSlot,
      )}
    </>
  );
}

function PhoneWorkspace({
  shell,
  git,
  frame,
  hosts,
  hostSlot,
}: {
  shell: Workbench;
  git?: GitClient | undefined;
  frame: FrameProps;
  hosts: ReactNode;
  hostSlot: HTMLElement;
}) {
  const [tab, setTab] = useState<PhoneTab>("Terminal");
  const active = frame.navSheet ? "Hosts" : tab === "Hosts" ? "Terminal" : tab;
  const go = (next: PhoneTab) => {
    if (shell.getState().tabLauncher) shell.tabs.closeTabLauncher(false);
    if (next !== "Terminal") shell.agentActivity.setPhoneTerminalVisible(false);
    frame.onNavSheetChange(next === "Hosts");
    shell.savedWorkspaces.closeStart(false);
    setTab(next);
  };
  const needsInput = useSyncExternalStore(shell.agentSessions?.subscribe ?? noSubscribe, () => {
    const list = shell.agentSessions?.getSnapshot();
    return list?.loaded && !list.error ? list.needsInput : undefined;
  });
  const launcher = useSyncExternalStore(shell.subscribe, () => shell.getState().tabLauncher);
  const screen = frame.cover ? "Start" : active === "Terminal" && launcher ? "New tab" : active;
  useLayoutEffect(() => {
    shell.windowLayout.setFrameMode("narrow", "phone");
    if (hostSlot.querySelector("dialog[open]")) shell.windowLayout.setNavSheet(true);
    return () => {
      if (!phoneLayout()) {
        if (shell.getState().tabLauncher) shell.tabs.closeTabLauncher(false);
        shell.windowLayout.selectDeviceLayout("desktop");
        shell.agentActivity.setPhoneTerminalVisible(true);
      }
    };
  }, [hostSlot, shell]);
  useLayoutEffect(() => {
    shell.agentActivity.setPhoneTerminalVisible(screen === "Terminal");
  }, [screen, shell]);
  const dismiss = () => go("Terminal");
  const { open, opening, dialog } = useOpenRow(shell, dismiss);
  let body = frame.children;
  if (frame.cover) body = frame.cover;
  else if (screen === "New tab" && launcher)
    body = <Launcher shell={shell} launcher={launcher} screen />;
  else if (screen === "Terminal")
    body = <PhoneTerminalBody shell={shell}>{frame.children}</PhoneTerminalBody>;
  else if (active === "Hosts") body = hosts;
  else if (active === "Agents")
    body = shell.agentSessions ? (
      <>
        <AgentsList
          phone
          store={shell.agentSessions}
          shell={shell}
          open={(row) => void open(row)}
          opening={opening}
        />
        {dialog}
      </>
    ) : (
      <p className="p-4">Agent sessions unavailable</p>
    );
  else if (active === "More")
    body = (
      <div className="flex flex-col items-start gap-2 p-4">
        <Button
          onClick={() =>
            shell.hostActions.openHostTools(shell.hostActions.focusedHost()?.id ?? null)
          }
        >
          Host tools
        </Button>
        <Button onClick={() => shell.commands.run("app.settings")}>Settings</Button>
        <Button onClick={() => shell.commands.run("app.startScreen")}>Start</Button>
        <Button onClick={frame.onSearch}>Search commands</Button>
      </div>
    );
  return (
    <FrameContext value={{ mode: "narrow", phone: true, dismiss, inspectorVisible: false }}>
      <PhoneFrame
        active={active}
        screen={screen}
        status={frame.statusExtra}
        needsInput={needsInput}
        onNavigate={go}
        header={
          screen === "Terminal" ? (
            <PhoneTerminalHeader shell={shell} git={git} onSearch={frame.onSearch} />
          ) : (
            <PhoneScreenHeader
              screen={screen}
              shell={shell}
              onSearch={frame.onSearch}
              onBack={(parent) => {
                go(parent);
                if (screen === "New tab")
                  requestAnimationFrame(() =>
                    document.getElementById("phone-terminal-new-tab")?.focus(),
                  );
              }}
            />
          )
        }
      >
        {frame.banner}
        {body}
      </PhoneFrame>
      {frame.inspectorOverlay !== undefined && (
        <Sheet side="right" label="Inspector" onClose={() => frame.onCloseInspectorOverlay?.()}>
          <div className="flex h-full min-h-0 flex-col pt-10">{frame.inspectorOverlay}</div>
        </Sheet>
      )}
    </FrameContext>
  );
}

const noSubscribe = () => () => {};
