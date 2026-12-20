# ADR 0050: Shared desktop controls own presentation and interaction

- Status: architecture reviewed under [#1014](https://github.com/KKloudTarus/tauminus/issues/1014#issuecomment-7869581600), pending maintainer ratification
- Date: 2026-12-19

## Context

A field can look different in a tunnel form and Settings despite both using
`.tm-input`. The original icon adapter exposed its vendor's prop type. The shared
adapter now owns IconProps for desktop and phone callers. A pane badge can carry a restore
action or report recording state, with different safety implications.
[The control map](../design-controls.md) records these callers and their
migration checks.

## Decision

The app shell owns layout, pane lifetime and focus across views. Feature
views own permissions, target resolution, validation, pending operations,
errors and retries. Shared compositions arrange primitives. Primitives
own accessible interaction and use semantic tokens. Dependencies flow
from the shell down these layers, skipping layers where appropriate.
Keep shared modules independent of features, stores, the shell and IPC.
A composition receives values, accessible text and callbacks. The feature
decides whether an action may run and checks again when it runs.

Keep the public icon vocabulary in the design layer. Resolve file names
there without consulting the filesystem. Callers supply Git state and
permissions independently. Keep brand artwork and activity shapes distinct.
For status indicators share dimensions across elements while preserving
the native button for an action and readable output for information.
Keep the session controller and terminal data path outside these controls.

## Compatibility with [#1012](https://github.com/KKloudTarus/tauminus/pull/1012)

Keep the shared Choice change guard and multiline tooltip wrapping when
integrating the orchestration work. A focusable disabled choice must suppress
both its own change handler and a parent form's handler. Feature callers
supply the reason and recheck permission at invocation. The launcher and
agent list retain ownership of session and worker policy. Keep brand lookup
and artwork attribution together when adding a new executable.

## Consequences

A new visual default changes all its callers, including small screens.
Review the production callers, unsupported states and removal list before
changing an API. Group a replacement with its caller migration, tests and
deletion of the old rule. A caller may constrain layout or handle a
platform input, such as a native file picker. Record the owner, reason
and affected callers for any remaining exception. Screen-specific
variants for a common field would preserve the conflicting defaults.
A single component that interprets terminal state would also couple
the design layer to session policy.

This decision grants no editor launch capability and changes no persistence,
security or transport contract. Review such changes separately.
