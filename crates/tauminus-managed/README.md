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

On the desktop, choose **Settings > Connections & hosts > Managed VM service endpoint** and save the operator's HTTPS base URL, including any routing prefix. The selection persists across restarts. Until a selection has been saved, the desktop uses `TAUMINUS_MANAGED_ENDPOINT` if configured. Saving an empty field disables managed VMs on this device, including the environment fallback. Store the account token in the operating system credential manager under service `io.github.kkloudtarus.tauminus` and account `managed-vm-<hash>`. The hash is lowercase SHA-256 of the fully qualified request URL, including the `/v1/managed-machines` suffix appended to the configured base URL. The desktop reads the token only for this endpoint. Local fixtures may use HTTP on a literal loopback address.

In **Hosts > Worktree machines**, choose the managed option and approve the operator, checkout and expiry. The service retains opaque checkout and lease identifiers, the provider receipt, expiry, and the verified console public key while the lease is open. The short-lived approval receipt prevents replay after cleanup. Guest code runs on the operator's infrastructure.

## Upgrading existing desktops

The previous desktop kept its installation identifier but did not record which operators had received launch approvals. Stop older desktop versions that share this installation before switching providers. For each operator previously used, obtain the original base URL and the ledger ID from the administrator of that account. After upgrading their service, administrators can read the ID from the account's persistent SQLite database with `SELECT id FROM operator_identity WHERE singleton=1`. The ID remains stable when the bearer credential rotates.

Place the verified origins in `legacy-operators.json` next to the desktop's managed `installation` file, using the original endpoint credentials in the OS keychain.

```json
[{"endpoint":"https://operator.example/account","operatorId":"0123456789abcdef0123456789abcdef"}]
```

The desktop contacts each listed account before a paid launch for that checkout. Each account reports any outstanding lease and blocks delayed approvals from older clients. If you cannot verify a historical account, recover its original ledger and access before launching. New installations record the operator identity for each launch automatically.
