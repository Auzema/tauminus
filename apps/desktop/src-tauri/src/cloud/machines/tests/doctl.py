#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline doctl fixture for paid dispatch, inventory and Droplet receipts."""
import json
import os
import sys
from pathlib import Path

os.chdir(Path(__file__).resolve().parent)
args = sys.argv[1:]
mode = Path("do-mode").read_text().strip()
team = "a" * 40
def flag(name):
    return args[args.index(name) + 1]
def emit(data):
    print(json.dumps(data))
def load():
    return json.loads(Path("droplets.json").read_text())
def save(rows):
    Path("droplets.json").write_text(json.dumps(rows))
if args[:2] == ["auth", "token"]:
    assert flag("--context") == "review"
    print(Path("context-token").read_text().strip())
    sys.exit()
assert flag("--api-url") == "https://api.digitalocean.com"
assert flag("--context") == "default" and flag("--http-retry-max") == "0"
assert flag("--config") == "/dev/null"
credential = os.environ["DIGITALOCEAN_ACCESS_TOKEN"]
if args[:2] == ["account", "get"]:
    if mode == "switch":
        Path("context-token").write_text("fixture-replaced")
    emit([{"uuid": "b" * 40, "team": {"uuid": team if credential == "fixture-approved" else "c" * 40}}])
    sys.exit()
assert credential == "fixture-approved"
assert args[:2] == ["compute", "droplet"]
rows = load()
if args[2] == "list":
    gpu = "--gpus" in args
    assert not (gpu and "--tag-name" in args)
    if gpu and mode == "gpu-list-failed":
        sys.exit(1)
    def is_gpu(row):
        return row.get("gpu", False) or row.get("size_slug", "").startswith("gpu-")
    emit([r for r in rows if is_gpu(r) == gpu and
          ("--tag-name" not in args or flag("--tag-name") in r["tags"])])
elif args[2] == "create":
    with Path("droplet-attempts").open("a") as f:
        f.write(args[3] + "\n")
    response = Path("create-error.json")
    if response.is_file():
        print(response.read_text())
        if mode == "mixed-error":
            print("connection lost", file=sys.stderr)
        sys.exit(1)
    if mode == "rate-limited-json":
        # doctl 2.16.0 --output json on a rate-limited POST to the loopback API.
        emit({"errors": [{"detail": 'POST https://api.digitalocean.com/v2/droplets: 429 (request "5ec05149-b85f-48f7-8a01-0b12b56f47e3") API rate limit exceeded',
                          "title": "Too Many Requests", "reason": "API rate limit exceeded", "status": 429,
                          "request_id": "5ec05149-b85f-48f7-8a01-0b12b56f47e3", "next_step": "run doctl account ratelimit"}]})
        sys.exit(1)
    if mode == "rate-limited":
        print('Error: POST https://api.digitalocean.com/v2/droplets: 429 (request "fixture") Too many requests', file=sys.stderr)
        sys.exit(1)
    with Path("droplet-creates").open("a") as f:
        f.write(args[3] + "\n")
    captured = flag("--user-data")
    assert "fixture-approved" not in captured and "DIGITALOCEAN_ACCESS_TOKEN" not in captured
    assert flag("--ssh-keys") == "77" and flag("--image") == "ubuntu-24-04-x64"
    tags = flag("--tag-names").split(",")
    token = args[3].removeprefix("tauminus-")
    expiry = next(tag.split(":")[1] for tag in tags if tag.startswith("tauminus-expires:"))
    assert "OnCalendar=@" + expiry in captured and "poweroff" in captured
    assert "TAUMINUS_DO_HOST_KEY_V1 " + team in captured and token in captured
    assert "169.254.169.254/metadata/v1/id" in captured
    m = {"id": 8001 + len(rows), "name": args[3], "region": {"slug": flag("--region")},
         "size_slug": flag("--size"), "networks": {"v4": [{"type":"public","ip_address":"192.0.2.8"}]}, "tags":tags}
    rows.append(m)
    save(rows)
    if mode == "followup-denied":
        print('Error: GET https://api.digitalocean.com/v2/droplets/8001: 429 (request "fixture") Too many requests', file=sys.stderr)
        sys.exit(1)
    if mode == "lost":
        sys.exit(1)
    emit([m])
elif args[2] == "get":
    emit([r for r in rows if str(r["id"]) == args[3]])
elif args[2] == "delete":
    assert "--force" in args
    with Path("droplet-deletes").open("a") as f:
        f.write(args[3] + "\n")
    if mode != "deleting":
        save([r for r in rows if str(r["id"]) != args[3]])
    if mode == "lost-delete-proof":
        Path("do-mode").write_text("gpu-list-failed")
else:
    raise AssertionError(args)
