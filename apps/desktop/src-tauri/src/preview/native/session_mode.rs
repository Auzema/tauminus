// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The packaged desktop connects to a private loopback sshd. The fake CLI only
//! records its PID and waits for input. tmux and the Linux process are real.
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{
    App, Value, Wry, main_csp::wait_for_value, native_app, on_private_display, screen_point,
};
use serde_json::json;

#[path = "../../../../../../crates/tauminus-ssh/tests/support/mod.rs"]
mod sshd;

struct Remote {
    server: sshd::Sshd,
    dir: PathBuf,
}

impl Remote {
    fn start(dir: &Path) -> Self {
        let path = dir.join("remote");
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let bin = path.join("bin");
        fs::create_dir(&bin).unwrap();
        let cli = bin.join("claude");
        fs::write(
            &cli,
            format!(
                r#"#!/bin/sh
case "$1" in
  --version) echo '2.1.55 (Claude Code)'; exit 0 ;;
  auth) echo '{{"loggedIn":false}}'; exit 0 ;;
esac
printf '%s\n' "$$" > '{}/agent.pid'
while IFS= read -r line; do :; done
"#,
                path.display()
            ),
        )
        .unwrap();
        fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
        sshd::keygen(&path, &["-q", "-t", "ed25519", "-N", "", "-f", "id"]);
        let binary = sshd::sshd_binary().expect("install OpenSSH server for the native M6 fixture");
        let server = sshd::Sshd::start(
            &binary,
            &[&path.join("id.pub")],
            None,
            sshd::SshdOptions {
                extra: vec![
                    "Subsystem sftp internal-sftp".into(),
                    format!(
                        "SetEnv HOME={0} TMUX_TMPDIR={0} PATH={0}/bin:/usr/local/bin:/usr/bin:/bin",
                        path.display()
                    ),
                    "PermitRootLogin prohibit-password".into(),
                ],
                ..Default::default()
            },
        );
        fs::write(
            dir.join("home/.ssh/known_hosts"),
            format!("[127.0.0.1]:{} {}", server.port, server.host_public_key()),
        )
        .unwrap();
        Self { server, dir: path }
    }

    fn seed(&self, dir: &Path) {
        use tauminus_app::ports::HostStore as _;
        use tauminus_domain::{Host, HostId, HostName, Inventory, Label, UserName};
        let mut host = Host::new(
            HostId::parse("m6").unwrap(),
            Label::parse("M6 fixture").unwrap(),
            HostName::parse("127.0.0.1").unwrap(),
        );
        host.settings.user = Some(UserName::parse(&sshd::current_user()).unwrap());
        host.settings.port = Some(self.server.port);
        host.settings.identity_files = Some(vec![self.dir.join("id")]);
        host.settings.identities_only = Some(true);
        let mut inventory = Inventory::default();
        inventory.put_host(host).unwrap();
        let config = dir.join("config");
        fs::create_dir_all(&config).unwrap();
        let store = tauminus_store::JsonHostStore::new(config.join("hosts.json"));
        tauri::async_runtime::block_on(async {
            let (_, version) = store.load().await.unwrap();
            store.save(&inventory, version).await.unwrap();
        });
    }

    fn process(&self) -> (String, Vec<u8>, String) {
        let pid: u32 = fs::read_to_string(self.dir.join("agent.pid"))
            .expect("fixture agent recorded its PID")
            .trim()
            .parse()
            .unwrap();
        let argv = fs::read(format!("/proc/{pid}/cmdline")).unwrap();
        let args: Vec<_> = argv.split(|byte| *byte == 0).collect();
        assert!(
            args.windows(2)
                .any(|pair| pair == [b"--permission-mode".as_slice(), b"default".as_slice()]),
            "missing supervised arguments: {args:?}"
        );
        let tmux = Command::new("tmux")
            .env_remove("TMUX")
            .env("TMUX_TMPDIR", &self.dir)
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{session_id} #{pid} #{start_time} #{pane_pid}",
            ])
            .output()
            .unwrap();
        assert!(tmux.status.success(), "{tmux:?}");
        let rows = String::from_utf8(tmux.stdout).unwrap();
        let row = rows
            .lines()
            .find(|row| row.split_whitespace().last() == Some(pid.to_string().as_str()))
            .expect("the fixture agent owns a tmux pane");
        let fields: Vec<_> = row.split_whitespace().collect();
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let started = stat
            .rsplit_once(") ")
            .unwrap()
            .1
            .split_whitespace()
            .nth(19)
            .unwrap();
        (
            format!("{} tmux:{}:{}", fields[0], fields[1], fields[2]),
            argv,
            format!("{pid}:{started}"),
        )
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .env_remove("TMUX")
            .env("TMUX_TMPDIR", &self.dir)
            .arg("kill-server")
            .output();
    }
}

fn command(app: &mut App<Wry>, name: &str, args: &Value) -> Value {
    // The application invokes these same public Tauri commands from its webview.
    let main = tauri::Manager::get_webview(app, "main").unwrap();
    main.eval(format!("window.fixtureReply = null; window.__TAURI_INTERNALS__.invoke({name:?}, {args}).then(value => window.fixtureReply = {{value}}, error => window.fixtureReply = {{error}})")).unwrap();
    let reply = wait_for_value(app, "window.fixtureReply");
    assert!(reply.get("error").is_none(), "{name}: {reply}");
    reply["value"].clone()
}

pub(super) fn item(app: &mut App<Wry>, selector: &str, label: &str) {
    let expression = format!(
        r#"(() => {{
            const match = Array.from(document.querySelectorAll({selector:?})).find(el =>
                (el.getAttribute('aria-label') === {label:?}
                    || document.getElementById(el.getAttribute('aria-labelledby'))?.textContent.trim() === {label:?}
                    || el.textContent.trim() === {label:?})
                    && el.getBoundingClientRect().width && !el.disabled && el.getAttribute('aria-disabled') !== 'true');
            if (!match) return null;
            window.fixtureItem = match;
            return true;
        }})()"#
    );
    assert_eq!(wait_for_value(app, &expression), true);
    let main = tauri::Manager::get_webview(app, "main").unwrap();
    main.eval("window.fixtureItem.focus(); window.fixtureItem.click()")
        .unwrap();
}

fn host_action(app: &mut App<Wry>, action: &str) {
    // Updates to the initial connection state may replace the host row while
    // its menu is opening. Act only on the menu belonging to this host.
    let expression = r#"(() => {
        const name = 'Actions for M6 fixture';
        const menu = Array.from(document.querySelectorAll('[role=menu],dialog,[role=dialog]'))
            .find(el => el.getAttribute('aria-label') === name && el.getBoundingClientRect().width);
        if (menu) return true;
        const opener = document.querySelector('button[aria-label="More actions for M6 fixture"]');
        if (opener?.getBoundingClientRect().width && opener.getAttribute('aria-expanded') !== 'true') {
            opener.focus();
            opener.click();
        }
        return null;
    })()"#;
    assert_eq!(wait_for_value(app, expression), true);
    item(
        app,
        r#"[aria-label="Actions for M6 fixture"] button"#,
        action,
    );
}

fn active_tab(app: &mut App<Wry>) -> String {
    wait_for_value(
        app,
        "document.querySelector('[role=tab][aria-selected=true]')?.id || null",
    )
    .as_str()
    .unwrap()
    .to_owned()
}

fn wait_for_new_tab(app: &mut App<Wry>, previous: &str) {
    let expression = format!(
        "(() => {{ const tab = document.querySelector('[role=tab][aria-selected=true]'); return tab?.id && tab.id !== {previous:?} ? tab.id : null; }})()"
    );
    let _ = wait_for_value(app, &expression);
}

fn info(app: &mut App<Wry>) -> String {
    let main = tauri::Manager::get_webview(app, "main").unwrap();
    main.eval("document.querySelector('[role=tab][aria-selected=true]').dispatchEvent(new MouseEvent('contextmenu',{bubbles:true, cancelable:true,button:2}))").unwrap();
    item(app, "[role=menuitem]", "Session info");
    let value = wait_for_value(
        app,
        r#"(() => {
            const dialog = document.querySelector('[aria-label="Agent mode"]')?.closest('dialog,[role=dialog]');
            if (!dialog) return null;
            const field = name => Array.from(dialog.querySelectorAll('dt'))
                .find(el => el.textContent === name)?.nextElementSibling?.textContent;
            const session = field('Session ID'), instance = field('Runtime instance');
            return session && instance ? session + ' ' + instance : null;
        })()"#,
    );
    value.as_str().unwrap().into()
}

#[test]
#[ignore = "needs packaged desktop assets, loopback OpenSSH, tmux, Xvfb and xdotool"]
#[expect(
    clippy::disallowed_methods,
    reason = "the native fixture reads its own process and drives a private X11 display"
)]
fn guarded_session_info_keeps_the_remote_process_supervised() {
    on_private_display(
        "preview::native::session_mode::guarded_session_info_keeps_the_remote_process_supervised",
        |dir| {
            let remote = Remote::start(dir);
            remote.seed(dir);
            let mut app = native_app(dir);
            assert_eq!(
                wait_for_value(
                    &mut app,
                    "document.querySelector('[aria-label=\"New tab\"]') ? location.href : null"
                ),
                "tauri://localhost/"
            );
            let id = "m6";
            let local_tab = active_tab(&mut app);
            host_action(&mut app, "Connect");
            wait_for_new_tab(&mut app, &local_tab);
            let inventory = command(&mut app, "preflight_run", &json!({"hostId":id}));
            // The default runtime is stored on the host: it changes only while connected.
            command(
                &mut app,
                "settings_override",
                &json!({"host":id,"id":"agents.defaultRuntime","value":{"text":"tmux"}}),
            );
            let cli = inventory["probes"]
                .as_array()
                .and_then(|probes| probes.iter().find(|probe| probe["group"] == "claude"));
            assert!(
                cli.is_some_and(|probe| probe["status"] == "found"),
                "the remote preflight did not find the fixture CLI: {cli:?}"
            );
            let ssh_tab = active_tab(&mut app);
            item(&mut app, "button", "New tab");
            item(&mut app, "[role=menuitem]", "Claude Code");
            wait_for_new_tab(&mut app, &ssh_tab);
            let shown = info(&mut app);
            let before = remote.process();
            assert_eq!(shown, before.0);
            item(&mut app, "dialog button,[role=dialog] button", "Close");
            host_action(&mut app, "Edit host");
            assert_eq!(
                wait_for_value(
                    &mut app,
                    r#"(() => { const label=Array.from(document.querySelectorAll('label')).find(el=>el.textContent.includes('Tags (comma-separated)')); const input=label?.control;if(!input)return null; Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(input,'prod');input.dispatchEvent(new Event('input',{bubbles:true}));return true; })()"#
                ),
                true
            );
            item(&mut app, "dialog button,[role=dialog] button", "Save");
            item(&mut app, "dialog button,[role=dialog] button", "Close");
            assert_eq!(info(&mut app), before.0);
            let point = wait_for_value(
                &mut app,
                r#"(() => {
                    const radio = document.querySelector('input[aria-label="Full access"]');
                    const reason = radio && document.getElementById(radio.getAttribute('aria-describedby'));
                    if (!radio?.disabled || !reason?.textContent.includes('M6 fixture is guarded.')) return null;
                    radio.scrollIntoView({block: 'center'});
                    const bounds = radio.getBoundingClientRect();
                    const x = bounds.x + bounds.width / 2, y = bounds.y + bounds.height / 2;
                    return document.elementFromPoint(x, y) === radio ? [x, y] : null;
                })()"#,
            );
            let [x, y] = screen_point(&app, point[0].as_f64().unwrap(), point[1].as_f64().unwrap());
            assert!(
                Command::new("xdotool")
                    .args(["mousemove", &x, &y, "click", "1"])
                    .status()
                    .unwrap()
                    .success()
            );
            assert_eq!(
                wait_for_value(
                    &mut app,
                    r#"document.querySelector('input[aria-label="Full access"]:hover')?.disabled || null"#
                ),
                true
            );
            item(&mut app, "dialog button,[role=dialog] button", "Close");
            assert_eq!(info(&mut app), before.0);
            assert_eq!(
                wait_for_value(
                    &mut app,
                    r#"document.querySelector('input[aria-label="Supervised"]')?.checked
                        && document.querySelector('input[aria-label="Full access"]')?.disabled
                        && !document.querySelector('input[aria-label="Full access"]').checked || null"#
                ),
                true
            );
            assert_eq!(remote.process(), before);
        },
    );
}
