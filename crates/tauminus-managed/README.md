<!-- SPDX-FileCopyrightText: 2026 Tauminus contributors -->
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Managed worktree machines

The `tauminus-managed` binary provisions EC2 worktree machines using the operator's AWS CLI account. Run one worker, state directory, TLS route and bearer credential per customer account. The configured EC2 key pair must belong to that customer. The operator's AWS CLI profile needs the desktop EC2 provider's permissions plus `ec2:DescribeImages` and `ec2:DescribeVolumes`. Managed launches require an AMI that explicitly sets `DeleteOnTermination` on every EBS mapping, including data disks. The worker verifies the exact image before requesting an instance. If a terminated or missing instance still has a volume tagged with its lease token, the lease stays unverified and occupies quota. This also protects existing leases. An operator can check and remove a retained volume before the worker releases that quota. No desktop cloud credentials or checkout files are uploaded.

The worker reads these environment variables at startup.

| Variable | Value |
| --- | --- |
| `TAUMINUS_MANAGED_LISTEN` | An IP loopback address and port behind the operator's HTTPS reverse proxy. |
| `TAUMINUS_MANAGED_ACCOUNT` | Stable operator-assigned customer identifier. A worker refuses a ledger registered to a different account. |
| `TAUMINUS_MANAGED_STATE` | A persistent, private directory for the SQLite lease ledger. |
| `TAUMINUS_MANAGED_EC2_TEMPLATE` | A JSON file containing `profile`, `account`, `region`, `imageId`, `instanceType`, `subnetId`, `securityGroupId`, and `keyName`. Use an AMI suitable for the existing EC2 console-key and expiry bootstrap. |
| `TAUMINUS_MANAGED_TOKEN` | The account's randomly generated bearer credential, at least 32 characters. |

Forward authenticated traffic to `POST /v1/managed-machines`. Preserve the Authorization header and exclude it and request bodies from proxy logs. Keep the ledger across restarts. Existing leases retain the original operator template and verified provider route after defaults change. Keep the original profile available through cleanup. The worker retries cleanup on startup and every 30 seconds. EC2 termination acknowledgement keeps the lease in inventory until the provider confirms completion.

On the desktop, choose **Settings > Connections & hosts > Managed VM service endpoint** and save the operator's HTTPS base URL, including any routing prefix. The selection persists across restarts. Outstanding reservations retain the endpoint and ledger that own them. Startup checks previous owners even when a different endpoint is selected or new managed launches are disabled. If an older reservation has only an endpoint hash, select its original URL to restore its route. Until a selection has been saved, the desktop uses `TAUMINUS_MANAGED_ENDPOINT` if configured. Saving an empty field disables managed VMs on this device, including the environment fallback. Store the account token in the operating system credential manager under service `io.github.kkloudtarus.tauminus` and account `managed-vm-<hash>`. The hash is lowercase SHA-256 of the fully qualified request URL, including the `/v1/managed-machines` suffix appended to the configured base URL. The desktop reads the token only for this endpoint. Local fixtures may use HTTP on a literal loopback address.

In **Hosts > Worktree machines**, choose the managed option and approve the operator, checkout and expiry. The service retains opaque checkout and lease identifiers, the provider receipt, expiry, and the verified console public key while the lease is open. The short-lived approval receipt prevents replay after cleanup. Guest code runs on the operator's infrastructure.

## Reconciling historical EBS volumes

Earlier workers could remove a lease from SQLite while a data volume still incurred charges. For every AWS account and region used by an older worker, inspect its original scope, including scopes no longer listed in today's template.

```sh
tauminus-managed list-launch-volumes operator-profile 111122223333 eu-west-1
```

The command checks the account with STS and lists volumes bearing the `tauminus:launch` tag in that region. It works with an empty or missing lease ledger. The JSON maps each volume ID to its launch token. Compare the tokens with historical launch records and inspect each volume's worktree tags, attachments and ownership in EC2. Active leases and desktop launches can also appear. Record unresolved candidates for the account owner, who can decide how to retain, back up or remove the data. The command performs read-only AWS operations. Keep inaccessible scopes and incomplete inventories outstanding. Volumes whose tags were removed require independent billing or audit records.

## Upgrading existing desktops

The previous desktop kept its installation identifier but did not record which operators had received launch approvals. Stop older desktop versions that share this installation before switching providers. For each operator previously used, obtain the original base URL and the ledger ID from the administrator of that account. After upgrading their service, administrators can read the ID from the account's persistent SQLite database with `SELECT id FROM operator_identity WHERE singleton=1`. The ID remains stable when the bearer credential rotates.

Place the verified origins in `legacy-operators.json` next to the desktop's managed `installation` file, using the original endpoint credentials in the OS keychain.

```json
[{"endpoint":"https://operator.example/account","operatorId":"0123456789abcdef0123456789abcdef"}]
```

The desktop contacts each listed account before a paid launch for that checkout. Each account reports its full outstanding inventory and fences delayed approvals from older clients across that account. The desktop records the native directory identity so a lease follows a renamed checkout. A historical path alone cannot distinguish a moved checkout from its replacement. If a lease cannot be associated with a known directory identity, it blocks new launches until the original operator confirms cleanup. Select the original operator in Settings, review the lease under Worktree machines and terminate it when appropriate. Retry once the operator confirms cleanup. If you cannot verify a historical account, recover its original ledger and access before launching. New installations record the operator identity for each launch automatically.
