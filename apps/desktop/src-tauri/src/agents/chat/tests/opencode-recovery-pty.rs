// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] {
        println!("opencode acp\n--session");
        return;
    }
    if !args.is_empty() {
        panic!(
            "{}",
            Command::new("python3").arg("peer.py").args(args).exec()
        );
    }
    // The initial PTY must itself be the held executable and own the receipt fd.
    let config = PathBuf::from(std::env::var_os("OPENCODE_TUI_CONFIG").unwrap());
    let root = config.parent().unwrap();
    let turn = fs::read_to_string("route.json").unwrap();
    let delay = Duration::from_millis(5);
    loop {
        for entry in fs::read_dir(root).unwrap().flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let Some((kind @ ("peek" | "hold"), nonce)) =
                name.to_str().and_then(|n| n.split_once('-'))
            else {
                continue;
            };
            let Ok(mut receipt) = fs::File::create_new(root.join(format!("reply-{nonce}"))) else {
                continue;
            };
            let fd = receipt.as_raw_fd();
            write!(
                receipt,
                "{{\"pid\":{},\"fd\":{fd},{}",
                std::process::id(),
                &turn[1..]
            )
            .unwrap();
            if kind == "hold" {
                while path.exists() {
                    sleep(delay);
                }
            }
        }
        sleep(delay);
    }
}
