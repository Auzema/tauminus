# Find a desktop control by task

Search this page by action, accessible name, workstream or view number.
The first link in each row opens the production caller in its owning area.
Use the component inventory to follow shared controls to other callers,
including phone views. Check the [design standard](design.md) and
[#1013](https://github.com/KKloudTarus/tauminus/issues/1013) for the target.
Update the affected rows in the same change as the caller.

Tests below are starting points. The last two columns track evidence
independently. **Open** means the specified comparison still needs a run
and a link to results for the reviewed revision. A test name alone gives
no assurance that all the target states exist. Record missing assertions
and unavailable environments in the [review record](desktop-review.md).

## Run a route

Follow [setup](../CONTRIBUTING.md) and the [browser test guide](../apps/desktop/e2e/README.md).
From the repository root, substitute the linked test path relative to
`apps/desktop` in the corresponding command.

```sh
pnpm --filter @tauminus/desktop e2e e2e/tree-menus.spec.ts --workers=1 --retries=0
pnpm --filter @tauminus/desktop exec vitest run src/features/agents/AgentsRegion.test.tsx
pnpm --filter @tauminus/desktop dev:e2e
```

For interactive fixture checks open the printed URL at `/`. For a seeded
test use its Playwright setup and add `--headed` to the first command.
The browser uses in-memory adapters. Repeat live steps on the packaged
desktop with an isolated profile, disposable projects and approved test
hosts. Record the exact build and OS. Keep passwords, keys, private paths
and terminal contents out of evidence.

## Navigation and work

| Task and caller | Steps and expected result | Test to extend | Fixture | Live |
| --- | --- | --- | --- | --- |
| W02 · 01, 20, 23 · [app Frame](../apps/desktop/src/app/Frame.tsx) sidebar buttons and resize handles | Toggle each side, drag to minimum, collapse and restart. Check the gray buttons, glyph and expanded state, independent widths, anchored headings and unclipped status bar. | [Layout](../apps/desktop/e2e/layout.spec.ts), [Inspector layout](../apps/desktop/e2e/inspector-layout.spec.ts) | Open | Open |
| W03 · 01, 25d · [hosts HostTree](../apps/desktop/src/features/hosts/HostTree.tsx) Menu | Search, reveal and favorite a host. On Home press Shift+F10 then End. Remove from workspace should explain “Home holds This computer's shells”. Enter leaves the menu open. Escape returns focus to Home. Check stale and disconnected rows separately. | [Tree menus](../apps/desktop/e2e/tree-menus.spec.ts) | Open | Open |
| W03 · 15, 21, 22, 25d · [agents AgentsRegion](../apps/desktop/src/features/agents/AgentsRegion.tsx) grouping and status | Use 15 sessions across three hosts and all five groups. Toggle host grouping by key and pointer during updates. Compare IDs, counts and unseen order. Hover, scroll and regroup preserve unseen state. Verify exact touch labels, tooltip, stale evidence and Unknown versus Idle. | [Agent rows](../apps/desktop/src/features/agents/AgentsRegion.test.tsx) | Open | Open |
| W03 · 16 · [hosts HerdrAttachDialog](../apps/desktop/src/features/hosts/HerdrAttachDialog.tsx) confirmation | Open an existing agent, then a detached session. Cancel and repeat with confirmation. Verify pane identity and one client for the intended host. Exercise Herdr separately from tmux. | [Agent opening](../apps/desktop/src/features/agents/AgentsRegion.open.test.tsx), [Runtime](../apps/desktop/e2e/runtime.spec.ts) | Open | Open |
| W04 · 01–03 · [workspace TabStrip](../apps/desktop/src/features/workspace/TabStrip.tsx) IconButton and Menu | Open New tab, select the project and hover or focus a tab. Check the 36 × 32 launcher, stationary title, always available Close, reachable More and split or move reasons on constrained sessions. | [Tabs](../apps/desktop/src/features/workspace/TabStrip.test.tsx), [Workspace](../apps/desktop/e2e/workspace.spec.ts) | Open | Open |
| W04 · 14, 23 · [workspace PaneTree](../apps/desktop/src/features/workspace/PaneTree.tsx) handles and [terminal TerminalView](../apps/desktop/src/features/terminal/TerminalView.tsx) status | Split both ways, drag, cancel, maximize and restore under output. Compare 10/2 px corners, 4 px gaps and final grid. Open Find while recording and broadcasting in a tiny pane. Verify protected input stays local, warnings remain visible and skipped targets are identified. | [Panes](../apps/desktop/src/features/workspace/PaneTree.test.tsx), [Broadcast](../apps/desktop/e2e/broadcast.spec.ts), [Recording](../apps/desktop/e2e/recording.spec.ts) | Open | Open |
| W05 · 01, 20, 23, 25a · [inspector Inspector](../apps/desktop/src/features/inspector/Inspector.tsx) Files actions | Filter and collapse the tree, reveal hidden files, locate the open file and copy a spaced path. Verify the root remains visible. For Open in VS Code inspect the actual opened target or unavailable reason. A toast gives insufficient evidence. | [File actions](../apps/desktop/e2e/inspector-file-actions.spec.ts) | Open | Open |
| W05 · 05, 20 · [inspector ChangesPanel](../apps/desktop/src/features/inspector/ChangesPanel.tsx) and [PullRequestDraft](../apps/desktop/src/features/inspector/PullRequestDraft.tsx) | Switch between clean Git, non-Git and unverified projects by tab, menu, keyboard, palette and restore. Check delayed replies, same-project retry and draft isolation. Verify partial staging and both diff layouts. Confirmed non-Git returns to Files and skips Changes. | [Changes](../apps/desktop/e2e/changes-panel.spec.ts), [Inspector](../apps/desktop/src/features/inspector/Inspector.test.tsx) | Open | Open |
| W05 · 06 · [inspector ProjectPorts](../apps/desktop/src/features/inspector/ProjectPorts.tsx) filter and forwarding | Scan, filter, forward a test port, close a tab and stop the tunnel. Confirm target and preview state. Check empty, stale and failed scans and retry. | [Project ports](../apps/desktop/e2e/project-ports.spec.ts) | Open | Open |
| W06 · 02, 04, 22 · [app Palette](../apps/desktop/src/app/Palette.tsx) search and [design TooltipLayer](../apps/desktop/src/design/Tooltip.tsx) | Open with Ctrl+Shift+P or ⌘⇧P. Try empty and long results, wrap selection and inspect disabled reasons. Hover for 800 ms, exit early, then focus by key. Keyboard help appears immediately. First Escape dismisses help, then close and check shell focus and passthrough. | [Palette](../apps/desktop/e2e/command-palette.spec.ts), [Tips](../apps/desktop/src/design/Tooltip.test.tsx) | Open | Open |

## Preferences, connections and transfers

| Task and caller | Steps and expected result | Test to extend | Fixture | Live |
| --- | --- | --- | --- | --- |
| W07 · 07, 24 · [settings-dialog SettingsDialog](../apps/desktop/src/features/settings-dialog/SettingsDialog.tsx) TextInput and Select | Open Settings from the sidebar. Search all settings, switch System, Light and Dark and compare host inheritance. Visit every section and scope. Check the single-line Appearance & Preferences title, restart notice, cancellation and persisted selection after restart. | [Settings](../apps/desktop/e2e/settings.spec.ts) | Open | Open |
| W07 · 08 · [vault KeysPage](../apps/desktop/src/features/vault/KeysPage.tsx) password fields | From Vault in a fresh profile use mismatched dummy values for Master password and Repeat it. Check masking, validation and cancel. Create a disposable vault, lock and unlock, then verify the selected identity remains associated. | [Vault](../apps/desktop/e2e/vault.spec.ts) | Open | Open |
| W08 · 09, 25c · [hosts AddHostDialog](../apps/desktop/src/features/hosts/AddHostDialog.tsx) Field and TextInput | Open Add host. Use Quick connect, invalidate Port, blur and correct it during delayed key resolution. Compare unchanged controls and footer through all transitions. Try Advanced, inherited identity and a failed check. Preserve edits for retry. | [Add host](../apps/desktop/e2e/add-host.spec.ts) | Open | Open |
| W08 · 10, 19 · [hosts FileImportForm](../apps/desktop/src/features/hosts/FileImportForm.tsx) import choices | Switch Create connection and File or cloud. Check sticky choices and SSH config under creation. Map CSV columns, preview duplicates and cancel. Try unavailable providers and partial failure. Explain each skipped selection. | [Imports](../apps/desktop/src/features/hosts/AddHostImport.test.tsx) | Open | Open |
| W08 · 25b · [hosts ProjectDialog](../apps/desktop/src/features/hosts/ProjectDialog.tsx) Folder picker | In the seeded project test press Shift+F10 on dev-box and choose Add project. Check Folder focus and picker stability through loading, invalid path, empty folder, failure and Browse. Preserve edits on recoverable errors. | [Project dialog](../apps/desktop/e2e/project-dialog.spec.ts) | Open | Open |
| W09 · 11–12 · [hosts HostToolsDialog](../apps/desktop/src/features/hosts/HostToolsDialog.tsx) target Select | Choose a saved host and visit Keys & vaults, Tunnels and Terminal tools. Check target name, shared width, snippets, logs and history. A removed target must remain unavailable with a reason. | [Host tools](../apps/desktop/src/features/hosts/HostToolsDialog.test.tsx), [Tunnels](../apps/desktop/e2e/forwards.spec.ts) | Open | Open |
| W09 · 13, 17–18 · [files SftpPane](../apps/desktop/src/features/files/SftpPane.tsx) and [TransferQueue](../apps/desktop/src/features/files/TransferQueue.tsx) | Choose Files on a host, connect Destination and copy from Source. Check conflict, permission error, disconnect, recovery, retry and cancel. Clear completed history during active work. Verify copied bytes, remaining progress, empty text and a flush hover action. | [Files](../apps/desktop/e2e/files.spec.ts), [Transfer queue](../apps/desktop/e2e/transfer-queue.spec.ts) | Open | Open |
| Shared phone controls · [app PhoneFrame](../apps/desktop/src/app/PhoneFrame.tsx) | Cross the frame boundary with unfinished terminal input and host search. Return to desktop. Check touch targets, retained drafts, phone navigation and independent desktop widths. | [Phone frame](../apps/desktop/e2e/phone-frame.spec.ts) | Open | Open |

## Shared field exercise

From a clean checkout find `TextInput` in [Field.tsx](../apps/desktop/src/design/Field.tsx).
Search for `tm-input` in [primitives.css](../apps/desktop/src/design/primitives.css)
and its consumers. Settings search, Add host and Vault use `TextInput`.
Check `FieldControl` for leading icons and the shared `:focus-visible` rule
for keyboard focus. Also search for direct class users. For example,
[HistoryPanel](../apps/desktop/src/features/history/HistoryPanel.tsx) and
[Player](../apps/desktop/src/features/recording/Player.tsx) apply `tm-input`
through a local `FIELD` constant. Check those callers when changing shared CSS.

On an isolated branch make one temporary change to the shared caret
color using a semantic token. Repeat the Settings search, Add host Port
and Vault Repeat it routes above. Compare computed caret color, fill,
outline and field rectangle before focus, with pointer focus and with
keyboard focus in both themes. Expect stable fill and bounds, a visible
caret, distinct keyboard focus and an announced validation error where
applicable. Record overrides or missing coverage at the caller. Remove
the temporary edit after recording the result. Run the three linked tests
and the [phone regression](../apps/desktop/e2e/phone-frame.spec.ts).

For delayed saves enable reduced motion and submit a valid host once.
Inspect [Button](../apps/desktop/src/design/Button.tsx) while pending.
Verify an accessible busy state, a readable saving label and no duplicate
submission. On failure retain edits and allow retry. Record a missing
delay fixture as a gap and repeat against a controlled live target.
