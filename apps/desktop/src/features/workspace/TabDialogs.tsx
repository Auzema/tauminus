// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The dialogs a tab opens: the question before closing it or one of its
// panes, and its Session info. Both follow the shell's state, so a key, the
// menu, the strip's buttons and a middle click open the same ones.

import { useSyncExternalStore } from "react";
import { createPortal } from "react-dom";

import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { LAYER_ATTR, useKeepFocusOnCaptionPress } from "@/design/focus.ts";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";
import type { TerminalController } from "@/features/terminal/controller.ts";
import type { Workbench } from "@/app/workbench.ts";

import { ShareDialog } from "./ShareDialog.tsx";
import { SessionInfoDialog } from "./SessionInfoDialog.tsx";
import "./workspace-dialogs.css";

export function TabDialogs({ shell }: { shell: Workbench }) {
  const { closing, sessionInfo, sharing } = useSyncExternalStore(shell.subscribe, shell.getState);
  const names = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  const { tabs } = useSyncExternalStore(shell.workspace.subscribe, shell.workspace.getSnapshot);
  const closingTab = closing && tabs.find((t) => t.id === closing.tabId);
  useKeepFocusOnCaptionPress(Boolean(closingTab && closing?.prompt));
  const closingPane =
    closing?.paneId === undefined ? undefined : shell.workspace.terminal(closing.paneId);
  const infoTab = sessionInfo === undefined ? undefined : tabs.find((t) => t.id === sessionInfo);
  const shareTab = sharing === undefined ? undefined : tabs.find((t) => t.id === sharing);
  return (
    <>
      {closing &&
        closingTab &&
        (closing.prompt ? (
          createPortal(
            <div className="tm-sheet-scrim bg-transparent" {...{ [LAYER_ATTR]: "" }}>
              <PromptDialog prompt={closing.prompt.prompt} onAnswer={closing.prompt.answer} />
            </div>,
            document.body,
          )
        ) : (
          <Dialog
            size="sm"
            className="tm-workspace-dialog"
            destructive={closing.impact.defaultAction !== "detach"}
            title={
              closing.paneId !== undefined
                ? `Close the ${paneLabel(closingPane)} pane?`
                : closing.also?.length
                  ? `Close ${closing.also.length + 1} tabs?`
                  : `Close ${names.get(closingTab.id) || "Terminal"}?`
            }
            description={shell.tabs.placeLabel(closingTab)}
            onClose={() => {
              if (!closing.ending) void shell.tabs.answerCloseTab("cancel");
            }}
            footer={
              closing.impact.detaches ? (
                <>
                  <Button
                    disabled={closing.ending === true}
                    data-autofocus={closing.impact.defaultAction === "cancel" ? true : undefined}
                    onClick={() => void shell.tabs.answerCloseTab("cancel")}
                  >
                    Cancel
                  </Button>
                  <Button
                    busy={closing.ending === true}
                    onClick={() => void shell.tabs.answerCloseTab("end")}
                  >
                    End process
                  </Button>
                  <Button
                    variant="primary"
                    disabled={closing.ending === true}
                    data-autofocus={closing.impact.defaultAction === "detach" ? true : undefined}
                    onClick={() => void shell.tabs.answerCloseTab("detach")}
                  >
                    Detach
                  </Button>
                </>
              ) : (
                <>
                  <Button data-autofocus onClick={() => void shell.tabs.answerCloseTab("cancel")}>
                    Cancel
                  </Button>
                  <Button
                    variant={
                      closing.impact.ends || closing.impact.closesPort ? "danger" : "primary"
                    }
                    onClick={() =>
                      void shell.tabs.answerCloseTab(closing.impact.ends ? "end" : "close")
                    }
                  >
                    {closing.impact.ends
                      ? "End process"
                      : closing.impact.closesPort
                        ? "Close port"
                        : closing.paneId === undefined
                          ? "Close tab"
                          : "Close pane"}
                  </Button>
                </>
              )
            }
          >
            {closing.impact.lines.map((line) => (
              <p key={line}>{line}</p>
            ))}
          </Dialog>
        ))}
      {infoTab && <SessionInfoDialog shell={shell} tab={infoTab} />}
      {shareTab && <ShareDialog shell={shell} tab={shareTab} />}
    </>
  );
}

/** What a pane is called: its title, else what runs in it. O(1). */
function paneLabel(terminal: TerminalController | undefined): string {
  return terminal ? terminal.title || terminal.defaultTitle : "Terminal";
}
