# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Read the installed CLI's requirements in a disposable managed container."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading


def verify(executable):
    with tempfile.TemporaryDirectory(prefix="tauminus-managed-codex-") as root:
        home = Path(root) / "home"
        home.mkdir()
        (home / "config.toml").write_text(
            'model = "gpt-5.2-codex"\nmodel_provider = "fixture"\n'
            'check_for_update_on_startup = false\n[model_providers.fixture]\n'
            'name = "Offline fixture"\nbase_url = "http://127.0.0.1:9/v1"\n'
            'wire_api = "responses"\n', encoding="utf-8")
        env = {"HOME": str(home), "CODEX_HOME": str(home), "PATH": os.environ["PATH"],
               "TOKIO_WORKER_THREADS": "2", "OTEL_SDK_DISABLED": "true"}
        version = subprocess.check_output(
            [executable, "--version"], cwd=root, env=env, text=True, timeout=10
        )
        assert version.strip() == "codex-cli 0.174.0", version
        with subprocess.Popen(
            [executable, "app-server", "--listen", "stdio://"],
            cwd=root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        ) as server:
            deadline = threading.Timer(90, server.kill)
            deadline.start()
            try:
                for request in [
                    {"id": 1, "method": "initialize", "params": {
                        "clientInfo": {"name": "tauminus-fixture", "version": "1"}
                    }},
                    {"method": "initialized", "params": {}},
                    {"id": 2, "method": "configRequirements/read", "params": {}},
                ]:
                    server.stdin.write(json.dumps(request) + "\n")
                    server.stdin.flush()
                    if "id" in request:
                        for line in server.stdout:
                            response = json.loads(line)
                            if response.get("id") == request["id"]:
                                assert "error" not in response, response
                                break
                        else:
                            raise AssertionError(f"No reply to {request['method']}")
                requirements = response["result"]["requirements"]
                assert requirements["defaultPermissions"] == ":read-only", requirements
                assert requirements["allowedPermissionProfiles"] == {":read-only": True}, requirements
            finally:
                server.kill()
                server.wait()
                deadline.cancel()


if __name__ == "__main__":
    verify(sys.argv[1])
