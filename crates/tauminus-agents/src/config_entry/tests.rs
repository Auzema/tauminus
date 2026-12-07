// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Mutex;

use tauminus_app::ports::{BoxFuture, ExecOutput};
use tauminus_domain::HostId;

use super::*;

/// Records every command; answers with `code`.
struct FakeExec {
    calls: Mutex<Vec<(HostRef, Vec<String>)>>,
    code: Option<i32>,
}

impl FakeExec {
    fn new(code: Option<i32>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            code,
        })
    }

    fn calls(&self) -> Vec<(HostRef, Vec<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl HostExec for FakeExec {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        self.calls
            .lock()
            .unwrap()
            .push((host.clone(), request.argv.clone()));
        let code = self.code;
        Box::pin(async move {
            Ok(ExecOutput {
                post_pin_error: None,
                code,
                stdout: Vec::new(),
                stderr: Vec::new(),
                stopped_at_cap: false,
                truncated: false,
            })
        })
    }
}

fn host(name: &str) -> HostRef {
    HostRef::Saved(HostId::parse(name).unwrap())
}

fn entry() -> ConfigEntry {
    ConfigEntry {
        cli: AgentCli::GeminiCli,
        file: "/home/me/.config/agent/hooks".into(),
        line: "status = '/home/me/.local/share/tauminus/tauminus-guard' 'status'".into(),
    }
}

fn consent(host: HostRef, entry: ConfigEntry, answer: Answer) -> Consent {
    Consent {
        host,
        entry,
        answer,
        change: Change::Add,
        at_ms: 1_700_000_000_000,
    }
}

#[tokio::test]
async fn no_user_config_changes_without_a_yes_to_that_entry_on_that_host() {
    let exec = FakeExec::new(Some(0));
    let entries = ConfigEntries::new(exec.clone());
    let web = host("web-1");
    let mut other_line = entry();
    other_line.line.push_str(" --x");
    let mut other_file = entry();
    other_file.file = "/home/me/.bashrc".into();
    let refused = [
        None,
        Some(consent(web.clone(), entry(), Answer::No)),
        Some(consent(host("db-1"), entry(), Answer::Yes)),
        Some(consent(web.clone(), other_line, Answer::Yes)),
        Some(consent(web.clone(), other_file, Answer::Yes)),
    ];
    for consent in &refused {
        assert_eq!(
            entries.add(&web, &entry(), consent.as_ref()).await,
            Err(EntryError::NoConsent),
            "{consent:?}"
        );
    }
    assert_eq!(exec.calls(), []);
}

#[tokio::test]
async fn a_yes_adds_the_entry_once_through_a_fixed_script_and_remove_takes_it_out() {
    let exec = FakeExec::new(Some(0));
    let entries = ConfigEntries::new(exec.clone());
    let web = host("web-1");
    let yes = consent(web.clone(), entry(), Answer::Yes);
    let added = entries.add(&web, &entry(), Some(&yes)).await.unwrap();
    assert_eq!(
        added,
        AddedEntry {
            host: web.clone(),
            entry: entry(),
            consented_at_ms: yes.at_ms,
        }
    );
    assert_eq!(
        entries.remove(&added, None).await,
        Err(EntryError::NoConsent)
    );
    let wrong = consent(host("other"), entry(), Answer::Yes);
    assert_eq!(
        entries.remove(&added, Some(&wrong)).await,
        Err(EntryError::NoConsent)
    );
    assert_eq!(
        entries.remove(&added, Some(&yes)).await,
        Err(EntryError::NoConsent)
    );
    let confirmed = Consent {
        change: Change::Remove,
        ..consent(web.clone(), entry(), Answer::Yes)
    };
    entries.remove(&added, Some(&confirmed)).await.unwrap();
    let calls = exec.calls();
    assert_eq!(calls.len(), 2);
    for ((on, argv), script) in calls.iter().zip([ADD, REMOVE]) {
        assert_eq!(on, &web);
        // The path and the line are arguments, never script text.
        assert_eq!(
            argv,
            &[
                "sh".to_owned(),
                "-c".into(),
                script.into(),
                "sh".into(),
                entry().file,
                entry().line
            ]
        );
    }
}

#[tokio::test]
async fn a_malformed_entry_or_a_failed_write_is_reported() {
    let web = host("web-1");
    let exec = FakeExec::new(Some(0));
    let entries = ConfigEntries::new(exec.clone());
    let mut two_lines = entry();
    two_lines.line.push_str("\nrm -rf ~");
    let mut relative = entry();
    relative.file = "hooks".into();
    for bad in [two_lines, relative] {
        let yes = consent(web.clone(), bad.clone(), Answer::Yes);
        assert_eq!(
            entries.add(&web, &bad, Some(&yes)).await,
            Err(EntryError::Invalid)
        );
    }
    assert_eq!(exec.calls(), []);

    let existing = ConfigEntries::new(FakeExec::new(Some(3)));
    let yes = consent(web.clone(), entry(), Answer::Yes);
    assert_eq!(
        existing.add(&web, &entry(), Some(&yes)).await,
        Err(EntryError::AlreadyPresent)
    );
    let failing = ConfigEntries::new(FakeExec::new(Some(1)));
    let yes = consent(web.clone(), entry(), Answer::Yes);
    assert_eq!(
        failing.add(&web, &entry(), Some(&yes)).await,
        Err(EntryError::Failed(Some(1)))
    );
}

#[cfg(unix)]
#[test]
fn a_preexisting_or_ambiguous_line_stays_in_the_file() {
    use std::process::Command;
    let root = std::env::temp_dir().join(format!(
        "tauminus-entry-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir(&root).unwrap();
    let file = root.join("config");
    let line = "status = 'fixture'";
    let run = |script| {
        Command::new("sh")
            .args(["-c", script, "sh"])
            .arg(&file)
            .arg(line)
            .status()
            .unwrap()
            .code()
    };
    let original = "first = 1\nstatus = 'fixture-extra'\n";
    std::fs::write(&file, original).unwrap();
    assert_eq!(run(ADD), Some(0));
    let added = std::fs::read_to_string(&file).unwrap();
    assert_eq!(added, format!("{original}{line}\n"));
    assert_eq!(run(ADD), Some(3));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), added);
    let ambiguous = format!("{added}{line}\n");
    std::fs::write(&file, &ambiguous).unwrap();
    assert_eq!(run(REMOVE), Some(4));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), ambiguous);
    std::fs::write(&file, added).unwrap();
    assert_eq!(run(REMOVE), Some(0));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(root).unwrap();
}
