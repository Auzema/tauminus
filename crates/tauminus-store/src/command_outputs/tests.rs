// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use curve25519_dalek::montgomery::MontgomeryPoint;
use tauminus_domain::TerminalSize;
use tauminus_domain::command_output::{OutputRecord, RecordDecoder, encode_record};

use super::*;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("tauminus-outputs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn keys(seed: u8) -> ([u8; 32], [u8; 32]) {
    let secret = [seed; 32];
    (secret, MontgomeryPoint::mul_base_clamped(secret).to_bytes())
}

fn records(output: &[u8]) -> Vec<OutputRecord> {
    vec![
        OutputRecord::Begin {
            at_ms: 5,
            size: TerminalSize::new(80, 24).unwrap(),
        },
        OutputRecord::Bytes(output.to_vec()),
        OutputRecord::End {
            at_ms: 9,
            exit: Some(0),
            cut: false,
        },
    ]
}

fn write(store: &FileOutputStore, id: &OutputId, public: &[u8; 32], records: &[OutputRecord]) {
    let mut sink = store.create(id, public).unwrap();
    for record in records {
        let mut bytes = Vec::new();
        encode_record(record, &mut bytes);
        sink.write(&bytes).unwrap();
    }
    sink.finish().unwrap();
}

/// The records read back, and whether the file was whole.
fn read_back(
    store: &FileOutputStore,
    id: &OutputId,
    secret: &[u8; 32],
) -> Result<(Vec<OutputRecord>, bool), String> {
    let mut decoder = RecordDecoder::new();
    let mut out = Vec::new();
    let mut failed = None;
    let complete = store
        .read(id, secret, &mut |plain| {
            if let Err(e) = decoder.push(plain, &mut out) {
                failed = Some(e);
                return false;
            }
            true
        })?
        .ok_or("no file")?;
    if let Some(e) = failed {
        return Err(e.to_string());
    }
    // Long output is split into records; join runs of it.
    let mut joined: Vec<OutputRecord> = Vec::new();
    for record in out {
        if let (Some(OutputRecord::Bytes(last)), OutputRecord::Bytes(more)) =
            (joined.last_mut(), &record)
        {
            last.extend_from_slice(more);
        } else {
            joined.push(record);
        }
    }
    Ok((joined, complete && decoder.ended()))
}

#[test]
fn an_output_reads_back_with_the_right_key_only() {
    let dir = Dir::new("round-trip");
    let store = FileOutputStore::new(dir.0.clone());
    let (secret, public) = keys(7);
    let id = store.new_id();
    // Larger than a frame, so it is sealed in several.
    let output: Vec<u8> = (0..200_000u32)
        .map(|n| b"abc\r\n"[n as usize % 5])
        .collect();
    write(&store, &id, &public, &records(&output));

    assert_eq!(
        read_back(&store, &id, &secret),
        Ok((records(&output), true))
    );
    let (other, _) = keys(8);
    assert!(read_back(&store, &id, &other).is_err());
    // The file holds none of the output in the clear.
    let raw = std::fs::read(store.path(&id)).unwrap();
    assert!(!raw.windows(5).any(|w| w == b"abc\r\n"));
}

#[test]
fn a_changed_file_does_not_read() {
    let dir = Dir::new("tamper");
    let store = FileOutputStore::new(dir.0.clone());
    let (secret, public) = keys(7);
    let id = store.new_id();
    write(&store, &id, &public, &records(b"secret output"));
    let path = store.path(&id);
    let mut raw = std::fs::read(&path).unwrap();
    let last = raw.len() - 1;
    raw[last] ^= 1;
    std::fs::write(&path, &raw).unwrap();
    assert!(read_back(&store, &id, &secret).is_err());

    // Another output's file under this one's name does not open either:
    // each frame names the file it was sealed for.
    let other = store.new_id();
    write(&store, &other, &public, &records(b"other"));
    std::fs::copy(store.path(&other), &path).unwrap();
    assert!(read_back(&store, &id, &secret).is_err());
}

#[test]
fn an_output_never_finished_reads_as_cut_short() {
    let dir = Dir::new("cut");
    let store = FileOutputStore::new(dir.0.clone());
    let (secret, public) = keys(7);
    let id = store.new_id();
    let mut sink = store.create(&id, &public).unwrap();
    let mut bytes = Vec::new();
    for record in &records(b"partial")[..2] {
        encode_record(record, &mut bytes);
    }
    sink.write(&bytes).unwrap();
    sink.flush().unwrap();
    drop(sink);
    assert_eq!(
        read_back(&store, &id, &secret),
        Ok((records(b"partial")[..2].to_vec(), false))
    );
    // An id is used once.
    assert!(store.create(&id, &public).is_err());
}

#[test]
fn outputs_are_listed_and_deleted_by_id() {
    let dir = Dir::new("list");
    let store = FileOutputStore::new(dir.0.clone());
    assert_eq!(store.list(), Ok(Vec::new()));
    let (_, public) = keys(7);
    let ids: Vec<OutputId> = (0..3).map(|_| store.new_id()).collect();
    for id in &ids {
        write(&store, id, &public, &records(b"x"));
    }
    // Files the store did not make are not outputs.
    std::fs::write(dir.0.join("notes.txt"), b"x").unwrap();
    std::fs::write(dir.0.join("NOTHEX.out.sealed"), b"x").unwrap();
    std::fs::create_dir(
        dir.0
            .join(format!("{}{SUFFIX}", OutputId::from_random([1; 16]))),
    )
    .unwrap();
    let mut listed: Vec<OutputId> = store.list().unwrap().into_iter().map(|f| f.id).collect();
    listed.sort();
    let mut expected = ids.clone();
    expected.sort();
    assert_eq!(listed, expected);
    assert!(
        store
            .list()
            .unwrap()
            .iter()
            .all(|f| f.bytes > 0 && f.modified_ms > 0)
    );
    // Asked by id, a folder of that name is not an output either.
    let folder = OutputId::from_random([1; 16]);
    let asked = [ids[0].clone(), folder, OutputId::from_random([3; 16])];
    assert_eq!(store.present(&asked), Ok(vec![ids[0].clone()]));

    assert_eq!(store.delete(&ids[..2]), Ok(2));
    assert_eq!(store.delete(&ids[..2]), Ok(0));
    assert_eq!(
        store
            .list()
            .unwrap()
            .into_iter()
            .map(|f| f.id)
            .collect::<Vec<_>>(),
        [ids[2].clone()]
    );
    assert_eq!(store.read(&ids[0], &keys(7).0, &mut |_| true), Ok(None));
    assert!(dir.0.join("notes.txt").exists());
}

#[test]
fn ids_name_files_in_the_folder_only() {
    let store = FileOutputStore::new(PathBuf::from("outputs"));
    let id = store.new_id();
    assert_eq!(id.as_str().len(), 32);
    assert_ne!(store.new_id(), id);
    assert_eq!(
        store.path(&id),
        PathBuf::from("outputs").join(format!("{id}.out.sealed"))
    );
}

#[cfg(unix)]
#[test]
fn the_folder_and_files_are_this_users_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("modes");
    std::fs::create_dir_all(&dir.0).unwrap();
    std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o755)).unwrap();
    let store = FileOutputStore::new(dir.0.clone());
    let (_, public) = keys(7);
    write(&store, &store.new_id(), &public, &records(b"x"));
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir.0), 0o700);
    for entry in std::fs::read_dir(&dir.0).unwrap().flatten() {
        assert_eq!(mode(&entry.path()), 0o600, "{:?}", entry.path());
    }
}

#[cfg(unix)]
#[test]
fn a_link_is_not_listed() {
    let dir = Dir::new("links");
    let store = FileOutputStore::new(dir.0.clone());
    let (_, public) = keys(7);
    let id = store.new_id();
    write(&store, &id, &public, &records(b"x"));
    let link = OutputId::from_random([2; 16]);
    std::os::unix::fs::symlink(store.path(&id), store.path(&link)).unwrap();
    assert_eq!(store.present(&[link]), Ok(Vec::new()));
    assert_eq!(
        store
            .list()
            .unwrap()
            .into_iter()
            .map(|f| f.id)
            .collect::<Vec<_>>(),
        [id]
    );
}
