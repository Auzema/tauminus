# Design system

Build desktop controls with the components in `apps/desktop/src/design`.
`design/primitives.css` styles them with the theme values in `design/tokens.css`.
`app/styles.css` exposes those tokens as Tailwind utilities for feature views.

## Tokens

`tokens.css` is the only file that writes a color value. UI colors are oklch
under `--tm-*` names. Terminal colors are hex, since xterm.js reads them for
its WebGL glyph atlas. Light is the default, `.dark` and `.light` force a
theme, and with neither class the system preference decides.

| Token | Use |
|---|---|
| `--tm-bg`, `--tm-rail`, `--tm-pane`, `--tm-elev` | Surfaces: window, side rail, panes, dialogs and popovers |
| `--tm-select`, `--tm-hover`, `--tm-pressed` | Selected, hovered and pressed rows and controls |
| `--tm-off`, `--tm-stage`, `--tm-scroll`, `--tm-scroll-hover` | Switch off state, canvas behind the terminal, scrollbar thumb |
| `--tm-line`, `--tm-line-strong` | Hairlines; strong for control borders |
| `--tm-text`, `--tm-text2`, `--tm-muted`, `--tm-dim` | Text levels; all keep 4.5:1 on every surface |
| `--tm-accent`, `--tm-accent-soft`, `--tm-on-accent` | Selection and links, tint, text on accent |
| `--tm-primary`, `--tm-primary-hover`, `--tm-on-primary` | Primary buttons |
| `--tm-green`, `--tm-amber`, `--tm-red`, `--tm-sky` | State |
| `--tm-prod-fill`, `--tm-prod-soft` | Production hosts only |
| `--tm-red-soft`, `--tm-danger-line`, `--tm-warn-bg`, `--tm-warn-line`, `--tm-close-hover` | Error and warning banners, the close button hover |
| `--tm-status-attention`, `--tm-status-progress`, `--tm-status-completed`, `--tm-status-idle` | Agents list headings (9.2): the attention color, the accent, aqua, grey |
| `--tm-mark-*` | One-color vendor marks: the brand hex, or the text color on the dark theme where the hex would not read |
| `--tm-diff-*`, `--tm-git-*`, `--tm-syn-*`, `--tm-fi-*` | Diffs, git status, syntax, file types |
| `--tm-tooltip-bg`, `--tm-tooltip-fg`, `--tm-scrim`, `--tm-elev-1` to `--tm-elev-3`, `--tm-shadow-lg` | Tooltips, modal backdrop, elevation |
| `--tm-radius*`, `--tm-space-*`, `--tm-font-*`, `--tm-fs-*`, `--tm-ctl-h*`, `--tm-dur*` | Scales shared by both themes |
| `--tm-focus-ring` | Keyboard focus outline, neutral (`--tm-muted`) |
| `--terminal-*` | xterm.js theme: background, foreground, cursor, selection, 16 ANSI colors |

Use the token name in CSS and the corresponding utility in JSX. For
example, `bg-surface-1` reads `--tm-rail` and `shadow-lg` reads `--tm-shadow-lg`.

`data-ui-size` (`small`, `large`), `data-density` (`compact`, `comfortable`) and
`data-motion="reduced"` on the root element rewrite the font sizes, the
control heights and the transition durations. Dialogs, drawers, fields and
buttons take their durations from `--tm-dur` and `--tm-dur-fast`, so the
attribute reaches all of them. Without them the defaults in
`tokens.css` apply.

Focus is neutral: keyboard focus draws a 1 px outline in `--tm-muted`, and a
focused field darkens its border. Neither uses the accent color.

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

Four tests guard this file. `src/app/theme-contrast.test.ts` checks the WCAG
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
file that imports the icon package (`@phosphor-icons/react`, regular weight,
16 px), enforced by oxlint and `primitives-rules.test.ts`.
Vendor marks (agent CLIs, operating systems, Git forges) come only from
`BrandMark` and `AgentIcon` in `@/design/BrandMark.tsx` and the registry in
`@/design/brand.ts`, which names each file's source. The files are in
`public/logos`. A colored mark loads as an image. A one-color mark paints
through a CSS mask in its `--tm-mark-*` token or the text color, so it follows
the theme. A system, CLI or forge without a mark keeps its generic icon.

| Primitive | Behaviour |
|---|---|
| `Dialog` | Sizes `sm` 440, `md` 540, `lg` 900, `palette` 600. Focus goes to `data-autofocus` (or a child that took it with `autoFocus`), then the first field, then the primary button. Tab wraps and closing returns focus to the opener, or to the main landmark when the opener is gone. With `dirty`, Escape and Close ask Keep editing or Discard inside the same dialog, and so does a press on the scrim, which exists only above 640 px of width and 560 px of height (below that the dialog is full screen). Further presses outside leave the question open. With `destructive`, focus lands on Cancel and Enter is ignored for 300 ms after the dialog opens. A `description` is linked with `aria-describedby`. Under 640 px of width or 560 px of height it is full screen. Only the innermost layer takes Tab and Escape, also when focus fell to the page body, and an input method that is composing keeps its keys. While a layer is open, global shortcuts do not run (`layerOpen()` in `design/focus.ts`). |
| `Sheet` | Edge panel over a scrim with the same focus rules. Not a dialog: a `Dialog` goes full screen on a small window. |
| `Select` | App-drawn listbox. Up and Down wrap, Home and End jump, Enter and Space pick, Escape closes without a change, letters type ahead, disabled options are skipped. |
| `Menu`, `useMenu` | Right-click opens at the pointer; Shift+F10, the Menu key and a button open under the row. Arrows wrap. An unavailable item stays, shows its reason next to its hint, and the same button toggles the menu. A menu with no available item takes focus itself so Escape still closes it. A heading starts a named group up to the next heading or separator, and a `head` above the items describes the menu. With `focusDisabled` the arrows, Home and End stop on unavailable items too, starting on the first item, so each reason is read (24-R4). |
| `TooltipLayer` | One per window, driven by `data-tip`, `data-reason`, `data-kbd` and the `aria-label` of an icon button. 350 ms on hover, at once on keyboard focus. Appends the reason of an unavailable control. The pointer can move onto the tooltip (150 ms grace) and Escape dismisses it and goes no further, so the first Escape in a dialog hides the tip and the second closes the dialog. |
| `Button`, `IconButton` | `busy` shows the busy mark beside the unchanged text. `disabled` with a `reason` keeps the control (also `Select`, `Switch`, `Checkbox`, `Radio`) focusable with `aria-disabled`; the reason is the tooltip text and the control's `aria-describedby`, and stays out of its accessible name. `IconButton` requires `label`. |
| `Field`, `TextInput`, `Textarea`, `Switch`, `Checkbox`, `Radio`, `RadioGroup`, `Pill`, `ToastProvider` | Label, hint and error wired by id; `role="switch"`; native checkbox and radio; status always in text; `role="status"` and `role="alert"` toasts. |

On a coarse pointer the primitives use `--tm-touch-target` (40 px) for buttons, icon buttons, fields, selects, menu and option rows and choice rows, give the switch a 40 px hit area, and set field text to `--tm-touch-field-text` (16 px).

Menu and Select placement is O(1): they read the anchor and popup sizes once and
clamp the box 8 px inside the window (`design/position.ts`).

## Layout rules

- The phone layout applies when the window is under 760 px wide, or under
  500 px high on a coarse pointer (a phone in landscape). The stylesheet still
  switches at 640 px today; the phone layout issue (plan id `M10-02`) moves it
  to this rule.
- At a viewport width of 640 px or less, or a height of 560 px or less,
  `primitives.css` makes `Dialog` full screen with the Close button at the top.
  Use `Sheet` for an edge panel.
- On a coarse pointer, buttons, icon buttons, and fields grow to 40 px.
- Hover-only actions also show on `pointer-coarse`, since touch has no hover.
- No `backdrop-filter` and no `filter`. On Linux the webview often composites
  in software, and every such effect costs a repaint over the terminal.
- A busy state may show a spinner: a mark of 16 px or less that rotates with
  `transform` only, on a control outside the terminal surface, and only while
  the work runs. It never sits over or inside a terminal pane. Under reduced
  motion it stops and the control shows a static mark and its text. No other
  animation repeats. A spinner beside a terminal under load must keep dropped
  frames under 5% (`docs/benchmarks.md`).
- Terminal ligatures are off by default, so commands appear as the bytes that
  run. A setting that turns them on is part of the Terminal settings (#133).

## Screenshots

`e2e/screens.spec.ts` captures the main screens at 1440 x 900 and 390 x 844,
light and dark:

```sh
cd apps/desktop
TAUMINUS_SCREENS=/tmp/shots pnpm exec playwright test screens.spec.ts
```
