// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use tauminus_app::ports::{OutputSink, Secret, SinkClosed};
use tauminus_app::vault::{DEFAULT_IDLE, IdentityInput, Vault};
use tauminus_app::{
    AttachRequest, AttachedHow, Fill, FillError, HostBook, SessionConfig, SessionManager,
    TmuxError, TmuxSessions, TopologyEvent, TopologySink,
};
use tauminus_domain::{Host, IdentityId, Label, TerminalSize, password_prompt};
use tauminus_store::vault::VaultFile;
use tauminus_store::{FileVaultBackend, JsonHostStore, OsKeychain};

struct Quiet;

impl OutputSink for Quiet {
    fn send_output(&self, _: Vec<u8>) -> Result<(), SinkClosed> {
        Ok(())
    }
    fn send_exit(&self, _: Option<u32>) {}
}

impl TopologySink for Quiet {
    fn send(&self, _: TopologyEvent) -> Result<(), SinkClosed> {
        Ok(())
    }
}

#[tokio::test]
async fn an_agent_pane_receives_only_user_input_after_launch_and_reattach() {
    let Some(fixture) = private_host().await else {
        return;
    };
    let Fixture {
        home,
        source,
        connector,
        mut start,
        proxy: _proxy,
        _sshd,
    } = fixture;
    let mut login = source.login.clone();
    let vault = Vault::new(
        Arc::new(FileVaultBackend::new(
            VaultFile::new(home.path("vault.json")),
            Arc::new(OsKeychain::new()),
        )),
        DEFAULT_IDLE,
    );
    vault
        .create(Secret::new("fixture-228-master".into()))
        .await
        .unwrap();
    let id = vault
        .save_identity(IdentityInput {
            name: "fill receiver".into(),
            password: Some(Secret::new("fixture-228-fill".into())),
            ..Default::default()
        })
        .await
        .unwrap();
    login.identity = Some(IdentityId::parse(&id).unwrap());
    let hosts = Arc::new(
        HostBook::open(Arc::new(JsonHostStore::new(home.path("hosts.json"))))
            .await
            .unwrap(),
    );
    let endpoint = &login.target.destination;
    let mut saved = Host::new(
        login.host.clone(),
        Label::parse("Fill receiver").unwrap(),
        endpoint.host.clone(),
    );
    saved.settings.identity.clone_from(&login.identity);
    hosts.edit(|book| book.put_host(saved)).await.unwrap();
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let fill = Fill::new(Arc::clone(&sessions), hosts, vault);
    let tmux = TmuxSessions::new(Arc::clone(&sessions));
    let (access, link) = connect(&source, &connector).await;
    let mut control = link
        .open_stdout_control(r#"test "$SSH_AUTH_SOCK" = "$HOME/fixture-agent.sock""#)
        .await
        .unwrap();
    assert_eq!(collect(&mut control).await.1, Some(0));
    let pool = Connections::new(Arc::new(connector));
    let script = home.path("fill-receiver.sh");
    // The child writes only a verdict and times out if its test stops sending input.
    fs::write(
        &script,
        r#"set -eu
stty -echo
[ -z "${SSH_AUTH_SOCK:-}" ]
if env | grep -Fq -e 'm5-vault-fixture-42' -e 'fixture-228-fill'; then exit 1; fi
for phase in first second; do
    IFS= read -r -t 30 ready
    [ "$ready" = "ready" ]
    printf '\r\nprompt-%s\r\n[sudo] password for %s: ' "$phase" "$1"
    IFS= read -r -t 30 line
    if [ "$line" = "$phase" ]; then printf 'clean\n'; else printf 'unexpected\n'; fi > "$phase.tmp"
    mv "$phase.tmp" "$phase"
done
"#,
    )
    .unwrap();
    start.argv = vec![
        "/bin/bash".into(),
        script.to_str().unwrap().into(),
        endpoint.user.to_string(),
    ];
    let made = access
        .start(&HostRef::Saved(login.host.clone()), None, &start)
        .await
        .unwrap();
    let size = TerminalSize::new(80, 24).unwrap();

    for phase in ["first", "second"] {
        let request = AttachRequest {
            key: made.key.clone(),
            witness: Some(made.witness),
            size,
            agent: phase == "first",
        };
        let attached = timeout(Duration::from_secs(10), async {
            loop {
                let dial = pool.reserve_dial(&login.host).await.unwrap();
                match tmux
                    .attach(
                        dial,
                        &login,
                        request.clone(),
                        ScriptedPrompter::trust(),
                        Quiet,
                        Quiet,
                        &access,
                    )
                    .await
                {
                    Err(TmuxError::AlreadyOpen) => {
                        tokio::time::sleep(Duration::from_millis(25)).await
                    }
                    result => break result.unwrap(),
                }
            }
        })
        .await
        .expect("the previous client detached");
        assert!(attached.session_marked);
        let AttachedHow::Control(control) = attached.how else {
            panic!("expected a single-pane control attach")
        };
        let window = &control.windows[0];
        let stream = tmux
            .attach_window(control.control, window.window, window.pane, size, Quiet)
            .await
            .unwrap();
        assert!(sessions.meta(stream).unwrap().agent);
        sessions.write(stream, b"ready\r".to_vec()).await.unwrap();
        let banner = format!("prompt-{phase}");
        let seen = timeout(Duration::from_secs(10), async {
            loop {
                let (tail, seen) = sessions.tail(stream).unwrap();
                if String::from_utf8_lossy(&tail).contains(&banner)
                    && password_prompt(&tail)
                        .is_some_and(|p| p.asks_for(endpoint.user.as_str(), endpoint.host.as_str()))
                {
                    break seen;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the pane displayed this attachment's matching login prompt");
        let offered = fill.offer(stream).await;
        let typed = fill.type_password(stream, seen).await;
        sessions
            .write(stream, format!("{phase}\r").into_bytes())
            .await
            .unwrap();
        let result = home.path(phase);
        wait_for(&result).await;
        assert_eq!(fs::read(result).unwrap(), b"clean\n");
        assert!(matches!(offered, Err(FillError::AgentPane)));
        assert!(matches!(typed, Err(FillError::AgentPane)));
        if phase == "first" {
            tmux.detach(control.control).unwrap();
        }
    }
}
