// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useRef, useState } from "react";
import { IconButton } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";

import { Folder, More, TerminalMark, Warning } from "@/design/icons.tsx";
import { useMenu } from "@/design/Menu.tsx";

import type { HostNode } from "@/features/hosts/host-tree.ts";
import { type MenuPresentation, PLACE_LABEL } from "@/features/hosts/HostTree.tsx";
import { TabRenameField } from "@/features/workspace/TabActions.tsx";
import type { ProjectView } from "@/ipc/index.ts";

import { type FlyoutEntry, hostState } from "./rail.ts";

import { Flyout } from "./Flyout.tsx";

export interface HostFlyoutProps {
  host: HostNode;
  /** The rail button that opened it: the flyout sits beside it and gives it focus back. */
  opener: HTMLElement;
  entries: readonly FlyoutEntry[];
  activeTab: string | undefined;
  selectedProject: string | undefined;
  /** What the projects are doing when they are not in, shown above the list. */
  projectsNote: string | undefined;
  titleOf: (tabId: string) => string;
  /** The host's operating system mark, shown before its name. */
  hostMark?: ReactNode;
  /** A project row's icon, as the tree shows it; the folder icon without one. */
  renderProjectIcon?: (project: ProjectView) => ReactNode;
  /** A tab row's icon, such as its agent's mark; the terminal icon without one. */
  renderTabIcon?: (tabId: string) => ReactNode;
  onPickProject: (project: ProjectView) => void;
  onPickTab: (tabId: string) => void;
  renderProjectMenu?: (project: ProjectView, menu: MenuPresentation) => ReactNode;
  renderTabMenu?: (tabId: string, menu: MenuPresentation, rename: () => void) => ReactNode;
  onRenameTab?: (id: string, name: string) => void;
  /** Shows the full sidebar: the tree, or a narrow window's sheet. */
  onPin: () => void;
  /** `refocus` is true when focus should go back to the opener. */
  onClose: (refocus: boolean) => void;
  /**
   * Called when the flyout goes away while it holds focus and nothing else
   * took it, such as when its host leaves the rail.
   */
  onFocusLost?: () => void;
}

/**
 * One host's projects and tabs beside its rail button (spec 7.4-R6). It is
 * a dialog the size of its list, clamped 8 px inside the window and kept
 * there as the window or its content resizes. Focus starts on the first row; Up, Down,
 * Home and End move it, Tab stays inside. Escape closes and gives the
 * opener focus back; a press outside closes it. Picking a row closes it.
 */
export function HostFlyout({
  host,
  opener,
  entries,
  activeTab,
  selectedProject,
  projectsNote,
  titleOf,
  hostMark,
  renderProjectIcon,
  renderTabIcon,
  onPickProject,
  onPickTab,
  renderProjectMenu,
  renderTabMenu,
  onRenameTab,
  onPin,
  onClose,
  onFocusLost,
}: HostFlyoutProps) {
  return (
    <Flyout
      label={`${host.label} projects and tabs`}
      opener={opener}
      onClose={onClose}
      onFocusLost={onFocusLost}
      onPin={onPin}
      heading={
        <>
          {host.gone !== undefined ? <Warning className="shrink-0 text-error" /> : hostMark}
          <strong className="min-w-0 flex-1 truncate font-medium">{host.label}</strong>
          <span className="shrink-0 text-xs text-faint">{hostState(host)}</span>
        </>
      }
    >
      {(menuId) => (
        <>
          {projectsNote && (
            <output className="block px-2 py-1.5 text-[12px] text-faint">{projectsNote}</output>
          )}
          {entries.length === 0 ? (
            <p className="px-2 py-1.5 text-faint">No projects or tabs on {host.label}.</p>
          ) : (
            <ul className="flex flex-col">
              {entries.map((entry) => (
                <li
                  key={entry.kind === "project" ? `p:${entry.project.id}` : `x:${entry.place}`}
                  className="flex flex-col"
                >
                  {entry.kind === "project" ? (
                    <FlyoutRow
                      menuId={menuId}
                      label={entry.project.name}
                      current={
                        selectedProject === entry.project.id &&
                        !entry.tabs.some((t) => t.id === activeTab)
                      }
                      // One row fills, as in the docked tree: the project
                      // only while none of its tabs is the one showing.
                      selected={
                        selectedProject === entry.project.id &&
                        !entry.tabs.some((t) => t.id === activeTab)
                      }
                      onPick={() => onPickProject(entry.project)}
                      {...(renderProjectMenu && {
                        menu: (props: MenuPresentation) => renderProjectMenu(entry.project, props),
                      })}
                    >
                      {renderProjectIcon?.(entry.project) ?? (
                        <Folder className="shrink-0 text-muted" />
                      )}
                      <span className="min-w-0 flex-1 truncate font-medium">
                        {entry.project.name}
                      </span>
                      {entry.tabs.length > 0 && (
                        <span className="shrink-0 text-[12px] text-faint" aria-hidden="true">
                          {entry.tabs.length}
                        </span>
                      )}
                    </FlyoutRow>
                  ) : (
                    <span className="tm-flyout-place">{PLACE_LABEL[entry.place]}</span>
                  )}
                  {entry.tabs.length > 0 && (
                    <ul className="flex flex-col">
                      {entry.tabs.map((tab) => (
                        <li key={tab.id} className="flex flex-col">
                          <FlyoutRow
                            menuId={menuId}
                            label={titleOf(tab.id) || "Terminal"}
                            current={tab.id === activeTab}
                            selected={tab.id === activeTab}
                            tab
                            onPick={() => onPickTab(tab.id)}
                            {...(renderTabMenu && {
                              menu: (props: MenuPresentation, rename: () => void) =>
                                renderTabMenu(tab.id, props, rename),
                            })}
                            {...(onRenameTab && {
                              onRename: (name: string) => onRenameTab(tab.id, name),
                            })}
                          >
                            {renderTabIcon?.(tab.id) ?? (
                              <TerminalMark className="shrink-0 text-muted" />
                            )}
                            <span className="min-w-0 flex-1 truncate">
                              {titleOf(tab.id) || "Terminal"}
                            </span>
                          </FlyoutRow>
                        </li>
                      ))}
                    </ul>
                  )}
                </li>
              ))}
            </ul>
          )}
        </>
      )}
    </Flyout>
  );
}

function FlyoutRow({
  menuId,
  label,
  current,
  selected,
  tab = false,
  onPick,
  menu,
  onRename,
  children,
}: {
  menuId: string;
  label: string;
  current: boolean;
  selected: boolean;
  tab?: boolean;
  onPick: () => void;
  menu?: (props: MenuPresentation, rename: () => void) => ReactNode;
  onRename?: (name: string) => void;
  children: ReactNode;
}) {
  const actions = useMenu();
  const button = useRef<HTMLButtonElement>(null);
  const [renaming, setRenaming] = useState(false);
  return (
    <div data-flyout-item className="tm-flyout-item group flex min-w-0 items-center">
      {renaming ? (
        <TabRenameField
          className="ml-7 w-full"
          initial={label}
          onDone={(name, unchanged) => {
            if (name !== undefined && !unchanged) onRename?.(name);
            setRenaming(false);
            requestAnimationFrame(() => {
              if (document.activeElement === document.body) button.current?.focus();
            });
          }}
        />
      ) : (
        <button
          ref={button}
          type="button"
          data-flyout-row
          aria-current={current ? "true" : undefined}
          className={cx("tm-flyout-row min-w-0", selected && "is-selected", tab && "tm-flyout-tab")}
          onClick={onPick}
          {...(menu && actions.triggerProps)}
          onKeyDown={(event) => {
            if (event.key === "F2" && onRename) {
              event.preventDefault();
              setRenaming(true);
            } else if (menu) actions.triggerProps.onKeyDown(event);
          }}
        >
          {children}
        </button>
      )}
      {menu && (
        <IconButton
          size="sm"
          label={`More actions for ${label}`}
          icon={<More />}
          data-row-action
          className="shrink-0 opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 aria-expanded:opacity-100 pointer-coarse:opacity-100"
          {...actions.buttonProps}
        />
      )}
      {menu &&
        actions.at &&
        menu(
          {
            id: menuId,
            focusDisabled: true,
            x: actions.at.x,
            y: actions.at.y,
            label: `Actions for ${label}`,
            opener: actions.at.opener,
            onClose: (refocus) => {
              actions.close(false);
              if (refocus) {
                actions.at?.opener
                  .closest("[data-flyout-item]")
                  ?.querySelector<HTMLElement>("[data-flyout-row]")
                  ?.focus();
              }
            },
          },
          () => setRenaming(true),
        )}
    </div>
  );
}
