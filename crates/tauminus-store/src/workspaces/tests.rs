// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn every_kind() -> PaneTree {
    let mut port = SerialSettings::new("/dev/ttyUSB0", 115_200, 7).unwrap();
    port.parity = Parity::Even;
    port.stop_bits = StopBits::Two;
    port.flow = SerialFlow::Hardware;
    port.encoding = Encoding::Koi8R;
    PaneTree::Split {
        desktop_sizes: vec![37.0, 63.0],
        phone_sizes: vec![72.0, 28.0],
        focused_child: 1,
        direction: Direction::Row,
        sizes: vec![30.0, 70.0],
        children: vec![
            PaneTree::pane(PaneLaunch::Local {
                folder: Some("/srv/api".into()),
            }),
            PaneTree::Split {
                desktop_sizes: vec![10.0, 20.0, 30.0, 40.0],
                phone_sizes: Vec::new(),
                focused_child: 2,
                direction: Direction::Column,
                sizes: vec![1.0, 1.0, 1.0, 1.0],
                children: vec![
                    PaneTree::pane(PaneLaunch::Host {
                        folder: None,
                        host: "web".into(),
                        transport: Transport::Mosh,
                    }),
                    PaneTree::pane(PaneLaunch::Serial(port)),
                    PaneTree::pane(PaneLaunch::Unavailable {
                        label: "SSH connection typed in by hand".into(),
                        reason: UnavailableReason::ConnectionNotSaved,
                        conversation: None,
                    }),
                    PaneTree::pane(PaneLaunch::Local { folder: None }),
                ],
            },
        ],
    }
}

#[test]
fn every_kind_of_pane_round_trips() {
    let tree = every_kind();
    let text = JsonPaneTrees.encode(&tree);
    assert_eq!(JsonPaneTrees.decode(&text).unwrap(), tree);
}

/// A pane keeps the session it showed. One saved before that names none, and
/// an id that does not read is no session either: the pane still opens.
#[test]
fn a_pane_keeps_its_session_id_and_reads_back_without_one() {
    let live = |name: Option<&str>| PaneTree::Pane {
        launch: PaneLaunch::Local { folder: None },
        name: name.map(Into::into),
        session: Some(SessionId::new(0xfeed)),
    };
    for tree in [live(None), live(Some("Logs"))] {
        let text = JsonPaneTrees.encode(&tree);
        assert!(text.contains("0000000000000000000000000000feed"), "{text}");
        assert_eq!(JsonPaneTrees.decode(&text).unwrap(), tree);
    }
    let odd = JsonPaneTrees
        .encode(&live(None))
        .replace("0000000000000000000000000000feed", "7");
    assert_eq!(
        JsonPaneTrees.decode(&odd).unwrap(),
        PaneTree::pane(PaneLaunch::Local { folder: None })
    );
}

#[test]
fn the_window_shares_of_an_earlier_build_are_ignored_and_not_written_again() {
    let tree = PaneTree::pane(PaneLaunch::Local { folder: None });
    let text = JsonPaneTrees.encode(&tree);
    let key = format!(r#"{}:[0,[\"row\",0,1]]:desktop:0"#, "b".repeat(64));
    for ratios in [format!(r#"{{"{key}":[37.0,63.0]}}"#), "[null]".to_owned()] {
        let old = text.replacen('{', &format!(r#"{{"windowRatios":{ratios},"#), 1);
        assert_eq!(JsonPaneTrees.decode(&old).unwrap(), tree);
    }
    assert!(!text.contains("windowRatios"));
}

#[test]
fn missing_or_malformed_split_sizes_still_open_the_same_panes() {
    for field in ["", r#""sizes": [null, 50],"#, r#""sizes": "wide","#] {
        let text = format!(
            r#"{{"version":1,"tree":{{"split":{{
            "direction":"row","focusedChild":1,{field}
            "desktopSizes":[40,"bad"],"phoneSizes":[70,30],
            "children":[{{"pane":{{"kind":"local"}}}},{{"pane":{{"kind":"local"}}}}]
        }}}}}}"#
        );
        let tree = JsonPaneTrees.decode(&text).unwrap().check().unwrap();
        let PaneTree::Split {
            sizes,
            desktop_sizes,
            phone_sizes,
            children,
            focused_child,
            ..
        } = tree
        else {
            panic!("lost the split");
        };
        assert_eq!(sizes, [1.0, 1.0]);
        assert_eq!(desktop_sizes, [] as [f64; 0]);
        assert_eq!(phone_sizes, [70.0, 30.0]);
        assert_eq!(children.len(), 2);
        assert_eq!(focused_child, 1);
    }
}

#[test]
fn unnamed_panes_keep_the_original_version_one_format() {
    let old = r#"{"version":1,"tree":{"pane":{"kind":"local"}}}"#;
    let pane = JsonPaneTrees.decode(old).unwrap();
    assert_eq!(pane, PaneTree::pane(PaneLaunch::Local { folder: None }));
    assert_eq!(JsonPaneTrees.encode(&pane), old);
}

#[test]
fn preview_round_trips_only_its_saved_rule() {
    let tree = PaneTree::pane(PaneLaunch::Preview {
        rule: Some("service".into()),
    });
    let text = JsonPaneTrees.encode(&tree);
    assert_eq!(
        text,
        r#"{"version":1,"tree":{"pane":{"kind":"preview","rule":"service"}}}"#
    );
    assert_eq!(JsonPaneTrees.decode(&text).unwrap(), tree);
}

#[test]
fn the_text_is_versioned_and_tagged() {
    let text = JsonPaneTrees.encode(&PaneTree::pane(PaneLaunch::Host {
        folder: None,
        host: "web".into(),
        transport: Transport::Ssh,
    }));
    assert_eq!(
        text,
        r#"{"version":1,"tree":{"pane":{"kind":"host","host":"web","transport":"ssh"}}}"#
    );
}

#[test]
fn an_explicit_plain_ssh_pane_round_trips() {
    let plain = PaneTree::pane(PaneLaunch::Host {
        folder: Some("/work/project".into()),
        host: "web".into(),
        transport: Transport::PlainSsh,
    });
    let text = JsonPaneTrees.encode(&plain);
    assert!(text.contains("plainSsh"));
    assert_eq!(JsonPaneTrees.decode(&text).unwrap(), plain);
}

#[test]
fn unknown_text_does_not_decode() {
    for text in [
        "",
        "[]",
        r#"{"version":2,"tree":{"pane":{"kind":"local"}}}"#,
        r#"{"version":1,"tree":{"pane":{"kind":"ssh","destination":"x"}}}"#,
        r#"{"version":1,"tree":{"pane":{"kind":"local","command":"rm"}}}"#,
        r#"{"version":1,"tree":{"pane":{"kind":"serial","path":"/dev/x","baud":3,"dataBits":8,"parity":"none","stopBits":1,"flow":"none","encoding":"UTF-8"}}}"#,
    ] {
        assert!(JsonPaneTrees.decode(text).is_err(), "{text}");
    }
}

const LEGACY: &str = r#"[
  {"id":"ws-1","name":"Dev","tabs":[
    {"kind":"pane","spec":{"kind":"local"}},
    {"kind":"split","direction":"row","sizes":[40,60],"children":[
      {"kind":"pane","spec":{"kind":"host","hostId":"web"}},
      {"kind":"pane","spec":{"kind":"ssh","destination":{"user":"me","host":"db","port":2222},
        "jumps":[{"user":"","host":"bastion","port":22}],"proxyCommand":"nc %h %p"}}
    ]}
  ]},
  {"id":"ws-2","name":"Ops","tabs":[
    {"kind":"pane","spec":{"kind":"serial","port":{"path":"COM3","baud":9600,"dataBits":8,
      "parity":"none","stopBits":1,"flow":"software","encoding":null}}}
  ]},
  {"id":"ws-3","name":"Broken","tabs":[{"kind":"pane","spec":{"kind":"telepathy"}}]},
  "not a workspace"
]"#;

#[test]
fn legacy_workspaces_read_with_their_reasons() {
    let payload = parse_legacy_workspaces(LEGACY).unwrap();
    let names: Vec<&str> = payload.workspaces.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, ["Dev", "Ops"]);
    let LegacyTree::Split {
        children, sizes, ..
    } = &payload.workspaces[0].tabs[1]
    else {
        panic!("a split reads as a split");
    };
    assert_eq!(sizes, &[40.0, 60.0]);
    assert_eq!(
        children[0],
        LegacyTree::Pane(LegacyPane::Host("web".into()))
    );
    assert_eq!(
        children[1],
        LegacyTree::Pane(LegacyPane::Ssh {
            endpoint: "me@db:2222 via bastion:22".into()
        })
    );
    let LegacyTree::Pane(LegacyPane::Serial(port)) = &payload.workspaces[1].tabs[0] else {
        panic!("a serial port reads as one");
    };
    assert_eq!(port.describe(), "COM3 9600 8N1");
    assert_eq!(port.flow, SerialFlow::Software);

    let skipped: Vec<&str> = payload
        .skipped
        .iter()
        .map(|s| s.workspace.as_str())
        .collect();
    assert_eq!(skipped, ["Broken", "Workspace 4"]);
}

#[test]
fn legacy_text_that_is_not_a_list_does_not_read() {
    assert!(parse_legacy_workspaces("{}").is_err());
    assert!(parse_legacy_workspaces("not json").is_err());
    assert_eq!(
        parse_legacy_workspaces("[]").unwrap(),
        LegacyPayload::default()
    );
}

#[test]
fn legacy_nesting_is_bounded() {
    let mut tab = r#"{"kind":"pane","spec":{"kind":"local"}}"#.to_owned();
    for _ in 0..=MAX_LEGACY_DEPTH {
        tab = format!(r#"{{"kind":"split","direction":"row","sizes":[1],"children":[{tab}]}}"#);
    }
    let raw = format!(r#"[{{"id":"a","name":"Deep","tabs":[{tab}]}}]"#);
    let payload = parse_legacy_workspaces(&raw).unwrap();
    assert_eq!(payload.workspaces.len(), 0);
    assert_eq!(payload.skipped[0].workspace, "Deep");
}

#[test]
fn plain_conversation_exit_evidence_survives_the_workspace_codec() {
    for (reason, wire) in [
        (UnavailableReason::PlainAgent, "plainAgent"),
        (UnavailableReason::PlainAgentExited, "plainAgentExited"),
    ] {
        let pane = PaneTree::pane(PaneLaunch::Unavailable {
            label: "Codex".into(),
            reason,
            conversation: Some(Conversation {
                cli: "codex".into(),
                id: "conversation-17".into(),
                host_id: Some("web".into()),
            }),
        });
        let text = JsonPaneTrees.encode(&pane);
        let encoded: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(encoded["tree"]["pane"]["reason"], wire);
        assert_eq!(JsonPaneTrees.decode(&text).unwrap().check().unwrap(), pane);
        let mut missing_host = encoded;
        missing_host["tree"]["pane"]["conversation"]
            .as_object_mut()
            .unwrap()
            .remove("hostId");
        assert!(JsonPaneTrees.decode(&missing_host.to_string()).is_err());
    }
}

#[test]
fn panes_an_earlier_version_kept_open_a_terminal_on_their_host() {
    let old = r#"{"version":1,"tree":{"split":{"direction":"row","sizes":[25.0,50.0,25.0],"children":[
        {"pane":{"kind":"local","folder":"/srv/api"}},
        {"pane":{"kind":"host","host":"web","transport":"gone"}},
        {"pane":{"kind":"session","host":"db","instance":"gone:1:1","runtimeId":"$0","witness":5,"detached":true}}]}}}"#;
    let ssh = |host: &str| {
        PaneTree::pane(PaneLaunch::Host {
            folder: None,
            host: host.into(),
            transport: Transport::Ssh,
        })
    };
    let tree = JsonPaneTrees.decode(old).unwrap();
    assert_eq!(
        tree,
        PaneTree::Split {
            desktop_sizes: Vec::new(),
            phone_sizes: Vec::new(),
            focused_child: 0,
            direction: Direction::Row,
            sizes: vec![25.0, 50.0, 25.0],
            children: vec![
                PaneTree::pane(PaneLaunch::Local {
                    folder: Some("/srv/api".into())
                }),
                ssh("web"),
                ssh("db"),
            ],
        }
    );
    let text = JsonPaneTrees.encode(&tree);
    assert!(
        !text.contains("gone") && !text.contains("session"),
        "{text}"
    );
    assert_eq!(JsonPaneTrees.decode(&text).unwrap(), tree);
}
