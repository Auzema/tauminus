# Security policy

Tauminus holds SSH credentials, opens shells on your hosts and starts coding
agents on them. Please report vulnerabilities privately.

## Supported versions

| Version | Receives security fixes |
|---|---|
| 0.1.x | Yes |
| `main` | Yes |
| Earlier builds | No |

Fixes ship in a new release. Tauminus offers it through the in-app updater.

## Reporting

Open a private advisory at
https://github.com/KKloudTarus/tauminus/security/advisories/new.

Do not open a public issue for a vulnerability.

Include the affected version or commit, the platform, steps to reproduce, and
the impact you expect.

## Response

- Acknowledgement within 5 working days.
- An assessment and a fix plan within 30 days.
- Credit in the release notes, unless you ask to stay anonymous.

## Scope

In scope:

- **The vault and history.** The encrypted `vault.json`, the keychain slot that
  unlocks it, and the encrypted command history
  ([ADR 0007](docs/adr/0007-vault.md), [ADR 0008](docs/adr/0008-history.md)).
- **SSH credentials and host keys.** Passwords, keys, passphrases, agent and
  FIDO2 use, and host key checks
  ([ADR 0004](docs/adr/0004-ssh-host-keys-and-auth.md)).
- **Updates.** Anything that makes Tauminus install a bundle the project did
  not sign, or a version other than the one announced
  ([ADR 0033](docs/adr/0033-updates.md)).
- **Agents on hosts.** Supervised mode, the full-access confirmation on This
  computer, and the `tauminus-guard` helper that Tauminus installs on a host
  ([ADR 0038](docs/adr/0038-agents-on-guarded-hosts.md),
  [ADR 0045](docs/adr/0045-guard-helper.md)).
- **Sync.** The end-to-end encryption of synced data and what a sync target can
  learn or change ([ADR 0030](docs/adr/0030-sync.md)).
- **The app boundary.** A web page, a preview, a terminal byte stream or a host
  that reaches the backend commands, the file system or secrets.

Out of scope:

- Programs that already run as your user account on your computer
  ([ADR 0009](docs/adr/0009-presence-unlock.md)).
- The behaviour of agent CLIs and other tools that Tauminus starts.
- Production command checks: the command guard is not part of 0.1.x and
  returns with [#814](https://github.com/KKloudTarus/tauminus/issues/814).

Earlier security reviews are in
[docs/security-review-v0.2.md](docs/security-review-v0.2.md) and
[docs/security-review-v0.6.md](docs/security-review-v0.6.md).
