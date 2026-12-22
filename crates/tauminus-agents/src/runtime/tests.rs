// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[test]
fn a_launch_records_the_conversation_its_arguments_select() {
    let uuid = "11111111-1111-4111-8111-111111111111";
    for (cli, args, expected) in [
        (AgentCli::ClaudeCode, vec!["--resume", uuid], Some(uuid)),
        (AgentCli::ClaudeCode, vec!["-r", uuid], Some(uuid)),
        (AgentCli::Codex, vec!["resume", uuid], Some(uuid)),
        (AgentCli::ClaudeCode, vec!["--continue"], None),
        (
            AgentCli::ClaudeCode,
            vec!["--resume", "weekly planning"],
            None,
        ),
        (
            AgentCli::ClaudeCode,
            vec!["--resume", uuid, "--fork-session"],
            None,
        ),
        (AgentCli::ClaudeCode, vec!["--no-session-persistence"], None),
        (AgentCli::Codex, vec!["resume", "--last"], None),
        (AgentCli::Codex, vec!["resume", "weekly planning"], None),
        (AgentCli::Codex, vec![], None),
        (AgentCli::OpenCode, vec![], None),
    ] {
        let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
        let selected = plain_conversation(cli, &args).unwrap();
        assert_eq!(selected.new_id(), None, "{args:?}");
        assert_eq!(
            selected.reference().as_ref().map(AgentRef::as_str),
            expected,
            "{args:?}"
        );
    }
}

#[test]
fn a_new_claude_code_conversation_gets_its_own_version_4_uuid() {
    let new = || {
        let selected = plain_conversation(AgentCli::ClaudeCode, &[]).unwrap();
        let id = selected.new_id().unwrap();
        assert_eq!(selected.reference().unwrap().as_str(), id);
        id
    };
    let (first, second) = (new(), new());
    assert_ne!(first, second);
    for id in [first, second] {
        assert!(is_conversation_uuid(&id));
        // Version 4, variant 1.
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
    }
}

#[test]
fn without_random_numbers_there_is_no_new_conversation() {
    assert!(matches!(
        select_conversation(AgentCli::ClaudeCode, &[], || None),
        Err(AgentRuntimeError::Failed(_))
    ));
}
