# ADR 0002: Self-hosted Hub for team features

- Status: accepted, amended by ADR 0039 (optional hosted services)
- Date: 2026-10-21

## Context

Teams need shared vaults with roles, access revocation, SSO, SCIM, shared
session logs, audit logs, and live terminal sharing. These features need a
central authority. Tauminus is local-first and asks for no account.

Personal sync works without a server. An encrypted blob in a git repo, an S3
bucket, or a synced folder is enough for one person on several devices.

Team features do not work that way:

- Revocation needs an authority that stops serving new keys to a removed member
  and rotates vault keys.
- SSO and SCIM need a server that the identity provider calls.
- Live sharing needs a relay both peers can reach.
- An audit log needs a writer that members cannot edit.

## Decision

Build Tauminus Hub: a self-hosted server, GPL-3.0-or-later, written in Rust,
shipped as one binary plus Postgres and as a Docker image. The Tauminus
project does not run a hosted Hub in the first releases.

The local Hub operator uses the synchronous Rust PostgreSQL client to bind
parameters, observe row locks and commit each membership change atomically.
It replaces a shell dependency on the external PostgreSQL client and a
separate connection or transaction implementation. The Hub pins
`postgres` to 0.19.15. The crate is dual-licensed under MIT or Apache-2.0,
both allowed by `deny.toml`. The rust-postgres maintainers published this
version on 3 December 2026. The upstream repository was active on 5 December
2026. [Crate release](https://crates.io/crates/postgres/0.19.15) ?
[Upstream repository](https://github.com/rust-postgres/rust-postgres)

## Constraints

- The desktop app works fully without a Hub. Hub features are additive.
- Vault contents stay end-to-end encrypted. The Hub stores ciphertext and
  wrapped keys and cannot read secrets.
- Live sharing goes through the Hub relay end-to-end encrypted between peers.
- The client speaks OIDC. SAML terminates on the Hub.

## Member-facing API

The operator runs `tauminus-hub init-db`, imports a trusted signed membership
checkpoint with `accept-membership`, and starts `serve-members ADDRESS`.
The service uses TLS 1.3 with mandatory client certificates. Configure
`TAUMINUS_HUB_DEVICE_CA`, `TAUMINUS_HUB_SERVER_CERT` and `TAUMINUS_HUB_SERVER_KEY`
with PEM file paths. Configure the OAuth introspection URL, expected issuer,
audience and client credentials with `TAUMINUS_HUB_INTROSPECTION_URL`,
`TAUMINUS_HUB_ISSUER`, `TAUMINUS_HUB_AUDIENCE`, `TAUMINUS_HUB_CLIENT_ID`
and `TAUMINUS_HUB_CLIENT_SECRET`. The issuer uses platform trust by default.
`TAUMINUS_HUB_ISSUER_CA` selects a private issuer CA.

| Method and route | OAuth scope | Required team permission |
| --- | --- | --- |
| `POST /v1/items/put` | `tauminus.items.write` | Edit or admin, plus the credentials grant for a secret |
| `POST /v1/items/use` | `tauminus.items.use` | Use, edit or admin, plus the credentials grant for a secret |
| `POST /v1/team-logs/put` | `tauminus.logs.write` | Edit or admin |
| `POST /v1/team-logs/note` | `tauminus.logs.manage` | Current team administrator |
| `POST /v1/team-logs/read-note` | `tauminus.logs.view` | Current recording viewer |
| `POST /v1/team-logs/delete` | `tauminus.logs.manage` | Current team administrator |
| `POST /v1/team-logs/view` | `tauminus.logs.view` | View or view-and-export |
| `POST /v1/team-logs/export` | `tauminus.logs.export` | View-and-export |
| `POST /v1/team-logs/access` | `tauminus.logs.manage` | Current team administrator |
| `POST /v1/team-logs/access-audit` | `tauminus.logs.manage` | Current team administrator |

All routes take a bearer token and JSON fields `vault`, `device` and
`binding` identifying the caller. Item use, log view and log export also take
`version`. The two IDs are 32 hexadecimal digits each, the binding signature
is 128 and the version hash is 64.
`DeviceKeys::bind_hub_certificate(audience, vault, sha256_der_leaf)` signs the
device's TLS enrollment. Requests reject unknown fields. A denial has an empty body.

The client seals each item, credential or recording on the writing device.
Each upload adds only `envelope` to the caller fields. It holds one
`SealedItem::to_bytes()` for items or `SealedTeamLog::to_bytes()` for recordings
in standard padded base64. The decoded envelope is limited to 4 MiB.
The item and recording upload routes allow the corresponding base64 length
in addition to the usual 8 KiB JSON request limit. The signed writer and
vault must match the enrolled caller and the write must use the current
membership checkpoint. A successful upload returns an empty HTTP 204.

Item use selects one version by the SHA-256 digest of the sealed bytes in
that vault. The Hub checks the current grants and verifies the stored
version under the membership lock. Item use, log view and log export return
the exact signed ciphertext bytes as HTTP 200 `application/octet-stream`.
Removing a member blocks new releases, including a use request queued
behind the removal. It cannot recall bytes already delivered.

Log access starts with zero grants. An enrolled team administrator can use
`/v1/team-logs/access` before anyone can read a recording. Include the
recipient's enrolled device ID in `target_device` and set `grant` to
`view`, `view_and_export`, or `none`. This replaces that device's grant for
the vault's team logs. Use `view` to remove export rights or `none` to
revoke both rights. A committed change returns an empty HTTP 204 response.

Each effective permission change writes an audit event in the same vault
transaction. Retrying the current grant adds no event. A current administrator
can search the history through `/v1/team-logs/access-audit`, including after
revoking the grant or removing the target device. Optional `target_device`
selects one device. Optional `after` is an exclusive ordinal, initially zero.
Each page returns up to 100 JSON objects in ascending vault-local order.
Each object contains `ordinal`, `membership_sequence`, `actor_device`,
`target_device` and `resulting_grant`. The actor is the authenticated device
at that signed membership sequence. The audit stores opaque device IDs and
the permission value. Recording bytes, keys, account labels and tokens are
excluded. Upgraded vaults begin recording events with their next change.

Member-facing handlers enter through `member_auth::with_verified_member`.
Each request introspects the token, checks its route scope and binds its
subject and TLS leaf to an enrolled device in that vault. The Hub indexes
public device cards on signed membership writes. `init-db` rebuilds the index
from verified history for existing vaults. The handler checks the current
signed checkpoint, ACL and token expiry inside the vault transaction before
returning data. The operator commands `audit-membership`, `init-db`,
`accept-membership`, `put-item`, `put-team-log`, `use-item` and `audit-vault`
retain their local operating-system trust boundary.

The member listener reuses the workspace's Hyper HTTP/1.1 and Tokio Rustls
stack for mTLS, Reqwest for HTTPS introspection, and ring for certificate
thumbprints. These dependencies are already pinned in the workspace lockfile.

### Recording notes and deletion

Identify a recording by its 64-digit hexadecimal `version` in the selected
vault. Send that field and the usual caller fields with every request.
Personal recordings live in separate storage.

- To append a note, an administrator adds `envelope`, a standard padded
  Base64 encoding of a signed `SealedTeamLog` of at most 65,536 bytes.
  Seal the note locally using a fresh counter and the data key. For the
  signed item ID, take the first 16 bytes of SHA-256 over the ASCII string
  `tauminus-team/recording-note/1` followed by the 32 raw bytes of the
  recording version. The Hub checks the enrolled signer, current checkpoint
  and this binding. Retrying the same envelope adds no second note.
- To read a note, pass its positive `ordinal`, starting at 1. The response
  is the signed envelope as binary data. Before displaying a note, verify
  its signature, vault and recording binding and decrypt it locally. The
  recording and note must still satisfy the retention policy. A missing
  note or unavailable recording returns an empty HTTP 403.
- Deleting the selected version removes its notes and leaves its digest
  in the vault to prevent re-upload of those exact bytes. Share audit
  entries remain. Deletion cannot recall prior downloads or erase backups.

Successful writes and deletions return an empty HTTP 204. The administrator
role alone grants no recording reads. Use a separate view grant.

### Require team SSO and a second factor

The operator can require evidence of both steps on every request to
`serve-members`. First confirm which values the trusted issuer returns from
HTTPS access-token introspection after team SSO and multi-factor authentication.
Configure the issuer to assert those values only for qualifying sign-ins.
An ID token or a claim sent by the member cannot satisfy this check.

Set both variables in the listener's environment and restart it. The values
below are synthetic. Replace them with your issuer's exact values.

```sh
export TAUMINUS_HUB_REQUIRED_ACR='urn:example:team:sso'
export TAUMINUS_HUB_REQUIRED_AMR='mfa'
```

- `TAUMINUS_HUB_REQUIRED_ACR` must match the entire `acr` string for the team's
  SSO authentication context.
- `TAUMINUS_HUB_REQUIRED_AMR` must match one entry in the `amr` array of
  authentication method strings. Use a value that attests to completed MFA.

Both comparisons are case-sensitive. For the example settings, an otherwise
valid introspection response with `"acr":"urn:example:team:sso"` and
`"amr":["pwd","mfa"]` passes this check. Password alone, missing claims,
incorrect types or mismatches yield an empty HTTP 401 response. Existing
issuer, audience, token lifetime, route scope, device and team permission
checks still apply.

Leave both variables unset to keep the default token checks. Setting only
one prevents startup. Each value must be nonempty UTF-8 of at most 4,096 bytes
without whitespace or control characters. The policy applies to all vaults
served by that listener. The Hub relies on the issuer for the meaning of
the claims and does not perform the sign-in or second-factor challenge.

The loopback test in `ci/hub-postgres.sh` uses a synthetic issuer and the same
enrolled administrator to check HTTP 200 and HTTP 401 on
`POST /v1/team-logs/access-audit`. Verify the configured claim mapping with
your own provider before relying on it in production.

### Audit a shared version

Run `tauminus-hub init-db` on upgrade before accepting new writes. A new
item, credential or recording version and its share event commit together. Retrying
the same sealed version adds no event. Existing versions are not backfilled.

The local operator can request a page for a current administrator with
`tauminus-hub audit-vault VAULT_ID DEVICE_ID --event share`. Rows contain a
vault-local ordinal, the word `share`, the signing device ID, the item ID,
the version digest and the signed membership sequence, separated by tabs.
Match the item or recording ID and digest to the member receipt. Pass `--after ORDINAL`
to continue after the last ordinal on a page of up to 100 events. The
event contains no item content, account label or credential value.

### Share from an enrolled member device

Run `tauminus-hub member --help` on the member's machine. This is a client
of the HTTPS service. It needs neither database access nor operator keys.
The device must already be enrolled. The client does not issue invitations,
sign users in or generate new enrollment material.

Configure the following `TAUMINUS_MEMBER_` variables for the selected vault.
Keep the input files and new downloads in a private, access-controlled
directory outside the repository and any synced folder.

| Suffix | Value |
| --- | --- |
| `URL`, `AUDIENCE` | Trusted Hub HTTPS origin and exact configured audience |
| `CA` | Optional private root certificate file (PEM). Omit for platform trust. |
| `IDENTITY` | File containing the enrolled TLS certificate chain, leaf first, and matching PEM private key |
| `TOKEN` | File containing the member's current bearer token. A final newline is optional. |
| `SUBJECT`, `DEVICE` | Account subject and path to the enrolled device's 64 binary bytes (32-byte signing seed followed by 32-byte sealing secret) |
| `MEMBERSHIP` | Complete signed membership file in the length-prefixed format of `audit-membership` |
| `FIRST`, `SEQUENCE`, `HEAD` | Independently trusted invite's first hash, latest decimal sequence and latest hash. Hashes are hexadecimal. |

Refresh the file and trusted checkpoint together when rights change.
A local membership file can span multiple accepted uploads. The member
verifies each length-prefixed entry in order, up to the exact trusted
checkpoint. It rejects missing or extra entries and records over 4 MiB.
The 4,096-entry and 64 MiB limits still apply to each operator upload.

Review the selected content before sharing. Everyone with use rights in
this vault can read the data, including literal text in commands and defaults.
Do not put credentials in these fields. Use the separate attachment step.
All examples use shell input redirection from private files.

```sh
tauminus-hub member share host HOST_ID < tauminus-host-inventory.json
tauminus-hub member share setting terminal.size < settings.json
tauminus-hub member share snippet < tauminus-snippet.json
```

Each successful share prints an opaque item ID and a version digest. Give
that pair and the kind to the intended recipient through a trusted channel.
The ID identifies a fresh snapshot, independent of the desktop ID. Sharing
requires edit rights and the write scope. Receiving requires use rights and
the use scope. The client seals the selection before uploading it and checks
the exact receipt, signed version and requested type before saving.

```sh
tauminus-hub member receive host ITEM VERSION host.csv
tauminus-hub member receive setting ITEM VERSION shared-setting.json
tauminus-hub member receive snippet ITEM VERSION snippet.json
```

- Select an SSH host from the desktop's **Saved host inventory** export.
  Review the single row and its resolved port in **Add host → File or cloud →
  A CSV file**. Supply your own login details if needed.
- Select one shared App boolean, integer or choice from the local settings
  file. The standalone document contains that one value. Review and set it
  in Settings. Replacing a profile's settings file would discard other values.
- Export one snippet with **Include command text and defaults** selected.
  Review its name, folder and body before saving it as a new snippet in
  **Host tools → Snippets**. The client never runs a command.

For an optional attachment, use the same item and data version. The sender
needs both scopes and the credentials grant. Only the separate digest is
printed. The recipient needs the use scope and the credentials grant.

```sh
tauminus-hub member attach ITEM VERSION < private-input
tauminus-hub member receive-credential ITEM VERSION CREDENTIAL_VERSION private-output
```

An attachment is a separate secrets-key envelope bound to this item and data
version. It carries up to 64 KiB of opaque bytes. Neither command prints
credential bytes. Receive commands create a new file and refuse to replace
one. Every receive requests a fresh release from the Hub. Removing a member
blocks new releases, including requests made with an old local checkpoint.
Revocation cannot erase earlier copies. Rotate previously shared credentials
at their source as described in [ADR 0034](0034-team-vaults.md).

### Publish a team recording

An enrolled editor or administrator with `tauminus.logs.write` can publish
one explicitly selected team recording. The member client reads the bytes
from redirected input, seals them locally and sends the signed envelope to
`/v1/team-logs/put`. The 4 MiB limit includes the envelope overhead. The
command prints only the recording ID and the SHA-256 digest of the sealed
version. It does not collect personal history or grant view or export rights.

```sh
tauminus-hub member share-log < team-terminal.cast
tauminus-hub member share-log < team-transcript.json
```

The client and service distinguish a recording from an ordinary vault item.
Use the recording view or export route with the receipt digest and an
explicit grant. The item-use route cannot retrieve a recording.

### Verify a disposable deployment

For a deployment check, record the exact revision and binary digest. Use a
fresh private database, a separate client on an authorized network and the
shipped member HTTPS listener. On the client, select one synthetic host and
two synthetic team recordings (terminal output and an agent transcript).
Give each a distinct marker. Keep the controls on the client, separate from
the server evidence. Do not use a personal profile or production data.

1. Send the host with `member share host` and both recordings with
   `member share-log`. Record the three IDs and sealed version digests.
2. The operator and a second person independently match each receipt to
   the corresponding row and original operator logs. Recompute SHA-256
   over the binary envelope, check the vault and signed ID, and confirm
   one row in `item_versions` and two in `team_log_versions` for this vault.
3. Each inspector checks the original logs, stored envelopes and database
   dump for the markers and unwrapped synthetic keys. Record counts and
   verify the same checks on positive controls. Keep the controls, original
   artifacts and access details out of public receipts.
4. Record both inspections and tear down the disposable service and database.

The local `three_member_receipts_match_their_sealed_rows` test exercises
the shipped commands and compares the three receipts with the database.
It runs on loopback and cannot attest to a deployment or an independent
inspection.

## Consequences

- Teams need to operate a service. Small teams can use git or S3 sync with
  shared keys and skip the Hub, without revocation.
- The Hub is a second product with its own threat model, tests, and security
  review before v1.0 ships.
- A hosted Hub can come later without changing the protocol.
