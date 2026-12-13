// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Portable companion for an interactive Studio parent. The desktop owns the
//! connection, verifies roles, reviews the batch and runs every worker.
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::time::Duration;

const GUIDE: &str = include_str!("../../../../../docs/studio-workers.md");

fn input() -> Result<Value, String> {
    let mut text = String::new();
    std::io::stdin()
        .take(65537)
        .read_to_string(&mut text)
        .map_err(|_| "Could not read the request.")?;
    if text.len() > 65536 {
        return Err("Shorten the request.".into());
    }
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "Expected one UTF-8 JSON document on stdin. See docs.".to_owned())
}

fn command(args: &[String]) -> Result<Value, String> {
    match args {
        [op] if op == "list" => Ok(json!({"action":op})),
        [op, cli, rest @ ..] if op == "models" && rest.len() <= 1 => {
            Ok(json!({"action":op,"cli":cli,"project":rest.first()}))
        }
        [op, run] if matches!(op.as_str(), "check" | "watch") => Ok(json!({"action":op,"run":run})),
        [op, flag] if op == "run" && flag == "--notify" => {
            Ok(json!({"action":"run","plan":input()?}))
        }
        [op] if op == "run" => Ok(json!({"action":op,"plan":input()?})),
        [op, run, rest @ ..]
            if matches!(op.as_str(), "wait" | "read" | "stop") && rest.len() <= 1 =>
        {
            Ok(json!({"action":op,"run":run,"worker":rest.first()}))
        }
        [op, run, worker] if op == "send" => {
            Ok(json!({"action":op,"run":run,"worker":worker,"message":input()?}))
        }
        _ => Err("Unknown command. See docs.".into()),
    }
}

fn exchange(request: Value) -> Result<Value, String> {
    let session = std::env::var("TAUMINUS_PARENT")
        .map_err(|_| "Open an enabled parent from Tauminus Studio on This computer.")?;
    let (port, grant) = session.split_once(':').ok_or("Invalid Studio session.")?;
    let port = port.parse::<u16>().map_err(|_| "Invalid Studio port.")?;
    let mut stream =
        TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(3))
            .map_err(|_| "This Studio session has ended.")?;
    let error = |_: std::io::Error| "No reply from Studio. Check Runs before retrying.".to_owned();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(error)?;
    stream
        .set_read_timeout(Some(Duration::from_secs(310)))
        .map_err(error)?;
    let body = json!({"grant":grant,"request":request}).to_string();
    if body.len() > 65536 {
        return Err("Shorten the request.".into());
    }
    stream.write_all(body.as_bytes()).map_err(error)?;
    stream.shutdown(std::net::Shutdown::Write).map_err(error)?;
    serde_json::from_reader(stream.take(4 * 1024 * 1024))
        .map_err(|_| "Studio did not return a complete reply. Check Runs before retrying.".into())
}

// A background tool can sleep on a tab-bound notification. Returning from
// that tool wakes the parent CLI without typing into its terminal.
fn invoke(args: &[String]) -> Result<Value, String> {
    let mut response = exchange(command(args)?)?;
    let batch = args.first().is_some_and(|arg| arg == "run")
        && args.get(1).is_some_and(|flag| flag == "--notify");
    if batch {
        let Some(id) = response["run"].as_str().map(str::to_owned) else {
            return Ok(response);
        };
        eprintln!("Tauminus started run {id}");
        response = exchange(json!({"action":"watch","run":id,"batch":true}))?;
    }
    if batch || args.first().is_some_and(|arg| arg == "watch") {
        while response["active"] == true
            && response["messages"].as_array().is_some_and(|messages| {
                messages.is_empty() || (batch && messages.iter().all(|m| m["event"] == "completed"))
            })
        {
            let id = response["run"].as_str().ok_or("Missing run ID")?;
            response = exchange(json!({"action":"watch","run":id,"batch":batch}))?;
        }
    }
    Ok(response)
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "docs" | "--help" | "help" | "-h") {
        println!("{GUIDE}");
        return;
    }
    let result = invoke(&args).unwrap_or_else(|error| json!({"error":error}));
    println!("{result}");
    if result.get("error").is_some() {
        std::process::exit(1);
    }
}
