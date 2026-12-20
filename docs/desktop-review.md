# Desktop change review

Use this checklist in the pull request. Link the completed record from
[#1013](https://github.com/KKloudTarus/tauminus/issues/1013). Keep the
[task guide](desktop-tasks.md) and [design standard](design.md) current in
the same change. Repeat affected checks after remediation and again on
the integrated revision. Keep absent or inconclusive evidence open.

## Change and responsibility

- Issue, workstream, task, numbered view or unpictured transition:
- Baseline, merge base, candidate and integrated full Git revisions:
- Owner, independent engineering reviewer and independent design reviewer:
- Production caller, underlying control, tokens and test links:
- Dependency and inventory diff, including private wrappers, phone callers and removed code:
- State and permissions retained, data migration if any, rollback steps and verification:

For a feature change trace its caller first. For a shared default list
every affected caller and disposition. Inspect the production import
graph and shipped chunks for duplicate primitives, unused glyphs,
fixture data, gallery and preview dependencies and retired packages. Explain any
remaining state-specific style, spacing, radius, color, dependency or
brand exception. Link the review decision for each one.

| Rule or exception | Owner | Affected callers | Reason and removal condition | Decision and reviewer |
| --- | --- | --- | --- | --- |
| | | | | Open |

## Reproduce and compare

- Starting state, profile, build command, data source and fixture seed:
- OS, WebView, actual renderer, scale, zoom, CSS viewport and theme:
- Input method, assistive technology, reduced motion and forced colors:
- Ordered steps, including cancellation, failure, retry and restart:
- Approved reference revision, before and after captures and raw traces:
- Dynamic masks with bounds and reason, differences and decision links:
- Named reviewer approving any reference update, date and explicit approval link:

Compare light and dark at 1440 × 900, 1080 × 720 and 1120 × 720, then at minimum
sidebar widths and phone sizes. Inspect hover, keyboard focus, selection,
disabled, busy, loading, empty, stale, offline, error and recovery. Check
accessible names, contrast, touch reachability, scrolling, focus return
and preserved selection. Keep approvals manual. Never capture real
secrets, authentication keystrokes or sensitive session content.

For W08 add both themes at 1080 × 720 CSS px and 100% zoom. Record rounded
Add host 588 × 640, Add project 588 × 625 and picker 540 × 204 targets
against measured values. Attach field, dialog and footer rectangles
through valid, invalid, blur, corrected and late key resolution states.
Require zero movement for unchanged controls, 36 px reserved validation
space, accessible long errors and no transient scrollbar. Repeat the
[picker route](desktop-tasks.md#preferences-connections-and-transfers)
with fixture and native chooser results recorded separately. Check
small windows, assignment, long paths, paste confirmations and palette
results. Check that wrapping preserves the original payload.

| Route and state | Expected | Actual | Command and test link | Before and after evidence | Verdict or blocker |
| --- | --- | --- | --- | --- | --- |
| Browser fixture | | | | | Open |
| Live Windows | | | | | Open |
| Live macOS | | | | | Open |
| Live Linux | | | | | Open |
| Phone regression | | | | | Open |

## Verification and disposition

- Exact commands and results for [project checks](../CONTRIBUTING.md), inventory rebuild and drift, dependency, icon, contrast and accessibility rules:
- Positive and negative rule cases, zero-retry browser results and affected live workflows:
- [Performance evidence](benchmarks.md) by OS, workload and metric, with raw paired runs, variability, hard limits and comparison verdicts:
- Failures, linked defects, owner, required environment and next check for each remaining gap:
- Fix revision, affected reruns and fresh evidence links:
- Independent sign-off on the integrated revision and links to decisions on the issue:

### Independent contributor exercise

Record the contributor, fresh checkout revision, setup commands, guidance
used and any intervention. Follow the [shared field exercise](desktop-tasks.md#shared-field-exercise)
using only repository guidance. Capture steps and results
for Settings, Add host and Vault separately, including both themes and
keyboard interaction. Record the patch and its removal. If a step needed
private tooling or author help, update the public instructions and repeat
from a clean checkout. Link each attempt and leave the outcome open until
the independent run succeeds.
