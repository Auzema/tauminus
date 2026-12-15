// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! SFTP against a real OpenSSH server running `internal-sftp`. sshd runs
//! as the current user, so "remote" paths are on this machine too.

#![cfg(unix)]

#[path = "sftp/demo_m8.rs"]
mod demo_m8;
#[path = "support/download_link.rs"]
mod download_link;
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use support::*;
use tauminus_app::ports::{
    Download, EntryKind, FsError, SftpError, SftpPort, SshConnection, SshConnector, TransferJob,
    TransferProgress, Upload,
};
use tauminus_app::project_files::contract::run_project_fs_contract;
use tauminus_domain::{HostPath, Route};
use tauminus_ssh::{AgentSource, HostKeyStore, RusshConnector};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

const MIB: usize = 1024 * 1024;

struct Setup {
    sshd: Sshd,
    scratch: Scratch,
    connector: RusshConnector,
    target: tauminus_domain::SshTarget,
    connection: Arc<dyn SshConnection>,
    sftp: Arc<dyn SftpPort>,
}

impl Setup {
    /// SFTP on a new connection, as after a reconnect.
    async fn again(&self) -> (Arc<dyn SshConnection>, Arc<dyn SftpPort>) {
        let connection = self
            .connector
            .connection(
                &self.target,
                ScriptedPrompter::new(vec![]),
                Arc::default(),
                false,
            )
            .await
            .expect("logs in again");
        let sftp = connection.open_sftp().await.expect("sftp starts again");
        (connection, sftp)
    }
}

impl Setup {
    /// A path in the scratch directory, as a string for the server.
    fn remote(&self, name: &str) -> String {
        self.scratch.path(name).to_string_lossy().into_owned()
    }
}

async fn setup() -> Option<Setup> {
    setup_with("internal-sftp").await
}

async fn setup_with(subsystem: &str) -> Option<Setup> {
    setup_with_config(vec![format!("Subsystem sftp {subsystem}")]).await
}

async fn setup_with_config(extra: Vec<String>) -> Option<Setup> {
    let binary = sshd_binary()?;
    let scratch = Scratch::new("sftp");
    keygen(&scratch.0, &["-q", "-t", "ed25519", "-N", "", "-f", "id"]);
    let sshd = Sshd::start(
        &binary,
        &[&scratch.path("id.pub")],
        None,
        SshdOptions {
            extra,
            ..SshdOptions::default()
        },
    );
    std::fs::write(
        scratch.path("known_hosts"),
        format!("[127.0.0.1]:{} {}", sshd.port, sshd.host_public_key()),
    )
    .unwrap();
    let store = HostKeyStore::new(
        vec![scratch.path("known_hosts")],
        scratch.path("tauminus_known_hosts"),
    );
    let connector = RusshConnector::new(store, Some(scratch.0.clone()), AgentSource::None);
    let target = target(
        sshd.endpoint(),
        vec![],
        Route::Direct,
        key_auth(&[scratch.path("id")]),
    );
    let connection = connector
        .connection(
            &target,
            ScriptedPrompter::new(vec![]),
            Arc::default(),
            false,
        )
        .await
        .expect("logs in");
    let sftp = connection.open_sftp().await.expect("sftp starts");
    Some(Setup {
        sshd,
        scratch,
        connector,
        target,
        connection,
        sftp,
    })
}

#[tokio::test]
async fn project_fs_contract_against_openssh() {
    let Some(setup) = setup().await else { return };
    let fs = setup.connection.open_project_fs().await.unwrap();
    let root = setup.scratch.path("project");
    let outside = setup.scratch.path("outside");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(&outside, b"outside the project").unwrap();
    std::os::unix::fs::symlink(outside, root.join("outside-link")).unwrap();
    let root = HostPath::parse(fs.family(), root.to_str().unwrap()).unwrap();
    run_project_fs_contract(
        fs,
        root,
        Some("outside-link"),
        tauminus_pty::create_download_stage,
    )
    .await;
}

#[tokio::test]
async fn project_reads_work_with_forced_sftp_but_staging_is_refused() {
    let Some(setup) = setup_with_config(vec![
        "Subsystem sftp internal-sftp".into(),
        "ForceCommand internal-sftp".into(),
    ])
    .await
    else {
        return;
    };
    std::fs::write(setup.scratch.path("original"), b"original").unwrap();
    let fs = setup.connection.open_project_fs().await.unwrap();
    let original = setup.remote("original");
    let stage = setup.remote(".tauminus-save-guard");
    assert!(
        fs.list(&setup.remote(""))
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.name == "original")
    );
    assert_eq!(fs.stat(&original).await.unwrap().known_size, Some(8));
    let reader = fs.open_read(&original).await.unwrap();
    assert_eq!(reader.read_at(0, 8).await.unwrap(), b"original");
    reader.close().await.unwrap();
    assert!(matches!(
        fs.write_staged(&stage, b"new data", None).await,
        Err(FsError::CannotReplace { .. })
    ));
    assert!(matches!(
        fs.copy_to_staged(&original, &stage, None).await,
        Err(FsError::CannotReplace { .. })
    ));
    assert!(!Path::new(&stage).exists());
    assert_eq!(std::fs::read(original).unwrap(), b"original");
    std::fs::create_dir(setup.scratch.path("dir")).unwrap();
    fs.rename_no_replace(&setup.remote("dir"), &setup.remote("renamed"))
        .await
        .unwrap();
    assert!(setup.scratch.path("renamed").is_dir());
}

#[tokio::test]
async fn project_sftp_rename_moves_files_links_and_directories_without_replacing_an_existing_name()
{
    let Some(setup) = setup().await else { return };
    let fs = setup.connection.open_project_fs().await.unwrap();
    std::fs::write(setup.scratch.path("file"), b"file").unwrap();
    std::os::unix::fs::symlink("renamed-file", setup.scratch.path("link")).unwrap();
    std::fs::create_dir(setup.scratch.path("dir")).unwrap();
    std::fs::write(setup.scratch.path("occupied"), b"original").unwrap();

    for name in ["file", "link", "dir"] {
        assert!(matches!(
            fs.rename_no_replace(&setup.remote(name), &setup.remote("occupied"))
                .await,
            Err(FsError::AlreadyExists(_))
        ));
        assert_eq!(
            std::fs::read(setup.scratch.path("occupied")).unwrap(),
            b"original"
        );
        let new = format!("renamed-{name}");
        fs.rename_no_replace(&setup.remote(name), &setup.remote(&new))
            .await
            .unwrap();
        assert!(matches!(
            fs.lstat(&setup.remote(name)).await,
            Err(FsError::NotFound(_))
        ));
    }
    assert_eq!(
        std::fs::read(setup.scratch.path("renamed-file")).unwrap(),
        b"file"
    );
    assert_eq!(
        std::fs::read_link(setup.scratch.path("renamed-link")).unwrap(),
        Path::new("renamed-file")
    );
    assert!(setup.scratch.path("renamed-dir").is_dir());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn openssh_default_acl_refuses_group_or_other_access_and_keeps_private_save_available() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use tauminus_app::project_files::contract::project_files_for_test;
    use tauminus_app::project_files::{ProjectFilesError, ProjectScope, WriteOptions};
    use tauminus_domain::HostRef;

    let Some(setup) = setup().await else { return };
    let root = setup.scratch.path("project");
    std::fs::create_dir(&root).unwrap();
    let target = root.join("target");
    let other = root.join("other");
    let private = root.join("private");
    for (path, bytes, mode) in [
        (&target, b"group".as_slice(), 0o640),
        (&other, b"other".as_slice(), 0o604),
        (&private, b"private".as_slice(), 0o600),
    ] {
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    symlink("private", root.join("link")).unwrap();
    if !set_linux_default_acl(&root).await {
        return;
    }

    let fs = setup.connection.open_project_fs().await.unwrap();
    let scope = ProjectScope {
        host: HostRef::Local,
        root: HostPath::parse(fs.family(), root.to_str().unwrap()).unwrap(),
    };
    let files = project_files_for_test(fs.clone(), tauminus_pty::create_download_stage);
    assert!(
        fs.list(root.to_str().unwrap())
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.name == "target")
    );
    assert_eq!(
        fs.stat(target.to_str().unwrap()).await.unwrap().known_size,
        Some(5)
    );
    let reader = fs.open_read(target.to_str().unwrap()).await.unwrap();
    assert_eq!(reader.read_at(0, 5).await.unwrap(), b"group");
    reader.close().await.unwrap();

    for (name, bytes, mode) in [("target", b"group", 0o640), ("other", b"other", 0o604)] {
        let save = files
            .write(&scope, name, "new", WriteOptions::default())
            .await;
        assert!(
            matches!(
                save,
                Err(ProjectFilesError::Fs(FsError::CannotReplace { .. }))
            ),
            "{save:?}"
        );
        let copy = files.copy(&scope, "private", name, true).await;
        assert!(
            matches!(
                copy,
                Err(ProjectFilesError::Fs(FsError::CannotReplace { .. }))
            ),
            "{copy:?}"
        );
        let path = root.join(name);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
    files
        .write(&scope, "private", "private new", WriteOptions::default())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&private).unwrap(), b"private new");
    assert_eq!(
        std::fs::metadata(&private).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(std::fs::read_dir(root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".tauminus-save-")
    }));
}

#[cfg(target_os = "linux")]
async fn set_linux_default_acl(root: &Path) -> bool {
    let result = tokio::process::Command::new("python3")
        .args([
            "-c",
            r#"
import errno, os, struct, sys
acl = struct.pack("<I", 2) + b"".join(struct.pack("<HHI", *entry) for entry in
    [(1, 7, 0xffffffff), (2, 4, 65534), (4, 0, 0xffffffff),
     (16, 4, 0xffffffff), (32, 0, 0xffffffff)])
try:
    os.setxattr(sys.argv[1], "system.posix_acl_default", acl)
except OSError as e:
    if e.errno in (errno.EOPNOTSUPP, errno.ENOSYS):
        sys.exit(77)
    raise
"#,
        ])
        .arg(root)
        .output()
        .await
        .unwrap();
    if result.status.code() == Some(77) {
        return false;
    }
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    true
}

#[cfg(target_os = "macos")]
mod macos_project_acl {
    use super::*;
    use tauminus_app::project_files::contract::project_files_for_test;
    use tauminus_app::project_files::{ProjectFilesError, ProjectScope, ReadOutcome, WriteOptions};
    use tauminus_domain::HostRef;

    #[tokio::test]
    async fn inheritable_read_acl_refuses_project_save_and_copy_but_allows_reads() {
        exercise_acl("everyone allow read,file_inherit,directory_inherit", true).await;
    }

    #[tokio::test]
    async fn non_inheritable_acl_allows_project_save_and_copy() {
        exercise_acl("everyone deny delete", false).await;
    }

    async fn exercise_acl(acl: &str, inherits: bool) {
        let Some(setup) = setup().await else { return };
        let root = setup.scratch.path("project");
        std::fs::create_dir(&root).unwrap();
        let target = root.join("original");
        std::fs::write(&target, b"original").unwrap();
        std::fs::write(root.join("source"), b"copied").unwrap();
        set_acl(&root, &["+a", acl]).await;

        let fs = setup.connection.open_project_fs().await.unwrap();
        let scope = ProjectScope {
            host: HostRef::Local,
            root: HostPath::parse(fs.family(), root.to_str().unwrap()).unwrap(),
        };
        let files = project_files_for_test(fs, tauminus_pty::create_download_stage);
        let read = files.read(&scope, "original", None).await.unwrap();
        let save = files
            .write(&scope, "original", "saved", WriteOptions::default())
            .await;
        let after_save = std::fs::read(&target).unwrap();
        let copy = files.copy(&scope, "source", "original", true).await;
        let after_copy = std::fs::read(&target).unwrap();
        set_acl(&root, &["-N"]).await;

        assert!(matches!(read, ReadOutcome::Text { bytes, .. } if bytes == b"original"));
        if inherits {
            assert_parent_acl_refusal(&save);
            assert_parent_acl_refusal(&copy);
            assert_eq!(after_save, b"original");
            assert_eq!(after_copy, b"original");
        } else {
            save.unwrap();
            copy.unwrap();
            assert_eq!(after_save, b"saved");
            assert_eq!(after_copy, b"copied");
        }
        assert!(std::fs::read_dir(root).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tauminus-save-")
        }));
    }

    async fn set_acl(path: &Path, args: &[&str]) {
        let output = tokio::process::Command::new("/bin/chmod")
            .args(args)
            .arg(path)
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn assert_parent_acl_refusal<T: std::fmt::Debug>(result: &Result<T, ProjectFilesError>) {
        assert!(
            matches!(
                result,
                Err(ProjectFilesError::Fs(FsError::CannotReplace { reason, .. }))
                    if reason.contains("has an inheritable access control list")
            ),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn project_listing_preserves_the_valid_replacement_character_filename() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use tauminus_app::WriteOptions;
    use tauminus_app::project_files::contract::project_files_for_test;

    let Some(setup) = setup().await else { return };
    let fs = setup.connection.open_project_fs().await.unwrap();
    let root = setup.scratch.path("project");
    std::fs::create_dir(&root).unwrap();
    let invalid = root.join(OsStr::from_bytes(b"note-\xff.txt"));
    let valid = root.join("note-\u{FFFD}.txt");
    let made = made_non_utf8(std::fs::write(&invalid, b"invalid-utf8"));
    std::fs::write(&valid, b"valid-replacement").unwrap();
    let root = HostPath::parse(fs.family(), root.to_str().unwrap()).unwrap();
    let files = project_files_for_test(Arc::clone(&fs), tauminus_pty::create_download_stage);
    let scope = tauminus_app::ProjectScope {
        host: tauminus_domain::HostRef::Local,
        root,
    };
    let listing = files.list(&scope, "").await.unwrap();
    assert_eq!(listing.entries.len(), 1);
    let name = &listing.entries[0].raw_name;
    assert_eq!(name, "note-\u{FFFD}.txt");
    files
        .write(&scope, name, "updated", WriteOptions::default())
        .await
        .unwrap();
    assert_eq!(std::fs::read(valid).unwrap(), b"updated");
    if !made {
        return;
    }
    assert_eq!(std::fs::read(&invalid).unwrap(), b"invalid-utf8");

    let link = setup.scratch.path("project/invalid-link");
    std::os::unix::fs::symlink(invalid, &link).unwrap();
    let link = link.to_str().unwrap();
    assert!(matches!(
        fs.canonicalize(link).await,
        Err(FsError::Io(message)) if message == "remote path is not valid UTF-8"
    ));
    assert!(matches!(
        setup.sftp.canonicalize(link).await,
        Err(SftpError::Server(message)) if message == "remote path is not valid UTF-8"
    ));
}

/// Writes `size` bytes no two MiB of which are alike, so a block copied to
/// the wrong place changes the checksum.
async fn write_pattern(path: &Path, size: usize) {
    let mut file = tokio::io::BufWriter::new(tokio::fs::File::create(path).await.unwrap());
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut block = vec![0_u8; MIB];
    let mut left = size;
    while left > 0 {
        for chunk in block.as_chunks_mut::<8>().0 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            chunk.copy_from_slice(&state.to_le_bytes());
        }
        let n = left.min(MIB);
        file.write_all(&block[..n]).await.unwrap();
        left -= n;
    }
    file.flush().await.unwrap();
}

async fn sha256(path: &Path) -> Vec<u8> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut file = std::fs::File::open(path).unwrap();
        let mut hasher = Sha256::new();
        let mut buffer = vec![0_u8; MIB];
        loop {
            let read = file.read(&mut buffer).unwrap();
            if read == 0 {
                break hasher.finalize().to_vec();
            }
            hasher.update(&buffer[..read]);
        }
    })
    .await
    .unwrap()
}

fn progress() -> (
    watch::Sender<TransferProgress>,
    watch::Receiver<TransferProgress>,
) {
    watch::channel(TransferProgress::default())
}

fn never() -> watch::Receiver<()> {
    let (stop, receiver) = watch::channel(());
    std::mem::forget(stop);
    receiver
}

fn download(setup: &Setup, remote: &str, local: &str) -> Download {
    Download {
        recovery: None,
        remote: setup.remote(remote),
        local: setup.scratch.path(local).into(),
        host: "test".into(),
        overwrite: true,
        resume: true,
        max: None,
        owner: 0,
    }
}

fn upload(setup: &Setup, local: &str, remote: &str) -> Upload {
    Upload {
        local: setup.scratch.path(local).into(),
        remote: setup.remote(remote),
        host: "test".into(),
        destination_login: None,
        overwrite: true,
        state: setup.scratch.path("state"),
        resume: true,
        owner: 0,
    }
}

#[tokio::test]
async fn renaming_the_selected_upload_file_stops_publication() {
    let Some(setup) = setup().await else { return };
    for resume in [false, true] {
        let mut job = upload(&setup, "notes.txt", "published.txt");
        job.overwrite = false;
        job.resume = resume;
        job.owner = 7;
        std::fs::write(&job.local, b"meeting notes").unwrap();
        let moved = setup.scratch.path("filed.txt");
        let (report, mut updates) = progress();
        let (result, ()) = tokio::join!(setup.sftp.upload(&job, report, never()), async {
            drop(
                updates
                    .wait_for(|progress| progress.total > 0)
                    .await
                    .unwrap(),
            );
            std::fs::rename(&job.local, &moved).unwrap();
            std::fs::write(&job.local, b"revised notes").unwrap();
        });
        assert!(matches!(result, Err(SftpError::Changed)), "{result:?}");
        assert_eq!(std::fs::read(&moved).unwrap(), b"meeting notes");
        assert!(!Path::new(&job.remote).exists());
        assert_eq!(std::fs::read_dir(&job.state).unwrap().count(), 0);
        assert!(
            std::fs::read_dir(&setup.scratch.0)
                .unwrap()
                .map(Result::unwrap)
                .all(|entry| !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("published.txt.tauminus-part-"))
        );

        let (report, updates) = progress();
        let copied = setup.sftp.upload(&job, report, never()).await.unwrap();
        assert_eq!(updates.borrow().resumed_from, 0);
        assert_eq!(copied, 13);
        assert_eq!(std::fs::read(&job.remote).unwrap(), b"revised notes");
        std::fs::remove_file(&job.remote).unwrap();
        std::fs::remove_file(&moved).unwrap();
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one interrupted upload, its cleanup and the receipt it leaves"
)]
async fn unavailable_upload_cleanup_retains_only_a_deletion_receipt() {
    let Some(setup) = setup_with("internal-sftp -P remove").await else {
        return;
    };
    let mut job = upload(&setup, "note.txt", "published.txt");
    job.overwrite = false;
    job.owner = 11;
    std::fs::write(&job.local, b"original note").unwrap();
    let (report, mut updates) = progress();
    let (result, ()) = tokio::join!(setup.sftp.upload(&job, report, never()), async {
        drop(
            updates
                .wait_for(|progress| progress.total > 0)
                .await
                .unwrap(),
        );
        std::fs::rename(&job.local, setup.scratch.path("filed.txt")).unwrap();
        std::fs::write(&job.local, b"revised note!").unwrap();
    });
    assert!(
        matches!(result, Err(SftpError::UploadSourceChangedWithStage(_))),
        "{result:?}"
    );
    let receipts: Vec<_> = std::fs::read_dir(&job.state)
        .unwrap()
        .map(Result::unwrap)
        .map(|entry| entry.file_name())
        .collect();
    assert!(
        receipts
            .iter()
            .any(|name| name.to_string_lossy().ends_with(".discards"))
    );
    assert!(
        !receipts
            .iter()
            .any(|name| name.to_string_lossy().ends_with(".part"))
    );
    assert_eq!(
        setup
            .sftp
            .resume_plan(&TransferJob::Upload(job.clone()))
            .await
            .unwrap(),
        tauminus_domain::Start::Fresh
    );
    assert!(!Path::new(&job.remote).exists());

    // The resume preview also requires a regular file at the selected name.
    std::fs::remove_file(&job.local).unwrap();
    std::fs::create_dir(&job.local).unwrap();
    assert!(matches!(
        setup
            .sftp
            .resume_plan(&TransferJob::Upload(job.clone()))
            .await,
        Err(SftpError::Local(_))
    ));
    std::fs::remove_dir(&job.local).unwrap();
    std::fs::write(&job.local, b"revised note!").unwrap();

    // This same server permits create and rename while it still refuses remove.
    // Pause the fresh retry after acknowledged writes and resume its new stage.
    let size = 16 * MIB;
    write_pattern(&job.local, size).await;
    let expected = sha256(&job.local).await;
    let retired = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut retry = tauminus_app::ports::UploadAttempt {
        retire_previous: Arc::clone(&retired),
        ..Default::default()
    };
    interrupted(MIB as u64, |report, cancel| {
        setup.sftp.upload_attempt(&job, report, cancel, &mut retry)
    })
    .await;
    drop(retry);
    assert!(!retired.load(std::sync::atomic::Ordering::Acquire));
    assert!(!Path::new(&job.remote).exists());
    let tauminus_domain::Start::Resume { offset } = setup
        .sftp
        .resume_plan(&TransferJob::Upload(job.clone()))
        .await
        .unwrap()
    else {
        panic!("the fresh stage retains its acknowledged prefix");
    };
    assert!(offset >= MIB as u64 && offset < size as u64);
    let mut resumed = tauminus_app::ports::UploadAttempt {
        retire_previous: retired,
        ..Default::default()
    };
    let (report, updates) = progress();
    let copied = setup
        .sftp
        .upload_attempt(&job, report, never(), &mut resumed)
        .await
        .unwrap();
    drop(resumed);
    assert_eq!(updates.borrow().resumed_from, offset);
    assert_eq!(copied + offset, size as u64);
    assert_eq!(sha256(Path::new(&job.remote)).await, expected);
    let directory = std::fs::read_dir(&job.state)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert!(
        directory
            .file_name()
            .to_string_lossy()
            .ends_with(".discards")
    );
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    // Once deletion is available, the earlier receipt still names its stage.
    let restored = self::setup().await.unwrap();
    restored
        .sftp
        .discard(&TransferJob::Upload(job.clone()))
        .await
        .unwrap();
    assert_eq!(sha256(Path::new(&job.remote)).await, expected);
    assert_eq!(std::fs::read_dir(&job.state).unwrap().count(), 0);
    assert!(
        !std::fs::read_dir(&setup.scratch.0)
            .unwrap()
            .map(Result::unwrap)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("published.txt.tauminus-part-"))
    );
}

#[tokio::test]
async fn a_new_interactive_upload_preserves_a_file_created_while_it_runs() {
    let Some(setup) = setup().await else { return };
    let mut job = upload(&setup, "incoming", "notes (1).txt");
    job.overwrite = false;
    job.destination_login = Some("test-login".into());
    std::fs::write(&job.local, b"first transfer").unwrap();
    let (report, mut updates) = progress();
    let (result, ()) = tokio::join!(
        setup.sftp.upload_interactive(&job, report, never(), None),
        async {
            updates.changed().await.unwrap();
            assert!(updates.borrow().total > 0);
            std::fs::write(&job.remote, b"second transfer").unwrap();
        },
    );
    assert!(matches!(result, Err(SftpError::Exists(_))));
    assert_eq!(std::fs::read(&job.remote).unwrap(), b"second transfer");
}

#[tokio::test]
async fn interactive_upload_publishes_only_over_the_approved_remote_version() {
    let Some(setup) = setup().await else { return };
    let mut job = upload(&setup, "incoming", "target");
    job.destination_login = Some("test-login".into());
    std::fs::write(&job.local, b"incoming content").unwrap();
    std::fs::write(&job.remote, b"original").unwrap();
    let approval = tauminus_app::FileVersion::remote(setup.sftp.as_ref(), &job.remote)
        .await
        .unwrap()
        .expect("the original destination can be fingerprinted over SFTP");
    let (report, mut updates) = progress();
    let (result, ()) = tokio::join!(
        setup
            .sftp
            .upload_interactive(&job, report, never(), Some(approval)),
        async {
            updates.changed().await.unwrap();
            assert!(updates.borrow().total > 0);
            let time = std::fs::metadata(&job.remote).unwrap().modified().unwrap();
            std::fs::write(&job.remote, b"modified").unwrap();
            std::fs::File::open(&job.remote)
                .unwrap()
                .set_modified(time)
                .unwrap();
        },
    );
    assert!(matches!(result, Err(SftpError::Exists(_))));
    assert_eq!(std::fs::read(&job.remote).unwrap(), b"modified");
    let changed = tauminus_app::FileVersion::remote(setup.sftp.as_ref(), &job.remote)
        .await
        .unwrap()
        .expect("the newer destination was restored");
    assert_eq!(changed.size, approval.size);
    assert_eq!(changed.modified, approval.modified);
    assert_eq!(changed.mode, approval.mode);
    assert_ne!(changed.digest, approval.digest);
    setup
        .sftp
        .upload_interactive(&job, progress().0, never(), Some(changed))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&job.remote).unwrap(), b"incoming content");
    assert_eq!(std::fs::read_dir(&job.state).unwrap().count(), 0);
}

#[tokio::test]
async fn a_folder_opens_for_listing_only_when_the_account_may_read_it() {
    use std::os::unix::fs::PermissionsExt;
    let Some(setup) = setup().await else { return };
    let open = setup.remote("open");
    let shut = setup.remote("shut");
    std::fs::create_dir(&open).unwrap();
    std::fs::create_dir(&shut).unwrap();
    for i in 0..3 {
        std::fs::create_dir(format!("{open}/d{i}")).unwrap();
    }
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o300)).unwrap();
    setup.sftp.open_dir(&open).await.unwrap();
    // A root account reads it anyway.
    if std::fs::read_dir(&shut).is_err() {
        assert!(setup.sftp.open_dir(&shut).await.is_err());
    }
    assert!(setup.sftp.open_dir(&setup.remote("nothing")).await.is_err());
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn a_folder_the_server_opens_but_will_not_read_is_not_listable() {
    // A server that allows OPENDIR and bans READDIR.
    let Some(setup) = setup_with("internal-sftp -P readdir").await else {
        return;
    };
    let open = setup.remote("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::create_dir(format!("{open}/d")).unwrap();
    assert!(setup.sftp.open_dir(&open).await.is_err());
    // A missing folder is refused at the open, as before.
    assert!(setup.sftp.open_dir(&setup.remote("nothing")).await.is_err());
}

#[tokio::test]
async fn files_are_listed_made_moved_and_changed() {
    let Some(setup) = setup().await else { return };
    let dir = setup.remote("tree");
    setup.sftp.mkdir(&dir).await.unwrap();
    std::fs::write(setup.scratch.path("tree/a.txt"), b"hello").unwrap();
    std::os::unix::fs::symlink("a.txt", setup.scratch.path("tree/link")).unwrap();
    let mut entries = setup.sftp.list(&dir).await.unwrap();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let summary: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    assert_eq!(
        summary,
        [("a.txt", EntryKind::File), ("link", EntryKind::Link)]
    );
    assert_eq!(entries[0].size, 5);

    let a = format!("{dir}/a.txt");
    let b = format!("{dir}/b.txt");
    setup.sftp.chmod(&a, 0o640).await.unwrap();
    assert_eq!(setup.sftp.stat(&a).await.unwrap().mode, Some(0o640));
    // A rename never replaces what is there.
    std::fs::write(setup.scratch.path("tree/b.txt"), b"old").unwrap();
    assert!(setup.sftp.rename(&a, &b).await.is_err());
    assert_eq!(
        std::fs::read(setup.scratch.path("tree/b.txt")).unwrap(),
        b"old"
    );
    std::fs::remove_file(setup.scratch.path("tree/b.txt")).unwrap();
    setup.sftp.rename(&a, &b).await.unwrap();
    assert_eq!(
        std::fs::read(setup.scratch.path("tree/b.txt")).unwrap(),
        b"hello"
    );
    setup.sftp.remove_file(&b).await.unwrap();
    setup
        .sftp
        .remove_file(&format!("{dir}/link"))
        .await
        .unwrap();
    setup.sftp.remove_dir(&dir).await.unwrap();
    assert!(setup.sftp.stat(&dir).await.is_err());
    let home = setup.sftp.canonicalize(".").await.unwrap();
    assert!(home.starts_with('/'), "{home}");
    let missing = setup.sftp.list(&setup.remote("nothing")).await;
    assert!(matches!(missing, Err(SftpError::Server(_))), "{missing:?}");
}

/// A release-build CI step runs this; in a debug build it takes minutes.
#[tokio::test]
#[ignore = "1 GiB; CI runs it in release with --ignored"]
async fn a_gibibyte_goes_up_and_comes_back_unchanged() {
    let Some(setup) = setup().await else { return };
    let size = 1024 * MIB;
    write_pattern(&setup.scratch.path("source"), size).await;
    let (tx, rx) = progress();
    let sent = setup
        .sftp
        .upload(&upload(&setup, "source", "uploaded"), tx, never())
        .await
        .unwrap();
    assert_eq!(sent, size as u64);
    assert_eq!(rx.borrow().done, size as u64);
    let (tx, _) = progress();
    let got = setup
        .sftp
        .download(&download(&setup, "uploaded", "downloaded"), tx, never())
        .await
        .unwrap();
    assert_eq!(got, size as u64);
    let expected = sha256(&setup.scratch.path("source")).await;
    assert_eq!(sha256(&setup.scratch.path("uploaded")).await, expected);
    assert_eq!(sha256(&setup.scratch.path("downloaded")).await, expected);
    // Nothing is left behind.
    assert!(!setup.scratch.path("downloaded.tauminus-part").exists());
    assert!(!setup.scratch.path("uploaded.tauminus-part").exists());
}

/// Starts a transfer and cancels it once `at_least` bytes are in place.
async fn interrupted<F, Fut>(at_least: u64, run: F)
where
    F: FnOnce(watch::Sender<TransferProgress>, watch::Receiver<()>) -> Fut,
    Fut: Future<Output = Result<u64, SftpError>>,
{
    let (tx, mut rx) = progress();
    let (stop, cancel) = watch::channel(());
    let watcher = tokio::spawn(async move {
        let _ = rx.wait_for(|p| p.done >= at_least).await;
        stop.send_replace(());
        // Keep the sender until the transfer saw it.
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    let result = run(tx, cancel).await;
    assert!(matches!(result, Err(SftpError::Cancelled)), "{result:?}");
    watcher.abort();
}

#[tokio::test]
async fn an_interrupted_download_resumes_where_it_stopped() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(setup) = setup().await else { return };
    let size = 64 * MIB;
    write_pattern(&setup.scratch.path("remote"), size).await;
    let job = download(&setup, "remote", "local");
    interrupted(16 * MIB as u64, |tx, cancel| {
        setup.sftp.download(&job, tx, cancel)
    })
    .await;
    let unfinished = std::fs::metadata(setup.scratch.path("local.tauminus-part")).unwrap();
    assert_eq!(unfinished.permissions().mode() & 0o7177, 0);
    assert!(!setup.scratch.path("local").exists());
    let (tx, rx) = progress();
    let moved = setup.sftp.download(&job, tx, never()).await.unwrap();
    let resumed = rx.borrow().resumed_from;
    assert!(resumed >= 16 * MIB as u64, "resumed from {resumed}");
    assert_eq!(moved + resumed, size as u64);
    assert_eq!(
        sha256(&setup.scratch.path("local")).await,
        sha256(&setup.scratch.path("remote")).await
    );
}

#[tokio::test]
async fn an_interrupted_upload_resumes_where_it_stopped() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(setup) = setup().await else { return };
    let size = 64 * MIB;
    write_pattern(&setup.scratch.path("local"), size).await;
    let job = upload(&setup, "local", "remote");
    interrupted(16 * MIB as u64, |tx, cancel| {
        setup.sftp.upload(&job, tx, cancel)
    })
    .await;
    assert!(
        !setup.scratch.path("remote").exists(),
        "not in place until whole"
    );
    let part = std::fs::read_dir(&setup.scratch.0)
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("remote.tauminus-part-")
        })
        .expect("the resumable upload retains its private part");
    assert_eq!(part.metadata().unwrap().permissions().mode() & 0o7177, 0);
    let (tx, rx) = progress();
    let moved = setup.sftp.upload(&job, tx, never()).await.unwrap();
    let resumed = rx.borrow().resumed_from;
    assert!(resumed > 0, "resumed from {resumed}");
    assert_eq!(moved + resumed, size as u64);
    assert_eq!(
        sha256(&setup.scratch.path("remote")).await,
        sha256(&setup.scratch.path("local")).await
    );
}

#[tokio::test]
async fn the_plan_of_an_interrupted_download_says_resume_and_a_discard_removes_the_part() {
    let Some(setup) = setup().await else { return };
    write_pattern(&setup.scratch.path("remote"), 32 * MIB).await;
    let job = download(&setup, "remote", "local");
    let planned = TransferJob::Download(job.clone());
    assert_eq!(
        setup.sftp.resume_plan(&planned).await.unwrap(),
        tauminus_domain::Start::Fresh
    );
    interrupted(8 * MIB as u64, |tx, cancel| {
        setup.sftp.download(&job, tx, cancel)
    })
    .await;
    let plan = setup.sftp.resume_plan(&planned).await.unwrap();
    assert!(
        matches!(plan, tauminus_domain::Start::Resume { offset } if offset >= 8 * MIB as u64),
        "{plan:?}"
    );
    let mut again = job.clone();
    again.resume = false;
    assert_eq!(
        setup
            .sftp
            .resume_plan(&TransferJob::Download(again))
            .await
            .unwrap(),
        tauminus_domain::Start::Fresh
    );
    // A finished file at the destination stays when the part goes.
    tokio::fs::write(setup.scratch.path("local"), b"finished")
        .await
        .unwrap();
    setup.sftp.discard(&planned).await.unwrap();
    assert!(!setup.scratch.path("local.tauminus-part").exists());
    assert!(!setup.scratch.path("local.tauminus-part.info").exists());
    assert_eq!(
        tokio::fs::read(setup.scratch.path("local")).await.unwrap(),
        b"finished"
    );
    setup.sftp.discard(&planned).await.unwrap();
}

#[tokio::test]
async fn the_plan_of_an_interrupted_upload_says_resume_and_a_discard_removes_the_part() {
    let Some(setup) = setup().await else { return };
    write_pattern(&setup.scratch.path("local"), 32 * MIB).await;
    let job = upload(&setup, "local", "remote");
    let planned = TransferJob::Upload(job.clone());
    assert_eq!(
        setup.sftp.resume_plan(&planned).await.unwrap(),
        tauminus_domain::Start::Fresh
    );
    interrupted(8 * MIB as u64, |tx, cancel| {
        setup.sftp.upload(&job, tx, cancel)
    })
    .await;
    let plan = setup.sftp.resume_plan(&planned).await.unwrap();
    assert!(
        matches!(plan, tauminus_domain::Start::Resume { offset } if offset > 0),
        "{plan:?}"
    );
    let parts = |dir: &Path| {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tauminus-part-"))
            .count()
    };
    assert_eq!(parts(&setup.scratch.0), 1);
    setup.sftp.discard(&planned).await.unwrap();
    assert_eq!(parts(&setup.scratch.0), 0, "the part on the server is gone");
    assert_eq!(
        setup.sftp.resume_plan(&planned).await.unwrap(),
        tauminus_domain::Start::Fresh
    );
    assert!(!setup.scratch.path("remote").exists());
    setup.sftp.discard(&planned).await.unwrap();
}

#[tokio::test]
async fn an_upload_record_that_names_another_file_is_not_trusted() {
    let Some(setup) = setup().await else { return };
    write_pattern(&setup.scratch.path("local"), 32 * MIB).await;
    let job = upload(&setup, "local", "remote");
    interrupted(8 * MIB as u64, |tx, cancel| {
        setup.sftp.upload(&job, tx, cancel)
    })
    .await;
    // The record of the part file now names a file that is no part file:
    // a record written by hand, or one damaged on disk.
    std::fs::write(setup.scratch.path("victim"), b"keep me").unwrap();
    let part_record = std::fs::read_dir(setup.scratch.path("state"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with(".upload.part"))
        .expect("the interrupted upload left a part record");
    let text = std::fs::read_to_string(&part_record).unwrap();
    let rest: Vec<&str> = text.lines().skip(1).collect();
    let victim = data_encoding::HEXLOWER.encode(setup.remote("victim").as_bytes());
    std::fs::write(&part_record, format!("{victim}\n{}\n", rest.join("\n"))).unwrap();

    let planned = TransferJob::Upload(job.clone());
    assert_eq!(
        setup.sftp.resume_plan(&planned).await.unwrap(),
        tauminus_domain::Start::Fresh
    );
    setup
        .sftp
        .upload(&job, progress().0, never())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(setup.scratch.path("victim")).unwrap(),
        b"keep me",
        "the file the record named is neither written nor removed"
    );
    assert_eq!(
        sha256(&setup.scratch.path("remote")).await,
        sha256(&setup.scratch.path("local")).await
    );
}

#[tokio::test]
async fn a_discard_leaves_the_part_file_of_another_source_alone() {
    let Some(setup) = setup().await else { return };
    write_pattern(&setup.scratch.path("older"), 32 * MIB).await;
    write_pattern(&setup.scratch.path("newer"), 32 * MIB).await;
    // Two files with one name in two places, both downloaded to "local".
    let newer = download(&setup, "newer", "local");
    interrupted(8 * MIB as u64, |tx, cancel| {
        setup.sftp.download(&newer, tx, cancel)
    })
    .await;
    let older = TransferJob::Download(download(&setup, "older", "local"));
    setup.sftp.discard(&older).await.unwrap();
    assert!(setup.scratch.path("local.tauminus-part").exists());
    assert!(setup.scratch.path("local.tauminus-part.info").exists());
    setup
        .sftp
        .discard(&TransferJob::Download(newer))
        .await
        .unwrap();
    assert!(!setup.scratch.path("local.tauminus-part").exists());
}

#[tokio::test]
async fn an_upload_discard_leaves_the_part_file_of_another_local_file_alone() {
    let Some(setup) = setup().await else { return };
    write_pattern(&setup.scratch.path("one"), 32 * MIB).await;
    write_pattern(&setup.scratch.path("two"), 32 * MIB).await;
    let job = upload(&setup, "one", "remote");
    interrupted(8 * MIB as u64, |tx, cancel| {
        setup.sftp.upload(&job, tx, cancel)
    })
    .await;
    let other = TransferJob::Upload(upload(&setup, "two", "remote"));
    setup.sftp.discard(&other).await.unwrap();
    let parts = |dir: &Path| {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tauminus-part-"))
            .count()
    };
    assert_eq!(parts(&setup.scratch.0), 1, "the other file's part stays");
    setup.sftp.discard(&TransferJob::Upload(job)).await.unwrap();
    assert_eq!(parts(&setup.scratch.0), 0);
}

#[tokio::test]
async fn a_discard_by_an_older_owner_leaves_the_part_file_a_newer_run_resumed() {
    let Some(setup) = setup().await else { return };
    let size = 64 * MIB;
    write_pattern(&setup.scratch.path("remote"), size).await;
    // The same source to the same file, twice. Both are cut short.
    let mut first = download(&setup, "remote", "local");
    first.owner = 1;
    interrupted(8 * MIB as u64, |tx, cancel| {
        setup.sftp.download(&first, tx, cancel)
    })
    .await;
    let mut second = first.clone();
    second.owner = 2;
    interrupted(16 * MIB as u64, |tx, cancel| {
        setup.sftp.download(&second, tx, cancel)
    })
    .await;
    // The first job's row is cancelled: its part file is no longer its own.
    setup
        .sftp
        .discard(&TransferJob::Download(first.clone()))
        .await
        .unwrap();
    assert!(setup.scratch.path("local.tauminus-part").exists());
    assert!(setup.scratch.path("local.tauminus-part.info").exists());
    // The second one resumes from there, and the bytes are the source's.
    let (tx, rx) = progress();
    let moved = setup.sftp.download(&second, tx, never()).await.unwrap();
    let resumed = rx.borrow().resumed_from;
    assert!(resumed >= 16 * MIB as u64, "resumed from {resumed}");
    assert_eq!(moved + resumed, size as u64);
    assert_eq!(
        sha256(&setup.scratch.path("local")).await,
        sha256(&setup.scratch.path("remote")).await
    );
    assert!(
        !setup
            .scratch
            .path("local.tauminus-part.info.owner")
            .exists()
    );
}

#[tokio::test]
async fn the_current_owner_discards_its_download_part_file() {
    let Some(setup) = setup().await else { return };
    write_pattern(&setup.scratch.path("remote"), 32 * MIB).await;
    let mut job = download(&setup, "remote", "local");
    job.owner = 7;
    interrupted(8 * MIB as u64, |tx, cancel| {
        setup.sftp.download(&job, tx, cancel)
    })
    .await;
    assert!(
        setup
            .scratch
            .path("local.tauminus-part.info.owner")
            .exists()
    );
    setup
        .sftp
        .discard(&TransferJob::Download(job))
        .await
        .unwrap();
    for name in [
        "local.tauminus-part",
        "local.tauminus-part.info",
        "local.tauminus-part.info.owner",
    ] {
        assert!(!setup.scratch.path(name).exists(), "{name}");
    }
}

#[tokio::test]
async fn a_discard_by_an_older_owner_leaves_the_part_file_a_newer_upload_resumed() {
    let Some(setup) = setup().await else { return };
    let size = 64 * MIB;
    write_pattern(&setup.scratch.path("local"), size).await;
    let mut first = upload(&setup, "local", "remote");
    first.owner = 1;
    interrupted(8 * MIB as u64, |tx, cancel| {
        setup.sftp.upload(&first, tx, cancel)
    })
    .await;
    let mut second = first.clone();
    second.owner = 2;
    interrupted(16 * MIB as u64, |tx, cancel| {
        setup.sftp.upload(&second, tx, cancel)
    })
    .await;
    let parts = |dir: &Path| {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tauminus-part-"))
            .count()
    };
    setup
        .sftp
        .discard(&TransferJob::Upload(first.clone()))
        .await
        .unwrap();
    assert_eq!(
        parts(&setup.scratch.0),
        1,
        "the newer run's part file stays"
    );
    let (tx, rx) = progress();
    let moved = setup.sftp.upload(&second, tx, never()).await.unwrap();
    let resumed = rx.borrow().resumed_from;
    assert!(resumed >= 8 * MIB as u64, "resumed from {resumed}");
    assert_eq!(moved + resumed, size as u64);
    assert_eq!(
        sha256(&setup.scratch.path("remote")).await,
        sha256(&setup.scratch.path("local")).await
    );
}

/// The queue over the real adapter and a real sshd: `Files` with the SSH
/// connector, as the app builds it.
fn queue_over_sshd(setup: &Setup) -> (tauminus_app::Files, tauminus_app::Login) {
    let store = HostKeyStore::new(
        vec![setup.scratch.path("known_hosts")],
        setup.scratch.path("tauminus_known_hosts"),
    );
    let connector = RusshConnector::new(store, Some(setup.scratch.0.clone()), AgentSource::None);
    let connections = Arc::new(tauminus_app::Connections::new(Arc::new(connector)));
    let login = tauminus_app::Login::new(
        tauminus_domain::HostId::parse("test").unwrap(),
        setup.target.clone(),
        None,
        Arc::default(),
    );
    (tauminus_app::Files::new(connections, rand::random), login)
}

async fn until_row(
    files: &tauminus_app::Files,
    id: u64,
    ready: impl Fn(&tauminus_app::TransferState) -> bool,
) -> tauminus_app::TransferState {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(row) = files.transfers().into_iter().find(|t| t.id == id)
                && ready(&row)
            {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("row {id} ready: {:?}", files.transfers()))
}

#[tokio::test]
async fn cancelling_a_partial_agent_upload_over_openssh_discards_only_its_file() {
    use tauminus_app::project_files::contract::project_files_for_test;
    use tauminus_app::{ProjectScope, TransferStatus};
    use tauminus_domain::HostRef;

    let Some(setup) = setup().await else { return };
    let (queue, login) = queue_over_sshd(&setup);
    let temp = setup.remote("agent-cancel-temp");
    std::fs::create_dir(&temp).unwrap();
    let scope = ProjectScope {
        host: HostRef::Saved(login.host),
        root: HostPath::parse(tauminus_domain::OsFamily::Posix, &temp).unwrap(),
    };
    let size = 16 * MIB;
    let selected = setup.scratch.path("cancel-source");
    std::fs::File::create(&selected)
        .unwrap()
        .set_len(size as u64)
        .unwrap();
    let source = std::fs::File::open(selected).unwrap();
    let project = project_files_for_test(
        setup.connection.open_project_fs().await.unwrap(),
        tauminus_pty::create_download_stage,
    );
    let (id, destination) = queue
        .upload_for_agent(&project, &scope, source, "report.txt", &temp)
        .await
        .unwrap();
    let parent = Path::new(&destination).parent().unwrap();
    // Observe a partial write on the server before asking the queue to stop.
    let stage = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(entries) = std::fs::read_dir(parent) {
                for entry in entries.flatten() {
                    if entry.file_name().to_string_lossy().starts_with(".part-")
                        && entry
                            .metadata()
                            .is_ok_and(|m| (1..size as u64).contains(&m.len()))
                    {
                        return entry.path();
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    let other = parent.join("keep.txt");
    std::fs::write(&other, b"owned separately").unwrap();
    assert!(queue.cancel(id));
    until_row(&queue, id, |row| row.status == TransferStatus::Cancelled).await;
    assert!(!stage.exists());
    assert!(!Path::new(&destination).exists());
    assert_eq!(std::fs::read(other).unwrap(), b"owned separately");
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one agent upload across a dropped and a new connection"
)]
async fn a_disconnected_agent_upload_needs_a_new_selection_on_the_new_connection() {
    use tauminus_app::project_files::contract::project_files_for_test;
    use tauminus_app::{FilesError, ProjectScope, TransferStatus};
    use tauminus_domain::HostRef;

    let Some(setup) = setup().await else { return };
    let (queue, login) = queue_over_sshd(&setup);
    let mut notices = queue.notice_events();
    let temp = setup.remote("agent-temp");
    std::fs::create_dir(&temp).unwrap();
    let scope = ProjectScope {
        host: HostRef::Saved(login.host.clone()),
        root: HostPath::parse(tauminus_domain::OsFamily::Posix, &temp).unwrap(),
    };
    let native_source = setup.scratch.path("private-picker-source");
    std::fs::write(&native_source, b"first selection").unwrap();
    let old_fs = setup.connection.open_project_fs().await.unwrap();
    let old_project =
        project_files_for_test(Arc::clone(&old_fs), tauminus_pty::create_download_stage);
    let (old_id, old_path) = queue
        .upload_for_agent(
            &old_project,
            &scope,
            std::fs::File::open(&native_source).unwrap(),
            "brief!.txt",
            &temp,
        )
        .await
        .unwrap();
    // The current-thread runtime has not run the queued worker yet. Place
    // another owner's directory at the planned destination before it can claim it.
    let old_parent = Path::new(&old_path).parent().unwrap();
    assert!(!old_parent.exists());
    std::fs::create_dir(old_parent).unwrap();
    std::fs::write(&old_path, b"existing file").unwrap();
    let failed = until_row(&queue, old_id, |r| r.status == TransferStatus::Failed).await;
    assert!(!failed.reselect_upload);
    assert_eq!(
        notices.try_recv().unwrap(),
        (
            Some(login.host.clone()),
            tauminus_app::notify::TransferNotice::Failed
        )
    );
    let (paused_id, paused_path) = queue
        .upload_for_agent(
            &old_project,
            &scope,
            std::fs::File::open(&native_source).unwrap(),
            "paused.txt",
            &temp,
        )
        .await
        .unwrap();
    queue.pause(paused_id).unwrap();
    let paused = until_row(&queue, paused_id, |r| r.status == TransferStatus::Paused).await;
    assert!(!paused.reselect_upload);
    assert!(!Path::new(&paused_path).parent().unwrap().exists());
    setup.sshd.kill_sessions();
    tokio::time::timeout(Duration::from_secs(10), old_fs.closed())
        .await
        .unwrap();
    let (new_connection, _sftp) = setup.again().await;
    assert!(matches!(
        queue.retry(old_id),
        Err(FilesError::ReselectUpload)
    ));
    assert!(matches!(
        queue.resume(paused_id),
        Err(FilesError::ReselectUpload)
    ));
    let paused = until_row(&queue, paused_id, |r| r.reselect_upload).await;
    assert_eq!(paused.status, TransferStatus::Paused);
    assert!(!Path::new(&paused_path).exists());
    let old = until_row(&queue, old_id, |r| r.reselect_upload).await;
    assert_eq!(old.status, TransferStatus::Failed);
    assert!(old.revision > failed.revision);
    let same = until_row(&queue, old_id, |r| r.reselect_upload).await;
    assert_eq!(same.revision, old.revision);
    assert_eq!(old.source, "brief_.txt");

    std::fs::write(&native_source, b"selected after reconnect").unwrap();
    let project = project_files_for_test(
        new_connection.open_project_fs().await.unwrap(),
        tauminus_pty::create_download_stage,
    );
    let (new_id, new_path) = queue
        .upload_for_agent(
            &project,
            &scope,
            std::fs::File::open(&native_source).unwrap(),
            "brief!.txt",
            &temp,
        )
        .await
        .unwrap();
    let row = until_row(&queue, new_id, |r| r.status == TransferStatus::Completed).await;
    assert_eq!(
        notices.try_recv().unwrap(),
        (
            Some(login.host),
            tauminus_app::notify::TransferNotice::Completed
        )
    );
    assert_eq!(row.destination, new_path);
    assert_eq!(row.source, "brief_.txt");
    assert_ne!(new_path, old_path);
    assert_eq!(std::fs::read(old_path).unwrap(), b"existing file");
    assert_private_upload(Path::new(&new_path), b"selected after reconnect");
}

fn assert_private_upload(path: &Path, contents: &[u8]) {
    use std::os::unix::fs::PermissionsExt as _;

    assert_eq!(std::fs::read(path).unwrap(), contents);
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let parent = path.parent().unwrap();
    assert_eq!(
        std::fs::metadata(parent).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

const REPORT_NAME: &str = "release-report.bin";
const REPORT_BODY: &str = "fixture-228-sftp-report-contents";
const REPORT_PASSPHRASE: &str = "fixture-228-sftp-key-passphrase";
const REPORT_MARKERS: [&str; 3] = [
    REPORT_BODY,
    REPORT_PASSPHRASE,
    "-----BEGIN OPENSSH PRIVATE KEY-----",
];
const RECONNECT_TEST: &str = "sftp_round_trip_reports_public_progress_across_reconnect";
const SFTP_CHILD: &str = "TAUMINUS_TEST_SFTP_RECEIVER_CHILD";
const RECONNECT_RECEIPT: &str = "verified reconnect destination, notice and bytes";

#[expect(
    clippy::disallowed_methods,
    reason = "the parent must capture both streams through child exit"
)]
fn capture_sftp_fixture(name: &str) -> std::process::Output {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--color", "never"])
        .env(SFTP_CHILD, name)
        .output()
        .expect("run the exact SFTP fixture")
}

#[derive(Debug, PartialEq, Eq)]
enum ReceiverFailure {
    StdoutMarker,
    StderrMarker,
    ChildFailed,
    MissingReceipt,
}

fn check_fixture_streams(output: &std::process::Output) -> Result<(), ReceiverFailure> {
    for (failure, bytes) in [
        (ReceiverFailure::StdoutMarker, &output.stdout),
        (ReceiverFailure::StderrMarker, &output.stderr),
    ] {
        for marker in REPORT_MARKERS {
            if bytes
                .windows(marker.len())
                .any(|part| part == marker.as_bytes())
            {
                return Err(failure);
            }
        }
    }
    Ok(())
}

fn check_reconnect_output(output: &std::process::Output) -> Result<(), ReceiverFailure> {
    check_fixture_streams(output)?;
    if !output.status.success() {
        return Err(ReceiverFailure::ChildFailed);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stdout
        .lines()
        .any(|line| line.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored;"))
        && stderr.lines().any(|line| line == RECONNECT_RECEIPT)
    {
        Ok(())
    } else {
        Err(ReceiverFailure::MissingReceipt)
    }
}

#[test]
fn reconnect_output_requires_the_receiver_and_checks_both_streams() {
    use std::os::unix::process::ExitStatusExt as _;

    let clean = || std::process::Output {
        status: std::process::ExitStatus::from_raw(0),
        stdout: b"test result: ok. 1 passed; 0 failed; 0 ignored;\n".to_vec(),
        stderr: RECONNECT_RECEIPT.as_bytes().to_vec(),
    };
    assert_eq!(check_reconnect_output(&clean()), Ok(()));
    let mut unsuccessful = clean();
    unsuccessful.status = std::process::ExitStatus::from_raw(1 << 8);
    assert_eq!(
        check_reconnect_output(&unsuccessful),
        Err(ReceiverFailure::ChildFailed)
    );
    for marker in REPORT_MARKERS {
        let mut out = unsuccessful.clone();
        out.stdout.extend_from_slice(marker.as_bytes());
        assert_eq!(
            check_reconnect_output(&out),
            Err(ReceiverFailure::StdoutMarker)
        );
        let mut err = unsuccessful.clone();
        err.stderr.extend_from_slice(marker.as_bytes());
        assert_eq!(
            check_reconnect_output(&err),
            Err(ReceiverFailure::StderrMarker)
        );
    }
    let mut missing = clean();
    missing.stderr.clear();
    assert_eq!(
        check_reconnect_output(&missing),
        Err(ReceiverFailure::MissingReceipt)
    );
    let mut unrun = clean();
    unrun.stdout.clear();
    assert_eq!(
        check_reconnect_output(&unrun),
        Err(ReceiverFailure::MissingReceipt)
    );
}

#[test]
fn key_generation_failure_keeps_the_passphrase_out_of_its_diagnostic() {
    const NAME: &str = "key_generation_failure_keeps_the_passphrase_out_of_its_diagnostic";
    if std::env::var(SFTP_CHILD).as_deref() != Ok(NAME) {
        let output = capture_sftp_fixture(NAME);
        check_fixture_streams(&output).expect("key-generation diagnostic must be public");
        assert!(
            !output.status.success()
                && String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .any(|line| line.starts_with("ssh-keygen failed with ")),
            "expected the key-generation child to report the executable and exit status"
        );
        return;
    }
    let dir = Scratch::new("keygen-failure");
    keygen(
        &dir.0,
        &[
            "-q",
            "-p",
            "-P",
            REPORT_PASSPHRASE,
            "-N",
            REPORT_PASSPHRASE,
            "-f",
            "missing",
        ],
    );
}

fn report_queue(setup: &Setup) -> (tauminus_app::Files, tauminus_app::Login) {
    use tauminus_app::ports::{Credentials, Secret};

    let (files, mut login) = queue_over_sshd(setup);
    // Encrypt this fixture's authorized key and use only its in-memory credentials on each dial.
    keygen(
        &setup.scratch.0,
        &["-p", "-q", "-P", "", "-N", REPORT_PASSPHRASE, "-f", "id"],
    );
    login.target.auth.identity_files.clear();
    login.target.auth.vault_key_only = true;
    let key = std::fs::read_to_string(setup.scratch.path("id")).unwrap();
    login.credentials = Arc::new(Credentials {
        private_key: Some(Secret::new(key)),
        passphrase: Some(Secret::new(REPORT_PASSPHRASE.to_owned())),
        ..Credentials::default()
    });
    (files, login)
}

async fn report_row(
    files: &tauminus_app::Files,
    id: u64,
    ready: impl Fn(&tauminus_app::TransferState) -> bool,
) -> tauminus_app::TransferState {
    until_row(files, id, |row| {
        for text in [
            row.name.as_str(),
            &row.source,
            &row.destination,
            row.note.as_deref().unwrap_or_default(),
            row.cause.as_deref().unwrap_or_default(),
            row.leftover.as_deref().unwrap_or_default(),
        ] {
            for marker in REPORT_MARKERS {
                assert!(!text.contains(marker), "fixture marker in transfer {id}");
            }
        }
        assert_eq!(row.name, REPORT_NAME);
        assert!(matches!(row.hosts.as_slice(), [host] if host.as_str() == "test"));
        assert_ne!(
            row.status,
            tauminus_app::TransferStatus::Failed,
            "{:?}",
            row.cause
        );
        ready(row)
    })
    .await
}

async fn upload_report(
    setup: &Setup,
    files: &tauminus_app::Files,
    session: u64,
    size: usize,
) -> (String, Vec<u8>) {
    use std::io::Write as _;

    let source = setup.scratch.path(REPORT_NAME);
    write_pattern(&source, size).await;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&source)
        .unwrap()
        .write_all(REPORT_BODY.as_bytes())
        .unwrap();
    let expected = sha256(&source).await;
    let server = setup.scratch.path("server");
    std::fs::create_dir(&server).unwrap();
    let remote = server.join(REPORT_NAME);
    let id = files
        .upload(
            session,
            &source,
            server.to_str().unwrap(),
            false,
            setup.scratch.path("state"),
        )
        .unwrap();
    let row = report_row(files, id, |row| {
        row.status == tauminus_app::TransferStatus::Completed
    })
    .await;
    assert_eq!(row.direction, tauminus_app::Direction::Upload);
    assert_eq!(row.session, session);
    assert_eq!(Path::new(&row.source), source);
    assert_eq!(Path::new(&row.destination), remote);
    assert_eq!(
        row.progress,
        TransferProgress {
            done: size as u64,
            total: size as u64,
            resumed_from: 0,
        }
    );
    let sftp = files.sftp(session).unwrap();
    let listing = sftp.list(server.to_str().unwrap()).await.unwrap();
    let [entry] = listing.as_slice() else {
        panic!("expected one published remote file");
    };
    assert_eq!(entry.name, REPORT_NAME);
    assert_eq!(entry.kind, EntryKind::File);
    assert_eq!(entry.size, size as u64);
    let reader = sftp.open_read(&row.destination).await.unwrap();
    let length = u32::try_from(REPORT_BODY.len()).unwrap();
    let prefix = reader.read(0, length).await.unwrap();
    reader.close().await;
    assert!(
        prefix == REPORT_BODY.as_bytes(),
        "wrong report contents over SFTP"
    );
    assert_eq!(sha256(&remote).await, expected);
    (row.destination, expected)
}

#[tokio::test]
#[expect(
    clippy::print_stderr,
    reason = "the parent requires a receipt after the final receiver assertions"
)]
async fn sftp_round_trip_reports_public_progress_across_reconnect() {
    if std::env::var(SFTP_CHILD).as_deref() != Ok(RECONNECT_TEST) {
        if sshd_binary().is_none() {
            return;
        }
        let output = capture_sftp_fixture(RECONNECT_TEST);
        check_reconnect_output(&output).unwrap_or_else(|failure| {
            panic!("SFTP reconnect child {}: {failure:?}", output.status)
        });
        return;
    }
    let setup = setup().await.expect("the reconnect receiver requires sshd");
    verify_report_reconnect(setup).await;
    eprintln!("{RECONNECT_RECEIPT}");
}

#[expect(
    clippy::too_many_lines,
    reason = "one download through a dropped link, then its report on reconnect"
)]
async fn verify_report_reconnect(setup: Setup) {
    use tauminus_app::TransferStatus;

    let size = 16 * MIB;
    let mut link = download_link::DownloadLink::start(setup.sshd.port).await;
    std::fs::write(
        setup.scratch.path("known_hosts"),
        format!(
            "[127.0.0.1]:{} {}",
            link.port(),
            setup.sshd.host_public_key()
        ),
    )
    .unwrap();
    let (files, mut login) = report_queue(&setup);
    login.target.destination.port = link.port();
    // The first grant also carries the handshake and upload acknowledgements.
    link.forward(4 * MIB as u64);
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
    let prompts = ScriptedPrompter::new(vec![]);
    let session = files
        .open_observed(
            &login,
            prompts.clone(),
            Some(Box::new(move || {
                let _ = closed_tx.send(());
            })),
        )
        .await
        .unwrap();
    let mut notices = files.notice_events();
    let (remote, expected) = upload_report(&setup, &files, session, size).await;
    let mut expect_completion = || {
        assert_eq!(
            notices.try_recv().unwrap(),
            (
                Some(login.host.clone()),
                tauminus_app::notify::TransferNotice::Completed
            )
        );
    };
    expect_completion();

    let into = setup.scratch.path("dl");
    std::fs::create_dir(&into).unwrap();
    let destination = into.join(REPORT_NAME);
    let id = files.download(session, &remote, &into, false).unwrap();
    link.wait_until_held().await;
    let active = report_row(&files, id, |row| row.progress.done > 0).await;
    assert_eq!(active.direction, tauminus_app::Direction::Download);
    assert_eq!(active.status, TransferStatus::Transferring);
    assert_eq!(active.session, session);
    assert_eq!(active.progress.total, size as u64);
    assert!(active.progress.done < active.progress.total);
    files.pause(id).unwrap();
    // Up to 8 MiB of outstanding READ replies can precede the CLOSE reply.
    // Allow another 2 MiB for framing, CLOSE and progress on the first resume.
    // Both grants together still leave at least 2 MiB for the replacement link.
    link.forward(10 * MIB as u64);
    let paused = report_row(&files, id, |row| {
        row.status == TransferStatus::Paused && row.resume.is_some()
    })
    .await;
    let Some(tauminus_domain::Start::Resume {
        offset: first_offset,
    }) = paused.resume
    else {
        panic!("pause did not retain a resumable download");
    };
    let part = into.join(format!("{REPORT_NAME}.tauminus-part"));
    assert!(first_offset > 0);
    assert_eq!(part.metadata().unwrap().len(), first_offset);
    assert!(!destination.exists());

    files.resume(id).unwrap();
    // Deliberately observe the row only after the relay has stopped forwarding.
    link.wait_until_held().await;
    let before_cut = report_row(&files, id, |row| {
        row.progress.resumed_from == first_offset && row.progress.done > first_offset
    })
    .await;
    assert_eq!(before_cut.status, TransferStatus::Transferring);
    assert!(before_cut.progress.done < size as u64);
    link.disconnect();
    tokio::time::timeout(Duration::from_secs(10), closed_rx)
        .await
        .expect("the original browse transport closed")
        .expect("the close observer delivered its event");
    let second_offset = link
        .reconnect(|| {
            assert!(!destination.exists());
            part.metadata().unwrap().len()
        })
        .await;
    assert!(second_offset >= before_cut.progress.done);
    assert!(second_offset < size as u64);
    let done = report_row(&files, id, |row| row.status == TransferStatus::Completed).await;
    assert_eq!(done.source, remote);
    assert_eq!(Path::new(&done.destination), destination);
    assert_eq!(done.progress.resumed_from, second_offset);
    assert_eq!(done.progress.done, size as u64);
    assert_eq!(done.progress.total, size as u64);
    expect_completion();
    assert!(matches!(
        notices.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    assert_eq!(prompts.asked().len(), 0, "unexpected authentication prompt");
    assert_eq!(sha256(&destination).await, expected);
    assert!(!part.exists());
}

#[tokio::test]
async fn a_cancelled_upload_through_the_queue_removes_its_part_files() {
    use tauminus_app::TransferStatus;
    let Some(setup) = setup().await else { return };
    write_pattern(&setup.scratch.path("local"), 128 * MIB).await;
    std::fs::create_dir_all(setup.scratch.path("out")).unwrap();
    let (files, login) = queue_over_sshd(&setup);
    let session = files
        .open(&login, ScriptedPrompter::new(vec![]))
        .await
        .unwrap();
    let id = files
        .upload(
            session,
            &setup.scratch.path("local"),
            &setup.remote("out"),
            true,
            setup.scratch.path("state"),
        )
        .unwrap();
    until_row(&files, id, |t| t.progress.done >= 8 * MIB as u64).await;
    files.cancel(id);
    until_row(&files, id, |t| t.status == TransferStatus::Cancelled).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let leftovers = std::fs::read_dir(setup.scratch.path("out")).map_or(0, Iterator::count);
    assert_eq!(leftovers, 0);
}

#[tokio::test]
async fn a_source_changed_since_the_partial_copy_starts_over() {
    let Some(setup) = setup().await else { return };
    write_pattern(&setup.scratch.path("remote"), 32 * MIB).await;
    let job = download(&setup, "remote", "local");
    interrupted(8 * MIB as u64, |tx, cancel| {
        setup.sftp.download(&job, tx, cancel)
    })
    .await;
    // The file on the server is now a different one of the same size.
    let mut bytes = std::fs::read(setup.scratch.path("remote")).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(setup.scratch.path("remote"), &bytes).unwrap();
    let modified = std::time::SystemTime::now() + Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(setup.scratch.path("remote"))
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let (tx, rx) = progress();
    setup.sftp.download(&job, tx, never()).await.unwrap();
    assert_eq!(rx.borrow().resumed_from, 0);
    assert_eq!(std::fs::read(setup.scratch.path("local")).unwrap(), bytes);
}

#[tokio::test]
async fn a_link_planted_where_the_partial_copy_goes_is_not_followed() {
    let Some(setup) = setup().await else { return };
    std::fs::write(setup.scratch.path("remote"), b"from the server").unwrap();
    std::fs::write(setup.scratch.path("victim"), b"keep me").unwrap();
    std::os::unix::fs::symlink(
        setup.scratch.path("victim"),
        setup.scratch.path("local.tauminus-part"),
    )
    .unwrap();
    let (tx, _) = progress();
    setup
        .sftp
        .download(&download(&setup, "remote", "local"), tx, never())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(setup.scratch.path("victim")).unwrap(),
        b"keep me"
    );
    assert_eq!(
        std::fs::read(setup.scratch.path("local")).unwrap(),
        b"from the server"
    );
}

#[tokio::test]
async fn an_existing_file_is_kept_unless_asked() {
    let Some(setup) = setup().await else { return };
    std::fs::write(setup.scratch.path("remote"), b"new").unwrap();
    std::fs::write(setup.scratch.path("local"), b"mine").unwrap();
    let mut job = download(&setup, "remote", "local");
    job.overwrite = false;
    let (tx, _) = progress();
    let result = setup.sftp.download(&job, tx, never()).await;
    assert!(matches!(result, Err(SftpError::Exists(_))), "{result:?}");
    assert_eq!(std::fs::read(setup.scratch.path("local")).unwrap(), b"mine");
    let mut job = upload(&setup, "local", "remote");
    job.overwrite = false;
    let (tx, _) = progress();
    let result = setup.sftp.upload(&job, tx, never()).await;
    assert!(matches!(result, Err(SftpError::Exists(_))), "{result:?}");
    // An empty file goes both ways too.
    std::fs::write(setup.scratch.path("empty"), b"").unwrap();
    let (tx, _) = progress();
    setup
        .sftp
        .upload(&upload(&setup, "empty", "empty-remote"), tx, never())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(setup.scratch.path("empty-remote")).unwrap(),
        b""
    );
}

#[tokio::test]
async fn a_download_cut_off_by_a_dropped_connection_resumes_on_the_next_one() {
    let Some(setup) = setup().await else { return };
    let size = 64 * MIB;
    write_pattern(&setup.scratch.path("remote"), size).await;
    let job = download(&setup, "remote", "local");
    let (tx, mut rx) = progress();
    let killer = async {
        let _ = rx.wait_for(|p| p.done >= 16 * MIB as u64).await;
        setup.sshd.kill_sessions();
    };
    let (result, ()) = tokio::join!(setup.sftp.download(&job, tx, never()), killer);
    assert!(matches!(result, Err(SftpError::Closed)), "{result:?}");
    let (_connection, sftp) = setup.again().await;
    let (tx, rx) = progress();
    let moved = sftp.download(&job, tx, never()).await.unwrap();
    let resumed = rx.borrow().resumed_from;
    assert!(resumed >= 16 * MIB as u64, "resumed from {resumed}");
    assert_eq!(moved + resumed, size as u64);
    assert_eq!(
        sha256(&setup.scratch.path("local")).await,
        sha256(&setup.scratch.path("remote")).await
    );
}

#[tokio::test]
async fn an_upload_replaces_a_link_at_the_target_and_never_writes_through_it() {
    let Some(setup) = setup().await else { return };
    std::fs::write(setup.scratch.path("victim"), b"keep me").unwrap();
    std::os::unix::fs::symlink(setup.scratch.path("victim"), setup.scratch.path("target")).unwrap();
    std::fs::write(setup.scratch.path("local"), b"new content").unwrap();
    let (tx, _) = progress();
    setup
        .sftp
        .upload(&upload(&setup, "local", "target"), tx, never())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(setup.scratch.path("victim")).unwrap(),
        b"keep me"
    );
    let target = std::fs::symlink_metadata(setup.scratch.path("target")).unwrap();
    assert!(target.is_file(), "the link was replaced by the file");
    assert_eq!(
        std::fs::read(setup.scratch.path("target")).unwrap(),
        b"new content"
    );
}

#[tokio::test]
async fn an_upload_keeps_the_targets_mode_without_setuid() {
    use std::os::unix::fs::PermissionsExt;
    let Some(setup) = setup().await else { return };
    std::fs::write(setup.scratch.path("tool"), b"old").unwrap();
    std::fs::set_permissions(
        setup.scratch.path("tool"),
        std::fs::Permissions::from_mode(0o4750),
    )
    .unwrap();
    std::fs::write(setup.scratch.path("local"), b"new").unwrap();
    let (tx, _) = progress();
    setup
        .sftp
        .upload(&upload(&setup, "local", "tool"), tx, never())
        .await
        .unwrap();
    let mode = std::fs::metadata(setup.scratch.path("tool"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o7777, 0o750);
    // No partial copy is left beside it.
    let leftovers: Vec<_> = std::fs::read_dir(&setup.scratch.0)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains("tauminus-part"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test]
async fn a_source_that_changes_during_the_copy_is_reported_not_kept() {
    let Some(setup) = setup().await else { return };
    write_pattern(&setup.scratch.path("remote"), 64 * MIB).await;
    let job = download(&setup, "remote", "local");
    let (tx, mut rx) = progress();
    let remote = setup.scratch.path("remote");
    let grow = async {
        let _ = rx.wait_for(|p| p.done >= 16 * MIB as u64).await;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&remote)
            .unwrap();
        std::io::Write::write_all(&mut file, b"more").unwrap();
    };
    let (result, ()) = tokio::join!(setup.sftp.download(&job, tx, never()), grow);
    assert!(matches!(result, Err(SftpError::Changed)), "{result:?}");
    assert!(
        !setup.scratch.path("local").exists(),
        "nothing mixed is kept"
    );
}

#[tokio::test]
async fn a_partial_copy_whose_tail_differs_starts_over() {
    let Some(setup) = setup().await else { return };
    write_pattern(&setup.scratch.path("remote"), 32 * MIB).await;
    let job = download(&setup, "remote", "local");
    interrupted(8 * MIB as u64, |tx, cancel| {
        setup.sftp.download(&job, tx, cancel)
    })
    .await;
    // The record still matches, but the bytes before the resume point do
    // not: someone wrote into the partial copy.
    let part = setup.scratch.path("local.tauminus-part");
    let mut bytes = std::fs::read(&part).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&part, &bytes).unwrap();
    let (tx, rx) = progress();
    setup.sftp.download(&job, tx, never()).await.unwrap();
    assert_eq!(rx.borrow().resumed_from, 0);
    assert_eq!(
        sha256(&setup.scratch.path("local")).await,
        sha256(&setup.scratch.path("remote")).await
    );
}

#[tokio::test]
async fn a_link_planted_at_a_guessed_partial_name_is_never_written() {
    let Some(setup) = setup().await else { return };
    std::fs::write(setup.scratch.path("victim"), b"keep me").unwrap();
    std::os::unix::fs::symlink(
        setup.scratch.path("victim"),
        setup.scratch.path("target.tauminus-part"),
    )
    .unwrap();
    std::fs::write(setup.scratch.path("local"), b"uploaded").unwrap();
    let (tx, _) = progress();
    setup
        .sftp
        .upload(&upload(&setup, "local", "target"), tx, never())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(setup.scratch.path("victim")).unwrap(),
        b"keep me"
    );
    assert_eq!(
        std::fs::read(setup.scratch.path("target")).unwrap(),
        b"uploaded"
    );
}

#[tokio::test]
async fn a_new_file_keeps_the_local_files_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let Some(setup) = setup().await else { return };
    std::fs::write(setup.scratch.path("secret"), b"token").unwrap();
    std::fs::set_permissions(
        setup.scratch.path("secret"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let (tx, _) = progress();
    setup
        .sftp
        .upload(&upload(&setup, "secret", "uploaded-secret"), tx, never())
        .await
        .unwrap();
    let mode = std::fs::metadata(setup.scratch.path("uploaded-secret"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "never wider than the source");
}

#[tokio::test]
async fn sftp_only_folder_copies_publish_nested_bytes_and_refuse_exclusive_staging_early() {
    let Some(setup) = setup_with_config(vec![
        "Subsystem sftp internal-sftp".into(),
        "ForceCommand internal-sftp".into(),
    ])
    .await
    else {
        return;
    };
    assert!(!setup.sftp.replacement_supported(&setup.remote("")).await);
    let root = setup.remote("free");
    let stage = setup
        .sftp
        .copy_directory_for_choice(&root, 0o755, None, false)
        .await
        .unwrap();
    let nested_path = format!("{}/nested", stage.work_path);
    let nested = setup
        .sftp
        .copy_directory_for_choice(&nested_path, 0o755, None, false)
        .await
        .unwrap();
    let mut job = upload(&setup, "source", "unused");
    std::fs::write(&job.local, b"folder payload").unwrap();
    job.remote = format!("{}/file", nested.work_path);
    job.overwrite = false;
    job.destination_login = Some("fixture".into());
    setup
        .sftp
        .upload_interactive(&job, progress().0, never(), None)
        .await
        .unwrap();
    setup.sftp.publish_directory(&nested).await.unwrap();
    setup.sftp.publish_directory(&stage).await.unwrap();
    assert_eq!(
        std::fs::read(setup.scratch.path("free/nested/file")).unwrap(),
        b"folder payload"
    );
    let names = || {
        let mut names: Vec<_> = std::fs::read_dir(&setup.scratch.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = names();
    let refused = setup
        .sftp
        .copy_directory_for_choice(&setup.remote("free (1)"), 0o755, None, true)
        .await;
    assert!(
        matches!(refused, Err(SftpError::Server(ref message)) if message.contains("cannot publish a folder"))
    );
    assert_eq!(names(), before);
    assert_eq!(
        std::fs::read(setup.scratch.path("free/nested/file")).unwrap(),
        b"folder payload"
    );
}

#[tokio::test]
async fn fresh_folder_children_preserve_safe_modes_and_times_in_both_directions() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(setup) = setup().await else { return };
    let when = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_001);
    std::fs::create_dir(setup.scratch.path("source")).unwrap();
    let script = setup.scratch.path("source/script");
    std::fs::write(&script, b"folder child").unwrap();
    std::fs::File::open(&script)
        .unwrap()
        .set_modified(when)
        .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o1700)).unwrap();
    let stage = setup
        .sftp
        .copy_directory(&setup.remote("uploaded"), 0o700, None)
        .await
        .unwrap();
    let mut up = upload(&setup, "source/script", "uploaded/script");
    up.remote = format!("{}/script", stage.work_path);
    up.overwrite = false;
    setup.sftp.upload(&up, progress().0, never()).await.unwrap();
    setup.sftp.publish_directory(&stage).await.unwrap();
    let check = |path: &Path, mode| {
        let meta = std::fs::metadata(path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, mode);
        assert_eq!(meta.modified().unwrap(), when);
        assert_eq!(std::fs::read(path).unwrap(), b"folder child");
    };
    let remote = setup.scratch.path("uploaded/script");
    check(&remote, 0o700);
    std::fs::set_permissions(&remote, std::fs::Permissions::from_mode(0o1700)).unwrap();
    std::fs::create_dir(setup.scratch.path("downloaded")).unwrap();
    let local = setup.scratch.path("downloaded/script");
    let mut down = download(&setup, "uploaded/script", "downloaded/script");
    down.overwrite = false;
    setup
        .sftp
        .download(&down, progress().0, never())
        .await
        .unwrap();
    check(&local, 0o700);
    assert!(matches!(
        setup.sftp.download(&down, progress().0, never()).await,
        Err(SftpError::Exists(_))
    ));
    down.overwrite = true;
    std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o600)).unwrap();
    setup
        .sftp
        .download(&down, progress().0, never())
        .await
        .unwrap();
    check(&local, 0o600);
}

#[tokio::test]
async fn an_upload_lands_where_the_server_refuses_to_set_modes() {
    let Some(setup) = setup_with("internal-sftp -P fsetstat,setstat").await else {
        return;
    };
    std::fs::write(setup.scratch.path("plain"), b"content").unwrap();
    let (tx, _) = progress();
    setup
        .sftp
        .upload(&upload(&setup, "plain", "landed"), tx, never())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(setup.scratch.path("landed")).unwrap(),
        b"content"
    );
    let left: Vec<_> = std::fs::read_dir(&setup.scratch.0)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".tauminus-part"))
        .collect();
    assert!(left.is_empty(), "no partial file left: {left:?}");
}

#[tokio::test]
async fn two_downloads_to_one_file_never_finish_with_the_other_ones_bytes() {
    let Some(setup) = setup().await else { return };
    let big: Vec<u8> = (0..16 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let small = vec![7u8; 256 * 1024 * 1024];
    std::fs::write(setup.scratch.path("big"), &big).unwrap();
    std::fs::write(setup.scratch.path("small"), &small).unwrap();
    std::fs::create_dir(setup.scratch.path("d")).unwrap();
    std::os::unix::fs::symlink(setup.scratch.path("d"), setup.scratch.path("d2")).unwrap();
    let first = download(&setup, "big", "d/x");
    let second = download(&setup, "small", "d2/x");
    let (tx1, mut rx1) = progress();
    let (tx2, _) = progress();
    let sftp = Arc::clone(&setup.sftp);
    let one = tokio::spawn(async move { sftp.download(&first, tx1, never()).await });
    rx1.wait_for(|p| p.done >= 2 * 1024 * 1024).await.unwrap();
    let two = setup.sftp.download(&second, tx2, never()).await;
    let one = one.await.unwrap();
    let landed = std::fs::read(setup.scratch.path("d/x")).unwrap_or_default();
    // Whichever finished Ok, the file holds that one's bytes.
    match (one, two) {
        (Ok(_), Ok(_)) => assert!(landed == small || landed == big),
        (Ok(_), Err(_)) => assert!(landed == big, "the first said Done"),
        (Err(_), Ok(_)) => assert!(landed == small, "the second said Done"),
        (Err(a), Err(b)) => panic!("both failed: {a} / {b}"),
    }
}

mod host_to_host {
    //! A copy from one sshd to another through this machine. Both servers
    //! run as the current user, so each "host" is a scratch folder.

    use std::collections::BTreeSet;

    use tauminus_app::copy::copy;
    use tauminus_app::ports::HostCopy;

    use super::*;

    pub(super) fn job(a: &Setup, b: &Setup, from: &str, to: &str) -> HostCopy {
        HostCopy {
            from: a.remote(from),
            from_host: "a".into(),
            to: b.remote(to),
            to_host: "b".into(),
            from_login: String::new(),
            to_login: String::new(),
            overwrite: true,
            // A local folder for the small record a resume needs.
            state: a.scratch.path("state"),
            resume: true,
            owner: 0,
        }
    }

    /// Names in the system's temp folder.
    fn temp_names() -> BTreeSet<String> {
        std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// Every file of at least 1 MiB under `dir`, by path relative to it.
    fn big_files(dir: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut stack = vec![dir.to_owned()];
        while let Some(next) = stack.pop() {
            for entry in std::fs::read_dir(next).unwrap().filter_map(Result::ok) {
                let meta = entry.metadata().unwrap();
                if meta.is_dir() {
                    stack.push(entry.path());
                } else if meta.len() >= MIB as u64 {
                    found.push(
                        entry
                            .path()
                            .strip_prefix(dir)
                            .unwrap()
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
        }
        found.sort();
        found
    }

    #[tokio::test]
    async fn a_100_mb_copy_matches_by_checksum_and_leaves_no_file_in_the_temp_folder() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        let size = 100 * MIB;
        write_pattern(&a.scratch.path("source"), size).await;
        let before = temp_names();
        let (tx, rx) = progress();
        let moved = copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "target"),
            tx,
            never(),
        )
        .await
        .unwrap();
        assert_eq!(moved, size as u64);
        assert_eq!(rx.borrow().done, size as u64);
        assert_eq!(
            sha256(&b.scratch.path("target")).await,
            sha256(&a.scratch.path("source")).await
        );
        // No temporary file: nothing new in the temp folder that holds file
        // data. Entries other tests make there meanwhile are small or are
        // folders, so only a new file of the data's order (1 MiB or more),
        // or one named as a part file, counts.
        let temp = std::env::temp_dir();
        let left: Vec<String> = temp_names()
            .difference(&before)
            .filter(|name| {
                let big = std::fs::symlink_metadata(temp.join(name))
                    .is_ok_and(|m| m.is_file() && m.len() >= MIB as u64);
                big || name.contains(".tauminus-part")
            })
            .cloned()
            .collect();
        assert!(left.is_empty(), "left in the temp folder: {left:?}");
        assert_eq!(big_files(&a.scratch.0), ["source"]);
        assert_eq!(big_files(&b.scratch.0), ["target"]);
        // No part file or record is left on either server or here.
        let leftovers = |dir: &Path| {
            std::fs::read_dir(dir)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().contains(".tauminus-part"))
                .count()
        };
        assert_eq!(leftovers(&b.scratch.0), 0);
        assert_eq!(
            std::fs::read_dir(a.scratch.path("state")).unwrap().count(),
            0
        );
    }

    #[tokio::test]
    async fn mtime_and_mode_arrive_and_a_0600_file_stays_0600() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 3 * MIB).await;
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let when = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        std::fs::File::options()
            .write(true)
            .open(a.scratch.path("source"))
            .unwrap()
            .set_modified(when)
            .unwrap();
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "target"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        let meta = std::fs::metadata(b.scratch.path("target")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
        assert_eq!(meta.modified().unwrap(), when);
        // Over a wider file already there, nothing gets wider than either.
        std::fs::write(b.scratch.path("wide"), b"old").unwrap();
        std::fs::set_permissions(
            b.scratch.path("wide"),
            std::fs::Permissions::from_mode(0o640),
        )
        .unwrap();
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "wide"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        let meta = std::fs::metadata(b.scratch.path("wide")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o640);
    }

    #[tokio::test]
    async fn an_interrupted_copy_resumes_from_the_destination_part_file() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        let size = 64 * MIB;
        write_pattern(&a.scratch.path("source"), size).await;
        let copy_job = job(&a, &b, "source", "target");
        interrupted(16 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &copy_job, tx, cancel)
        })
        .await;
        assert!(
            !b.scratch.path("target").exists(),
            "not in place until whole"
        );
        let parts = std::fs::read_dir(&b.scratch.0)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tauminus-part-"))
            .count();
        assert_eq!(parts, 1, "the part file waits on the destination");
        let planned = TransferJob::Copy(copy_job.clone());
        let plan = b.sftp.resume_plan(&planned).await.unwrap();
        assert!(
            matches!(plan, tauminus_domain::Start::Resume { offset } if offset > 0),
            "{plan:?}"
        );
        let (tx, rx) = progress();
        let moved = copy(&*a.sftp, &*b.sftp, &copy_job, tx, never())
            .await
            .unwrap();
        let resumed = rx.borrow().resumed_from;
        assert!(resumed > 0, "resumed from {resumed}");
        assert_eq!(moved + resumed, size as u64);
        assert_eq!(
            sha256(&b.scratch.path("target")).await,
            sha256(&a.scratch.path("source")).await
        );
    }

    #[tokio::test]
    async fn a_copy_onto_its_own_source_is_refused_and_the_source_is_not_replaced() {
        use std::os::unix::fs::MetadataExt;
        let Some(a) = setup().await else { return };
        write_pattern(&a.scratch.path("source"), 2 * MIB).await;
        let inode = std::fs::metadata(a.scratch.path("source")).unwrap().ino();
        let mut same = job(&a, &a, "source", "source");
        same.to_host = same.from_host.clone();
        let result = copy(&*a.sftp, &*a.sftp, &same, progress().0, never()).await;
        assert!(matches!(result, Err(SftpError::Exists(_))), "{result:?}");
        let after = std::fs::metadata(a.scratch.path("source")).unwrap();
        assert_eq!(after.ino(), inode, "the source file was not replaced");
        assert_eq!(after.len(), 2 * MIB as u64);
    }

    /// Part files named for copies on `dir`.
    fn part_files(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tauminus-part-"))
            .count()
    }

    #[tokio::test]
    async fn a_copy_whose_finish_fails_leaves_no_part_file_when_it_cannot_resume() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 3 * MIB).await;
        // The target is a folder: the bytes arrive, the rename cannot.
        std::fs::create_dir(b.scratch.path("target")).unwrap();
        let mut copy_job = job(&a, &b, "source", "target");
        copy_job.resume = false;
        let result = copy(&*a.sftp, &*b.sftp, &copy_job, progress().0, never()).await;
        assert!(result.is_err(), "{result:?}");
        assert_eq!(part_files(&b.scratch.0), 0, "no orphan part file");
        assert!(b.scratch.path("target").is_dir());
        assert_eq!(
            std::fs::read_dir(a.scratch.path("state")).unwrap().count(),
            0
        );
    }

    #[tokio::test]
    async fn an_older_owner_cannot_discard_the_part_file_a_newer_one_took() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 32 * MIB).await;
        let mut newer = job(&a, &b, "source", "target");
        newer.owner = 7;
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &newer, tx, cancel)
        })
        .await;
        let mut older = newer.clone();
        older.owner = 5;
        b.sftp.discard(&TransferJob::Copy(older)).await.unwrap();
        assert_eq!(part_files(&b.scratch.0), 1, "the newer owner's file stays");
        b.sftp.discard(&TransferJob::Copy(newer)).await.unwrap();
        assert_eq!(part_files(&b.scratch.0), 0);
    }

    fn state_entries(a: &Setup) -> usize {
        std::fs::read_dir(a.scratch.path("state")).map_or(0, Iterator::count)
    }

    #[tokio::test]
    async fn the_owner_file_goes_with_the_record_however_a_copy_ends() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 64 * MIB).await;
        // Complete.
        let mut done = job(&a, &b, "source", "target");
        done.owner = 9;
        copy(&*a.sftp, &*b.sftp, &done, progress().0, never())
            .await
            .unwrap();
        assert_eq!(state_entries(&a), 0, "after a completed copy");
        // The target appears while it runs: Exists at the rename.
        let mut refusing = job(&a, &b, "source", "other");
        refusing.owner = 9;
        refusing.overwrite = false;
        let (tx, mut rx) = progress();
        let target = b.scratch.path("other");
        let watcher = tokio::spawn(async move {
            let _ = rx.wait_for(|p| p.done >= 8 * MIB as u64).await;
            std::fs::write(target, b"theirs").unwrap();
        });
        let result = copy(&*a.sftp, &*b.sftp, &refusing, tx, never()).await;
        watcher.abort();
        assert!(matches!(result, Err(SftpError::Exists(_))), "{result:?}");
        assert_eq!(state_entries(&a), 0, "after the Exists path");
        assert_eq!(part_files(&b.scratch.0), 0);
        // Stopped, with nothing to resume.
        let mut fresh = job(&a, &b, "source", "third");
        fresh.owner = 9;
        fresh.resume = false;
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &fresh, tx, cancel)
        })
        .await;
        assert_eq!(state_entries(&a), 0, "after an abort that keeps nothing");
        assert_eq!(part_files(&b.scratch.0), 0);
    }

    #[tokio::test]
    async fn a_resumed_part_file_is_the_resumer_s_and_an_older_owner_cannot_discard_it() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 64 * MIB).await;
        let mut first = job(&a, &b, "source", "target");
        first.owner = 5;
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &first, tx, cancel)
        })
        .await;
        let mut second = first.clone();
        second.owner = 7;
        interrupted(24 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &second, tx, cancel)
        })
        .await;
        b.sftp.discard(&TransferJob::Copy(first)).await.unwrap();
        assert_eq!(part_files(&b.scratch.0), 1, "the resumer's file stays");
        b.sftp.discard(&TransferJob::Copy(second)).await.unwrap();
        assert_eq!(part_files(&b.scratch.0), 0);
    }

    #[tokio::test]
    async fn a_state_folder_that_cannot_be_written_fails_a_resume_and_the_next_one_works() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 32 * MIB).await;
        let mut copy_job = job(&a, &b, "source", "target");
        copy_job.owner = 5;
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &copy_job, tx, cancel)
        })
        .await;
        let state = a.scratch.path("state");
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut again = copy_job.clone();
        again.owner = 6;
        let blocked = copy(&*a.sftp, &*b.sftp, &again, progress().0, never()).await;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(blocked.is_err(), "{blocked:?}");
        // The failed try left the part file for the one after it.
        let moved = copy(&*a.sftp, &*b.sftp, &again, progress().0, never())
            .await
            .unwrap();
        assert!(moved < 32 * MIB as u64, "resumed, moved {moved}");
        assert_eq!(
            sha256(&b.scratch.path("target")).await,
            sha256(&a.scratch.path("source")).await
        );
    }

    #[tokio::test]
    async fn a_part_file_left_by_an_earlier_run_is_anyone_s_to_discard() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 32 * MIB).await;
        // Owner tokens: the run in the high bits, the item id below.
        let shift = tauminus_app::ports::OWNER_ID_BITS;
        let mut earlier = job(&a, &b, "source", "target");
        earlier.owner = (6 << shift) | 9;
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &earlier, tx, cancel)
        })
        .await;
        // Same run, another item: refused. Another run: its owner is gone.
        let mut same_run = earlier.clone();
        same_run.owner = (6 << shift) | 3;
        b.sftp.discard(&TransferJob::Copy(same_run)).await.unwrap();
        assert_eq!(part_files(&b.scratch.0), 1);
        let mut later = earlier.clone();
        later.owner = (7 << shift) | 3;
        b.sftp.discard(&TransferJob::Copy(later)).await.unwrap();
        assert_eq!(part_files(&b.scratch.0), 0);
    }

    #[tokio::test]
    async fn a_zero_byte_file_still_copies() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        std::fs::write(a.scratch.path("empty"), b"").unwrap();
        let moved = copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "empty", "empty"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        assert_eq!(moved, 0);
        assert_eq!(std::fs::metadata(b.scratch.path("empty")).unwrap().len(), 0);
    }

    #[tokio::test]
    async fn a_read_only_source_and_a_read_only_destination_keep_their_modes() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 2 * MIB).await;
        let mode = |dir: &Setup, name: &str| {
            std::fs::metadata(dir.scratch.path(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777
        };
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "target"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        assert_eq!(mode(&b, "target"), 0o400);
        // Replacing an existing 0400 file: the narrower of the two.
        std::fs::write(b.scratch.path("old"), b"old").unwrap();
        std::fs::set_permissions(
            b.scratch.path("old"),
            std::fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "old"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        assert_eq!(mode(&b, "old"), 0o400);
        assert_eq!(
            sha256(&b.scratch.path("old")).await,
            sha256(&a.scratch.path("source")).await
        );
    }

    #[tokio::test]
    async fn a_server_that_refuses_to_set_modes_never_publishes_a_wider_file() {
        use std::os::unix::fs::PermissionsExt;
        let Some(a) = setup().await else { return };
        let Some(b) = setup_with("internal-sftp -P setstat,fsetstat").await else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 2 * MIB).await;
        // 0400 asked, 0600 is all the server leaves: refused, part kept.
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        let copy_job = job(&a, &b, "source", "target");
        let result = copy(&*a.sftp, &*b.sftp, &copy_job, progress().0, never()).await;
        let Err(SftpError::Server(why)) = &result else {
            panic!("{result:?}");
        };
        assert!(why.contains("mode"), "{why}");
        assert!(!b.scratch.path("target").exists(), "nothing is published");
        assert_eq!(
            part_files(&b.scratch.0),
            1,
            "the part file waits for a resume"
        );
        // 0644 asked: the file stays 0600, narrower, and is published.
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let mut wide = job(&a, &b, "source", "wide");
        wide.owner = 2;
        copy(&*a.sftp, &*b.sftp, &wide, progress().0, never())
            .await
            .unwrap();
        let mode = std::fs::metadata(b.scratch.path("wide"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o600);
    }

    #[tokio::test]
    async fn a_refused_rename_keeps_the_part_file_and_says_so_while_a_real_conflict_still_ends_exists()
     {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 64 * MIB).await;
        let mut keeping = job(&a, &b, "source", "target");
        keeping.overwrite = false;
        let (tx, mut rx) = progress();
        let folder = b.scratch.0.clone();
        // The folder turns read-only once the bytes are in: the rename of
        // the part file into place is refused, and nothing is in the way.
        let watcher = tokio::spawn(async move {
            let _ = rx.wait_for(|p| p.done >= 60 * MIB as u64).await;
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        });
        let result = copy(&*a.sftp, &*b.sftp, &keeping, tx, never()).await;
        watcher.abort();
        std::fs::set_permissions(&b.scratch.0, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            matches!(&result, Err(SftpError::Server(_))),
            "a refusal is not a conflict: {result:?}"
        );
        assert_eq!(part_files(&b.scratch.0), 1, "the part file is kept");
        assert!(state_entries(&a) > 0, "and its records");
        assert!(!b.scratch.path("target").exists());
        // The next try goes through, and leaves nothing behind.
        copy(&*a.sftp, &*b.sftp, &keeping, progress().0, never())
            .await
            .unwrap();
        assert_eq!(part_files(&b.scratch.0), 0);
        assert_eq!(state_entries(&a), 0);
        assert_eq!(
            sha256(&b.scratch.path("target")).await,
            sha256(&a.scratch.path("source")).await
        );
    }

    #[tokio::test]
    async fn special_bits_of_the_source_are_not_propagated() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o4755),
        )
        .unwrap();
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "target"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        let mode = std::fs::metadata(b.scratch.path("target"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o755, "no setuid on the copy");
    }

    #[tokio::test]
    async fn a_dropped_open_leaves_no_part_file_and_no_handle_however_far_it_got() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        let reader = a.sftp.open_read(&a.remote("source")).await.unwrap();
        let entry = reader.entry().clone();
        let copy_job = job(&a, &b, "source", "target");
        // Drop the open after longer and longer waits: some land before the
        // part file exists, some after it was made and before it was
        // recorded, some after it all.
        for micros in [0_u64, 100, 300, 600, 1000, 2000, 4000, 8000, 20_000] {
            let opening = b.sftp.open_write(&copy_job, &entry);
            // An open that finished in time is the copy's: it ends it.
            if let Ok(Ok(writer)) =
                tokio::time::timeout(Duration::from_micros(micros), opening).await
            {
                writer.abort(false).await;
            }
            // The background cleanup of a guard.
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(part_files(&b.scratch.0), 0, "after {micros} us");
        }
        reader.close().await;
    }

    #[tokio::test]
    async fn replacing_a_0600_file_keeps_it_0600_and_an_absent_target_gets_the_source_mode() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let mode = |name: &str| {
            std::fs::metadata(b.scratch.path(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777
        };
        std::fs::write(b.scratch.path("secret"), b"old").unwrap();
        std::fs::set_permissions(
            b.scratch.path("secret"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "secret"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        assert_eq!(mode("secret"), 0o600, "a 0600 file stays 0600");
        // Confirmed absent: the source's mode, narrowed to what it has.
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "fresh"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        assert_eq!(mode("fresh"), 0o644);
    }

    /// Writes the part of an upload for `target` on `b` that stops early,
    /// recorded in `a`'s state folder under host "b".
    async fn interrupted_upload(a: &Setup, b: &Setup, target: &str) {
        let up = Upload {
            local: a.scratch.path("source").into(),
            remote: b.remote(target),
            host: "b".into(),
            destination_login: None,
            overwrite: true,
            state: a.scratch.path("state"),
            resume: true,
            owner: 0,
        };
        interrupted(8 * MIB as u64, |tx, cancel| b.sftp.upload(&up, tx, cancel)).await;
    }

    #[tokio::test]
    async fn a_retry_that_cannot_resume_removes_the_old_part_file_first() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 64 * MIB).await;
        let copy_job = job(&a, &b, "source", "target");
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &copy_job, tx, cancel)
        })
        .await;
        assert_eq!(part_files(&b.scratch.0), 1);
        // The source is saved again: its time differs, so the part cannot
        // be continued.
        std::fs::File::options()
            .write(true)
            .open(a.scratch.path("source"))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &copy_job, tx, cancel)
        })
        .await;
        assert_eq!(part_files(&b.scratch.0), 1, "the old one went, one is left");
        copy(&*a.sftp, &*b.sftp, &copy_job, progress().0, never())
            .await
            .unwrap();
        assert_eq!(part_files(&b.scratch.0), 0);
        assert_eq!(state_entries(&a), 0);
        assert_eq!(
            sha256(&b.scratch.path("target")).await,
            sha256(&a.scratch.path("source")).await
        );
    }

    #[tokio::test]
    async fn a_record_of_another_transfer_is_left_alone() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 64 * MIB).await;
        // An upload to the same target left a part file and a record.
        interrupted_upload(&a, &b, "target").await;
        assert_eq!(part_files(&b.scratch.0), 1);
        let copy_job = job(&a, &b, "source", "target");
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &copy_job, tx, cancel)
        })
        .await;
        assert_eq!(
            part_files(&b.scratch.0),
            2,
            "the other transfer's file stays"
        );
    }

    #[tokio::test]
    async fn a_target_that_appears_during_the_copy_is_never_replaced_by_a_wider_file() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 64 * MIB).await;
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let appear = |b: &Setup, rx: watch::Receiver<TransferProgress>| {
            let target = b.scratch.path("target");
            tokio::spawn(async move {
                let mut rx = rx;
                let _ = rx.wait_for(|p| p.done >= 8 * MIB as u64).await;
                std::fs::write(&target, b"theirs").unwrap();
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
            })
        };
        // Replacing is allowed: the file that appeared (0600) is replaced
        // by a copy no wider than it.
        let (tx, rx) = progress();
        let watcher = appear(&b, rx);
        let copy_job = job(&a, &b, "source", "target");
        let result = copy(&*a.sftp, &*b.sftp, &copy_job, tx, never()).await;
        watcher.abort();
        if result.is_ok() {
            let mode = std::fs::metadata(b.scratch.path("target"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o7777, 0o600, "never wider than what it replaced");
        }
        // Not replacing: what appeared is untouched.
        std::fs::remove_file(b.scratch.path("target")).ok();
        let mut keeping = job(&a, &b, "source", "target");
        keeping.overwrite = false;
        let (tx, rx) = progress();
        let watcher = appear(&b, rx);
        let result = copy(&*a.sftp, &*b.sftp, &keeping, tx, never()).await;
        watcher.abort();
        assert!(matches!(result, Err(SftpError::Exists(_))), "{result:?}");
        assert_eq!(std::fs::read(b.scratch.path("target")).unwrap(), b"theirs");
        assert_eq!(part_files(&b.scratch.0), 0, "the part file went");
    }

    #[tokio::test]
    async fn an_upload_and_a_copy_to_one_target_keep_their_own_part_files_and_records() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 64 * MIB).await;
        // A failed upload, then a copy to the same destination.
        let up = Upload {
            local: a.scratch.path("source").into(),
            remote: b.remote("target"),
            host: "b".into(),
            destination_login: None,
            overwrite: true,
            state: a.scratch.path("state"),
            resume: true,
            owner: 0,
        };
        interrupted(8 * MIB as u64, |tx, cancel| b.sftp.upload(&up, tx, cancel)).await;
        let copy_job = job(&a, &b, "source", "target");
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &copy_job, tx, cancel)
        })
        .await;
        assert_eq!(part_files(&b.scratch.0), 2);
        // The upload still resumes from its own part file.
        let (tx, rx) = progress();
        b.sftp.upload(&up, tx, never()).await.unwrap();
        assert!(rx.borrow().resumed_from > 0, "the upload resumed");
        assert_eq!(part_files(&b.scratch.0), 1, "the copy's part file stays");
        // And the copy's own discard finds its part file.
        b.sftp
            .discard(&TransferJob::Copy(copy_job.clone()))
            .await
            .unwrap();
        assert_eq!(part_files(&b.scratch.0), 0);
        // The other way round: the copy resumes, the upload is discarded.
        std::fs::remove_file(b.scratch.path("target")).unwrap();
        interrupted(8 * MIB as u64, |tx, cancel| b.sftp.upload(&up, tx, cancel)).await;
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &copy_job, tx, cancel)
        })
        .await;
        b.sftp
            .discard(&TransferJob::Upload(up.clone()))
            .await
            .unwrap();
        assert_eq!(part_files(&b.scratch.0), 1, "only the upload's went");
        let (tx, rx) = progress();
        copy(&*a.sftp, &*b.sftp, &copy_job, tx, never())
            .await
            .unwrap();
        assert!(rx.borrow().resumed_from > 0, "the copy resumed");
    }

    #[tokio::test]
    async fn a_part_file_that_cannot_be_removed_keeps_its_records_until_a_discard_can() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 64 * MIB).await;
        let mut keeping = job(&a, &b, "source", "target");
        keeping.overwrite = false;
        let (tx, mut rx) = progress();
        let folder = b.scratch.0.clone();
        // The target appears and the folder turns read-only: the lookup
        // finds the target, and the part file cannot be removed.
        let watcher = tokio::spawn(async move {
            let _ = rx.wait_for(|p| p.done >= 60 * MIB as u64).await;
            std::fs::write(folder.join("target"), b"theirs").unwrap();
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        });
        let result = copy(&*a.sftp, &*b.sftp, &keeping, tx, never()).await;
        watcher.abort();
        std::fs::set_permissions(&b.scratch.0, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err(), "{result:?}");
        assert_eq!(part_files(&b.scratch.0), 1, "the part file is still there");
        assert!(state_entries(&a) > 0, "and its records name it");
        b.sftp.discard(&TransferJob::Copy(keeping)).await.unwrap();
        assert_eq!(part_files(&b.scratch.0), 0);
        assert_eq!(state_entries(&a), 0);
    }

    #[tokio::test]
    async fn a_symlink_source_replaced_through_a_link_to_its_folder_is_refused() {
        use std::os::unix::fs::symlink;
        let Some(a) = setup().await else { return };
        std::fs::create_dir(a.scratch.path("d")).unwrap();
        std::fs::create_dir(a.scratch.path("e")).unwrap();
        write_pattern(&a.scratch.path("e/real"), MIB).await;
        symlink(a.scratch.path("e/real"), a.scratch.path("d/link")).unwrap();
        symlink(a.scratch.path("d"), a.scratch.path("alias")).unwrap();
        let mut same = job(&a, &a, "d/link", "alias/link");
        same.to_host = same.from_host.clone();
        let result = copy(&*a.sftp, &*a.sftp, &same, progress().0, never()).await;
        assert!(matches!(result, Err(SftpError::Exists(_))), "{result:?}");
        assert_eq!(
            std::fs::read_link(a.scratch.path("d/link")).unwrap(),
            a.scratch.path("e/real"),
            "the source link is still a link to its file"
        );
    }

    /// Entries of `dir` left by a swap or a probe.
    fn swap_leftovers(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            // The aside names of a swap and the probe files of the rename
            // check.
            .filter(|n| n.contains(".tauminus-old-") || n.starts_with(".tmp-"))
            .collect()
    }

    #[tokio::test]
    async fn replacing_swaps_the_target_aside_and_leaves_nothing_behind() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 2 * MIB).await;
        let mode = |name: &str| {
            std::fs::metadata(b.scratch.path(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777
        };
        // A 0644 target replaced by a 0644 source.
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        std::fs::write(b.scratch.path("t644"), b"old").unwrap();
        std::fs::set_permissions(
            b.scratch.path("t644"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "t644"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        assert_eq!(mode("t644"), 0o644);
        assert_eq!(
            sha256(&b.scratch.path("t644")).await,
            sha256(&a.scratch.path("source")).await
        );
        // A 0400 target keeps 0400.
        std::fs::write(b.scratch.path("t400"), b"old").unwrap();
        std::fs::set_permissions(
            b.scratch.path("t400"),
            std::fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "t400"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        assert_eq!(mode("t400"), 0o400);
        // A folder is not replaced.
        std::fs::create_dir(b.scratch.path("folder")).unwrap();
        let result = copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "folder"),
            progress().0,
            never(),
        )
        .await;
        assert!(result.is_err(), "{result:?}");
        assert!(b.scratch.path("folder").is_dir());
        assert_eq!(swap_leftovers(&b.scratch.0), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_0600_file_that_appears_is_never_replaced_by_a_wider_one_whoever_wins() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 64 * MIB).await;
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        // A 0644 target is there at the start; before the end a 0600 file
        // takes its place.
        std::fs::write(b.scratch.path("target"), b"first").unwrap();
        std::fs::set_permissions(
            b.scratch.path("target"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let (tx, mut rx) = progress();
        let target = b.scratch.path("target");
        let watcher = tokio::spawn(async move {
            let _ = rx.wait_for(|p| p.done >= 60 * MIB as u64).await;
            let secret = target.with_extension("secret");
            std::fs::write(&secret, b"secret").unwrap();
            std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::rename(&secret, &target).unwrap();
        });
        let result = copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "target"),
            tx,
            never(),
        )
        .await;
        watcher.abort();
        let mode = std::fs::metadata(b.scratch.path("target"))
            .unwrap()
            .permissions()
            .mode();
        if result.is_ok() {
            assert_eq!(mode & 0o7777, 0o600, "published over a 0600 file: no wider");
        } else {
            assert_eq!(
                std::fs::read(b.scratch.path("target")).unwrap(),
                b"secret",
                "{result:?}"
            );
        }
        assert!(
            swap_leftovers(&b.scratch.0).is_empty() || result.is_err(),
            "a finished copy leaves nothing aside"
        );
    }

    #[tokio::test]
    async fn a_copy_continues_a_part_file_only_with_the_same_logins() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 64 * MIB).await;
        let mut first = job(&a, &b, "source", "target");
        first.from_login = "login-a".into();
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &first, tx, cancel)
        })
        .await;
        // The source login changed: the part file of the other is removed
        // and the copy starts from 0, leaving exactly one part file.
        let mut edited = first.clone();
        edited.from_login = "login-b".into();
        let (tx, rx) = progress();
        let watcher_rx = rx.clone();
        let (stop, cancel) = watch::channel(());
        let stopper = tokio::spawn(async move {
            let mut rx = watcher_rx;
            let _ = rx.wait_for(|p| p.done >= 4 * MIB as u64).await;
            stop.send_replace(());
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let result = copy(&*a.sftp, &*b.sftp, &edited, tx, cancel).await;
        stopper.abort();
        assert!(matches!(result, Err(SftpError::Cancelled)), "{result:?}");
        assert_eq!(rx.borrow().resumed_from, 0, "it started over");
        assert_eq!(part_files(&b.scratch.0), 1, "the old part file went");
        // The same login continues.
        let (tx, rx) = progress();
        copy(&*a.sftp, &*b.sftp, &edited, tx, never())
            .await
            .unwrap();
        assert!(rx.borrow().resumed_from > 0, "the same logins resume");
    }

    /// A copy of `source` to `target` on `b` whose finish is dropped after
    /// `micros`: the swap is cut wherever the time falls.
    async fn cut_finish(a: &Setup, b: &Setup, micros: u64) {
        use tauminus_app::ports::CopyMeta;
        let reader = a.sftp.open_read(&a.remote("source")).await.unwrap();
        let entry = reader.entry().clone();
        let copy_job = job(a, b, "source", "target");
        let writer = b.sftp.open_write(&copy_job, &entry).await.unwrap();
        let chunk = u64::from(reader.chunk().min(writer.chunk()));
        let mut at = 0;
        while at < entry.size {
            let len = (entry.size - at).min(chunk);
            let data = reader.read(at, u32::try_from(len).unwrap()).await.unwrap();
            // As the copy loop does: fed in order, then written.
            writer.feed(at, &data);
            writer.write(at, data).await.unwrap();
            at += len;
        }
        writer.acked(entry.size);
        let meta = CopyMeta {
            mode: entry.mode,
            modified: entry.modified,
        };
        let _ = tokio::time::timeout(Duration::from_micros(micros), writer.finish(meta)).await;
        reader.close().await;
        // What was in flight reaches the server.
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    fn aside_files(dir: &Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tauminus-old-"))
            .map(|e| e.path())
            .collect()
    }

    #[tokio::test]
    async fn a_swap_cut_short_is_settled_before_the_next_try_judges_the_target() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        for micros in [
            0_u64, 300, 600, 1000, 1500, 2000, 3000, 4000, 6000, 9000, 15_000, 40_000,
        ] {
            std::fs::write(b.scratch.path("target"), b"original").unwrap();
            std::fs::set_permissions(
                b.scratch.path("target"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            cut_finish(&a, &b, micros).await;
            // The retry: whatever state the cut left, the original is put
            // back first, so the mode is judged by it and never by an
            // absent path.
            let result = copy(
                &*a.sftp,
                &*b.sftp,
                &job(&a, &b, "source", "target"),
                progress().0,
                never(),
            )
            .await;
            if let Err(SftpError::Server(why)) = &result {
                // The cut left a file at the target that nothing proves is
                // the copy's: the original is kept, never deleted on a
                // guess, and the error names it. Clear it by hand.
                assert!(why.contains(".tauminus-old-"), "after {micros} us: {why}");
                let aside = aside_files(&b.scratch.0);
                assert_eq!(aside.len(), 1, "after {micros} us");
                assert_eq!(std::fs::read(&aside[0]).unwrap(), b"original");
                std::fs::remove_file(&aside[0]).unwrap();
                for entry in std::fs::read_dir(a.scratch.path("state"))
                    .unwrap()
                    .flatten()
                {
                    std::fs::remove_file(entry.path()).unwrap();
                }
                for entry in std::fs::read_dir(&b.scratch.0).unwrap().flatten() {
                    if entry
                        .file_name()
                        .to_string_lossy()
                        .contains(".tauminus-part-")
                    {
                        std::fs::remove_file(entry.path()).unwrap();
                    }
                }
                continue;
            }
            result.unwrap_or_else(|e| panic!("after {micros} us: {e:?}"));
            let mode = std::fs::metadata(b.scratch.path("target"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(
                mode & 0o7777,
                0o600,
                "never wider than the original, after {micros} us"
            );
            assert_eq!(
                sha256(&b.scratch.path("target")).await,
                sha256(&a.scratch.path("source")).await,
                "{micros} us"
            );
            assert_eq!(
                aside_files(&b.scratch.0),
                Vec::<std::path::PathBuf>::new(),
                "after {micros} us"
            );
            assert_eq!(part_files(&b.scratch.0), 0, "after {micros} us");
            assert_eq!(
                state_entries(&a),
                0,
                "the swap record is cleared, after {micros} us"
            );
        }
    }

    #[tokio::test]
    async fn a_foreign_file_at_the_target_of_a_cut_swap_is_never_replaced() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        let Some((aside, record)) = cut_to_aside(&a, &b).await else {
            panic!("no delay cut the swap between its two renames");
        };
        // A foreign file takes the empty target; the part file still waits.
        std::fs::write(b.scratch.path("target"), b"foreign").unwrap();
        let recovery = tauminus_ssh::read_remote_swap_info(&record, &[])
            .unwrap()
            .unwrap();
        assert!(!recovery.published);
        assert_eq!(recovery.host.as_deref(), Some("b"));
        assert_eq!(recovery.destination, b.remote("target"));
        assert_eq!(Path::new(&recovery.original), aside);
        assert_eq!(std::fs::read(&recovery.original).unwrap(), b"original");
        assert_eq!(std::fs::read(&recovery.destination).unwrap(), b"foreign");
        let result = copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "target"),
            progress().0,
            never(),
        )
        .await;
        let Err(SftpError::Server(why)) = &result else {
            panic!("{result:?}");
        };
        assert!(why.contains(".tauminus-old-"), "names the original: {why}");
        assert_eq!(std::fs::read(b.scratch.path("target")).unwrap(), b"foreign");
        assert_eq!(std::fs::read(&aside).unwrap(), b"original");
    }

    fn swap_files(a: &Setup) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(a.scratch.path("state"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "swap"))
            .collect()
    }

    /// Cuts a swap until the original is aside and the target empty, with
    /// its record in the state folder. Returns the aside file and the record.
    async fn cut_to_aside(
        a: &Setup,
        b: &Setup,
    ) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
        use std::os::unix::fs::PermissionsExt;
        for micros in (0..80).map(|n| n * 300) {
            std::fs::write(b.scratch.path("target"), b"original").unwrap();
            std::fs::set_permissions(
                b.scratch.path("target"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            cut_finish(a, b, micros).await;
            let aside = aside_files(&b.scratch.0);
            let record = swap_files(a);
            if aside.len() == 1 && !b.scratch.path("target").exists() && record.len() == 1 {
                return Some((aside[0].clone(), record[0].clone()));
            }
            // Not the state wanted: settle it and try the next delay.
            let _ = copy(
                &*a.sftp,
                &*b.sftp,
                &job(a, b, "source", "target"),
                progress().0,
                never(),
            )
            .await;
            for entry in std::fs::read_dir(&b.scratch.0).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.contains(".tauminus-part-") || name.contains(".tauminus-old-") {
                    std::fs::remove_file(entry.path()).ok();
                }
            }
            for entry in std::fs::read_dir(a.scratch.path("state"))
                .unwrap()
                .flatten()
            {
                std::fs::remove_file(entry.path()).ok();
            }
        }
        None
    }

    /// Everything in `dir`, with contents, to see that nothing changed.
    fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut all: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                // The scratch folder also holds the sshd's own files.
                name == "target" || name.contains(".tauminus-") || name.starts_with(".tmp-")
            })
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap_or_default(),
                )
            })
            .collect();
        all.sort();
        all
    }

    #[tokio::test]
    async fn a_swap_record_that_cannot_be_trusted_stops_the_copy_before_the_target_is_touched() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        let Some((aside, record)) = cut_to_aside(&a, &b).await else {
            panic!("no delay cut the swap between its two renames");
        };
        let good = std::fs::read(&record).unwrap();
        let before = snapshot(&b.scratch.0);
        let broken: [(&str, Vec<u8>); 4] = [
            ("truncated", b"tauminus-swap 2\nmo".to_vec()),
            (
                "unknown version",
                b"tauminus-swap 9\nmoved\n00\n00\n00\n".to_vec(),
            ),
            ("extra fields", [good.clone(), b"00\n".to_vec()].concat()),
            ("empty", Vec::new()),
        ];
        let try_copy = || async {
            copy(
                &*a.sftp,
                &*b.sftp,
                &job(&a, &b, "source", "target"),
                progress().0,
                never(),
            )
            .await
        };
        for (what, bytes) in broken {
            std::fs::write(&record, &bytes).unwrap();
            std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();
            let result = try_copy().await;
            let Err(SftpError::Server(why)) = &result else {
                panic!("{what}: {result:?}");
            };
            assert!(why.contains("replacement"), "{what}: {why}");
            assert_eq!(
                snapshot(&b.scratch.0),
                before,
                "{what}: nothing at the target changed"
            );
            assert_eq!(
                std::fs::read(&record).unwrap(),
                bytes,
                "{what}: kept as it was"
            );
        }
        // Unreadable.
        std::fs::write(&record, &good).unwrap();
        std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = try_copy().await;
        std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(&result, Err(SftpError::Server(_))), "{result:?}");
        assert_eq!(
            snapshot(&b.scratch.0),
            before,
            "unreadable: nothing changed"
        );
        // A good record is settled: the original goes back, then the copy.
        assert_eq!(std::fs::read(&aside).unwrap(), b"original");
        try_copy().await.unwrap();
        let mode = std::fs::metadata(b.scratch.path("target"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o600);
        assert_eq!(aside_files(&b.scratch.0), Vec::<std::path::PathBuf>::new());
        assert_eq!(swap_files(&a), Vec::<std::path::PathBuf>::new());
    }

    #[tokio::test]
    async fn a_foreign_file_and_a_removed_part_never_get_the_original_deleted() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        // (1) the original is aside.
        let Some((aside, record)) = cut_to_aside(&a, &b).await else {
            panic!("no delay cut the swap between its two renames");
        };
        // (2) a foreign file appears at the target.
        std::fs::write(b.scratch.path("target"), b"foreign").unwrap();
        // (3) the publish failed and the abort removed the part file.
        for entry in std::fs::read_dir(&b.scratch.0).unwrap().flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .contains(".tauminus-part-")
            {
                std::fs::remove_file(entry.path()).unwrap();
            }
        }
        // (4) a retry and a discard: neither deletes the original.
        let copy_job = job(&a, &b, "source", "target");
        let retry = copy(&*a.sftp, &*b.sftp, &copy_job, progress().0, never()).await;
        let Err(SftpError::Server(why)) = &retry else {
            panic!("{retry:?}");
        };
        assert!(why.contains(".tauminus-old-"), "{why}");
        let discarded = b.sftp.discard(&TransferJob::Copy(copy_job)).await;
        assert!(discarded.is_err(), "{discarded:?}");
        assert_eq!(std::fs::read(&aside).unwrap(), b"original");
        assert_eq!(std::fs::read(b.scratch.path("target")).unwrap(), b"foreign");
        assert!(record.exists(), "the record stays");
    }

    #[tokio::test]
    async fn a_published_swap_whose_aside_deletion_was_cut_is_finished_once() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        let Some((aside, record)) = cut_to_aside(&a, &b).await else {
            panic!("no delay cut the swap between its two renames");
        };
        // The state a cut after the publish leaves: the copy at the target,
        // the record saying so, the old file still aside.
        std::fs::copy(a.scratch.path("source"), b.scratch.path("target")).unwrap();
        let text = std::fs::read_to_string(&record)
            .unwrap()
            .replacen("moved", "published", 1);
        std::fs::write(&record, text).unwrap();
        let recovery = tauminus_ssh::read_remote_swap_info(&record, &[])
            .unwrap()
            .unwrap();
        assert!(recovery.published);
        assert_eq!(std::fs::read(&recovery.original).unwrap(), b"original");
        assert_eq!(
            sha256(Path::new(&recovery.destination)).await,
            sha256(&a.scratch.path("source")).await
        );
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", "target"),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        assert!(!aside.exists(), "the old file went");
        assert_eq!(swap_files(&a), Vec::<std::path::PathBuf>::new());
        assert_eq!(
            sha256(&b.scratch.path("target")).await,
            sha256(&a.scratch.path("source")).await
        );
    }

    /// Whether a swap record in the state folder holds a proof: the part
    /// file is final and the next step is the rename that publishes it.
    fn swap_has_proof(state: &Path) -> bool {
        std::fs::read_dir(state)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "swap"))
            .any(|e| {
                std::fs::read_to_string(e.path())
                    .ok()
                    .and_then(|text| text.lines().nth(2).map(|l| l != "-"))
                    .unwrap_or(false)
            })
    }

    /// Replaces a 0600 `target` on `b` with a copy whose record of the
    /// publish cannot be saved: the state folder turns read-only once the
    /// proof is recorded, before the rename. Returns the error, the file
    /// kept aside and the swap record, with the folder writable again.
    async fn published_unrecorded(
        a: &Setup,
        b: &Setup,
    ) -> Option<(String, std::path::PathBuf, std::path::PathBuf)> {
        use std::os::unix::fs::PermissionsExt;
        let state = a.scratch.path("state");
        let copy_job = job(a, b, "source", "target");
        for _ in 0..30 {
            std::fs::write(b.scratch.path("target"), b"original").unwrap();
            std::fs::set_permissions(
                b.scratch.path("target"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            let side = state.clone();
            let watcher = tokio::spawn(async move {
                loop {
                    if swap_has_proof(&side) {
                        std::fs::set_permissions(&side, std::fs::Permissions::from_mode(0o500))
                            .unwrap();
                        return;
                    }
                    tokio::task::yield_now().await;
                }
            });
            let result = copy(&*a.sftp, &*b.sftp, &copy_job, progress().0, never()).await;
            watcher.abort();
            std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
            let Err(SftpError::Server(why)) = result else {
                // The folder turned read-only too late: try again.
                continue;
            };
            let aside = aside_files(&b.scratch.0);
            let record = swap_files(a);
            assert_eq!((aside.len(), record.len()), (1, 1), "{why}");
            return Some((why, aside[0].clone(), record[0].clone()));
        }
        None
    }

    #[tokio::test]
    async fn a_published_copy_whose_record_cannot_be_saved_says_so_and_settles_later() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        std::fs::set_permissions(
            a.scratch.path("source"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let Some((why, aside, record)) = published_unrecorded(&a, &b).await else {
            panic!("the folder never turned read-only in time");
        };
        assert!(why.contains("no new transfer is needed"), "{why}");
        assert!(why.contains(".tauminus-old-"), "names the original: {why}");
        assert!(why.contains(".swap"), "names the record: {why}");
        assert!(why.contains("copy or cancel this transfer again"), "{why}");
        // The data is in place, and the original is kept.
        assert_eq!(
            sha256(&b.scratch.path("target")).await,
            sha256(&a.scratch.path("source")).await
        );
        assert_eq!(std::fs::read(&aside).unwrap(), b"original");
        // With the folder writable again, a discard settles it: the file at
        // the target is the one the swap published, bytes and attributes.
        b.sftp
            .discard(&TransferJob::Copy(job(&a, &b, "source", "target")))
            .await
            .unwrap();
        assert!(!aside.exists(), "the old file went");
        assert!(!record.exists(), "the record was cleared");
        assert_eq!(
            sha256(&b.scratch.path("target")).await,
            sha256(&a.scratch.path("source")).await,
            "no new transfer was needed"
        );
    }

    /// Sets the time of `path`.
    fn set_time(path: &Path, modified: std::time::SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    /// A retry and a discard both keep the original and the record, and
    /// say why.
    async fn both_keep_the_original(a: &Setup, b: &Setup, aside: &Path, record: &Path, what: &str) {
        let copy_job = job(a, b, "source", "target");
        let target = std::fs::read(b.scratch.path("target")).unwrap();
        let retry = copy(&*a.sftp, &*b.sftp, &copy_job, progress().0, never()).await;
        assert!(
            matches!(&retry, Err(SftpError::Server(why)) if why.contains("cannot prove")),
            "{what}: retry {retry:?}"
        );
        assert_eq!(std::fs::read(aside).unwrap(), b"original", "{what}: retry");
        assert!(record.exists(), "{what}: retry keeps the record");
        let discarded = b.sftp.discard(&TransferJob::Copy(copy_job)).await;
        assert!(
            matches!(&discarded, Err(SftpError::Server(why)) if why.contains("cannot prove")),
            "{what}: discard {discarded:?}"
        );
        assert_eq!(
            std::fs::read(aside).unwrap(),
            b"original",
            "{what}: discard"
        );
        assert!(record.exists(), "{what}: discard keeps the record");
        assert_eq!(
            std::fs::read(b.scratch.path("target")).unwrap(),
            target,
            "{what}: the target is untouched"
        );
    }

    #[tokio::test]
    async fn the_published_bytes_with_a_wider_mode_never_get_the_original_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        let Some((_, aside, record)) = published_unrecorded(&a, &b).await else {
            panic!("the folder never turned read-only in time");
        };
        // The bytes of the copy, every other attribute too, but 0640 where
        // the copy was 0600.
        let target = b.scratch.path("target");
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o600, "the copy kept the original's mode");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        both_keep_the_original(&a, &b, &aside, &record, "0640").await;
    }

    #[tokio::test]
    async fn the_published_bytes_with_another_time_never_get_the_original_deleted() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        let Some((_, aside, record)) = published_unrecorded(&a, &b).await else {
            panic!("the folder never turned read-only in time");
        };
        let target = b.scratch.path("target");
        let time = std::fs::metadata(&target).unwrap().modified().unwrap();
        set_time(&target, time + Duration::from_secs(60));
        both_keep_the_original(&a, &b, &aside, &record, "mtime + 60 s").await;
    }

    #[tokio::test]
    async fn other_bytes_with_every_attribute_of_the_copy_never_get_the_original_deleted() {
        use std::io::{Seek, SeekFrom, Write};
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        let Some((_, aside, record)) = published_unrecorded(&a, &b).await else {
            panic!("the folder never turned read-only in time");
        };
        // One byte flipped in place: same size, mode, owner; the time put back.
        let target = b.scratch.path("target");
        let time = std::fs::metadata(&target).unwrap().modified().unwrap();
        let byte = std::fs::read(&target).unwrap()[MIB / 2];
        let mut file = std::fs::File::options().write(true).open(&target).unwrap();
        file.seek(SeekFrom::Start((MIB / 2) as u64)).unwrap();
        file.write_all(&[byte ^ 0xff]).unwrap();
        drop(file);
        set_time(&target, time);
        assert_eq!(
            std::fs::metadata(&target).unwrap().modified().unwrap(),
            time
        );
        both_keep_the_original(&a, &b, &aside, &record, "one byte flipped").await;
    }

    /// What a hook does to the target while the recovery reads it back.
    #[derive(Clone, Copy, Debug)]
    enum DuringRead {
        /// The target turns 0640.
        Chmod,
        /// The path gets another file with the same bytes and time, 0640;
        /// the file read is renamed away untouched.
        PathReplaced,
        /// The file read turns 0640 and is renamed away; the path gets
        /// one with its bytes, time and old mode.
        ReadFileChanged,
    }

    fn put(path: &Path, bytes: &[u8], mode: u32, time: std::time::SystemTime) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        set_time(path, time);
    }

    /// A change to the target while the recovery reads it, made by the
    /// hook between the read and the checks after it, keeps the original
    /// for a retry and for a discard alike.
    async fn a_change_during_the_read_keeps_the_original(change: DuringRead) {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        let Some((_, aside, record)) = published_unrecorded(&a, &b).await else {
            panic!("the folder never turned read-only in time");
        };
        let target = b.scratch.path("target");
        let away = b.scratch.path("target.away");
        let bytes = std::fs::read(&target).unwrap();
        let time = std::fs::metadata(&target).unwrap().modified().unwrap();
        let (armed, ran) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicUsize::new(0)),
        );
        let _hook = {
            let (armed, ran) = (Arc::clone(&armed), Arc::clone(&ran));
            let (target, away, bytes) = (target.clone(), away.clone(), bytes.clone());
            tauminus_ssh::testing::after_verify_read(&b.remote("target"), move || {
                if !armed.swap(false, Ordering::SeqCst) {
                    return;
                }
                ran.fetch_add(1, Ordering::SeqCst);
                let narrow = std::fs::Permissions::from_mode(0o640);
                match change {
                    DuringRead::Chmod => std::fs::set_permissions(&target, narrow).unwrap(),
                    DuringRead::PathReplaced => {
                        std::fs::rename(&target, &away).unwrap();
                        put(&target, &bytes, 0o640, time);
                    }
                    DuringRead::ReadFileChanged => {
                        std::fs::set_permissions(&target, narrow).unwrap();
                        std::fs::rename(&target, &away).unwrap();
                        put(&target, &bytes, 0o600, time);
                    }
                }
            })
        };
        let copy_job = job(&a, &b, "source", "target");
        for step in ["retry", "discard"] {
            // The published file as it was, for each step.
            std::fs::remove_file(&away).ok();
            std::fs::remove_file(&target).unwrap();
            put(&target, &bytes, 0o600, time);
            armed.store(true, Ordering::SeqCst);
            let result = if step == "retry" {
                copy(&*a.sftp, &*b.sftp, &copy_job, progress().0, never())
                    .await
                    .map(drop)
            } else {
                b.sftp.discard(&TransferJob::Copy(copy_job.clone())).await
            };
            let what = format!("{change:?} {step}");
            assert_eq!(
                ran.load(Ordering::SeqCst),
                usize::from(step == "discard") + 1,
                "{what}: read"
            );
            assert!(
                matches!(&result, Err(SftpError::Server(why)) if why.contains("cannot prove")),
                "{what}: {result:?}"
            );
            assert_eq!(
                std::fs::read(&aside).unwrap(),
                b"original",
                "{what}: original"
            );
            assert!(record.exists(), "{what}: the record stays");
            assert_eq!(
                std::fs::read(&target).unwrap(),
                bytes,
                "{what}: target untouched"
            );
        }
    }

    #[tokio::test]
    async fn a_mode_change_while_the_copy_is_read_back_keeps_the_original() {
        a_change_during_the_read_keeps_the_original(DuringRead::Chmod).await;
    }

    #[tokio::test]
    async fn a_path_replaced_while_the_copy_is_read_back_keeps_the_original() {
        a_change_during_the_read_keeps_the_original(DuringRead::PathReplaced).await;
    }

    #[tokio::test]
    async fn a_read_file_changed_and_moved_away_keeps_the_original() {
        a_change_during_the_read_keeps_the_original(DuringRead::ReadFileChanged).await;
    }

    #[tokio::test]
    async fn a_long_file_name_still_probes_and_swaps() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), MIB).await;
        let name = "n".repeat(224);
        std::fs::write(b.scratch.path(&name), b"old").unwrap();
        copy(
            &*a.sftp,
            &*b.sftp,
            &job(&a, &b, "source", &name),
            progress().0,
            never(),
        )
        .await
        .unwrap();
        assert_eq!(
            sha256(&b.scratch.path(&name)).await,
            sha256(&a.scratch.path("source")).await
        );
        assert_eq!(aside_files(&b.scratch.0), Vec::<std::path::PathBuf>::new());
        assert_eq!(swap_leftovers(&b.scratch.0), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_discard_removes_the_part_file_on_the_destination() {
        let (Some(a), Some(b)) = (setup().await, setup().await) else {
            return;
        };
        write_pattern(&a.scratch.path("source"), 32 * MIB).await;
        let copy_job = job(&a, &b, "source", "target");
        interrupted(8 * MIB as u64, |tx, cancel| {
            copy(&*a.sftp, &*b.sftp, &copy_job, tx, cancel)
        })
        .await;
        let planned = TransferJob::Copy(copy_job);
        b.sftp.discard(&planned).await.unwrap();
        let parts = std::fs::read_dir(&b.scratch.0)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tauminus-part-"))
            .count();
        assert_eq!(parts, 0);
        assert_eq!(
            b.sftp.resume_plan(&planned).await.unwrap(),
            tauminus_domain::Start::Fresh
        );
    }
}
