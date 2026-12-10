// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::diff_notes::DiffNoteVersionSpec;
use std::os::unix::fs::PermissionsExt as _;

const SID: &str = "06fd6789-93d9-4db9-8cf8-7b05537aa10f";
const CHILD: &str = "TAUMINUS_NOTE_RESTART_PARENT";
const TEST: &str =
    "agents::chat::tests::restart::orphaned_sdk_writer_is_reconciled_before_any_absent_row_retry";
const TEXT: &str = "one note revision retained across application restart";

const SDK: &str = r#"#!/usr/bin/python3
import json, os, pathlib, sys, time
folder=pathlib.Path.cwd()
transcript=folder.parent/"transcript-path"
def emit(row): print(json.dumps(row),flush=True)
init=json.loads(sys.stdin.readline())
emit(dict(type="control_response",response=dict(subtype="success",request_id=init["request_id"])))
for line in sys.stdin:
    message=json.loads(line)
    text=message["message"]["content"]
    if text=="ordinary input":
        emit(dict(message,isReplay=True))
        emit(dict(type="result",session_id=message["session_id"],subtype="success",is_error=False))
        continue
    with (folder/"wire").open("a") as out:print(message["uuid"],file=out)
    first=not (folder/"first-read").exists()
    if first:
        (folder/"first-read").write_text(str(os.getpid()))
        deadline=time.monotonic()+30
        while not (folder/"release-first").exists():
            if time.monotonic()>deadline:sys.exit(13)
            time.sleep(.015)
    if text=="acknowledged without a saved row":
        emit(dict(message,isReplay=True))
        emit(dict(type="result",session_id=message["session_id"],subtype="success",is_error=False))
        continue
    with pathlib.Path(transcript.read_text()).open("a") as out:
        print(json.dumps(dict(type="user",cwd=str(folder),sessionId=message["session_id"],
            uuid=message["uuid"],message=message["message"])),file=out)
    if first:
        (folder/"first-persisted").touch()
        # The parent that owned our pipes is gone. Stay alive long enough to
        # prove that the replacement accepts a positive receipt from a live writer.
        deadline=time.monotonic()+15
        while not (folder/"finish-first").exists() and time.monotonic()<deadline:time.sleep(.015)
        sys.exit(0)
    emit(dict(message,isReplay=True))
    emit(dict(type="result",session_id=message["session_id"],subtype="success",is_error=False))
"#;

fn context(root: &Path) -> Arc<Prepared> {
    use tauminus_domain::agent_launch::AgentCli;
    let folder = root.join("project");
    let request = StartRequest {
        host: HostRef::Local,
        cli: AgentCli::ClaudeCode,
        mode: AgentMode::Supervised,
        args: vec![],
        project: Some(ProjectId::parse("restart-project").unwrap()),
        folder: Some(folder.to_str().unwrap().into()),
        executable: None,
    };
    let raw = LocalShell {
        program: Some(root.join("sdk").to_str().unwrap().into()),
        args: vec![
            "--permission-mode".into(),
            "default".into(),
            "--session-id".into(),
            SID.into(),
        ],
        cwd: Some(folder),
        env: vec![
            (
                "CLAUDE_CONFIG_DIR".into(),
                root.join("config").to_str().unwrap().into(),
            ),
            ("CLAUDE_CODE_SKIP_PROMPT_HISTORY".into(), "0".into()),
        ],
    };
    Prepared::capture(&request, &raw, Some(&AgentRef::parse(SID).unwrap())).unwrap()
}

fn batch(root: &Path, context: &Prepared, id: &str, text: &str) -> delivery::Request {
    versioned_batch(root, context, id, 1, text)
}

fn versioned_batch(
    root: &Path,
    context: &Prepared,
    id: &str,
    revision: u32,
    text: &str,
) -> delivery::Request {
    let mut versions = vec![DiffNoteVersionSpec {
        id: id.into(),
        revision,
    }];
    let uuid = peer::batch_id(&context.project, SID, &mut versions).unwrap();
    delivery::Request {
        directory: root.join("app-data/chat-note-deliveries"),
        batch: delivery::Batch::new(uuid, versions, text),
        saved: HashMap::from([(id.to_owned(), revision)]),
    }
}

async fn wait_file(path: &Path) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing fixture receipt {}", path.display()));
}

#[test]
fn orphaned_sdk_writer_is_reconciled_before_any_absent_row_retry() {
    if let Some(dir) = std::env::var_os(CHILD) {
        let root = Path::new(&dir);
        tauri::async_runtime::block_on(async {
            let context = context(root);
            let (_lifetime, live) = watch::channel(());
            let peer =
                Peer::start(Arc::clone(&context), SID, "original".into(), live, |_| true).unwrap();
            let _receipt = peer
                .send(TEXT.into(), Some(batch(root, &context, "note", TEXT)))
                .unwrap();
            wait_file(&root.join("project/first-read")).await;
            // End the actual parent process without running drop or stopping its SDK.
            std::process::exit(0);
        });
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let transcript = seed_restart_fixture(root);
    let orphan = start_orphaned_writer(root);
    let folder = root.join("project");
    tauri::async_runtime::block_on(async {
        let context = context(root);
        let (_lifetime, live) = watch::channel(());
        let peer = Peer::start(
            Arc::clone(&context),
            SID,
            "replacement".into(),
            live,
            |_| true,
        )
        .unwrap();
        let retry = || {
            peer.send(TEXT.into(), Some(batch(root, &context, "note", TEXT)))
                .unwrap()
        };
        let check_raw =
            || delivery::raw_receipt(&context, SID, &batch(root, &context, "note", TEXT));
        assert!(check_raw().unwrap_err().contains("previous SDK writer"));
        let error = retry().await.unwrap().unwrap_err();
        assert!(error.contains("previous SDK writer"), "{error}");
        assert_eq!(
            fs::read_to_string(folder.join("wire"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        assert!(
            peer.send("ordinary input".into(), None)
                .unwrap()
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        fs::write(folder.join("release-first"), []).unwrap();
        wait_file(&folder.join("first-persisted")).await;
        assert!(stop::process(orphan).is_some());
        assert_eq!(check_raw().unwrap().unwrap()[0].id, "note");
        let recorded = retry().await.unwrap().unwrap().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!((&*recorded[0].id, recorded[0].revision), ("note", 1));
        let id = fs::read_to_string(folder.join("wire")).unwrap();
        assert_eq!(id.lines().count(), 1);
        let rows = fs::read_to_string(&transcript).unwrap();
        assert_eq!(
            rows.lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|r| r["uuid"] == id.trim()
                    && r["sessionId"] == SID
                    && r["message"]["content"] == TEXT)
                .count(),
            1
        );
        fs::write(folder.join("finish-first"), []).unwrap();

        let missing = "acknowledged without a saved row";
        let send_missing = || {
            peer.send(
                missing.into(),
                Some(batch(root, &context, "next-note", missing)),
            )
            .unwrap()
        };
        assert!(send_missing().await.unwrap().unwrap().is_none());
        assert!(send_missing().await.unwrap().is_err());
        assert_eq!(
            fs::read_to_string(folder.join("wire"))
                .unwrap()
                .lines()
                .count(),
            2
        );
        peer.stop().await.unwrap();
    });
}

fn seed_restart_fixture(root: &Path) -> PathBuf {
    let folder = root.join("project");
    fs::create_dir(&folder).unwrap();
    fs::write(root.join("sdk"), SDK).unwrap();
    fs::set_permissions(root.join("sdk"), fs::Permissions::from_mode(0o700)).unwrap();
    let key: String = folder
        .to_str()
        .unwrap()
        .encode_utf16()
        .map(|c| match u8::try_from(c) {
            Ok(b) if b.is_ascii_alphanumeric() => char::from(b),
            _ => '-',
        })
        .collect();
    let project = root.join("config/projects").join(key);
    fs::create_dir_all(&project).unwrap();
    let transcript = project.join(format!("{SID}.jsonl"));
    let earlier = json!({"type":"user","sessionId":SID,"cwd":folder,"uuid":"previous","message":{"role":"user","content":"earlier"}});
    fs::write(&transcript, format!("{earlier}\n")).unwrap();
    fs::write(root.join("transcript-path"), transcript.to_str().unwrap()).unwrap();
    transcript
}

fn start_orphaned_writer(root: &Path) -> u32 {
    let mut parent = Command::new(std::env::current_exe().unwrap())
        .env(CHILD, root)
        .args(["--exact", TEST, "--nocapture"])
        .spawn()
        .unwrap();
    let original_parent = parent.id();
    assert!(parent.wait().unwrap().success());
    let orphan: u32 = fs::read_to_string(root.join("project/first-read"))
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(stop::process(orphan).unwrap().0, original_parent);
    orphan
}

#[test]
fn a_restart_between_first_witness_and_publication_delivers_once() {
    const TEST: &str = "agents::chat::tests::restart::a_restart_between_first_witness_and_publication_delivers_once";
    const CRASH: &str = "TAUMINUS_TEST_EXIT_AFTER_FIRST_WITNESS";
    if let Some(dir) = std::env::var_os(CRASH) {
        let root = Path::new(&dir);
        tauri::async_runtime::block_on(async {
            let context = context(root);
            let (_owner, live) = watch::channel(());
            let peer = Peer::start(
                Arc::clone(&context),
                SID,
                "before crash".into(),
                live,
                |_| true,
            )
            .unwrap();
            let _ = peer
                .send(TEXT.into(), Some(batch(root, &context, "note", TEXT)))
                .unwrap()
                .await;
            panic!("expected to exit after syncing the first witness");
        });
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let transcript = seed_restart_fixture(root);
    let status = Command::new(std::env::current_exe().unwrap())
        .env(CRASH, root)
        .args(["--exact", TEST])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(76));
    let folder = root.join("project");
    assert!(!folder.join("wire").exists());
    // The replacement peer should write, persist, and replay immediately.
    fs::write(folder.join("first-read"), []).unwrap();
    tauri::async_runtime::block_on(async {
        let context = context(root);
        let (_owner, live) = watch::channel(());
        let peer = Peer::start(
            Arc::clone(&context),
            SID,
            "replacement".into(),
            live,
            |_| true,
        )
        .unwrap();
        let send = || {
            peer.send(TEXT.into(), Some(batch(root, &context, "note", TEXT)))
                .unwrap()
        };
        assert!(send().await.unwrap().unwrap().is_none());
        assert_eq!(send().await.unwrap().unwrap().unwrap().len(), 1);
        let wire = fs::read_to_string(folder.join("wire")).unwrap();
        assert_eq!(wire.lines().count(), 1);
        assert_eq!(
            fs::read_to_string(&transcript)
                .unwrap()
                .lines()
                .filter(|r| r.contains(wire.trim()))
                .count(),
            1
        );
        let next = || versioned_batch(root, &context, "note", 2, TEXT);
        assert!(
            delivery::raw_receipt(&context, SID, &next())
                .unwrap()
                .is_none()
        );
        assert!(
            peer.send(TEXT.into(), Some(next()))
                .unwrap()
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        let historical = peer
            .send(TEXT.into(), Some(next()))
            .unwrap()
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(historical.len(), 1);
        assert_eq!(historical[0].revision, 2);
        let wire = fs::read_to_string(folder.join("wire")).unwrap();
        let ids: Vec<_> = wire.lines().collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        let history = fs::read_to_string(&transcript).unwrap();
        for id in ids {
            assert_eq!(
                history
                    .lines()
                    .filter(|r| r.contains(id) && r.contains(TEXT))
                    .count(),
                1
            );
        }
        peer.stop().await.unwrap();
    });
}
