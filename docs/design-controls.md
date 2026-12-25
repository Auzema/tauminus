# Desktop control ownership

Start with the feature caller in the [task guide](desktop-tasks.md).
Use the [generated inventory](component-inventory.md) to find its control,
tests, private wrappers and other consumers, including phone views.
For shared behavior follow the [design standard](design.md).

## Follow a change from caller to owner

Import shared components from [design/index.ts](../apps/desktop/src/design/index.ts).
Use the named modules below for direct imports, including FieldControl,
Textarea, Spinner and icons. Keep private helpers with their parent.
Shared helpers include `focus.ts` for Root and TabDialogs, `dialog-back.ts`
for KeysPage and SnippetsPage, `position.ts` for the shared Host and Agents shell in `sidebar/Flyout.tsx`, `reason.tsx`
for Rail and HostTree, `count.ts` for SyncSettings and SftpPage, and
`cx.ts` for class composition. Paths below start in [desktop source](../apps/desktop/src) and omit
`features/` for feature callers.

Features compose controls and own business state. Shared controls use
[semantic tokens](../apps/desktop/src/design/tokens.css) and
[primitive styles](../apps/desktop/src/design/primitives.css).
Dialog reads [shared language context](../apps/desktop/src/design/language.ts).
The shell supplies the provider. Verify English and Vietnamese actions on
desktop and phone without translating user content.

[ADR 0050](adr/0050-desktop-controls.md) records the reviewed boundaries and
compatibility with #1012. Track maintainer ratification in [#1014](https://github.com/KKloudTarus/tauminus/issues/1014). Follow [#1016](https://github.com/KKloudTarus/tauminus/issues/1016)
for inventory generation and drift checks.

### Shared API review

| Owner and source | Public contract and behavior | Representative callers and checks |
| --- | --- | --- |
| W01 foundations, `tokens.css`, `primitives.css`, `phone.css` | Theme values, type, density, radius, elevation, status, motion, focus and coarse targets. Change defaults centrally. | Settings theme switch and phone host actions. Run `design-rules.test.ts`, `primitives-rules.test.ts` and contrast checks in both themes. |
| W01 Button, IconButton, direct Spinner in `Button.tsx` | Native button props and ref, md/sm, icon, kbd, disabled and reason. Button defaults to secondary, also primary/danger/ghost. Group form buttons outside a dialog with `tm-form-actions` (Changes and Ports) for the same secondary fill and md field height. Small form actions wrap long labels and retain a 32 px minimum. Expanded disclosures keep the chevron beside the label. Busy suppresses activation, sets aria-busy and replaces the icon. IconButton requires label and icon, supports ghost/danger and pressed. Spinner takes className. | `vault/KeysPage` submit, `workspace/TabStrip` actions, `hosts/HostTree` progress. Run `Button.test.tsx`. Verify disabled reasons, repeat clicks and a readable saving label with reduced motion. |
| W01 Field, TextInput, direct FieldControl and Textarea in `Field.tsx` | Field takes label, hint, error and a render function. Spread its id, aria-describedby and aria-invalid onto the actual control. Error is an alert. Use FieldControl for a leading icon. Dialog toolbar search and scope sit on the elevated surface inside tm-dialog-toolbar. A search in the body inherits the same fill as a text field. Native input and textarea forward props and ref, defaulting to text and three rows respectively. | `hosts/AddHostDialog` (Quick connect), `settings-dialog/SettingsDialog` (Search all settings), `vault/KeysPage` (Master password), `settings-dialog/SettingRow`, `inspector/GitDiffTab`. Verify focused search, masked input, an invalid port, numeric input and multiline editing. |
| W01 Checkbox, Radio, RadioGroup, Switch in `Controls.tsx` | Native labeled choices with disabled reason. Checkbox also supports indeterminate. Its 18 px box uses the neutral text and background pair in dark mode and primary and on-primary in light mode. RadioGroup supplies a label and children, radios share a name. Switch takes checked, onChange(boolean), label or aria-label and optional id, disabled and reason. Space and Enter toggle the 38 by 22 px track with an 18 px thumb. | `hosts/AddHostEnvironment`, `files/TransferConflicts`, `settings-dialog/SettingRow`. Run `Controls.test.tsx` including disabled input. |
| W01 Select in `Select.tsx` | Controlled string or undefined, onChange(string), options with value, label, searchLabel, disabled, reason and optional decorative icon. Settings scope and theme marks share the same aria-hidden slot in the trigger and list. Keep names and typeahead textual. Preserve placeholder, describeValue, trigger naming, invalid and description props. Keep active option separate from committed value. | `hosts/AddHostDialog`, `vault/KeysPage`, `files/SftpPane`. Run `Select.test.tsx` and `typeahead.test.ts`. Check portal placement, arrow navigation, Escape and unavailable options. |
| W01 Pill in `Pill.tsx` | Children, icon, optional tip for supplementary context, and tone neutral/ok/warn/err/prod/busy. Default height 18px with 6px horizontal padding. Keep a readable label independent of color. | `hosts/HostTree`, `mobile/PhoneHostCards` and `settings-dialog/HookEntries`. Check unknown, warning, tooltip and production states. |
| W01 Dialog in `Dialog.tsx`, W08 sizing | sm/confirmation/md/lg/palette, center/top anchor, title or label, description, children, footer, bare and destructive modes. Use `navigation` for tabs that stay fixed between the header and scrolling body, as in Add host. Preserve onClose, dirty, dismissBlocked, leaveRef, returnFocusRef, portalRoot, onOpenerDoubleClick, compact and Back callbacks, label and block reason. | `hosts/AddHostDialog` and `settings-dialog/SettingsDialog`. Run `Dialog.test.tsx` and `focus.test.tsx`. Check blocked close, nested confirmation, focus return and small screens. The 464 px confirmation size fits multiline paste. Keep the paste target and warning visible, with Cancel focused. |
| W02 Sheet in `Sheet.tsx` | Left/right/bottom, label, children and onClose. Keep overlay dismissal independent of persisted sidebar state. | `app/Frame`, `app/ResponsiveFrame`, `agents/PhoneAgentRow`. Check touch dismissal and restored focus. |
| W01 Menu and useMenu in `Menu.tsx` | Label, x/y, opener, onClose(refocus), focusDisabled, refocusOnOutside, headings, separators and items with icon, label, run, reason, hint, descriptionId, danger, quiet (muted text), expanded, toggled, checked, kbd or submenu. Keep actions on one line with shortcuts at the right. Arrow keys reach disabled rows. Hover for 800 ms, focus with the keyboard or tap to read the full reason. Escape dismisses help and closes the current menu level together. Use `MenuItem.shortReason` for concise hints such as `2+ panes` in Pane layout. Keep the full reason for screen readers and keyboard focus. Compact menus keep touch targets on coarse pointers. A submenu replaces the current level and tracks live entries by its unique label. Use triggerProps for rows and buttonProps for buttons. | `hosts/HostTree`, `workspace/TabStrip`. Open with Shift+F10 or the menu button, pass at.opener and close(true) on Escape. Check actual focus after dismissal in `Menu.test.tsx` and the host tree. |
| W06 TooltipLayer in `Tooltip.tsx` | Document-level data-tip, data-reason, data-kbd and icon button accessible name fallback. | `app/Root` mounts once. Check 800 ms hover in `Tooltip.test.tsx`. Verify exit cancellation, immediate keyboard help and first Escape inside a popup. |
| W01 ToastProvider and useToast in `Toast.tsx` | Pass the message and options through `Workbench.toast` or `useToast`. Info starts with text, ok uses a muted check and error uses an alert with recovery text. Errors persist unless given a duration. Hover or focus pauses dismissal. One optional action supplies label/run. | `app/Root`. Verify error recovery with the real operation's result. A notification alone cannot demonstrate success. |
| W05/W06 direct WindowedRows in `WindowedRows.tsx` | rows, scroller, estimatedRowHeight, activeIndex and renderRow. Retain focused controls and active selection when windowing. | `inspector/ChangesPanel` and `app/Palette`. Check keyboard selection through scrolling and rerun both list budgets after density changes. |
| W01 direct `icons.tsx`, `BrandMark.tsx`, `brand.ts` | Semantic exports default to 16 px and aria-hidden. BrandMark takes mark and size. AgentIcon and ShellIcon resolve agent or name with fallback. | `workspace/TabStrip` imports IconProps. `agents/AgentsRegion`, `hosts/HostToolsDialog` and `app/PhoneFrame` request weights. Check active, favorite, unknown and branded states and `brand.test.ts`. |

### Form composition

Use `tm-form-dialog` on Dialog for a 588 px form with a 36 px validation
reserve. AddHostDialog uses `tm-connection-dialog` for its grouped form.
ProjectDialog uses `tm-form-stacked` when adding a project. At a dialog
viewport height of 742 px the description stacks below the heading and
editable labels use the primary text color. The Host caption stays muted.
Compact full-screen dialogs must respect safe-area insets after resizing.
Verify both themes in `connection-geometry.spec.ts` and compact insets in
`phone-frame.spec.ts`. The caller owns listing state, edits and retries.

## Feature boundaries and replacement checks

See the [adoption ledger](https://github.com/KKloudTarus/tauminus/issues/1013#issuecomment-7861292476)
for historical ownership and the [merged changes](https://github.com/KKloudTarus/tauminus/pull/1027/files)
for removals in SSH prompts and workspace tabs.

Use these boundaries when replacing a local control. Record affected
callers, removals and exceptions in the [change review](desktop-review.md).

- **Icons.** The registry owns IconProps (SVG attributes, size, regular,
  bold or fill weight and mirrored panels). Preserve explicit accessible
  attributes, bold phone selection, filled favorites, status dots and
  origin marks. When integrating [#1012](https://github.com/KKloudTarus/tauminus/pull/1012), verify its pending Antigravity executable lookup and attribution.
  Use [FileIcon](../apps/desktop/src/design/FileIcon.tsx) for basenames
  with extensions. fileMark checks test suffixes before languages and
  falls back to a generic Catppuccin mask. Update the source notice and
  [resolver tests](../apps/desktop/src/design/FileIcon.test.ts) together.
  Check 16 px marks in Files, editor tabs, Changes, SFTP, conflicts and
  preview fallbacks. Callers own Git decorations, capabilities and actions.
- **Shell.** RegionHead, TabStrip and Inspector share header height.
  PaneTree owns clipping, layout, resize and pane identity. Check launcher
  alignment through overflow, custom themes, forced colors, coarse pointers
  and [Git navigation](../apps/desktop/e2e/changes-panel.spec.ts) with and
  without Changes. Keep title width stable when tab actions appear.
  Preserve unseen labels and sensitive warnings.
- **Search and menus.** Share leading icons, clear actions, placeholders
  and keycaps. Keep query parsing, shell passthrough and results local.
  Check HostFlyout and HostTree hook users alongside direct Menu callers.
  Preserve tooltip newlines and wrap long reasons at minimum width.
- **Pane status.** Connecting, recording, broadcast and hidden markers
  share height, padding and radius. Preserve output and restore button
  semantics and data-block-obstacle for FindBar. Panes own collisions.
  Run PaneTree and FindBar tests with tiny panes and simultaneous warnings.
  Verify live recording and broadcast separately.
- **Forms.** Settings uses a bare desktop Dialog toolbar and compact Back
  header. Check weight 500 on field labels and inactive Settings links,
  16 px between Settings groups and 6 px above and below menu separators
  and the Files root. Dim Inspector tools only at rest. Preserve autocomplete, refs, named selects, protected SSH input
  and the SlotSource help button beside its reference field. Keep draft
  validation and submission repository-specific. Use neutral and err Pills
  for off and bad states, warn with help for unconfirmed hook ownership,
  and Chip for literal code. Follow the [field exercise](desktop-tasks.md#shared-field-exercise).
- **Files.** Keep import parsing, file access, endpoint identity, transfer
  behavior and flex constraints local. Check rename and restart inputs at
  both endpoint widths and target selection in snippets and SFTP.
