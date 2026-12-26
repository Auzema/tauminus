# Installing Tauminus

This guide covers v0.1.0 on Windows, macOS and Linux: what each system needs,
how to install each package, how to open a build that is not code-signed, how
updates work, and how to uninstall.

## Downloads

Every release is published in two places with the same files:

- the GitHub release, for example
  [v0.1.0](https://github.com/KKloudTarus/tauminus/releases/tag/v0.1.0);
- `https://download.kkloudtarus.net/tauminus/<version tag>/`, for example
  `https://download.kkloudtarus.net/tauminus/v0.1.0/`.

| Platform | Architecture | File | Kind |
|---|---|---|---|
| Windows | x64 | `Tauminus_0.1.0_x64-setup.exe` | Installer for the current user |
| Windows | x64 | `Tauminus_0.1.0_x64_en-US.msi` | Windows Installer package |
| macOS | Apple silicon and Intel | `Tauminus_0.1.0_universal.dmg` | Disk image with a universal app |
| Linux | x86_64 | `Tauminus_0.1.0_amd64.deb` | Debian and Ubuntu package |
| Linux | x86_64 | `Tauminus-0.1.0-1.x86_64.rpm` | Fedora and openSUSE package |
| Linux | x86_64 | `Tauminus_0.1.0_amd64.AppImage` | Single file for other distributions |

There are no builds for Windows on Arm or Linux on Arm. The files ending in
`.sig` and `.app.tar.gz`, and `latest.json`, are for the updater; you do not
need to download them.

## System requirements

### Windows

- Windows 10 or Windows 11, x64.
- The Microsoft Edge WebView2 runtime. Windows 11 includes it. Both installers
  download it from Microsoft when it is missing.

Local terminals run in Microsoft's console host from Windows Terminal, which
both installers include (`conpty.dll` and `OpenConsole.exe`, MIT). Unlike the
host built into Windows, it passes a terminal's OSC reply on to the program
that asked, which Claude Code needs to report its status. If either file is
missing or changed, terminals open in the built-in host.

### macOS

- One universal app runs on Apple silicon and Intel Macs.
- The app declares macOS 10.13 as its minimum (`LSMinimumSystemVersion` in
  its `Info.plist`). That is the Tauri default, as
  `apps/desktop/src-tauri/tauri.conf.json` sets no `minimumSystemVersion`.
  Releases are built and tested on GitHub's current macOS runner only, so
  older versions are untested. Report problems on them as bugs.

### Linux

- x86_64.
- The glibc of Ubuntu 22.04 or newer. Release builds are made on Ubuntu 22.04.
- WebKitGTK 2.40 or newer with the 4.1 API (`libwebkit2gtk-4.1-0` on Debian
  and Ubuntu). The `.deb` and `.rpm` install it as a dependency.
- For the AppImage, FUSE 2:
  - Ubuntu 22.04 and Debian: `sudo apt install libfuse2`
  - Ubuntu 24.04 and later: `sudo apt install libfuse2t64`
  - Fedora: `sudo dnf install fuse-libs`

### Agents

Tauminus starts coding agents; it does not install them. Install the CLI of
each agent you want on the host where it will run, this computer or a saved
SSH host:

| Agent | Command Tauminus looks for |
|---|---|
| Claude Code | `claude` |
| Codex | `codex` |
| OpenCode | `opencode` |
| Gemini CLI | `gemini` |
| Custom command | the executable you set |

**New tab** lists the agent CLIs found on the selected computer or host.
If a check fails, the disabled row explains why. To see missing CLIs or
check again after installing one, choose **New tab → Agent CLI settings…**
and select **Rescan** in **Agents & sessions**.

When you open an agent on a saved host, it runs in Normal mode. The CLI
uses its own approval settings. Full access (YOLO) is available only on
This computer after you confirm the selected tools in a system dialog.

Normal mode skips the supervised Codex version check. When supervision
is required, stable Codex releases before 0.149.0 use approval and sandbox
flags directly. Later releases need a verified helper. On POSIX systems,
the release must match an entry in
[`SUPERVISED_CODEX_VERSIONS`](../crates/tauminus-domain/src/agent_launch.rs)
(0.149.0 through 0.175.0). On local Windows x64, the helper accepts only
0.175.0.

A host needs no extra software for terminals. Without the guard helper on the
host, an SSH terminal or remote agent ends with its connection. With it, most of
them go on when the connection is lost or the app quits
([ADR 0053](adr/0053-session-holders.md)).

## Install

### Windows: setup.exe or MSI

Pick one of the two installers.

- **`Tauminus_0.1.0_x64-setup.exe`** installs Tauminus for your user account
  and does not need administrator rights. Pick it for a personal computer.
- **`Tauminus_0.1.0_x64_en-US.msi`** is a Windows Installer package. It asks
  for administrator rights and suits computers that are managed with
  software deployment tools.

Run the file you downloaded and follow the installer. Tauminus updates itself
with the same kind of installer you used.

### macOS

1. Open `Tauminus_0.1.0_universal.dmg`.
2. Drag Tauminus to Applications.
3. Start it from Applications. The first start of an unsigned build is
   blocked; see [macOS Gatekeeper](#macos-gatekeeper).

### Debian and Ubuntu

```sh
sudo apt install ./Tauminus_0.1.0_amd64.deb
```

Run it from your application menu or with `tauminus-desktop`.

### Fedora

```sh
sudo dnf install ./Tauminus-0.1.0-1.x86_64.rpm
```

### openSUSE

```sh
sudo zypper install --allow-unsigned-rpm ./Tauminus-0.1.0-1.x86_64.rpm
```

The package is not signed, so zypper needs `--allow-unsigned-rpm`.

### AppImage

```sh
chmod +x Tauminus_0.1.0_amd64.AppImage
./Tauminus_0.1.0_amd64.AppImage
```

The AppImage needs FUSE 2; see [Linux](#linux) for the package name.

## Unsigned builds

The v0.1.0 builds are not code-signed on any platform. Windows and macOS warn
before the first start. The README's
[code signing policy](../README.md#code-signing-policy) says what is signed in
later releases and by whom.

### macOS Gatekeeper

On macOS 15 and later:

1. Start Tauminus. macOS says it cannot verify the app. Choose Done.
2. Open System Settings, then Privacy & Security.
3. Find the message about Tauminus near the bottom and choose Open Anyway.
4. Confirm with your password. Later starts open without a prompt.

On macOS 14 and earlier, Control-click Tauminus in Applications, choose Open,
then choose Open in the dialog.

If macOS says that Tauminus "is damaged and can't be opened", the download
still carries the quarantine flag. Remove it, then start the app again:

```sh
xattr -dr com.apple.quarantine /Applications/Tauminus.app
```

### Windows SmartScreen

SmartScreen may say "Windows protected your PC". Choose More info, then Run
anyway. A signed installer names SignPath Foundation as its publisher; check
that it does.

### Windows Smart App Control

Smart App Control, on Windows 11, blocks unsigned apps. It has no exception for
a single app and does not show Run anyway. To run an unsigned build you would
have to turn Smart App Control off for the whole system, in Windows Security,
App & browser control, Smart App Control settings. Turning it off affects
every app, so decide whether that trade is worth it before you do it.

## Verifying a download

Download only from the GitHub release or from
`https://download.kkloudtarus.net/tauminus/`. Both are served over HTTPS.

No checksum file is published. The `.sig` files beside each package are
minisign signatures for the updater: Tauminus checks every update against the
public key built into the app before it installs it. They are not meant for
checking a first download by hand.

## Updates

- Tauminus looks for a new version when it starts, at most once a day, by
  reading `latest.json` from the latest GitHub release. A check at start says
  nothing unless it finds a version.
- To check now, open Settings, then Updates & dependencies, and choose Check
  for updates. The palette action "Check for updates" does the same.
- Nothing installs until you choose Download. Tauminus then downloads the
  update and installs it only if its signature checks against the key in the
  app and names the version announced.
- When it is ready, choose Restart now, or Later to apply it at the next
  start. Before the restart, Tauminus lists what the restart will end on this
  computer, such as local terminals, agents, transfers and forwarding.
- A `.deb` or `.rpm` install asks for your password to install the update.
- To turn off the check at start, run "Check for updates at start: turn on or
  off" from the command palette.

In Settings, open **Updates & dependencies**, choose the host and select
**Check dependencies**. Use **Open instructions** to see how to update a
CLI yourself. Tauminus does not install or update agent CLIs.

## Uninstall

- **Windows:** open Settings, then Apps (Installed apps on Windows 11, Apps &
  features on Windows 10), select Tauminus and choose Uninstall.
- **macOS:** quit Tauminus and move `/Applications/Tauminus.app` to the Trash.
- **Debian and Ubuntu:** `sudo apt remove tauminus`
- **Fedora:** `sudo dnf remove tauminus`
- **openSUSE:** `sudo zypper remove tauminus`
- **AppImage:** delete the file.

Uninstalling removes the program. Your data stays until you delete it.

### Where data lives

Tauminus keeps its data in folders named after its identifier,
`io.github.kkloudtarus.tauminus`:

| Platform | Settings, hosts, vault and history | Local data | Cache |
|---|---|---|---|
| Linux | `~/.config/io.github.kkloudtarus.tauminus` | `~/.local/share/io.github.kkloudtarus.tauminus` | `~/.cache/io.github.kkloudtarus.tauminus` |
| macOS | `~/Library/Application Support/io.github.kkloudtarus.tauminus` | the same folder | `~/Library/Caches/io.github.kkloudtarus.tauminus` |
| Windows | `%APPDATA%\io.github.kkloudtarus.tauminus` | `%LOCALAPPDATA%\io.github.kkloudtarus.tauminus` | `%LOCALAPPDATA%\io.github.kkloudtarus.tauminus` |

On Linux, `$XDG_CONFIG_HOME`, `$XDG_DATA_HOME` and `$XDG_CACHE_HOME` replace
`~/.config`, `~/.local/share` and `~/.cache` when they are set.

The first folder holds `hosts.json`, `vault.json`, `state.db`, `history.db`,
`settings.json`, `known_hosts`, recordings and transfer state. The local data
folder holds shell integration scripts, web preview data and downloaded
updates. The cache holds repository avatars.

If you turned on unlocking the vault with the system keychain, Tauminus also
keeps an entry under the service name `io.github.kkloudtarus.tauminus` in the
macOS Keychain, the Windows Credential Manager or the Linux Secret Service.

To remove everything, uninstall Tauminus, delete these folders and delete that
keychain entry. Deleting `vault.json` deletes every saved secret.

## Troubleshooting

- **"Tauminus is already open in another session of this account."** Only one
  Tauminus may use the data folder at a time. Close the other copy, for example
  in another desktop session, and start it again.
- **Logs on Linux and macOS.** Start Tauminus from a terminal with
  `TAUMINUS_LOG=debug`, for example `TAUMINUS_LOG=debug tauminus-desktop` on
  Linux or `TAUMINUS_LOG=debug /Applications/Tauminus.app/Contents/MacOS/tauminus-desktop`
  on macOS. Logs go to the terminal. Remove host names and secrets before you
  share them.
- **Logs on Windows.** Release builds run without a console window, so they
  show no logs.

Report a bug with the
[bug template](https://github.com/KKloudTarus/tauminus/issues/new/choose).
