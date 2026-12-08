// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

#[derive(Clone, Copy, PartialEq)]
enum Cut {
    None,
    RenameReply,
    BeforeMetadata,
    AfterRetirement,
    NoDirectorySetHandle,
    NoHandleRenameReply,
    CleanupReply,
}

async fn frame(input: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Vec<u8>> {
    let size = input.read_u32().await?;
    assert!(size > 0 && size <= 1024 * 1024);
    let mut data = vec![0; size as usize];
    input.read_exact(&mut data).await?;
    Ok(data)
}
async fn send(output: &mut (impl AsyncWrite + Unpin), data: &[u8]) -> std::io::Result<()> {
    output.write_u32(u32::try_from(data.len()).unwrap()).await?;
    output.write_all(data).await?;
    output.flush().await
}

// A single local OpenSSH subsystem, with a deterministic interruption between
// two complete SFTP packets. No listener, user account, or external target.
async fn session(binary: &Path, home: &Path, cut: Cut) -> Sftp {
    session_with_gate(binary, home, cut, None).await
}

struct ReplyGate {
    renames: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    kind: u8,
    reached: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

async fn session_with_gate(
    binary: &Path,
    home: &Path,
    cut: Cut,
    mut gate: Option<ReplyGate>,
) -> Sftp {
    let mut command = tokio::process::Command::new(binary);
    if matches!(cut, Cut::NoDirectorySetHandle | Cut::NoHandleRenameReply) {
        command.args(["-P", "fsetstat"]);
    }
    let mut child = command
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (client, mut wire) = tokio::io::duplex(262_144);
    tokio::spawn(async move {
        let mut renamed = false;
        let count = gate.as_ref().map(|g| g.renames.clone());
        while let Ok(request) = frame(&mut wire).await {
            let kind = request[0];
            // The capability check renames disposable siblings before the
            // folder operation. Only the latter reaches the publication gate.
            let probe = request.windows(6).any(|part| part == b"/.tmp-");
            if kind == 18
                && !probe
                && let Some(count) = &count
            {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            if cut == Cut::BeforeMetadata && renamed && kind == 10 {
                break;
            } // FSETSTAT
            if send(&mut stdin, &request).await.is_err() {
                break;
            }
            let Ok(reply) = frame(&mut stdout).await else {
                break;
            };
            let success = reply.first() == Some(&101) && reply.get(5..9) == Some(&[0, 0, 0, 0]); // STATUS OK
            if success && kind == 18 && !probe {
                // RENAME
                renamed = true;
                if matches!(cut, Cut::RenameReply | Cut::NoHandleRenameReply) {
                    break;
                }
            }
            // REMOVE only retires the private holder's seal, after metadata confirmation.
            if success && kind == 13 && renamed && cut == Cut::CleanupReply {
                break;
            }
            if success && kind == 15 && !probe && cut == Cut::AfterRetirement {
                break;
            } // RMDIR
            if !probe && gate.as_ref().is_some_and(|g| g.kind == kind) {
                let gate = gate.take().unwrap();
                gate.reached.send(()).unwrap();
                gate.release.await.unwrap();
            }
            if send(&mut wire, &reply).await.is_err() {
                break;
            }
        }
        drop(wire);
        let _ = child.kill().await;
    });
    Sftp::from_stream(client, None).await.unwrap()
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    shared: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("tauminus-recovery-{:016x}", rand::random::<u64>()));
        let home = root.join("home");
        let shared = root.join("shared");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        Self { root, home, shared }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for path in [
            self.shared.join("copied"),
            self.shared.join("copied/nested"),
        ] {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
fn binary() -> Option<PathBuf> {
    let found = [
        "/usr/lib/openssh/sftp-server",
        "/usr/libexec/sftp-server",
        "/usr/libexec/openssh/sftp-server",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.is_file());
    assert!(
        found.is_some() || std::env::var_os("CI").is_none(),
        "CI requires the OpenSSH SFTP subsystem"
    );
    found
}

#[tokio::test]
async fn cancel_at_a_held_reply_stops_only_unsubmitted_directory_renames() {
    let Some(bin) = binary() else { return };
    // MKDIR creates the marker, SETSTAT prepares the fallback metadata, RENAME commits.
    for (cut, kind) in [
        (Cut::None, 14),
        (Cut::NoDirectorySetHandle, 9),
        (Cut::None, 18),
    ] {
        let f = Fixture::new();
        let dest = f.home.join("copy");
        let setup = session(&bin, &f.home, Cut::None).await;
        let dir = setup
            .prepare_sftp_directory(dest.to_str().unwrap(), 0o755, Some(1_700_000_000))
            .await
            .unwrap();
        let (reached, waiting) = tokio::sync::oneshot::channel();
        let (release, held) = tokio::sync::oneshot::channel();
        let renames = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sftp = session_with_gate(
            &bin,
            &f.home,
            cut,
            Some(ReplyGate {
                renames: renames.clone(),
                kind,
                reached,
                release: held,
            }),
        )
        .await;
        let (stop, receiver) = tokio::sync::watch::channel(());
        let task =
            tokio::spawn(async move { sftp.publish_directory_until(&dir, Some(&receiver)).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap();
        drop(stop);
        release.send(()).unwrap();
        let result = task.await.unwrap();
        assert_eq!(
            renames.load(std::sync::atomic::Ordering::Relaxed),
            usize::from(kind == 18)
        );
        if kind == 18 {
            result.unwrap();
            let stat = std::fs::metadata(&dest).unwrap();
            assert_eq!((stat.mode() & 0o777, stat.mtime()), (0o755, 1_700_000_000));
        } else {
            assert!(matches!(result, Err(SftpError::Cancelled)));
            assert!(!dest.exists());
        }
    }
}

#[tokio::test]
async fn nested_sftp_publication_recovers_a_lost_rename_reply_and_interrupted_metadata() {
    let Some(bin) = binary() else { return };
    let f = Fixture::new();
    let dest = f.shared.join("copied");
    let first = session(&bin, &f.home, Cut::None).await;
    let outer = first
        .prepare_sftp_directory(dest.to_str().unwrap(), 0o555, Some(1_700_000_000))
        .await
        .unwrap();
    let inner = first
        .prepare_sftp_directory(
            &remote_join(&outer.work_path, "nested"),
            0o555,
            Some(1_600_000_000),
        )
        .await
        .unwrap();
    std::fs::write(Path::new(&inner.work_path).join("data"), b"copied bytes").unwrap();
    assert!(
        session(&bin, &f.home, Cut::RenameReply)
            .await
            .publish_sftp_directory(&inner, None)
            .await
            .is_err()
    );
    assert!(!Path::new(&inner.work_path).exists());
    session(&bin, &f.home, Cut::None)
        .await
        .publish_sftp_directory(&inner, None)
        .await
        .unwrap();
    assert!(!dest.exists());
    assert!(
        session(&bin, &f.home, Cut::BeforeMetadata)
            .await
            .publish_sftp_directory(&outer, None)
            .await
            .is_err()
    );
    assert_eq!(std::fs::metadata(&dest).unwrap().mode() & 0o777, 0o700);
    // An ordinary different directory at the final name must remain untouched,
    // even when it has the same owner and mode as the interrupted copy.
    let saved = f.shared.join("original");
    std::fs::rename(&dest, &saved).unwrap();
    std::fs::create_dir(&dest).unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o700)).unwrap();
    let retry = session(&bin, &f.home, Cut::None).await;
    assert!(retry.publish_sftp_directory(&outer, None).await.is_err());
    assert_eq!(std::fs::metadata(&dest).unwrap().mode() & 0o777, 0o700);
    std::fs::remove_dir(&dest).unwrap();
    std::fs::rename(&saved, &dest).unwrap();
    retry.publish_sftp_directory(&outer, None).await.unwrap();
    retry.publish_sftp_directory(&outer, None).await.unwrap();
    for (dir, mtime) in [
        (&dest, 1_700_000_000),
        (&dest.join("nested"), 1_600_000_000),
    ] {
        let stat = std::fs::metadata(dir).unwrap();
        assert_eq!((stat.mode() & 0o777, stat.mtime()), (0o555, mtime));
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
    }
    assert_eq!(
        std::fs::read(dest.join("nested/data")).unwrap(),
        b"copied bytes"
    );
}

#[tokio::test]
async fn a_server_without_directory_fsetstat_can_still_publish_in_a_protected_parent() {
    let Some(bin) = binary() else { return };
    let f = Fixture::new();
    let dest = f.home.join("copy");
    let sftp = session(&bin, &f.home, Cut::NoDirectorySetHandle).await;
    let dir = sftp
        .prepare_sftp_directory(dest.to_str().unwrap(), 0o755, Some(1_700_000_000))
        .await
        .unwrap();
    std::fs::write(Path::new(&dir.work_path).join("child"), b"data").unwrap();
    sftp.publish_sftp_directory(&dir, None).await.unwrap();
    let attrs = std::fs::metadata(&dest).unwrap();
    assert_eq!(
        (attrs.mode() & 0o777, attrs.mtime()),
        (0o755, 1_700_000_000)
    );
    assert_eq!(std::fs::read(dest.join("child")).unwrap(), b"data");
    assert_eq!(std::fs::read_dir(dest).unwrap().count(), 1);
}

// Restart from the original source into a new wrapper with independent directory receipts.
async fn restart_in_new_folder(sftp: &Sftp, base: &Path, name: &str, original: Option<&[u8]>) {
    let destination = base.join("Restart");
    let wrapper = sftp
        .prepare_sftp_directory(destination.to_str().unwrap(), 0o700, None)
        .await
        .unwrap();
    let nested = sftp
        .prepare_sftp_directory(
            &remote_join(&wrapper.work_path, name),
            0o555,
            Some(1_700_000_000),
        )
        .await
        .unwrap();
    if let Some(bytes) = original {
        std::fs::write(Path::new(&nested.work_path).join("child"), bytes).unwrap();
    }
    sftp.publish_sftp_directory(&nested, None).await.unwrap();
    sftp.publish_sftp_directory(&wrapper, None).await.unwrap();
    let copied = destination.join(name);
    let stat = std::fs::metadata(&copied).unwrap();
    assert_eq!((stat.mode() & 0o777, stat.mtime()), (0o555, 1_700_000_000));
    assert_eq!(
        std::fs::read_dir(&copied).unwrap().count(),
        usize::from(original.is_some())
    );
    if let Some(bytes) = original {
        assert_eq!(std::fs::read(copied.join("child")).unwrap(), bytes);
    }
    std::fs::set_permissions(&copied, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn retirement_without_a_final_metadata_ack_retains_the_error() {
    let Some(bin) = binary() else { return };
    let f = Fixture::new();
    let dest = f.shared.join("copied");
    let cut = session(&bin, &f.home, Cut::AfterRetirement).await;
    let stage = cut
        .prepare_sftp_directory(dest.to_str().unwrap(), 0o555, Some(1_700_000_000))
        .await
        .unwrap();
    assert!(cut.publish_sftp_directory(&stage, None).await.is_err());
    let error = session(&bin, &f.home, Cut::None)
        .await
        .publish_sftp_directory(&stage, None)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("retired before its final metadata"),
        "{error}"
    );
    let before = std::fs::metadata(&dest).unwrap();
    let retry = session(&bin, &f.home, Cut::None).await;
    restart_in_new_folder(&retry, &f.shared, "copied", None).await;
    let after = std::fs::metadata(&dest).unwrap();
    assert_eq!(
        (after.ino(), after.mode(), after.mtime()),
        (before.ino(), before.mode(), before.mtime())
    );
    assert_eq!(after.mode() & 0o777, 0o700);
}

#[tokio::test]
async fn lost_fallback_rename_preserves_verified_metadata_and_keeps_the_uncertain_row_failed() {
    let Some(bin) = binary() else { return };
    let f = Fixture::new();
    let dest = f.home.join("copied");
    let cut = session(&bin, &f.home, Cut::NoHandleRenameReply).await;
    let stage = cut
        .prepare_sftp_directory(dest.to_str().unwrap(), 0o555, Some(1_700_000_000))
        .await
        .unwrap();
    std::fs::write(Path::new(&stage.work_path).join("child"), b"contents").unwrap();
    assert!(cut.publish_sftp_directory(&stage, None).await.is_err());
    let attrs = std::fs::metadata(&dest).unwrap();
    assert_eq!(
        (attrs.mode() & 0o777, attrs.mtime()),
        (0o555, 1_700_000_000)
    );
    assert_eq!(std::fs::read(dest.join("child")).unwrap(), b"contents");
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
    let error = session(&bin, &f.home, Cut::NoDirectorySetHandle)
        .await
        .publish_sftp_directory(&stage, None)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("did not confirm its rename"),
        "{error}"
    );
    let retry = session(&bin, &f.home, Cut::NoDirectorySetHandle).await;
    restart_in_new_folder(&retry, &f.home, "copied", Some(b"contents")).await;
    let after = std::fs::metadata(&dest).unwrap();
    assert_eq!(
        (after.ino(), after.mode(), after.mtime()),
        (attrs.ino(), attrs.mode(), attrs.mtime())
    );
    assert_eq!(std::fs::read(dest.join("child")).unwrap(), b"contents");
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn a_confirmed_child_resumes_private_cleanup_before_its_parent_publishes() {
    let Some(bin) = binary() else { return };
    let f = Fixture::new();
    let dest = f.shared.join("copied");
    let first = session(&bin, &f.home, Cut::None).await;
    let outer = first
        .prepare_sftp_directory(dest.to_str().unwrap(), 0o555, Some(1_700_000_000))
        .await
        .unwrap();
    let inner = first
        .prepare_sftp_directory(
            &remote_join(&outer.work_path, "nested"),
            0o555,
            Some(1_600_000_000),
        )
        .await
        .unwrap();
    std::fs::write(Path::new(&inner.work_path).join("data"), b"complete child").unwrap();
    assert!(
        session(&bin, &f.home, Cut::CleanupReply)
            .await
            .publish_sftp_directory(&inner, None)
            .await
            .is_err()
    );
    assert!(!dest.exists());
    let retry = session(&bin, &f.home, Cut::None).await;
    retry.publish_sftp_directory(&inner, None).await.unwrap();
    retry.publish_sftp_directory(&outer, None).await.unwrap();
    for (path, mtime) in [
        (&dest, 1_700_000_000),
        (&dest.join("nested"), 1_600_000_000),
    ] {
        let stat = std::fs::metadata(path).unwrap();
        assert_eq!((stat.mode() & 0o777, stat.mtime()), (0o555, mtime));
        assert_eq!(std::fs::read_dir(path).unwrap().count(), 1);
    }
    assert_eq!(
        std::fs::read(dest.join("nested/data")).unwrap(),
        b"complete child"
    );
}
