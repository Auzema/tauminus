# ADR 0039: Optional hosted services

- Status: accepted
- Date: 2026-11-30
- Amends: ADR 0002

## Context

ADR 0002 said the project runs no hosted Hub in the first releases. The agent
workspace (ADR 0036) adds features that need a process reachable from the
internet or a vendor key:

- The phone apps need a relay to reach the desktop and hosts behind NAT.
- Push notifications on the official iOS and Android apps go through APNs and
  FCM keys held by the publisher.
- Webhooks from GitHub, Linear and Slack, and schedules, need an endpoint that
  is up while the laptop is closed.
- A managed cloud VM per worktree needs someone to run the account.

The project also plans to sell a hosted offering later.

## Decision

Tauminus offers two ways to run every server-side part, and the desktop app
works fully with neither.

- Self-hosted, free: the relay and the Hub ship as GPL-3.0-or-later binaries
  and Docker images. Without them, the app uses what needs no server: SSH to
  each host, polling the user's `gh` and `linear` CLIs instead of webhooks, and
  cloud VMs created through the user's own cloud CLI (as in ADR 0032).
- Hosted by the project, paid: the relay with push notifications for the
  official phone apps, the Hub for teams, webhook intake and automations that
  run around the clock, and managed cloud VMs.

### Rules for every hosted part

- End-to-end encryption stays for the relay and the Hub. They store and log
  only ciphertext and wrapped keys, as ADR 0034 and the sync format already
  require. The operator, including the project, cannot read vault contents,
  terminal output or agent transcripts.
- Webhook intake and automations read the event payloads they verify and hold
  the tokens the user grants them, and a managed VM runs the user's code on
  the operator's machines. Each says so where the user turns it on, and keeps
  only what it needs.
- Push payloads carry an opaque wake-up only. Content is fetched over the
  encrypted channel.
- A self-hosted deployment and the hosted one speak the same protocol. Moving
  between them is a setting, not a migration.
- Triggered runs from webhooks or schedules are supervised, never target a
  guarded host, and never run in full access (ADR 0038).

## Consequences

- Each hosted part needs the canary test already used for sync and the team
  protocol (`the_hub_holds_only_ciphertext`), run against its database and logs.
- Selling a hosted service on GPL code is allowed. Any proprietary part, or a
  change of license, needs rights to all of the code, so a contributor license
  agreement is decided before more outside contributions land.
- Operating the hosted services is a new responsibility: uptime, abuse
  handling, billing, data protection. It is planned with the Hub in v1.0.
