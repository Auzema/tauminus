# ADR 0033: Updates from the project's releases

- Status: accepted, amended 2026-11-30 (restart flow from the functional spec, 22.3),
  amended 2026-12-13 (bundles served from the download host; Windows signed
  through SignPath)
- Date: 2026-10-26

## Context

v0.5 lists auto-update with `tauri-plugin-updater`, its signing key in
CI secrets. An SSH client holds keys and passwords, so whoever can make
it install a build owns every server it reaches. Releases are built by
`.github/workflows/release.yml` as drafts the maintainer publishes.

## Decision

`tauri-plugin-updater` 2.14 (2.14.1 in `Cargo.lock`) reads `latest.json` from the latest
GitHub release, over HTTPS only. A bundle installs only when its
minisign signature checks against the public key in `tauri.conf.json`
and names the version `latest.json` announces (`requireSignedVersion`),
so an edited `latest.json` cannot pair a new version number with an
older bundle. The private key and its password live in the
`TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`
secrets of the `release` environment and nowhere in the repository.

The key never meets the build. The release builds and bundles without
it; a `sign` job then takes the bundles, builds only `cargo xtask`, and
with the key in reach runs `cargo xtask updater-sign`, which signs each
bundle as `tauri signer` does with `version:` in the trusted comment,
checks every signature with `minisign-verify` (what the app uses),
checks the key against the public key in `tauri.conf.json`, writes
`latest.json` with one entry per target the plugin looks up, and
attaches them to the draft release. No package install and no app build
runs in that job.

- Only a push of a `v*` tag may use the `release` environment. The
  maintainer approves each run and only repository admins can create,
  move or delete these tags. A manual run on a branch or a tag uses
  `updates-dry-run` and a temporary update key. It keeps workflow
  artifacts without creating a draft, uploading to R2 or attaching files.
- The release notes in `latest.json` are the tag's message
  (`git tag -a`).

- The plugin's `zip` feature is off. It only reads the formats of
  Tauri 1 (zipped Windows installers, gzipped AppImages), and the `zip`
  crate it brings had three open advisories (RUSTSEC-2026-0367 to
  0369). Windows gets the `.msi` or `.exe` itself, Linux the AppImage
  itself, macOS the `.app.tar.gz`, whose `tar` the plugin needs anyway.
  Its system proxy feature is off too, as for every other client here.
- The webview has no updater permission. It calls two app commands:
  `update_check`, which keeps the update it found, and `update_install`,
  which installs only that one and restarts. Release notes reach the
  view with control and bidi characters removed, cut to 4000
  characters, and are shown as text.
- A check gives up after 30 s. A download reports each whole percent
  and is given up after 60 s without a byte, however long it takes in
  all. Release builds take a bundle only from `https://github.com` or
  from `https://download.kkloudtarus.net/tauminus/` (see the amendment).
  Installing runs off the async workers, as a `.deb` or `.rpm` waits on
  a password dialog.
- The app looks when it starts, at most once a day, and the user can
  turn that off from the command palette. A look at start says nothing
  unless it finds a version; a check the user asks for always answers.
  Nothing installs until the user presses "Install and restart".
- Releases are no longer marked prerelease, as `releases/latest`
  skips prereleases; the draft the maintainer publishes is the last
  review.
- `.deb` and `.rpm` installs update through `dpkg -i` or `rpm -U`, as
  the plugin does, run through `pkexec`, else a password dialog for
  `sudo`, else `sudo` itself.

## Consequences

- The updater key cannot be rotated without a release that carries the
  new public key and is signed with the old one. Losing the private key
  or its password strands every installed copy on its version.
- Until a release is published with `latest.json`, a check finds
  nothing to read (404): quietly at start, as an error when asked.
- The `sign` job still builds `xtask`'s dependencies on the runner
  before the key arrives; a build script that left a process behind
  could read the next step's environment. That is a far smaller set than
  the app's crates and npm packages, and is the risk left.
- The plugin holds the whole bundle in memory and checks its signature
  on an async worker (about 1.5 ms per MB); a download cannot be capped
  in size from outside the plugin.
- Checked live with a debug build pointed at a local server, and
  bundles `cargo xtask updater-sign` signed with the real key: a
  signature for another file was refused, a `latest.json` announcing
  0.0.2 for a bundle signed as 0.0.1 was refused, a signature with no
  version was refused, and a correct one installed in place of the app
  file and restarted into it.
- `a_bundle_installs_only_as_it_was_signed_for_its_version` repeats
  those refusals on every CI run: `update_check` and the download
  `update_install` uses, with the settings in `tauri.conf.json`, against
  a local server and bundles signed by a test key. The stall abort
  has no test: it needs `STALL` and `WATCH` injected to run in time.

## Amendment: restart flow from the functional spec

Amended 2026-11-30 to follow [spec 22.3](../spec.md#223-updates). The signing
and checking above are unchanged.

- Installing and restarting become two steps. After the download and the
  signature check, the update waits in **Ready to restart**, and the user can
  restart now or later.
- Before the restart, the app lists what it affects on this device: local
  terminals and agents, transfers, forwarding, plain SSH sessions. It never
  says everything is safe because remote sessions use tmux.
- The app update is separate from host dependencies (tmux, Herdr Core), which
  are checked and updated per host from Settings, only on request, through the
  host's own install source.

## Amendment 2026-12-13: bundles on the download host

GitHub's release downloads are slow and uneven for many users in Asia.
The `sign` job now uploads the bundles, their signatures, `latest.json`
and the macOS `.dmg` to a Cloudflare R2 bucket, `tauminus-releases`,
under `tauminus/<tag>/`, served at `https://download.kkloudtarus.net`,
and `latest.json` names the bundles there.

- `latest.json` is still read from the latest GitHub release, so the
  draft the maintainer publishes stays the last review: until then no
  copy of the app is pointed at the new bundles.
- Signatures are unchanged: a bundle installs only when it checks
  against the public key, wherever it was downloaded from. The host
  check is a second fence: `https`, that host on its default port, and
  only the `/tauminus/` folder.
- The bucket's S3 keys (`R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY`,
  `R2_ENDPOINT`) live in the `release` environment beside the signing
  key, scoped to that one bucket. The upload must first list the tag's
  folder successfully and find it empty. Each write uses `If-None-Match: *`
  so a concurrent upload cannot replace a file. The job checks each
  stored length against the local file before checking the public URLs.
- Before attaching `latest.json`, the job downloads every file at its
  public URL, follows only HTTPS redirects and requires a final HTTP 200
  with exactly the local bytes. If the host blocks the runner or serves
  different bytes, the manifest stays off the draft.
- A retry starts with the same empty-folder check. Once any file has
  been uploaded, use a new version and tag, even for a partial upload.
  A cache can keep the old bytes for a year after a bucket object is
  removed. Never empty a folder to reuse its URLs.
- Whoever controls the Cloudflare account can replace a bundle, but not
  make the app install it; the worst they can do is make an update
  fail its signature check.

## Amendment 2026-12-13: Windows signed through SignPath

Windows warns before it runs an unsigned installer, and Smart App Control
can block unsigned programs. The Windows binaries and installers are
now signed with Authenticode through SignPath, with the certificate
SignPath Foundation gives open-source projects for free, once the
project's application is approved.

- The release signs on a pushed `v*` tag when the
  `SIGNPATH_ORGANIZATION_ID` repository variable is set, and builds
  unsigned otherwise, as before; the condition is the same
  `push`-and-tag test as every other publishing step.
  The first Windows job reads that once and every later one follows its
  output, so a variable changed during a run, or before a rerun of its
  failed jobs, cannot mix signed and unsigned steps.
  The API token, `SIGNPATH_API_TOKEN`, is a secret of the `release`
  environment only; the build jobs cannot read it, so the variable is the
  switch they can see, and a missing token fails the signing job instead
  of shipping unsigned.
- Signing rewrites a file, so Windows builds in three steps with a
  signing job after each, every step building from the last one's signed
  output. The local approval helper comes first, because the app pins its
  SHA-256 when it compiles. The app comes next, in two copies: tauri
  writes the installer kind into the app binary as it packs each
  installer, which the updater reads to pick `windows-x86_64-msi` or
  `-nsis`, and which would break a signature, so the release marks one
  copy per installer (`ci/bundle_type.py`, checked against the binary
  tauri itself packs), signs both, and packs each installer from its copy
  with `tauri bundle --no-binary-patching`. The installers come last, as
  files of their own: SignPath cannot open an NSIS installer.
- The update signatures, `latest.json` and the upload to the download
  host come after the last signing, so they cover the signed bytes. The
  signed installers go through the same guarded upload and public
  download check as every other bundle.
- SignPath takes the file as a workflow artifact of this repository,
  checks that every job leading to the request ran on a GitHub-hosted
  runner, checks the product name and version of every file against the
  release's, and an approver confirms each request in SignPath. The
  artifact configurations are kept in `.signpath/artifact-configurations/`,
  one per slug; SignPath holds its own copy, which must match.
- Each signing job checks that the same files came back, with a valid,
  timestamped signature whose certificate is SignPath Foundation's, and
  that a signed `.exe` is the file sent with a signature added. The bundle
  job refuses an unsigned app or helper in a signing run, and checks that
  both installers, unpacked, hold the app and every helper byte for
  byte.

Rejected:

- Signing only the installers: SmartScreen and Smart App Control
  judge the program that runs, so the app and the helper need signatures
  of their own.
- One signed app binary for both installers, left unmarked: the updater
  would read it as neither kind and take `windows-x86_64`, the NSIS
  installer, so an MSI install would update through NSIS.
- Azure Trusted Signing (Artifact Signing): a monthly fee, identity
  validation of the publisher that the project would have to pass and
  keep current, and signing tied to an Azure subscription.
- An OV or EV certificate from a certificate authority: a few hundred
  dollars a year, a hardware token or cloud HSM to hold the key, and
  either a self-hosted runner or another signing service to reach it.
- `bundle.windows.signCommand`: tauri would sign during the build, so
  the build job, which runs every npm and cargo build script, would hold
  the signing credential, and SignPath's origin check works on uploaded
  workflow artifacts, not on files a build hands it.

Consequences:

- A tag that signs waits for four approvals of the `release` environment
  (three signing jobs and the update signing) and three in SignPath, each
  within an hour of its job starting. A manual run, on a branch or a
  tag, never signs; it builds unsigned through the same steps, and is the
  way to try them before a tag.
- The uninstaller an NSIS installer writes at install time is unsigned:
  NSIS makes it inside the installer, out of SignPath's reach.
- The helper now carries Windows version information (product Tauminus,
  the release's version), which SignPath Foundation requires of every
  signed file.
- SignPath Foundation may revoke the certificate or end the service if
  its terms are broken; the release then builds unsigned again once the
  variable is removed.
