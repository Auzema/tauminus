# Tauminus documentation

## Using Tauminus

- [install.md](install.md): system requirements, packages, unsigned builds, updates, uninstalling and where data lives.
- [../CHANGELOG.md](../CHANGELOG.md): what each release changes.
- [spec.md](spec.md): what each feature does, with its behaviour and rules.

## Contributing

- [../CONTRIBUTING.md](../CONTRIBUTING.md): prerequisites, build, checks and the workflow for pull requests.
- [design.md](design.md): the design system and the visual rules for desktop controls.
- [../apps/desktop/e2e/README.md](../apps/desktop/e2e/README.md): the Playwright tests, page objects and scenarios.
- [testing/](testing/): manual test steps for FIDO2 keys, hardware keys through agents and the presence check, which need real hardware.
- [brand/](brand/README.md): the logo, the app icon and its variants.

## Design and architecture

- [architecture.md](architecture.md): the crate layers, the terminal data flow, where state lives and where new code goes.
- [adr/](adr/): architecture decision records, one decision each, with its reasons.
- [benchmarks.md](benchmarks.md): performance measurements and the budgets they check.
- [feature-parity.md](feature-parity.md): open technical risks.

## Plan

- [roadmap.md](roadmap.md): milestones, what shipped and what comes later.
- [plan/epic.md](plan/epic.md): the delivery plan for the rebuild, its decisions log and target architecture.
- [plan/requirements.md](plan/requirements.md): every spec requirement with the id that issues cite.
- [plan/issues.md](plan/issues.md): plan ids mapped to GitHub issues.

## Security

- [../SECURITY.md](../SECURITY.md): supported versions, how to report a vulnerability and what is in scope.
- [security-review-v0.2.md](security-review-v0.2.md): review of vault and history storage.
- [security-review-v0.6.md](security-review-v0.6.md): review of the workspace rebuild's paths from the UI to hosts, credentials and local state.
