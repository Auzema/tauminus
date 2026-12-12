# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Exercise the member-facing Hub API with real TLS identities and token introspection."""

import base64
from concurrent.futures import ThreadPoolExecutor
from functools import partial
import hashlib
import http.client
import http.server
import json
import os
from pathlib import Path
import queue
import ssl
import subprocess
import sys
import threading
import time
import urllib.parse

mode, directory, hub = sys.argv[1:]
profile = Path(directory)

def openssl(*arguments):
    subprocess.run(["openssl", *arguments], cwd=profile, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=15)


def prepare():
    openssl("req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-subj", "/CN=disposable Tauminus test CA", "-keyout", "ca.key", "-out", "ca.pem",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    for name in ("server", "owner", "reader", "other"):
        openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=" + name,
                "-keyout", name + ".key", "-out", name + ".csr")
        usage = "serverAuth" if name == "server" else "clientAuth"
        (profile / "extension.cnf").write_text(
            "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\n"
            "extendedKeyUsage=" + usage + "\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n")
        openssl("x509", "-req", "-days", "1", "-in", name + ".csr", "-CA", "ca.pem",
                "-CAkey", "ca.key", "-CAcreateserial", "-out", name + ".pem",
                "-extfile", "extension.cnf")
        openssl("x509", "-in", name + ".pem", "-outform", "DER", "-out", name + ".der")

class Authority(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        auth = "Basic " + base64.b64encode(b"test%3Aid+%2B%25:test%3A%2B+secret%25").decode()
        if self.path != "/introspect" or self.headers.get("Authorization") != auth:
            self.send_error(403)
            return
        form = urllib.parse.parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode())
        token = form.get("token", [""])[0]
        claims = {"active": False}
        if token in self.server.tokens:
            subject, scope = self.server.tokens[token]
            claims = dict(active=True, sub=subject, aud="tauminus-test", iss="https://issuer.invalid",
                          exp=int(time.time()) + (3 if token == "short" else 180),
                          token_type="Bearer", scope=scope)
            if mode == "signin":
                claims.update(self.server.assurance)
            if token in ("bound", "other-leaf"):
                leaf = "reader" if token == "bound" else "other"
                thumb = hashlib.sha256((profile / (leaf + ".der")).read_bytes()).digest()
                claims["cnf"] = {"x5t#S256": base64.urlsafe_b64encode(thumb).rstrip(b"=").decode()}
        body = json.dumps(claims).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def check_recording_policy(data, request):
    version = data["selected"]
    upload = partial(request, "put", who="owner", envelope=data["selected_wire"])
    add = partial(request, "note", who="owner", token="owner-admin",
                  version=version, envelope=data["note"])
    read = partial(request, "read-note", version=version, ordinal=1)
    delete = partial(request, "delete", who="owner", token="owner-admin", version=version)
    add(403)
    upload(204)
    add(401, token="owner")
    add(403, who="reader", token="reader-admin")
    add(403, version=data["version"])
    add(403, envelope=data["envelope"])
    add(204)
    add(204)
    read(403)
    request("access", 204, who="owner", token="owner-admin",
            target_device=data["reader"]["device"], grant="view")
    read(200)
    read(403, ordinal=2)
    read(403, version=data["version"])
    delete(403, who="reader", token="reader-admin")
    delete(401, token="owner")
    read(200)
    delete(204)
    read(403)
    add(403)
    upload(403)
    request("view", 403, version=version)
    request("view", 200)
    print("Selected team note, access denial, deletion and replay checks passed.", file=sys.stderr)


def check_sign_in(provider, request):
    # Keep the administrator, token, scope and enrolled device fixed across requests.
    audit = partial(request, "access-audit", who="owner", token="owner-admin")
    sso = "urn:example:team:sso"
    provider.assurance = dict(acr=sso, amr=["pwd", "mfa"])
    assert audit(200) == []
    for claims in ({}, dict(acr=sso), dict(amr=["mfa"]),
                   dict(acr=sso + ":other", amr=["mfa"]), dict(acr=sso, amr=["pwd"]),
                   dict(acr=sso, amr=["MFA"]), dict(acr=sso, amr="mfa"),
                   dict(acr=[sso], amr=["mfa"]), dict(acr=sso, amr=["mfa", None])):
        provider.assurance = claims
        audit(401)
    print("Synthetic SSO and MFA returned 200. Missing, wrong or malformed assurance returned 401.",
          file=sys.stderr)


def check_recording_audit(data, env, access, request):
    actor = data["owner"]["device"]
    target = data["reader"]["device"]
    seq = data["membership_sequence"]

    def audit(**filters):
        return request("access-audit", 200, who="owner", token="owner-admin", **filters)

    assert audit() == []
    access("view_and_export")
    access("view_and_export")
    request("export", 200)
    access("none")
    access("none")
    request("view", 403)
    request("export", 403)
    expected = [dict(ordinal=index, membership_sequence=seq, actor_device=actor,
                     target_device=target, resulting_grant=grant)
                for index, grant in enumerate(("view_and_export", "none"), 1)]
    assert audit(target_device=target) == expected
    assert audit(after=1) == expected[1:]
    assert audit(target_device=actor) == []
    request("access-audit", 403, token="reader-admin")
    request("access-audit", 401, who="owner")
    request("access-audit", 403, who="owner", token="owner-admin", leaf="other")
    args = [hub, "audit-vault", data["owner"]["vault"], actor, "--event", "recording-access"]
    local = subprocess.run(args, env=env, check=True, capture_output=True, timeout=12)
    rows = "".join(f"{e['ordinal']}\trecording-access\t{actor}\t{target}\t{e['resulting_grant']}\t{seq}\n"
                   for e in expected)
    assert local.stdout.decode().splitlines() == rows.splitlines() and not local.stderr
    print("The admin found both grant and revoke after revocation; audit row shapes and identifiers matched.", file=sys.stderr)


def check_upload_denials(put, envelope, foreign_vault, wrong_kind):
    put(403, who="reader")
    put(403, leaf="other")
    put(403, envelope=foreign_vault)
    put(400, envelope=wrong_kind)
    put(400, envelope=envelope.rstrip("="))
    wire = bytearray(base64.b64decode(envelope))
    wire[-1] ^= 1
    put(403, envelope=base64.b64encode(wire).decode())


def check_log_upload(data, request):
    put = partial(request, "put", who="owner")
    for token in ("owner", "owner-admin", "owner-put"):
        put(401, token=token)
    put(400, grant="view_and_export")
    check_upload_denials(put, data["envelope"], data["foreign_log"], data["items"]["data"]["envelope"])
    put(204)
    put(204)
    request("view", 403, who="owner")


def check_item_uploads(data, request):
    put = partial(request, "put", who="owner")
    items = data["items"]
    put(401, token="owner-use")
    put(401, token="owner-log-put")
    check_upload_denials(put, items["data"]["envelope"], items["foreign"], data["envelope"])
    put(400, subject="owner")
    put(400, envelope="invalid base64!")
    put(400, envelope=base64.b64encode(bytes(4 * 1024 * 1024 + 1)).decode())
    request("use", 403, who="owner")
    put(204)
    put(204)
    put(204, item="secret")
    request("use", 200, who="owner")
    request("use", 401, who="owner", token="owner-put")
    request("use", 400, who="owner", padding=8192)
    request("use", 400, version="not a digest")
    request("use", 400, subject="owner")
    request("use", 403, who="owner", version=data["version"])
    request("use", 403)  # The reader starts with view only.


def check_item_grants(request):
    print("grant use", flush=True)
    assert input() == "grant use"
    request("put", 403, who="owner")  # Even the original writer needs a fresh checkpoint.
    request("use", 200)
    request("use", 403, leaf="other")
    request("use", 403, item="secret")
    print("grant credentials", flush=True)
    assert input() == "grant credentials"
    request("use", 200, item="secret")
    print("remove member", flush=True)
    assert input() == "remove member"
    request("use", 403)  # Queued behind the signed removal.
    request("use", 403)
    request("use", 403, item="secret")
    request("use", 200, who="owner")
    print("Item upload, use, separate credential grant and queued removal passed.", file=sys.stderr)


def exercise():
    data = None if mode == "saved" else json.loads(input())
    provider = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Authority)
    read = "tauminus.logs.view"
    both = read + " tauminus.logs.export"
    manage = "tauminus.logs.manage"
    provider.tokens = {"owner": ("owner", both), "reader": ("reader", both),
                       "owner-admin": ("owner", manage), "reader-admin": ("reader", manage),
                       "owner-read": ("owner", read), "bound": ("reader", read),
                       "other-leaf": ("reader", read), "short": ("reader", read)}
    for name in ("owner", "reader"):
        provider.tokens[name + "-put"] = (name, "tauminus.items.write")
        provider.tokens[name + "-use"] = (name, "tauminus.items.use")
        if mode == "exercise":
            provider.tokens[name + "-log-put"] = (name, "tauminus.logs.write")
    if mode == "saved":
        for member in ("owner", "reader"):
            provider.tokens[member] = (member, "tauminus.items.write tauminus.items.use tauminus.logs.write")
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(profile / "server.pem", profile / "server.key")
    provider.socket = tls.wrap_socket(provider.socket, server_side=True)
    server = threading.Thread(target=provider.serve_forever, daemon=True)
    server.start()
    settings = dict(DEVICE_CA=profile/"ca.pem", SERVER_CERT=profile/"server.pem",
                    SERVER_KEY=profile/"server.key", ISSUER_CA=profile/"ca.pem",
                    INTROSPECTION_URL=f"https://localhost:{provider.server_port}/introspect",
                    ISSUER="https://issuer.invalid", AUDIENCE="tauminus-test",
                    CLIENT_ID="test:id +%", CLIENT_SECRET="test:+ secret%")
    env = {**os.environ, **{"TAUMINUS_HUB_" + name: str(value) for name, value in settings.items()}}
    if mode == "signin":
        policy = dict(TAUMINUS_HUB_REQUIRED_ACR="urn:example:team:sso", TAUMINUS_HUB_REQUIRED_AMR="mfa")
        for name, value in policy.items():
            incomplete = {**env, name: value}
            result = subprocess.run([hub, "serve-members", "127.0.0.1:0"], env=incomplete,
                                    capture_output=True, timeout=12)
            assert result.returncode == 1 and not result.stdout and b"TAUMINUS_HUB_REQUIRED_" in result.stderr
        env.update(policy)
    process = subprocess.Popen([hub, "serve-members", "127.0.0.1:0"], env=env, stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, text=True)
    try:
        ready = queue.Queue()
        threading.Thread(target=lambda: ready.put(process.stdout.readline()), daemon=True).start()
        address = ready.get(timeout=12).strip()
        assert address.startswith("127.0.0.1:")
        port = int(address.split(":")[1])
        if mode == "saved":
            print("https://" + address, flush=True)
            sys.stdin.read()
            return
        envelope = base64.b64decode(data["envelope"])

        def request(action, expected, who="reader", token=None, leaf=None, scheme="Bearer",
                    item="data", padding=0, resource="team-logs", **overrides):
            leaf = leaf or who
            ctx = ssl.create_default_context(cafile=str(profile/"ca.pem"))
            ctx.minimum_version = ssl.TLSVersion.TLSv1_3
            ctx.load_cert_chain(profile/(leaf + ".pem"), profile/(leaf + ".key"))
            body = dict(data[who])
            expected_bytes = envelope
            if resource == "items":
                token = token or who + "-" + action
                record = data["items"][item]
                field = "envelope" if action == "put" else "version"
                body[field] = record[field]
                expected_bytes = base64.b64decode(record["envelope"])
            elif action == "read-note":
                expected_bytes = base64.b64decode(data["note"])
            elif action == "put":
                token = token or who + "-log-put"
                body["envelope"] = data["envelope"]
            elif action in ("view", "export"):
                body["version"] = data["version"]
            body.update(overrides)
            conn = http.client.HTTPSConnection("localhost", port, context=ctx, timeout=12)
            try:
                conn.request("POST", f"/v1/{resource}/{action}", json.dumps(body) + " " * padding,
                             {"Authorization": scheme + " " + (token or who), "Content-Type":"application/json"})
                reply = conn.getresponse()
                assert reply.status == expected, (action, reply.status, expected)
                assert reply.getheader("Cache-Control") == "no-store"
                if action == "access-audit" and expected == 200:
                    assert reply.getheader("Content-Type") == "application/json"
                    return json.loads(reply.read())
                if expected == 200:
                    assert reply.getheader("Content-Type") == "application/octet-stream"
                    assert reply.read() == expected_bytes
                else:
                    assert reply.read() == b""
            finally:
                conn.close()

        if mode == "signin":
            check_sign_in(provider, request)
            return

        def access(grant, target="reader", who="owner", expected=204, **kwargs):
            token = kwargs.pop("token", who + "-admin")
            request("access", expected, who=who, token=token, grant=grant,
                    target_device=data[target]["device"], **kwargs)

        item_request = partial(request, resource="items")
        check_log_upload(data, request)
        check_item_uploads(data, item_request)
        request("view", 403)
        request("export", 403)
        request("export", 403, who="owner")
        access("view_and_export", who="reader", expected=403)
        access("view_and_export", token="owner", expected=401)
        access("view_and_export", leaf="other", expected=403)
        request("view", 403)
        request("export", 403)
        check_recording_audit(data, env, access, request)
        check_recording_policy(data, request)
        access("view")
        access("view_and_export", target="owner")
        request("view", 200)
        request("view", 401, who="owner", token="owner-log-put")
        request("view", 200, scheme="bearer")
        request("view", 400, padding=8192)
        request("export", 403)
        request("export", 200, who="owner")
        request("export", 401, who="owner", token="owner-read")
        request("view", 200, token="bound")
        request("view", 401, token="other-leaf")
        request("view", 401, token="inactive")
        request("view", 403, token="owner")
        request("view", 403, leaf="other")
        request("view", 403, vault="ff" * 16)
        request("view", 403, binding=data["owner"]["binding"])
        request("view", 403, version="ff" * 32)
        request("view", 400, subject="owner")
        del provider.tokens["bound"]
        request("view", 401, token="bound")
        print("queue request", flush=True)
        assert input() == "queue request"
        request("view", 401, token="short")
        access("view_and_export")
        request("view", 200)
        request("export", 200)
        print("queue export downgrade", flush=True)
        assert input() == "start downgrade"
        with ThreadPoolExecutor(max_workers=1) as pool:
            downgrade = pool.submit(access, "view")
            assert input() == "queue export"
            request("export", 403)
            downgrade.result(timeout=12)
        request("view", 200)
        print("Queued HTTP export denied; next view returned the sealed version.", file=sys.stderr)
        access("none")
        request("view", 403)
        request("export", 403)
        print("promote", flush=True)
        assert input() == "promoted"
        request("put", 403, who="owner")  # The recording predates the promotion.
        access("view", who="reader")
        request("view", 200)
        request("export", 403)
        print("demote", flush=True)
        assert input() == "queue grant"
        access("view_and_export", who="reader", expected=403)
        request("view", 200)
        request("export", 403)
        print("Queued HTTPS grant denied after admin demotion; view-only access preserved.", file=sys.stderr)
        access("view_and_export")
        request("view", 200)
        request("export", 200)
        print("Admin HTTPS grants, queued downgrade and explicit revocation passed from zero grants.", file=sys.stderr)
        check_item_grants(item_request)
        request("view", 403)
        request("export", 403)
        access("view", expected=403)
        request("export", 200, who="owner")
        print("Signed-in log view, export, queued token expiry and membership removal passed.", file=sys.stderr)
    finally:
        process.terminate()
        process.wait(timeout=10)
        provider.shutdown()
        provider.server_close()
        server.join(timeout=5)


if mode == "prepare":
    prepare()
elif mode in ("exercise", "saved", "signin"):
    exercise()
else:
    raise ValueError("unexpected fixture mode")
