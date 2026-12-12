// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeMap;

use serde_json::{Value as Json, json};
use tauminus_domain::{
    Host, HostId, HostName, Inventory, Label, Library, Snippet, SnippetId, UserName,
    settings::{Registry, SettingsDoc, Value},
};

use super::{Kind, MAX_ITEM_BYTES, Selection, SnippetInput, decode, encode};

// The Settings > Connections & hosts export has explicit nulls and mixed protocols.
const INVENTORY: &str = r#"{
    "version": 1,
    "groups": [
        {"id":"lab","name":"Lab","parent":null,"port":2222},
        {"id":"rack","name":"Rack","parent":"lab","port":null}
    ],
    "hosts": [
        {"id":"build","label":"Build","address":"build.example","group":"rack","protocol":"ssh","port":null},
        {"id":"switch","label":"Switch","address":"192.0.2.4","group":null,"protocol":"telnet","port":2323},
        {"id":"dev","label":"Dev","address":"dev.example","group":null,"protocol":"mosh","port":null}
    ]
}"#;

fn parse(bytes: &[u8]) -> Json {
    serde_json::from_slice(bytes).unwrap()
}

#[test]
fn one_ssh_row_keeps_the_inherited_port_and_accepts_the_recipients_own_user() {
    let plain = encode(Selection::Host("build"), INVENTORY.as_bytes()).unwrap();
    assert_eq!(
        parse(&plain),
        json!({
            "version":1, "item":{"host":{"label":"Build","address":"build.example","port":2222}}
        })
    );
    let csv = decode(Kind::Host, &plain).unwrap();
    let text = std::str::from_utf8(&csv).unwrap();
    assert_eq!(
        text,
        "Label,Address,Port,Protocol\r\n\"Build\",build.example,2222,ssh\r\n"
    );
    // Use the row as the desktop import does after review, without a sender identity.
    let fields: Vec<_> = text.lines().nth(1).unwrap().split(',').collect();
    let id = HostId::parse("local").unwrap();
    let mut host = Host::new(
        id.clone(),
        Label::parse(fields[0].trim_matches('"')).unwrap(),
        HostName::parse(fields[1]).unwrap(),
    );
    host.settings.port = Some(fields[2].parse().unwrap());
    let inventory = Inventory::new(vec![], vec![host]).unwrap();
    let user = UserName::parse("recipient").unwrap();
    let target = inventory.resolve(&id, &user).unwrap();
    assert_eq!(target.destination.user, user);
    assert_eq!(target.destination.host.as_str(), "build.example");
    assert_eq!(target.destination.port, 2222);
    assert_eq!(target.jumps.as_slice(), &[]);
    assert!(decode(Kind::Snippet, &plain).is_err());
}

#[test]
fn host_uses_the_nearest_port_and_preserves_a_quoted_label_as_one_field() {
    let mut export = parse(INVENTORY.as_bytes());
    export["hosts"][0]["label"] = json!("Build, \"A\"");
    for (group, port, expected) in [
        (json!("rack"), json!(2200), 2200),
        (Json::Null, Json::Null, 22),
    ] {
        export["hosts"][0]["group"] = group;
        export["hosts"][0]["port"] = port;
        let plain = encode(
            Selection::Host("build"),
            &serde_json::to_vec(&export).unwrap(),
        )
        .unwrap();
        let csv = decode(Kind::Host, &plain).unwrap();
        let row = format!("\"Build, \"\"A\"\"\",build.example,{expected},ssh\r\n");
        assert_eq!(
            std::str::from_utf8(&csv).unwrap(),
            format!("Label,Address,Port,Protocol\r\n{row}")
        );
    }
}

#[test]
fn malformed_or_ambiguous_inventories_cannot_be_selected() {
    for id in ["missing", "", "switch", "dev"] {
        assert!(encode(Selection::Host(id), INVENTORY.as_bytes()).is_err());
    }
    for (old, new) in [
        (r#""switch""#, r#""build""#),
        (r#""parent":null"#, r#""parent":"rack""#),
        (r#""group":"rack""#, r#""group":"missing""#),
        ("2222", "0"),
        ("2222", "65536"),
        (r#""protocol":"ssh""#, r#""protocol":"ssh","notes":"extra""#),
        (
            r#""protocol":"ssh""#,
            r#""protocol":"ssh","protocol":"ssh""#,
        ),
        (r#","port":null"#, ""),
        (r#""Build""#, r#""=formula""#),
        ("Build", r"\u202eBuild"),
        ("build.example", r"build.example\nother"),
    ] {
        let bad = INVENTORY.replacen(old, new, 1);
        assert_ne!(bad, INVENTORY);
        assert!(encode(Selection::Host("build"), bad.as_bytes()).is_err());
    }
}

#[test]
fn only_one_registered_app_value_survives_and_reads_back() {
    let original = br#"{
        "version":1,
        "app":{"appearance.theme":"dark","terminal.size":14,"appearance.avatars":false,
               "future.setting":{"opaque":"local only"},"terminal.paste":"ask"},
        "hosts":{"private":{"terminal.size":17}}
    }"#;
    let original_doc = parse(original);
    for (id, expected) in [
        ("appearance.theme", Value::Text("dark".into())),
        ("terminal.size", Value::Int(14)),
        ("appearance.avatars", Value::Bool(false)),
    ] {
        let plain = encode(Selection::Setting(id), original).unwrap();
        let selected = &original_doc["app"][id];
        assert_eq!(
            parse(&plain)["item"],
            json!({"setting":{"id":id,"value":selected}})
        );
        let file = decode(Kind::Setting, &plain).unwrap();
        let doc = parse(&file);
        assert_eq!(doc, json!({"version":1,"app":{(id):selected},"hosts":{}}));
        assert_eq!(
            encode(Selection::Setting(id), &file).unwrap().as_slice(),
            plain.as_slice()
        );
        let raw = &doc["app"][id];
        let text = raw.as_str().map_or_else(|| raw.to_string(), str::to_owned);
        let value = Registry::builtin()
            .get(id)
            .unwrap()
            .kind
            .from_plain(id, &text)
            .unwrap();
        assert_eq!(value, expected);
        SettingsDoc {
            app: BTreeMap::from([(id.into(), value)]),
            hosts: BTreeMap::new(),
        }
        .check_limits()
        .unwrap();
    }
}

#[test]
fn rejects_duplicate_setting_ids_and_unshareable_or_invalid_values() {
    for app in [
        r#"{"terminal.size":13,"terminal.\u0073ize":14}"#,
        r#"{"terminal.size":"14"}"#,
        r#"{"terminal.size":21}"#,
        r#"{"terminal.size":[14]}"#,
        r#"{"terminal.size":null}"#,
        "{}",
    ] {
        let file =
            format!(r#"{{"version":1,"app":{app},"hosts":{{"build":{{"terminal.size":12}}}}}}"#);
        assert!(encode(Selection::Setting("terminal.size"), file.as_bytes()).is_err());
    }
    for (key, value) in [
        ("terminal.paste", "always"),
        ("files.destination", "local only"),
        ("appearance.theme", "other"),
        ("unknown", "discard"),
        ("connections.identity", "id"),
    ] {
        let file = json!({"version":1,"app":{(key):value}});
        assert!(encode(Selection::Setting(key), &serde_json::to_vec(&file).unwrap()).is_err());
    }
}

#[test]
fn opted_in_command_is_a_new_snippet_draft_that_the_library_can_save() {
    let export = br#"{"version":1,"snippet":{"name":"One","folder":"Operations","body":"echo {{argument:fixture-default}}"}}"#;
    let plain = encode(Selection::Snippet, export).unwrap();
    let draft = decode(Kind::Snippet, &plain).unwrap();
    assert_eq!(parse(&draft), parse(export)["snippet"]);
    let input: SnippetInput = serde_json::from_slice(&draft).unwrap();
    let id = SnippetId::parse("recipient-id").unwrap();
    let snippet = Snippet::new(
        id.clone(),
        Label::parse(&input.name).unwrap(),
        input
            .folder
            .as_deref()
            .map(Label::parse)
            .transpose()
            .unwrap(),
        input.body.clone(),
    )
    .unwrap();
    let mut library = Library::default();
    library.put(snippet).unwrap();
    let saved = library.get(&id).unwrap();
    assert_eq!(saved.folder.as_ref().unwrap().as_str(), "Operations");
    assert_eq!(saved.body(), "echo {{argument:fixture-default}}");
    assert_eq!(
        saved.variables()[0].default.as_deref(),
        Some("fixture-default")
    );
}

#[test]
fn metadata_alone_or_an_invalid_snippet_never_becomes_a_draft() {
    for fields in [
        r#""name":"One","folder":null"#,
        r#""name":"One","folder":null,"body":"  ""#,
        r#""name":"One","folder":null,"body":"bad\u001b""#,
        r#""name":"One","folder":null,"body":"text","id":"existing""#,
        r#""name":"One","folder":null,"body":"text","startup":true"#,
        r#""name":"One","folder":null,"body":"one","body":"two""#,
    ] {
        let file = format!(r#"{{"version":1,"snippet":{{{fields}}}}}"#);
        assert!(encode(Selection::Snippet, file.as_bytes()).is_err());
    }
    let file = json!({"version":1,"snippet":{"name":"One","folder":null,
        "body":"x".repeat(tauminus_domain::MAX_BODY + 1)}});
    assert!(encode(Selection::Snippet, &serde_json::to_vec(&file).unwrap()).is_err());
}

#[test]
fn a_sender_cannot_bypass_validation_or_smuggle_fields_in_opened_data() {
    for (kind, item) in [
        (
            Kind::Host,
            json!({"host":{"label":"Build","address":"a,b","port":22}}),
        ),
        (
            Kind::Host,
            json!({"host":{"label":"Build","address":"a","port":0}}),
        ),
        (
            Kind::Host,
            json!({"host":{"label":"Build","address":"a","port":22,"user":"extra"}}),
        ),
        (
            Kind::Setting,
            json!({"setting":{"id":"files.destination","value":"hidden-marker"}}),
        ),
        (
            Kind::Setting,
            json!({"setting":{"id":"terminal.size","value":100}}),
        ),
        (
            Kind::Snippet,
            json!({"snippet":{"name":"One","folder":null,"body":"x\u{0}"}}),
        ),
        (
            Kind::Snippet,
            json!({"snippet":{"name":"One","folder":null,"body":"x","extra":true}}),
        ),
    ] {
        let bytes = serde_json::to_vec(&json!({"version":1,"item":item})).unwrap();
        let error = decode(kind, &bytes).unwrap_err();
        assert!(!format!("{error:?} {error}").contains("hidden-marker"));
    }
    assert!(decode(Kind::Host, INVENTORY.as_bytes()).is_err());
    for input in [
        r#"{"version":2,"item":{"host":{"label":"A","address":"a","port":22}}}"#,
        r#"{"version":1,"item":{"host":{"label":"A","address":"a","port":22}},"extra":1}"#,
        r#"{"version":1,"item":{"host":["A","a",22]}}"#,
        r#"{"version":1,"item":{"host":{"label":"A","address":"a","port":22}}}{}"#,
    ] {
        assert!(decode(Kind::Host, input.as_bytes()).is_err());
    }
}

#[test]
fn keeps_the_maximum_snippet_body_bounded_even_after_json_escaping() {
    let body = "\\".repeat(tauminus_domain::MAX_BODY);
    let export = json!({"version":1,"snippet":{"name":"Full","folder":null,"body":body}});
    let mut plain = encode(Selection::Snippet, &serde_json::to_vec(&export).unwrap()).unwrap();
    let draft = decode(Kind::Snippet, &plain).unwrap();
    assert_eq!(parse(&draft), export["snippet"]);
    plain.resize(MAX_ITEM_BYTES + 1, b' ');
    assert!(decode(Kind::Snippet, &plain).is_err());
}
