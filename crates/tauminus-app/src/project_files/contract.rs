// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared contract test suite for [`ProjectFs`] adapters.
//!
//! Both `LocalProjectFs` (`tauminus-pty`) and `SftpProjectFs` (`tauminus-ssh`)
//! run every assertion here against a real backing store (ADR 0041, ADR 0010,
//! issue #174).

use std::sync::Arc;

use tauminus_domain::project_files::{FileEncoding, LineEnding};
use tauminus_domain::{HostPath, HostRef};

use crate::ports::{DecodedFileText, EntryKind, FileCodec, FsError, HostFs, ProjectFs};
use crate::project_files::{
    CreateKind, MetadataReason, ProjectFiles, ProjectFilesError, ProjectScope, ReadOutcome,
    WriteOptions,
};

/// Minimal UTF-8 codec used by the shared adapter contract suite so
/// `tauminus-app` stays free of `encoding_rs`.
struct Utf8ContractCodec;

impl FileCodec for Utf8ContractCodec {
    fn decode(
        &self,
        bytes: &[u8],
        _forced: Option<FileEncoding>,
    ) -> Result<DecodedFileText, String> {
        let (body, bom) = match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            Some(rest) => (rest, true),
            None => (bytes, false),
        };
        let text = std::str::from_utf8(body).map_err(|e| e.to_string())?;
        Ok(DecodedFileText {
            text: text.to_owned(),
            encoding: FileEncoding::Utf8,
            bom,
        })
    }

    fn encode(&self, text: &str, _encoding: FileEncoding, bom: bool) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        if bom {
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        }
        out.extend_from_slice(text.as_bytes());
        Ok(out)
    }
}

struct SingleHostFs(Arc<dyn ProjectFs>);

impl HostFs for SingleHostFs {
    fn open<'a>(
        &'a self,
        _host: &'a HostRef,
    ) -> crate::ports::BoxFuture<'a, Result<Arc<dyn ProjectFs>, FsError>> {
        let fs = Arc::clone(&self.0);
        Box::pin(async move { Ok(fs) })
    }
}

/// Constructs the project file use case for a single test adapter.
#[must_use]
pub fn project_files_for_test(
    fs: Arc<dyn ProjectFs>,
    create_stage: super::CreateDownloadStage,
) -> ProjectFiles {
    ProjectFiles::new(
        Arc::new(SingleHostFs(fs)),
        Arc::new(Utf8ContractCodec),
        create_stage,
    )
}

/// Runs the shared [`ProjectFs`] + [`ProjectFiles`] contract suite against
/// `fs` rooted at an empty writable directory `root`.
///
/// If `escaping_link_name` is provided (a symlink inside `root` pointing to a
/// file outside `root`), the suite also verifies symlink-escape refusal.
///
/// # Panics
/// Panics if any contract assertion fails against the adapter.
pub async fn run_project_fs_contract(
    fs: Arc<dyn ProjectFs>,
    root: HostPath,
    escaping_link_name: Option<&str>,
    create_stage: super::CreateDownloadStage,
) {
    let scope = ProjectScope {
        host: HostRef::Local,
        root,
    };
    let use_case = project_files_for_test(fs, create_stage);
    contract_create_write_read(&use_case, &scope).await;
    contract_copy_and_rename(&use_case, &scope).await;
    contract_pdf_preview(&use_case, &scope).await;
    contract_security(&use_case, &scope, escaping_link_name).await;
}

async fn contract_create_write_read(use_case: &ProjectFiles, scope: &ProjectScope) {
    let dir = use_case
        .create(scope, "alpha-dir", CreateKind::Dir)
        .await
        .expect("create dir");
    assert_eq!(dir.kind, EntryKind::Dir);

    let created = use_case
        .create(scope, "zebra.txt", CreateKind::File)
        .await
        .expect("create file");
    assert_eq!(created.kind, EntryKind::File);

    assert!(matches!(
        use_case.create(scope, "zebra.txt", CreateKind::File).await,
        Err(ProjectFilesError::Fs(FsError::AlreadyExists(_)))
    ));

    let wrote = use_case
        .write(
            scope,
            "zebra.txt",
            "line1\nline2",
            WriteOptions {
                encoding: FileEncoding::Utf8,
                bom: false,
                line_ending: LineEnding::Crlf,
                replace: true,
            },
        )
        .await
        .expect("write existing file");
    assert_eq!(wrote.bytes_written, b"line1\r\nline2".len() as u64);

    let listing = use_case.list(scope, "").await.expect("list root");
    assert!(
        !listing
            .entries
            .iter()
            .any(|e| e.raw_name.contains(".tauminus-save-")),
        "staged file leaked after write: {:?}",
        listing.entries
    );
    let dir_idx = listing
        .entries
        .iter()
        .position(|e| e.raw_name == "alpha-dir")
        .expect("dir present");
    let file_idx = listing
        .entries
        .iter()
        .position(|e| e.raw_name == "zebra.txt")
        .expect("file present");
    assert!(dir_idx < file_idx, "folders must sort before files");

    match use_case.read(scope, "zebra.txt", None).await.expect("read") {
        ReadOutcome::Text {
            bytes,
            encoding,
            line_ending,
            mixed_line_endings,
            ..
        } => {
            assert_eq!(bytes, b"line1\nline2");
            assert_eq!(encoding, FileEncoding::Utf8);
            assert_eq!(line_ending, LineEnding::Crlf);
            assert!(!mixed_line_endings);
        }
        other => panic!("expected Text, got {other:?}"),
    }

    let range = use_case
        .read_range(scope, "zebra.txt", 2, 5)
        .await
        .expect("read range");
    assert_eq!(range.bytes, b"ne1\r\n");
    assert!(!range.eof);
}

async fn contract_pdf_preview(files: &ProjectFiles, scope: &ProjectScope) {
    let header = "%PDF-1.7\nfixture";
    files
        .write(scope, "document.bin", header, WriteOptions::default())
        .await
        .expect("write fixture");
    assert!(matches!(
        files.read(scope, "document.bin", None).await.expect("read PDF"),
        ReadOutcome::Pdf { bytes, .. } if bytes == header.as_bytes()
    ));
    assert!(matches!(
        files.read_range(scope, "document.bin", 0, 4).await,
        Err(ProjectFilesError::BinaryFile)
    ));
}

async fn contract_copy_and_rename(use_case: &ProjectFiles, scope: &ProjectScope) {
    use_case
        .write(
            scope,
            "fresh.txt",
            "hello",
            WriteOptions {
                replace: false,
                ..WriteOptions::default()
            },
        )
        .await
        .expect("save as new");
    assert!(matches!(
        use_case
            .write(
                scope,
                "fresh.txt",
                "overwrite",
                WriteOptions {
                    replace: false,
                    ..WriteOptions::default()
                },
            )
            .await,
        Err(ProjectFilesError::Fs(FsError::AlreadyExists(_)))
    ));

    use_case
        .copy(scope, "fresh.txt", "alpha-dir/copied.txt", false)
        .await
        .expect("copy");
    match use_case
        .read(scope, "alpha-dir/copied.txt", None)
        .await
        .expect("read copy")
    {
        ReadOutcome::Text { bytes, .. } => assert_eq!(bytes, b"hello"),
        other => panic!("expected copied text, got {other:?}"),
    }

    assert!(matches!(
        use_case
            .rename(scope, "fresh.txt", "zebra.txt", false)
            .await,
        Err(ProjectFilesError::Fs(FsError::AlreadyExists(_)))
    ));
    use_case
        .rename(scope, "fresh.txt", "renamed.txt", false)
        .await
        .expect("rename to new name");
    assert!(matches!(
        use_case.stat(scope, "fresh.txt").await,
        Err(ProjectFilesError::Fs(FsError::NotFound(_)))
    ));
}

async fn contract_security(
    use_case: &ProjectFiles,
    scope: &ProjectScope,
    escaping_link_name: Option<&str>,
) {
    use_case
        .write(
            scope,
            "secret.txt",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n",
            WriteOptions::default(),
        )
        .await
        .expect("write key-like file");
    assert!(matches!(
        use_case
            .read(scope, "secret.txt", None)
            .await
            .expect("read key"),
        ReadOutcome::MetadataOnly {
            reason: MetadataReason::PrivateKey,
            ..
        }
    ));

    assert!(matches!(
        use_case.list(scope, "..").await,
        Err(ProjectFilesError::EscapesRoot)
    ));
    assert!(matches!(
        use_case.read(scope, "../outside.txt", None).await,
        Err(ProjectFilesError::EscapesRoot)
    ));
    assert!(matches!(
        use_case
            .write(scope, "../escape.txt", "nope", WriteOptions::default())
            .await,
        Err(ProjectFilesError::EscapesRoot)
    ));

    if let Some(link) = escaping_link_name {
        assert!(matches!(
            use_case.read(scope, link, None).await,
            Err(ProjectFilesError::EscapesRoot)
        ));
        assert!(matches!(
            use_case.stat(scope, link).await,
            Err(ProjectFilesError::EscapesRoot)
        ));
        assert!(matches!(
            use_case
                .write(scope, link, "nope", WriteOptions::default())
                .await,
            Err(ProjectFilesError::EscapesRoot)
        ));
    }
}
