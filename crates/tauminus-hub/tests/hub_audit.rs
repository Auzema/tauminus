// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Output, Stdio};

use tauminus_team::{DeviceKeys, Entry, Invite, Keyring, Log, Role, UserId, VaultId};

fn frame(entry: &Entry) -> Vec<u8> {
    let bytes = entry.to_bytes();
    let mut out = u32::try_from(bytes.len()).unwrap().to_be_bytes().to_vec();
    out.extend(bytes);
    out
}

fn hex(value: &[u8]) -> String {
    let mut result = String::with_capacity(2 * value.len());
    for byte in value {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

fn run(invite: &Invite, filter: &[&str], input: &[u8]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tauminus-hub"));
    let mut child = command
        .args([
            "audit-membership",
            &hex(&invite.first),
            &invite.seq.to_string(),
            &hex(&invite.head),
        ])
        .args(filter)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn operator_reads_only_verified_membership_events() {
    let admin = DeviceKeys::generate(UserId::new("fixture-administrator").unwrap()).unwrap();
    let viewer = DeviceKeys::generate(UserId::new("fixture-private-subject").unwrap()).unwrap();
    let (mut log, first) = Log::create(VaultId::random().unwrap(), &admin).unwrap();
    let entry = log
        .add_member(
            &admin,
            &Keyring::open(&log, &admin).unwrap(),
            viewer.card(),
            Role::View,
            false,
        )
        .unwrap();
    let mut input = frame(&first);
    let first_len = input.len();
    input.extend(frame(&entry));
    log.extend([&entry]).unwrap();
    let invite = log.invite();

    let output = run(&invite, &["--event", "add-member"], &input);
    assert!(output.status.success(), "{:?}", output.stderr);
    let actor = hex(&admin.id().0);
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("1\tadd-member\t{actor}\n")
    );
    assert_eq!(output.stderr.as_slice(), b"");

    // A later corrupt or truncated entry must also suppress the earlier genuine row.
    let reject = |bytes: &[u8], pin: &Invite| {
        let output = run(pin, &[], bytes);
        assert!(!output.status.success());
        assert_eq!(output.stdout.as_slice(), b"");
        assert!(
            !String::from_utf8(output.stderr)
                .unwrap()
                .contains("fixture-private")
        );
    };
    reject(&input[..first_len], &invite);
    reject(&input[..input.len() - 1], &invite);
    reject(&[0xff; 4], &invite);
    let mut wrong = invite;
    wrong.head[0] ^= 1;
    reject(&input, &wrong);
    let mut copied = input.clone();
    *copied.last_mut().unwrap() ^= 1;
    reject(&copied, &invite);
    let mut repeated = input;
    repeated.extend(frame(&entry));
    reject(&repeated, &invite);
}
