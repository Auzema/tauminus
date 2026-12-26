// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { createPortal } from "react-dom";
import { type ReactNode, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";

import { Sheet } from "@/design/Sheet.tsx";
import { PhoneMore, type PhoneMoreContext } from "@/features/mobile/PhoneMore.tsx";
import { hasNativeWindow } from "@/ipc/lifecycle.ts";
import type { GitClient } from "@/ipc/git.ts";
import { PhoneScreenHeader } from "@/features/mobile/PhoneScreen.tsx";
import {
  PhoneTerminalHeader,
  PhoneTerminalBody,
  usePhoneComposer,
} from "@/features/mobile/PhoneTerminal.tsx";
import { Launcher } from "@/features/workspace/Launcher.tsx";
import { AgentsList, useOpenRow, useOpenRun } from "@/features/agents/AgentsRegion.tsx";
import { Frame, FrameContext, Mount, StatusLocation, slotHost, type FrameProps } from "./Frame.tsx";
import { PhoneFrame, type PhoneTab } from "./PhoneFrame.tsx";
import { phoneLayout, watchPhoneLayout } from "./phone-layout.ts";
import type { Workbench } from "./workbench.ts";

interface ResponsiveFrameProps extends FrameProps, PhoneMoreContext {
  git?: GitClient | undefined;
  phoneTab: PhoneTab;
  setPhoneTab: (tab: PhoneTab) => void;
  shell: Workbench;
}

export function ResponsiveFrame({
  shell,
  git,
  phoneTab,
  setPhoneTab,
  project,
  store,
  editor,
  ...desktop
}: ResponsiveFrameProps) {
  const phone = useSyncExternalStore(watchPhoneLayout, phoneLayout);
  const [hostSlot] = useState(slotHost);
  const [desktopTreeVisible, setDesktopTreeVisible] = useState(false);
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
      {phone && hasNativeWindow() && desktop.windowControls && (
        // The window has no native title bar (decorations off), so a phone-sized
        // window still needs a way to move, minimise, maximise and close it.
        <div data-tauri-drag-region className="tm-window-bar">
          {desktop.windowControls}
        </div>
      )}
      {phone ? (
        <PhoneWorkspace
          tab={phoneTab}
          setTab={setPhoneTab}
          project={project}
          store={store}
          editor={editor}
          git={git}
          shell={shell}
          hosts={hostView}
          hostSlot={hostSlot}
          frame={desktop}
        />
      ) : (
        <Frame {...desktop} sidebar={hostView} onSidebarVisibilityChange={setDesktopTreeVisible} />
      )}
      {createPortal(
        <FrameContext
          value={{
            mode: phone ? "narrow" : shell.getState().frameMode,
            phone,
            hostMarksVisible: phone ? desktop.navSheet && !desktop.cover : desktopTreeVisible,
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

/** The phone's Agents screen. It is mounted for one visit. */
function PhoneAgents({
  store,
  shell,
  dismiss,
  openRun,
}: {
  store: NonNullable<Workbench["agentSessions"]>;
  shell: Workbench;
  dismiss: () => void;
  openRun: ReturnType<typeof useOpenRun>;
}) {
  const shown = useRef(false);
  useLayoutEffect(() => {
    shown.current = true;
    return () => {
      shown.current = false;
    };
  }, []);
  const open = useOpenRow(shell, () => {
    // A session found late dismisses only the visit that asked.
    if (shown.current) dismiss();
  });
  return <AgentsList phone store={store} shell={shell} open={open} openRun={openRun} />;
}

function PhoneWorkspace({
  tab,
  setTab,
  project,
  store,
  editor,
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
  tab: PhoneTab;
  setTab: (tab: PhoneTab) => void;
} & PhoneMoreContext) {
  const active = frame.navSheet ? "Hosts" : tab === "Hosts" ? "Terminal" : tab;
  const launcher = useSyncExternalStore(shell.subscribe, () => shell.getState().tabLauncher);
  const screen = frame.cover ? "Start" : active === "Terminal" && launcher ? "New tab" : active;
  const composer = usePhoneComposer(shell, screen === "Terminal");
  const go = (next: PhoneTab) => {
    composer.compose(false);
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
  const previousScreen = useRef(screen);
  useLayoutEffect(() => {
    if (screen === "More" && previousScreen.current === "Start")
      document.getElementById("phone-more-start")?.focus();
    previousScreen.current = screen;
  }, [screen]);
  const dismiss = () => go("Terminal");
  const openRun = useOpenRun(shell, dismiss);
  const inspectorOverlay = frame.inspectorOverlay !== undefined && (
    <Sheet side="right" label="Inspector" onClose={() => frame.onCloseInspectorOverlay?.()}>
      <div className="flex h-full min-h-0 flex-col pt-10">{frame.inspectorOverlay}</div>
    </Sheet>
  );
  let body = frame.children;
  if (frame.cover) body = frame.cover;
  else if (screen === "New tab" && launcher)
    body = <Launcher shell={shell} launcher={launcher} screen />;
  else if (screen === "Terminal")
    body = (
      <PhoneTerminalBody shell={shell} git={git} composer={composer}>
        {frame.children}
      </PhoneTerminalBody>
    );
  else if (active === "Hosts") body = hosts;
  else if (active === "Agents")
    body = shell.agentSessions ? (
      <PhoneAgents store={shell.agentSessions} shell={shell} dismiss={dismiss} openRun={openRun} />
    ) : (
      <p className="p-4">Agent sessions unavailable</p>
    );
  else if (active === "More")
    return (
      <FrameContext value={{ mode: "narrow", phone: true, dismiss, inspectorVisible: false }}>
        <PhoneMore
          shell={shell}
          project={project}
          store={store}
          editor={editor}
          status={frame.statusExtra}
          needsInput={needsInput}
          onNavigate={go}
          onTerminal={dismiss}
        />
        {inspectorOverlay}
      </FrameContext>
    );
  return (
    <FrameContext value={{ mode: "narrow", phone: true, dismiss, inspectorVisible: false }}>
      <PhoneFrame
        active={active}
        screen={screen}
        status={
          <>
            {screen === "Terminal" && (
              <StatusLocation
                status={frame.status}
                project={frame.statusProject}
                branch={frame.statusBranch}
              />
            )}
            {frame.statusExtra}
          </>
        }
        needsInput={needsInput}
        onNavigate={go}
        header={
          screen === "Terminal" && composer.composing ? (
            <PhoneScreenHeader
              screen="Compose"
              shell={shell}
              onSearch={frame.onSearch}
              onBack={() => composer.compose(false)}
            />
          ) : screen === "Terminal" ? (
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
        {body}
      </PhoneFrame>
      {inspectorOverlay}
    </FrameContext>
  );
}

const noSubscribe = () => () => {};
