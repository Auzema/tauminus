# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Exercise the release workflow's event guards without publishing anything."""

import re
from pathlib import Path

flow = (Path(__file__).resolve().parents[1] / ".github/workflows/release.yml").read_text(encoding="utf-8")


def step(name):
    return flow.split(f"      - name: {name}\n", 1)[1].split("\n      - ", 1)[0]


def steps(name):
    return [part.split("\n      - ", 1)[0] for part in flow.split(f"      - name: {name}\n")[1:]]


def job(name):
    return re.split(r"\n  [a-z][a-z-]*:\n", flow.split(f"\n  {name}:\n", 1)[1], maxsplit=1)[0]


def field(block, key):
    return next(line.split(": ", 1)[1] for line in block.splitlines() if line.strip().startswith(key + ": "))


def check(event, ref, publish):
    # These guards use only equality and conjunction. Unknown terms fail closed.
    def enabled(guard):
        matches = {f"github.event_name == '{event}'", f"github.ref_type == '{ref}'"}
        return all(term in matches for term in guard.split(" && "))

    # The build job and the first Windows job each check the tag.
    tag_checks = steps("Check that the tag matches the app version")
    assert len(tag_checks) == 2
    for block in tag_checks:
        assert enabled(field(block, "if")) == publish

    for name in (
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
    windows = field(flow, "SIGN_WINDOWS")
    assert windows.endswith(" && vars.SIGNPATH_ORGANIZATION_ID != '' }}")
    assert enabled(windows.removeprefix("${{ ").split(" && vars.")[0]) == publish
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

# Windows decides once, in its first job, whether this run signs. Every
# SignPath job follows that answer, holds the token in `release`, and only
# a signing run names an artifact `-unsigned`.
assert field(job("windows-helper"), "sign") == "${{ env.SIGN_WINDOWS }}"
signers = ("windows-helper-sign", "windows-app-sign", "windows-installers-sign")
for name in signers:
    block = job(name)
    assert field(block, "if") == "needs.windows-helper.outputs.sign == 'true'", name
    assert field(block, "environment") == "release", name
    assert "uses: $/.github/actions/signpath" in block, name
    assert "SIGNPATH_API_TOKEN" in block, name
assert flow.count("environment: release") == len(signers)
assert flow.count("secrets.SIGNPATH_API_TOKEN") == len(signers)
assert (
    "name: ${{ env.SIGN_WINDOWS == 'true' && 'windows-helper-unsigned' || 'windows-helper' }}"
    in job("windows-helper")
)
for name, artifact in (
    ("windows-build", "windows-app"),
    ("windows-bundle", "updates-windows"),
):
    unsigned = "windows-installers" if artifact == "updates-windows" else artifact
    assert (
        f"name: ${{{{ needs.windows-helper.outputs.sign == 'true' && '{unsigned}-unsigned' || '{artifact}' }}}}"
        in job(name)
    ), name
# Later jobs take only the signed artifacts, by exact name, and check
# their signatures against the decision, not the live variable.
downloads = {
    "windows-build": ["windows-helper"],
    "windows-bundle": ["windows-helper", "windows-app"],
}
for name, wanted in downloads.items():
    block = job(name)
    names = [line.split("name: ", 1)[1] for line in block.splitlines() if line.startswith("          name: ")]
    assert [n for n in names if n.startswith("windows-")] == wanted, name
    assert "pattern: windows-" not in block, name
bundle = job("windows-bundle")
assert field(bundle, "SIGNED") == "${{ needs.windows-helper.outputs.sign }}"
assert field(step("Check the app and helper are signed"), "if") == "env.SIGNED == 'true'"
# The composite action refuses anything but a pushed v* tag by itself.
action = (Path(__file__).resolve().parents[1] / ".github/actions/signpath/action.yml").read_text(encoding="utf-8")
assert "$env:GITHUB_EVENT_NAME -ne 'push' -or $env:GITHUB_REF_TYPE -ne 'tag'" in action
# It checks what SignPath returned with check-signed.ps1, which
# ci/test-check-signed.ps1 runs in CI, before uploading it: the files
# sent, as downloaded, against the files back from SignPath, for the
# publisher input.
verify = action.split("    - name: Check the signed files\n", 1)[1].split("\n    - ", 1)[0]
assert "PUBLISHER: ${{ inputs.publisher }}" in verify
assert "& (Join-Path $env:GITHUB_ACTION_PATH 'check-signed.ps1')" in verify
assert "-Unsigned (Join-Path $env:RUNNER_TEMP 'signpath/unsigned')" in verify
assert "-Signed (Join-Path $env:RUNNER_TEMP 'signpath/signed')" in verify
assert "-Publisher $env:PUBLISHER" in verify
assert "continue-on-error" not in verify and "if:" not in verify
assert "output-artifact-directory: ${{ runner.temp }}/signpath/signed" in action
assert "path: ${{ runner.temp }}/signpath/unsigned" in action
assert action.index("signpath/github-action-submit-signing-request@") < action.index("name: Check the signed files")
# The script is looked for before anything is sent to sign.
find = action.split("    - name: Find the signed-file check\n", 1)[1].split("\n    - ", 1)[0]
assert "Test-Path -LiteralPath (Join-Path $env:GITHUB_ACTION_PATH 'check-signed.ps1') -PathType Leaf" in find
assert "if:" not in find and "continue-on-error" not in find
assert action.index("name: Find the signed-file check") < action.index("signpath/github-action-submit-signing-request@")
assert action.index("name: Check the signed files") < action.index("actions/upload-artifact@")
assert "path: ${{ runner.temp }}/signpath/signed" in action.split("actions/upload-artifact@", 1)[1]
ci = (Path(__file__).resolve().parents[1] / ".github/workflows/ci.yml").read_text(encoding="utf-8")
assert "run: ./ci/test-check-signed.ps1" in ci.split("\n  signed-files:\n", 1)[1]
# The signed Windows installers reach the bundle folder that is uploaded,
# verified and attached like every other bundle.
publish_job = flow.split("\n  sign:\n")[1]
assert "windows-installers-sign" in field(publish_job, "needs")
assert "pattern: updates-*" in publish_job
assert "./*.msi ./*-setup.exe" in step("Attach to the draft release")
assert flow.index("bash ci/upload-release.sh") < flow.index("bash ci/verify-release.sh") < flow.index("gh release upload")
assert 'run: bash ci/upload-release.sh "$RUNNER_TEMP/updates"' in step("Upload to the download host")
assert 'run: bash ci/verify-release.sh "$RUNNER_TEMP/updates"' in step("Verify the public downloads")
assert "continue-on-error" not in step("Verify the public downloads")
assert "continue-on-error" not in step("Upload to the download host")
check("workflow_dispatch", "branch", False)
check("workflow_dispatch", "tag", False)
check("push", "tag", True)
