# Desktop control ownership and migration

This is the W00 review map for [#1013](https://github.com/KKloudTarus/tauminus/issues/1013)
on `94b6def6afbbeca9811d505b7056a967562864e6`. See the [design standard](design.md)
and [proposed boundary decision](adr/0050-desktop-controls.md). The contracts
below describe source inspection. The migration and evidence columns are
open work. Architecture review, measured baseline and caller reconciliation
are required before migration. No visual or runtime approval is implied.

The [revised desktop contract](https://github.com/KKloudTarus/tauminus/issues/1013#issuecomment-7861456892)
uses [semantic tokens](../apps/desktop/src/design/tokens.css) and
[shared control styles](../apps/desktop/src/design/primitives.css).
Use `--tm-row-radius` (5 px) for tree rows, menu items and options,
`--tm-radius` (6 px) for compact icon buttons, `--tm-field-radius`
(7 px) for fields, tabs, search and Settings navigation,
`--tm-popover-radius` (9 px) for menus and lists and
`--tm-dialog-radius` (14 px) for standard dialogs. Field labels and inactive
Settings navigation use weight 500. Keep 16 px between adjacent Settings
row groups and 6 px above and below menu separators and the Files root.
Dim Inspector tools only at rest.

RegionHead, TabStrip and Inspector share `--tm-header-height`.
PaneTree owns clipping with `--tm-workspace-radius` and `--tm-split-radius`.
Keep the 36 by 32 px launcher aligned as tabs overflow.
Run [desktop geometry](../apps/desktop/e2e/layout.spec.ts) at both reference
sizes and themes. Test changes to these roles against custom themes,
coarse pointers and forced colors too. Recheck Files and Ports without
Changes, and run [Git navigation](../apps/desktop/e2e/changes-panel.spec.ts)
on a verified repository.

## Follow a change from caller to owner

Paths start in [desktop source](../apps/desktop/src). Feature paths below
omit `features/`. The [design directory](../apps/desktop/src/design) owns
the controls. Import through [the public exports](../apps/desktop/src/design/index.ts)
or the indicated source module for symbols outside that list. Treat local
helpers as private. The examples identify regression routes. Use the W11
source inventory for the complete caller list, including phone consumers.
Record each caller's replacement, deletion or reviewed exception in its PR.

One current dependency runs in the opposite direction. `design/Dialog.tsx`
reads `useUiText` from `app/language.ts`. W01 should move the existing pure
language context and hook into the shared layer, update every importer and
verify the same English and Vietnamese action names on desktop and phone.
Keep the provider in the shell and user content outside translation.

### Shared API review

Keep the named exports in `design/icons.tsx`. Define `IconProps` locally
with native SVG attributes, optional numeric or CSS `size` (default 16),
`weight` limited to regular, bold or fill, and optional `mirrored` for the
right panel. Preserve decorative defaults and explicit accessible attributes.
Map bold phone selection and filled favorites to supported glyphs. Keep
state dots and the TabStrip origin marks distinct. Verify every export with
its callers before removing the vendor type. Track `useMenu` consumers
including HostFlyout and HostTree separately from direct Menu renderers.

Review against #1012 at `d8680eb4` and refresh the comparison when it moves.
Preserve disabled Choice change suppression and its enabled callback tests,
tooltip newlines and long-word wrapping, and Antigravity executable lookup
and attribution in the brand registry if that change lands. Keep the
registry separate from general controls. Recheck disabled input with
keyboard and pointer, long reasons at minimum width, and path-based marks.

In W09, remove the duplicate compact height and font rules from
`.sftp-edit .tm-input` and `.sftp-restart .tm-input` in `files/sftp.css`.
Use one shared compact field treatment and leave flex constraints with
the caller. Verify rename and restart input at both endpoint widths.

| Owner and source | Existing inputs and behavior to preserve | Representative callers and checks |
| --- | --- | --- |
| W01 foundations, `tokens.css`, `primitives.css`, `phone.css` | Theme values, type, density, radius, elevation, status, motion, focus and coarse targets. Change defaults centrally. | Settings theme switch and phone host actions. Run `design-rules.test.ts`, `primitives-rules.test.ts` and contrast checks in both themes. |
| W01 Button, IconButton, direct Spinner in `Button.tsx` | Native button props and ref, md/sm, icon, kbd, disabled and reason. Button defaults to secondary, also primary/danger/ghost. Group form buttons outside a dialog with `tm-form-actions` (Changes and Ports) for the same secondary fill and md field height. Small form actions wrap long labels and retain a 32 px minimum. Expanded disclosures keep the chevron beside the label. Busy suppresses activation, sets aria-busy and replaces the icon. IconButton requires label and icon, supports ghost/danger and pressed. Spinner takes className. | `vault/KeysPage` submit, `workspace/TabStrip` actions, `hosts/HostTree` progress. Run `Button.test.tsx`. Verify disabled reasons, repeat clicks and a readable saving label with reduced motion. |
| W01 Field, TextInput, direct Textarea in `Field.tsx` | Field takes label, hint, error and a render function. Spread its id, aria-describedby and aria-invalid onto the actual control. Error is an alert. Use FieldControl for a leading icon. Dialog toolbar search and scope sit on the elevated surface inside tm-dialog-toolbar. A search in the body inherits the same fill as a text field. Native input and textarea forward props and ref, defaulting to text and three rows respectively. | `hosts/AddHostDialog` (Quick connect), `settings-dialog/SettingsDialog` (Search all settings), `vault/KeysPage` (Master password), `settings-dialog/SettingRow`, `inspector/GitDiffTab`. Verify focused search, masked input, an invalid port, numeric input and multiline editing. |
| W01 Checkbox, Radio, RadioGroup, Switch in `Controls.tsx` | Native labeled choices with disabled reason. Checkbox also supports indeterminate. Its 18 px box uses the neutral text and background pair in dark mode and primary and on-primary in light mode. RadioGroup supplies a label and children, radios share a name. Switch takes checked, onChange(boolean), label or aria-label and optional id, disabled and reason. Space and Enter toggle the 38 by 22 px track with an 18 px thumb. | `hosts/AddHostEnvironment`, `files/TransferConflicts`, `settings-dialog/SettingRow`. Run `Controls.test.tsx` including disabled input. |
| W01 Select in `Select.tsx` | Controlled string or undefined, onChange(string), options with value, label, searchLabel, disabled, reason and optional decorative icon. Settings scope and theme marks share the same aria-hidden slot in the trigger and list. Keep names and typeahead textual. Preserve placeholder, describeValue, trigger naming, invalid and description props. Keep active option separate from committed value. | `hosts/AddHostDialog`, `vault/KeysPage`, `files/SftpPane`. Run `Select.test.tsx` and `typeahead.test.ts`. Check portal placement, arrow navigation, Escape and unavailable options. |
| W01 Pill in `Pill.tsx` | Children, icon, optional tip for supplementary context, and tone neutral/ok/warn/err/prod/busy. Default height 18px with 6px horizontal padding. Keep a readable label independent of color. | `hosts/HostTree`, `mobile/PhoneHostCards` and `settings-dialog/HookEntries`. Check unknown, warning, tooltip and production states. |
| W01 Dialog in `Dialog.tsx`, W08 sizing | sm/confirmation/md/lg/palette, center/top anchor, title or label, description, children, footer, bare and destructive modes. Preserve onClose, dirty, dismissBlocked, leaveRef, returnFocusRef, portalRoot, onOpenerDoubleClick, compact and Back callbacks, label and block reason. | `hosts/AddHostDialog` and `settings-dialog/SettingsDialog`. Run `Dialog.test.tsx` and `focus.test.tsx`. Check blocked close, nested confirmation, focus return and small screens. The 464 px confirmation size fits Herdr and multiline paste. Keep the paste target and warning visible, with Cancel focused. |
| W02 Sheet in `Sheet.tsx` | Left/right/bottom, label, children and onClose. Keep overlay dismissal independent of persisted sidebar state. | `app/Frame`, `app/ResponsiveFrame`, `agents/PhoneAgentRow`. Check touch dismissal and restored focus. |
| W01 Menu and useMenu in `Menu.tsx` | Label, x/y, opener, onClose(refocus), focusDisabled, refocusOnOutside, headings, separators and items with icon, label, run, reason, hint, descriptionId, danger, expanded, toggled, checked, kbd or submenu. Use `disabledReason="tooltip"` for tab, launcher and project actions. This keeps disabled items reachable with arrows on desktop, preserves their accessible descriptions and shortcuts, and shows the reason after 800 ms hover or immediately on keyboard focus. Escape dismisses help first. Touch and hybrid devices keep inline reasons. Compact menus keep touch targets on coarse pointers. A submenu replaces the current level and tracks live entries by its unique label. Use triggerProps for rows and buttonProps for buttons. | `hosts/HostTree`, `workspace/TabStrip`. Open with Shift+F10 or the menu button, pass at.opener and close(true) on Escape. Check actual focus after dismissal in `Menu.test.tsx` and the host tree. |
| W06 TooltipLayer in `Tooltip.tsx` | Document-level data-tip, data-reason, data-kbd and icon button accessible name fallback. | `app/Root` mounts once. Update `Tooltip.test.tsx` from 350 to 800 ms hover. Verify exit cancellation, immediate keyboard help and first Escape inside a popup. |
| W01 ToastProvider and useToast in `Toast.tsx` | Message, kind info/ok/error, optional duration and action with label/run. Hover or focus pauses dismissal. Errors persist by default. | `app/Root`. Verify error recovery with the real operation's result. A notification alone cannot demonstrate success. |
| W05/W06 direct WindowedRows in `WindowedRows.tsx` | rows, scroller, estimatedRowHeight, activeIndex and renderRow. Retain focused controls and active selection when windowing. | `inspector/ChangesPanel` and `app/Palette`. Check keyboard selection through scrolling and rerun both list budgets after density changes. |
| W01 direct `icons.tsx`, `BrandMark.tsx`, `brand.ts` | Semantic exports default to 16 px and aria-hidden. BrandMark takes mark and size. AgentIcon and ShellIcon resolve agent or name with fallback. | `workspace/TabStrip` imports IconProps. `agents/AgentsRegion`, `hosts/HostToolsDialog` and `app/PhoneFrame` request weights. Check active, favorite, unknown and branded states and `brand.test.ts`. |

## Migration and removal ledger

1. **W00 before W01.** Review the proposed dependency direction and API
   impact with architecture owners. Reconcile [#1012](https://github.com/KKloudTarus/tauminus/pull/1012)
   against `Controls.tsx`, `Controls.test.tsx`, `brand.ts`, `brand.test.ts`
   and `primitives.css` at integration. Rerun shared tests and regenerate
   callers after either branch lands. W11 records ownership and W12 checks
   imports, cycles, production reachability and rule failures throughout.
2. **W01 fields and choices.** Move the Settings treatment into the shared
   input and select rules. Remove competing focus borders in
   `primitives.css`, `.tm-set-search` in `settings-dialog/settings-dialog.css`
   and `.tm-tunnel-form` in `forwards/tunnels.css`. Preserve container
   widths. For one field change compare computed fill, caret, keyboard
   outline and bounds before and after focus in Add host Port,
   Settings search and Vault Repeat it. Exercise `AddHostDialog.test.tsx`,
   `SettingsDialog.test.tsx` and `KeysPage.test.tsx` plus rendered checks.
   Keep secrets out of captures.
3. **W01 icons.** Replace the vendor IconProps re-export with the reviewed
   set of caller props. Resolve weight uses by semantic state. Route
   controls and folders through Hugeicons. Use [FileIcon](../apps/desktop/src/design/FileIcon.tsx)
   for file names. Pass a base name, including its extension. The shared
   `fileMark` resolver selects a bundled Catppuccin mask and theme token.
   A test suffix precedes the language rule. An unknown name gets the
   generic file mark. Git decorations, file capabilities and open actions
   remain with the caller. When adding a glyph, update the source notice
   and [resolver cases](../apps/desktop/src/design/FileIcon.test.ts).
   Delete the old lookup and previous icon imports, dependency and lint
   assumptions together. Cover Files, editor tabs, Changes, SFTP,
   conflicts and preview fallbacks with the same 16 px marks. Check
   fallback, attribution, bundle contents and independent Git colors.
4. **W02 then W03 through W06.** Keep resizing, layout and pane identity in
   the shell. Replace `app/styles.css` palette button visual overrides with
   shared search and keycap styling. Share leading icon, clear affordance
   and placeholder treatment with Settings and Files. Keep query parsing,
   shell passthrough and list ownership local. Remove the redundant
   unseen dot in Agents and production tag in `workspace/TabStrip`.
   Preserve unseen labels and mandatory sensitive warnings. Keep tab
   action reveal and stable title width in the tab composition. Migrate
   `inspector/PullRequestDraft` native text controls to Field inputs while
   keeping validation and submission scoped to the repository.
5. **W04 status proof.** Replace separate utility geometry on
   `terminal/TerminalView` connecting and recording indicators and
   `workspace/PaneTree` broadcast and hidden markers with one shared
   geometry rule. Preserve output versus restore button semantics,
   data-block-obstacle and the selectors used by `terminal/FindBar` and
   `terminal/find.css`. Position and collision handling stay with panes.
   Compare measured height, padding and radius for all four, then exercise
   tiny panes, simultaneous warnings and Find with `PaneTree.test.tsx`,
   `FindBar.test.tsx` and real recording and broadcast.
6. **W07 through W09 after reviewed W01 contracts.** Settings uses the bare
   desktop Dialog slot for its scope, search and Close controls. Compact
   mode retains the standard back header. Search and password inputs in
   `vault/KeysPage` and `sync/SyncSettings` share FieldControl with Add Host.
   Field owns the labels and ids in both forms. Preserve autocomplete, refs,
   errors and select names. The local SlotSource label still pairs its
   separate help button with the reference field. Migrate
   `hosts/HostEditForm` including SelectField separately.
   Settings and Sync use the shared Pill. The off and bad states map to
   neutral and err. Keep ok and warn, including the unconfirmed hook
   ownership tip. The unused info style was removed. Keep Chip for literal
   code values. Replace `ssh/PromptDialog`'s private Button,
   preserving submit, focus and protected input. Reserve validation
   space in shared dialog layout and test W08 dimensions separately.
   Review native CSV mapping in `hosts/FileImportForm` against Select.
   Keep file access and import parsing local. Consolidate target selection
   across `snippets/term-tools.css` and `files/sftp.css`, removing per-page
   icon sizing and disabled styling. Retain endpoint identity and transfers.
7. **W10 sign-off.** Resolve every remaining inventory entry against its
   owner, review the final graph, shipped chunks and used glyphs, and link
   before/after evidence, reviewers and any approved exceptions on the EPIC.
   Run phone regressions and all platform gates on the integrated revision.
