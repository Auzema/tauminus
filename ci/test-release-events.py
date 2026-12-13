# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Exercise the release workflow's event guards without publishing anything."""

from pathlib import Path

flow = (Path(__file__).resolve().parents[1] / ".github/workflows/release.yml").read_text(encoding="utf-8")


def step(name):
    return flow.split(f"      - name: {name}\n", 1)[1].split("\n      - ", 1)[0]


def field(block, key):
    return next(line.split(": ", 1)[1] for line in block.splitlines() if line.strip().startswith(key + ": "))


def check(event, ref, publish):
    # These guards use only equality and conjunction. Unknown terms fail closed.
    def enabled(guard):
        matches = {f"github.event_name == '{event}'", f"github.ref_type == '{ref}'"}
        return all(term in matches for term in guard.split(" && "))

    for name in (
        "Check that the tag matches the app version",
        "Read the release notes",
        "Sign",
        "Upload to the download host",
        "Verify the public downloads",
        "Attach to the draft release",
    ):
        assert enabled(field(step(name), "if")) == publish, name

    for name in ("Build, signed and notarized", "Build, unsigned"):
        tag = field(step(name), "tagName")
        assert tag.endswith(" && github.ref_name || '' }}")
        assert enabled(tag.removeprefix("${{ ").split(" && github.ref_name")[0]) == publish, name

    apple = [line.split("SIGN_MACOS: ${{ ")[1] for line in flow.splitlines() if "SIGN_MACOS: ${{ " in line]
    assert len(apple) == 2
    for guard in apple:
        assert enabled(guard.split(" && matrix.name")[0]) == publish
    env = field(flow.split("\n  sign:\n")[1], "environment")
    assert env.endswith(" && 'release' || 'updates-dry-run' }}")
    assert enabled(env.removeprefix("${{ ").split(" && 'release'")[0]) == publish
    dry = step("Sign with a key made for this run")
    assert enabled(field(dry, "if")) != publish and "--dry-run" in dry
    artifacts = flow.split("name: updates-dry-run")[0].rsplit("      - uses: ", 1)[1]
    assert artifacts.startswith("actions/upload-artifact@") and enabled(field(artifacts, "if")) != publish
    print(event, ref, "publish" if publish else "dry run")


# A new platform can add a separate signing path. Its tag check needs the event too.
for line in flow.splitlines():
    if "github.ref_type" in line:
        assert "github.event_name == 'push' && github.ref_type == 'tag'" in line, line
assert 'tags: ["v*"]' in flow
assert flow.index("bash ci/upload-release.sh") < flow.index("bash ci/verify-release.sh") < flow.index("gh release upload")
assert 'run: bash ci/upload-release.sh "$RUNNER_TEMP/updates"' in step("Upload to the download host")
assert 'run: bash ci/verify-release.sh "$RUNNER_TEMP/updates"' in step("Verify the public downloads")
assert "continue-on-error" not in step("Verify the public downloads")
assert "continue-on-error" not in step("Upload to the download host")
check("workflow_dispatch", "branch", False)
check("workflow_dispatch", "tag", False)
check("push", "tag", True)
