# Design system

## Desktop authority

Use [production controls](design-controls.md) and the [theme tokens](../apps/desktop/src/design/tokens.css)
for desktop UI. The [design README](../apps/desktop/src/design/README.md)
directs contributors to examples and review guidance.

Compare both themes with the [approved views](https://github.com/KKloudTarus/tauminus/issues/1013)
and [December revision](https://github.com/KKloudTarus/tauminus/issues/1013#issuecomment-7861456892).
Use the written transitions for states the images omit. Record discrepancies
and approval on the issue before changing a reference. The [spec](spec.md)
and accepted [ADRs](adr/) govern data, security and lifecycle. Resolve
conflicts before changing behavior. Keep phone navigation separate.

Build desktop controls with the components in `apps/desktop/src/design`.
`design/primitives.css` styles them with the theme values in `design/tokens.css`.
`app/styles.css` exposes those tokens as Tailwind utilities for feature views.

## Tokens

`tokens.css` is the only file that writes a color value. UI colors are oklch
under `--tm-*` names. Terminal colors are hex, since xterm.js reads them for
its WebGL glyph atlas. Light is the default, `.dark` and `.light` force a
theme, and with neither class the system preference decides. The dark theme
is a neutral grey scale with no hue: the window is darkest, then the rail
(header, sidebar, tab strip, Inspector, status bar), then panes and popovers.
The workspace sits on the window color and reaches the status bar.
See [layout rules](#layout-rules) for clipping and spacing.

| Token | Use |
|---|---|
| `--tm-bg`, `--tm-rail`, `--tm-pane`, `--tm-elev` | Surfaces: window, side rail, panes, dialogs and popovers |
| `--tm-select`, `--tm-hover`, `--tm-pressed` | Selected, hovered and pressed rows and controls |
| `--tm-off`, `--tm-stage`, `--tm-scroll`, `--tm-scroll-hover` | Switch off state, canvas behind the terminal, scrollbar thumb |
| `--tm-line`, `--tm-line-strong` | Hairlines; strong for control borders |
| `--tm-text`, `--tm-text2`, `--tm-muted`, `--tm-dim` | Text levels. Text, secondary and muted keep 4.5:1 on every surface; dim, the faint level for disabled text and meta lines, keeps 3:1 |
| `--tm-accent`, `--tm-accent-soft`, `--tm-on-accent` | Selection and links, tint, text on accent |
| `--tm-primary`, `--tm-on-primary` | Primary buttons; hover and press brighten or darken the same color with a filter |
| `--tm-green`, `--tm-amber`, `--tm-red`, `--tm-sky` | State |
| `--tm-prod-fill`, `--tm-prod-soft` | Production hosts only |
| `--tm-red-soft`, `--tm-danger-line`, `--tm-warn-bg`, `--tm-warn-line`, `--tm-close-hover` | Error and warning banners, the close button hover |
| `--tm-status-attention`, `--tm-status-progress`, `--tm-status-completed`, `--tm-status-idle` | Agents list headings (9.2): the attention color, the accent, aqua, grey |
| `--tm-mark-*` | One-color vendor marks: the brand hex, or on the dark theme a lighter tint of the same hue where the hex would not read |
| `--tm-diff-*`, `--tm-git-*`, `--tm-syn-*`, `--tm-fi-*` | Diffs, git status, syntax, file types |
| `--tm-tooltip-bg`, `--tm-tooltip-fg`, `--tm-scrim`, `--tm-elev-1` to `--tm-elev-3`, `--tm-shadow-lg` | Tooltips, modal backdrop, elevation |
| `--tm-radius*`, `--tm-space-*`, `--tm-font-*`, `--tm-fs-*`, `--tm-ctl-h*`, `--tm-dur*` | Scales shared by both themes |
| `--tm-focus-ring` | Keyboard focus outline: 1 px of `--tm-muted` |
| `--tm-fill` | Tinted fill of chips: the text color at 7% |
| `--tm-tl-close`, `--tm-tl-min`, `--tm-tl-zoom`, `--tm-tl-glyph`, `--tm-tl-ring` | macOS traffic lights, the system's colors in both themes |
| `--terminal-*` | xterm.js theme: background, foreground, cursor, selection, 16 ANSI colors |

Use the token name in CSS and the corresponding utility in JSX. For
example, `bg-surface-1` reads `--tm-rail` and `shadow-lg` reads `--tm-shadow-lg`.

Interface font sizes follow `--tm-fs-md` on the root element (13 px by default).
Application zoom scales the main webview once, including terminals.
`data-density` (`compact`, `comfortable`) and `data-motion="reduced"` on the
root change control heights and transition durations. Dialogs, drawers, fields and
buttons take their durations from `--tm-dur` and `--tm-dur-fast`, so the
attribute reaches all of them. Without them the defaults in
`tokens.css` apply.

Keep field fill stable through focus and selection. Show the caret
and a keyboard-only focus cue without moving adjacent content. Selection is
neutral white in dark mode and restrained blue in light mode. Preserve forced
colors. W01 replaces the current icon adapter with Hugeicons for controls and
folders and Catppuccin for file types. W06 changes hover help to 800 ms while
keyboard help stays immediate. W08 owns the fixed dialog measurements and
reserved validation space. Update each implementation rule and its checks in
the owning change.

Fonts are Geist (UI) and JetBrains Mono (code and terminal), bundled through
fontsource, so the app never fetches a font.

Colors and their roles reach Tailwind as `bg-primary`, `bg-hover`,
`bg-stage`, `border-danger-line`, `text-status-attention`, `shadow-elev-2` and
the like, with `bg-tooltip`, `bg-scroll` and `bg-select` for the surface roles. The syntax, file-type, git, diff
and terminal colors are the one group read as plain CSS variables (the editor,
the tree and xterm.js consume them from code), so they have no utility class.
Tailwind's default transition duration and easing are `--tm-dur-fast`
and `--tm-ease`, so `transition-*` utilities follow `data-motion` too. A
component uses a color through `var(--tm-*)`; a named color, a hex or a color
function in a declaration, a custom property or a gradient fails the guard.

The design checks cover tokens, bundled assets and browser behaviour. `src/app/theme-contrast.test.ts` checks the WCAG
contrast of every text token, status color, syntax color and ANSI color, and
that the two copies of each theme match. `src/design/design-rules.test.ts`
fails when another stylesheet writes a color or when a stylesheet or
`index.html` names a font host, including a named color, a `color()` function
or a hex outside `tokens.css`, and when the Tauri CSP loosens `font-src` or
`style-src`. `e2e/design-tokens.spec.ts` reads computed styles for motion,
density and size. A palette change that fails them does not ship.

## Component classes

| Class | What it is |
|---|---|
| `tm-btn`, `tm-btn-primary`, `tm-btn-danger`, `tm-btn-ghost`, `tm-btn-sm` | `Button` and its variants |
| `tm-icon-btn` | `IconButton` with an accessible label |
| `tm-field`, `tm-input` | `Field` around a labelled control and its hint or error, and the input style used by `TextInput` and `Textarea` |
| `tm-select`, `tm-select-list` | `Select` trigger and listbox |
| `tm-dialog`, `tm-dialog-body`, `tm-dialog-foot`, `tm-scrim` | `Dialog` surface, scrolling content, actions and backdrop |
| `tm-sheet`, `tm-sheet-scrim` | `Sheet` edge panel and backdrop |
| `tm-pill`, `tm-pill-prod` | `Pill` status label and its production-host variant |

Utilities override these classes, because Tailwind's utilities layer comes
after the components layer.

## Primitives

`apps/desktop/src/design` holds the components new screens use, styled by
`design/primitives.css` (classes `tm-*`, in the `components` layer). Import shared
primitives from `@/design/index.ts` or their component modules. For example,
`Textarea` comes from `@/design/Field.tsx`. Icons come from `@/design/icons.tsx`, the only
file that imports the icon package (`@hugeicons/core-free-icons`), enforced by oxlint
and `primitives-rules.test.ts`. Add a named glyph to that registry and
export its semantic name through `adapt`. The local `IconProps` accepts native
SVG props, numeric or CSS size (default 16), regular, bold or fill weight
and mirrored direction. Icons default to decorative. Label the control.
Use bold for selected phone navigation and fill for favorites and activity.
Keep the MIT notice in `public/THIRD-PARTY-NOTICES.txt` with the build.
Vendor marks (agent CLIs, operating systems, Git forges and the VS Code project action) come only from
`BrandMark` and `AgentIcon` in `@/design/BrandMark.tsx` and the registry in
`@/design/brand.ts`, which names each file's source. The files are in
`public/logos`. A colored mark loads as an image. A one-color mark paints
through a CSS mask in its `--tm-mark-*` token or the text color, so it follows
the theme. A system, CLI or forge without a mark keeps its generic icon.

| Primitive | Behaviour |
|---|---|
| `Dialog` | Choose a [dialog size](design-controls.md) and use the [shared widths](../apps/desktop/src/design/primitives.css). Focus goes to `data-autofocus` (or a child that took it with `autoFocus`), then the first field, then the primary button. Tab wraps and closing returns focus to the opener, or to the main landmark when the opener is gone. With `dirty`, Escape and Close ask Keep editing or Discard inside the same dialog, and so does a press on the visible scrim. Further presses outside leave the question open. With `destructive`, focus lands on Cancel and Enter is ignored for 300 ms after the dialog opens. A `description` is linked with `aria-describedby`. Only the innermost layer takes Tab and Escape, also when focus fell to the page body, and an input method that is composing keeps its keys. While a layer is open, global shortcuts do not run (`layerOpen()` in `design/focus.ts`). |
| `Sheet` | Edge panel over a scrim with the same focus rules. Not a dialog: a `Dialog` goes full screen on a small window. |
| `Select` | App-drawn listbox. Up and Down wrap, Home and End jump, Enter and Space pick, Escape closes without a change, letters type ahead, disabled options are skipped. |
| `Menu`, `useMenu` | Right-click opens at the pointer; Shift+F10, the Menu key and a button open under the row. Arrows wrap. An unavailable item stays in the menu. Up and Down reach unavailable actions. Hover, focus with the keyboard or tap for the accessible reason. Escape closes the help and the current menu level together. Keep each action on one line. Only Pane layout uses compact pane counts on touch devices. The same button toggles the menu. A menu with no available item takes focus itself so Escape still closes it. A heading starts a named group up to the next heading or separator, and a `head` above the items describes the menu. With `focusDisabled` Home and End stop on unavailable items too, starting on the first item, so each reason is read (24-R4). |
| `TooltipLayer` | One per window, driven by `data-tip`, `data-reason`, `data-kbd` and the `aria-label` of an icon button. Hover waits 800 ms and cancels on exit. Keyboard focus shows help immediately. Appends the reason of an unavailable control. The pointer can move onto the tooltip (150 ms grace) and Escape dismisses it and goes no further, so the first Escape in a dialog hides the tip and the second closes the dialog. |
| `Button`, `IconButton` | `busy` shows the busy mark beside the unchanged text. `disabled` with a `reason` keeps the control (also `Select`, `Switch`, `Checkbox`, `Radio`) focusable with `aria-disabled`; the reason is the tooltip text and the control's `aria-describedby`, and stays out of its accessible name. `IconButton` requires `label`. |
| `Field`, `TextInput`, `Textarea`, `Switch`, `Checkbox`, `Radio`, `RadioGroup`, `Pill`, `ToastProvider` | Label, hint and error wired by id; `role="switch"`; native checkbox and radio; status always in text; `role="status"` and `role="alert"` toasts. |

Enabled buttons, tabs, selectable rows and menu actions inherit the shared pointer cursor from the base layer in `primitives.css`. Use native disabled or ARIA state for unavailable actions. Keep text, drag and resize cursors specific to their interaction.

On a coarse pointer the primitives use `--tm-touch-target` (40 px) for buttons, icon buttons, fields, selects, menu and option rows and choice rows, give the switch a 40 px hit area, and set field text to `--tm-touch-field-text` (16 px).

Menu and Select placement is O(1): they read the anchor and popup sizes once and
clamp the box 8 px inside the window (`design/position.ts`).

## Layout rules

- Chrome is one surface: the title bar, sidebar, tab strip, Inspector and
  status bar share the rail tone (`--tm-rail`) with no dividing lines;
  regions are told apart by tone and space. The sidebar and Inspector edges
  paint nothing on hover, focus or drag; only the cursor changes.
- TextInput, Textarea and Select share `--tm-field-bg` and a transparent
  1 px border. Command search uses `--tm-pane`. At default density single-line
  fields are 34 px high with a 7 px radius. Keep fill and dimensions
  unchanged through selection, invalid input and opening a selector.
  Keyboard focus uses `--tm-focus-ring`. Pointer focus keeps the caret
  without the ring. In forced colors use the system selection and edge.
  Check both themes in `src/design/Field.test.tsx` before changing a token.
- Command block hover: a radius-8 tint of text at 3% over the block's rows;
  a 22 px `--tm-elev` bar on the block's first row, right-aligned, 12 px
  `--tm-dim` text, failed exit in `--tm-red`, 22 px icon buttons. Only its
  buttons take the pointer.
- Clip the workspace once at 10 px. Keep internal corners at 2 px and gaps at 4 px. Separators paint
  nothing on hover, focus or drag; only the cursor changes. The tab strip and
  the work area share an 8 px side gutter. The selected tab uses `--tm-tab-active` with no underline. "+" follows the last tab, and the
  24 px Pane layout button sits in the same row. A shared pane uses the share
  teal (`--tm-share`).
- Desktop chrome uses a 40 px title bar and a 24 px status bar at pointer
  reference sizes. Align HOSTS, terminal tabs, launcher, Pane layout and available
  Inspector tabs within 1 CSS px of the same centerline. The 36 px strip
  contains 32 px tabs and 4 px of clearance below them. In view 01 the row center
  is at y=56 and the workspace spans y=76 to 876. The Inspector visibility
  button remains in the title bar per the measured HTML. Keep the two sidebar controls neutral. Change the glyph
  and `aria-expanded` together when a tree, dock or sheet opens or closes.
  Keep the Hosts and Agents labels and counts in monospace above independent
  scrolling lists. Check [shell geometry](../apps/desktop/e2e/layout.spec.ts)
  at 1440 by 900 with 232 and 248 px docks and at 1120 by 720 with 184 and
  200 px docks. Keep saved widths on restart and clamp them to available space.
  During a [sidebar drag](../apps/desktop/e2e/rail.spec.ts), follow the pointer
  between stops. Expand above 200 px and collapse below 120 px. On release
  snap immediately to the rail or minimum tree width if needed. Save
  only the settled layout.
- Sidebar: host and project names use weight 400 at 13 px; secondary sidebar
  text is 12 px. Host tags are mono 11 px, weight 500, on a 16 px line with
  0 5 px padding and no border. Neutral is muted text on an 8% text tint;
  red, amber and green use their token on a 14% tint; blue uses
  `--tm-accent` and purple `--tm-syn-kw`. Buttons inside a settings page are
  28 px tall with 13 px text.
- Files tree: an ignored row's name uses `--tm-git-ignored` and its icon is at
  60% opacity.
- Inspector tabs are 32 px tall with a 7 px corner radius. Changes appears
  only for verified repositories on desktop. Keep the project root visible,
  reveal the file filter from the magnifier and put the commit message above
  the changes list. The selected tab uses `--tm-elev`, with no underline and
  no border, and no line separates them from the panel. Git states colour
  names with `--tm-git-m` (modified, renamed), `--tm-git-a` (added),
  `--tm-git-new` (unversioned), `--tm-git-d` with strike-through (deleted)
  and `--tm-red` (conflicted); the state is always in the accessible name
  too. The file open in the editor has a softer selection tone.
- Title bar: Search commands is 28 px tall, at least 280 px wide, with 12 px
  text. On macOS the traffic lights (12 px, 8 px apart) sit at the left edge
  and the right holds no window buttons; on Windows and Linux the caption
  buttons sit flush right. The Close target and its hover fill reach the top-right
  corner. The sidebar toggle's glyph is 14 px from the
  logo (and from the last light on macOS); with the sidebar folded to the
  rail it centres over the rail's icon column. Rail labels are one line of
  at most 54 px; a longer name ends in an ellipsis, and the button's name
  and tooltip keep it whole.

- Right-align notifications 8 px above the desktop status bar and 16 px
  from the right. Each toast fits its content up to 360 px. A single
  line is 36 px high with 7 px corners and a subtle shadow. Keep the
  14 px success check and dismiss control neutral. Wrap long text and
  preserve touch targets.
- Desktop builds retain the desktop frame and its saved layout at every
  width. Set `VITE_TAUMINUS_PHONE_LAYOUT=1` at build time to opt into
  [phone navigation](../apps/desktop/src/app/phone-layout.ts). The test
  and e2e modes enable it for regression coverage. Keep the media query
  for `phone.css` aligned with the [phone breakpoints](spec.md).
- `Dialog` uses its own container. Below 640 px wide or 560 px high it fills
  the container and shows Back in the header. At 640 × 560 px it still shows
  Close. Use `Sheet` for an edge panel.
- On a coarse pointer, buttons, icon buttons, and fields grow to 40 px.
- Hover-only actions also show on `pointer-coarse`, since touch has no hover.
- Avoid filters over the terminal. On Linux the webview often composites in
  software. Keep brightness changes local to the control being pressed or
  hovered.
- A busy state may show a spinner: a mark of 16 px or less that rotates with
  `transform` only, on a control outside the terminal surface, and only while
  the work runs. It never sits over or inside a terminal pane. Under reduced
  motion it stops and the control shows a static mark and its text. No other
  animation repeats. A spinner beside a terminal under load must keep dropped
  frames under 5% (`docs/benchmarks.md`).
- Terminal ligatures are off by default, so commands appear as the bytes that
  run. A setting that turns them on is part of the Terminal settings (#133).

## Pages: one visual language

Rules from the second alignment pass, for every dialog page (Settings, Host
tools, Add host, the editor):

- Short labels and headings. Explanations live in a tooltip (`data-tip`, or
  an ⓘ beside the label), with at most one dim one-line hint under a field
  or page. Placeholders are generic (`user@server.example.com:22`), never a
  person's name.
- Lists are flat rows between hairlines, each with an icon; fingerprints,
  versions and paths are dim mono chips with the full text in a tooltip.
  Empty states are a dashed box with an icon and the next action.
- Status is colour: a tinted pill or a dot, green found/on/done, amber
  locked/waiting/attention, red failed, dim absent or off.
- Each page has one filled primary action; secondary actions carry an icon;
  row actions are 28–30 px ghost icon buttons with tooltips. A danger action
  is a red filled button with light text, at least 4.5:1 at rest and on hover.
  The exception is Discard in the two "keep editing?" questions (unsaved
  input in a dialog, unsaved changes in the editor): it is red text on a
  ghost button, set apart on the left from **Keep editing**, the focused
  safe answer.
- Forms are short labels over fields, grouped into titled sections with a
  `--tm-line` rule above and a dim icon, related fields side by side (port
  88 px). Number fields hold their unit inside. Every dropdown is the
  app-drawn `Select`.
- Settings pages are headings, rows and cards (Vault, Secret sources, Sync).
  The About page is an identity header (logo, version and build chips, OS),
  the data folder with a copy button, then Support and Diagnostics cards.
- SFTP panes are cards: host picker, breadcrumbs (the root without the
  `\\?\` prefix; the pencil opens a typed path), the file table, a footer of
  icon tools. Copy right is the filled primary between the panes.
- Tunnels: one bordered list of rows (status dot, name with a tinted state
  pill, mono route, one dim meta line, icon actions, More).
- Editor header: one 40 px row, breadcrumb left; quiet icon buttons with
  tooltips on the right (Source/Split/Preview segmented, Word wrap, Reveal,
  Send path to agent, Close). Save is filled only while dirty; the save state
  is text, not a pill.
- Markdown preview: JetBrains Mono at the source's size (`--tm-fs-md`) and
  line height (1.6), ligatures off, in a centred column of 88 body
  characters; a short heading scale carried by weight, h1 and h2 ruled;
  tables bordered with a `--tm-fill` header row and their own horizontal
  scroll; code blocks on `--tm-fill` with a border, radius and horizontal
  scroll; inline code as a tinted chip in the body face and size. In split
  view the source soft wraps unless Alt+Z turned wrap off since the setting
  last changed. Both editor panes use thin scrollbars.
- Menus: an unavailable row is dim (label and note in `--tm-dim`, icon
  faded). A menu opened from a button at the right of a bar hangs from the
  button's right edge (`Menu align="end"`).
- The rail's host buttons are 52 px wide with 7 px padding and a
  `--tm-radius-lg` corner; the rail has a `--tm-line` edge on its right.

## Screenshots

`e2e/screens.spec.ts` captures the main screens at 1440 x 900, 1080 x 720 and 390 x 844,
light and dark:

```sh
cd apps/desktop
TAUMINUS_SCREENS=/tmp/shots pnpm exec playwright test screens.spec.ts
```
