// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A holder that becomes another release while its program runs.

use sha2::{Digest as _, Sha256};
use tauminus_domain::hold::Upgrade;

use super::*;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where releases are installed, with the one the holders start from.
struct Installed {
    place: Place,
    old: PathBuf,
}

impl Installed {
    fn new() -> Self {
        let place = Place::new();
        let old = install(&place, "old", &std::fs::read(GUARD).unwrap());
        Self { place, old }
    }

    fn start(&self, launch: &Launch) -> Held {
        self.place.start_from(&self.old, launch, &[]).unwrap()
    }

    /// Installs `program` as the release to become.
    fn release(&self, program: &[u8]) -> Upgrade {
        let sha256: [u8; 32] = Sha256::digest(program).into();
        let folder = hex(&sha256[..8]);
        install(&self.place, &folder, program);
        Upgrade {
            version: VERSION.into(),
            sha256,
        }
    }

    /// The same program in another place.
    fn next(&self) -> Upgrade {
        self.release(&std::fs::read(GUARD).unwrap())
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn install(place: &Place, folder: &str, program: &[u8]) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = place.root.join("guard").join(folder);
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("tauminus-guard");
    // Never over one that may run.
    let new = folder.join("new");
    std::fs::write(&new, program).unwrap();
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::rename(&new, &file).unwrap();
    file
}

/// How the process was started last.
fn arguments(pid: u32) -> String {
    let out = Command::new("ps")
        .args(["-o", "args=", "-p", &pid.to_string()])
        .output();
    out.map_or_else(
        |_| {
            let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap();
            String::from_utf8_lossy(&line).replace('\0', " ")
        },
        |out| String::from_utf8(out.stdout).unwrap(),
    )
}

impl Held {
    /// Asks for the release and gives the reason when it does not come.
    fn upgrade(&self, wanted: &Upgrade) -> Result<(), String> {
        let mut client = self.proven(Role::Control);
        client.send(&Frame::Upgrade(wanted.clone()));
        loop {
            match client.next() {
                Some(Frame::UpgradeFailed(reason)) => return Err(reason),
                Some(_) => {}
                None => break,
            }
        }
        eventually("the new release", || {
            arguments(self.pid).contains("hold-resume").then_some(())
        });
        Ok(())
    }

    /// Connects again where `client` stopped.
    fn resume(&self, client: &Client) -> (Client, Attached) {
        let mut next = self.proven(Role::Control);
        next.send(&Frame::Attach(Attach {
            resume: Some(client.offset),
            ..asks(1)
        }));
        let attached = next.attached();
        next.offset = client.offset;
        (next, attached)
    }

    /// What someone who comes now is painted.
    fn painted(&self) -> String {
        let mut client = self.proven(Role::Watch);
        client.send(&Frame::Attach(Attach {
            control: false,
            size: None,
            ..asks(9)
        }));
        assert_eq!(client.attached().resume, Resume::Fresh);
        loop {
            if let Some(Frame::Snapshot { last: true, .. }) = client.next() {
                return String::from_utf8(client.seen).unwrap();
            }
        }
    }
}

#[test]
fn a_running_program_does_not_notice() {
    let installed = Installed::new();
    // Counts without a pause, and writes down what it reads: in the terminal
    // that would come between the numbers. The count must outlast the updates.
    // A connection that closes still holds some 200 KB on Linux, and nothing
    // more would come once it had everything.
    let heard = installed.place.root.join("heard");
    let launch = installed.place.sh(
        "stty -echo; (i=0; while [ $i -lt 200000 ]; do i=$((i+1)); echo \"n$i.\"; done; echo all) & \
         while read -r word; do echo \"$word.\" >> heard; [ \"$word\" = end ] && break; done; wait; exit 7",
    );
    let held = installed.start(&launch);
    let next = installed.next();
    let (mut client, attached) = held.attach();
    let program = attached.pid;
    let mut all = Vec::new();
    for round in 0..4 {
        client.until("n");
        client.type_in(&format!("before{round}\n"));
        held.upgrade(&next).unwrap();
        // What the connection still had, until it closed.
        while client.next().is_some() {}
        let (mut back, attached) = held.resume(&client);
        assert_eq!(
            (attached.pid, attached.resume),
            (program, Resume::Exact),
            "round {round}"
        );
        // The one before the update may not have been read.
        if attached.input < client.seq {
            back.seq = client.seq - 1;
            back.type_in(&format!("before{round}\n"));
        }
        back.type_in(&format!("after{round}\n"));
        all.append(&mut client.seen);
        client = back;
    }
    client.until("all");
    client.type_in("end\n");
    let exit = client.exit();
    assert_eq!((exit.code, exit.signal), (Some(7), None));
    all.append(&mut client.seen);
    // When a terminal's queue is full, macOS writes the return of a line break
    // twice, also without a holder.
    let text = String::from_utf8(all).unwrap().replace("\r\r\n", "\r\n");
    let numbers: Vec<u32> = text
        .lines()
        .filter_map(|line| line.rsplit_once('n')?.1.strip_suffix('.')?.parse().ok())
        .collect();
    let wrong = numbers.iter().zip(1..).find(|&(&got, want)| got != want);
    let near = wrong.map(|(_, want)| {
        let at = text.find(&format!("n{}.", want - 1)).unwrap_or(0);
        text[at..].chars().take(80).collect::<String>()
    });
    assert_eq!((numbers.len(), near), (200_000, None));
    let words = std::fs::read_to_string(heard).unwrap();
    let words: Vec<&str> = words.lines().collect();
    let typed: Vec<String> = (0..4)
        .flat_map(|n| [format!("before{n}."), format!("after{n}.")])
        .chain(["end.".to_owned()])
        .collect();
    assert_eq!(words, typed);
    client.send(&Frame::ExitAck);
    clean(&installed.place, &held);
}

#[test]
fn the_screen_the_scrollback_and_the_modes_come_along() {
    let installed = Installed::new();
    let launch = installed.place.sh(
        "stty -echo; i=0; while [ $i -lt 500 ]; do i=$((i+1)); printf 'line %s \\033[3%sm\u{4e2d}\\033[m\\r\\n' $i $((i%8)); done; \
         printf '\\033]2;a title\\007\\033[?2004h\\033[?1000h\\033[?1006h\\033[5;20r\\033[?1049h\\033[31mfull screen\\033[7;9H'; \
         read -r x; printf '\\033[?1049l'; echo back; read -r x; exit 3",
    );
    let held = installed.start(&launch);
    let (mut client, _) = held.attach();
    client.until("full screen");
    let before = eventually("the whole screen", || {
        let now = held.painted();
        now.contains("[7;9H").then_some(now)
    });
    for _ in 0..3 {
        held.upgrade(&installed.next()).unwrap();
        assert_eq!(held.painted(), before);
    }
    assert!(before.contains("line 1 ") && before.contains("a title") && before.contains("?1006h"));
    let (mut client, _) = held.attach();
    client.type_in("\n");
    client.until("back");
    client.type_in("\n");
    assert_eq!(client.exit().code, Some(3));
}

#[test]
fn keys_nobody_read_yet_come_along() {
    let installed = Installed::new();
    let launch = installed.place.sh(
        "stty raw -echo; echo ready; while [ ! -e go ]; do sleep 0.05; done; head -c 300000 | cksum; exit 0",
    );
    let held = installed.start(&launch);
    let (mut client, _) = held.attach();
    client.until("ready");
    let text = "0123456789abcdefghijklmnopqrst".repeat(10_000);
    for part in text.as_bytes().chunks(30_000) {
        client.type_in(std::str::from_utf8(part).unwrap());
    }
    // It answers this only after it has read what came before.
    client.send(&Frame::InfoRequest);
    while !matches!(client.next(), Some(Frame::Info(_))) {}
    held.upgrade(&installed.next()).unwrap();
    std::fs::write(installed.place.root.join("go"), "").unwrap();
    let (mut client, attached) = held.attach();
    assert_eq!(attached.input, 10);
    let copy = installed.place.root.join("typed");
    std::fs::write(&copy, &text).unwrap();
    let sum = Command::new("sh")
        .arg("-c")
        .arg(format!("cksum < '{}'", copy.display()))
        .output()
        .unwrap();
    let sum = String::from_utf8(sum.stdout).unwrap();
    client.until(sum.trim());
    assert_eq!(client.exit().code, Some(0));
}

#[test]
fn a_program_that_ends_meanwhile_is_still_heard() {
    let installed = Installed::new();
    let next = installed.next();
    for round in 0..40_u32 {
        let wait = f64::from(round) * 0.004;
        // One that has nothing left to say is gone at once, and on macOS it
        // takes its end of the terminal along.
        let script = if round % 2 == 0 {
            format!("sleep {wait}; echo bye; exit {}", 10 + round)
        } else {
            format!("echo bye; sleep {wait}; exit {}", 10 + round)
        };
        let launch = installed.place.sh(&script);
        let held = installed.start(&launch);
        let (client, _) = held.attach();
        // It may be over before the holder is asked.
        let asked = held.upgrade(&next);
        if let Err(reason) = &asked {
            assert_eq!(reason, "its program does not run");
        }
        let mut client = client;
        if asked.is_ok() {
            while client.next().is_some() {}
        }
        let (mut back, _) = held.resume(&client);
        let exit = back.exit();
        assert_eq!(
            exit.code,
            Some(10 + i32::try_from(round).unwrap()),
            "{asked:?}"
        );
        let mut all = client.seen;
        all.append(&mut back.seen);
        assert_eq!(
            String::from_utf8_lossy(&all).matches("bye").count(),
            1,
            "round {round}"
        );
        back.send(&Frame::ExitAck);
        clean(&installed.place, &held);
    }
}

#[test]
fn what_cannot_be_is_refused_and_nothing_changes() {
    let installed = Installed::new();
    let launch = installed
        .place
        .sh("stty -echo; while read -r word; do echo \"got $word\"; done");
    let held = installed.start(&launch);
    let next = installed.next();

    // Before anyone is there to see the program.
    let reason = held.upgrade(&next).unwrap_err();
    assert_eq!(reason, "its program does not run");
    let (mut client, attached) = held.attach();

    let refused = |wanted: &Upgrade, why: &str| {
        let reason = held.upgrade(wanted).unwrap_err();
        assert!(reason.contains(why), "{reason:?} for {why:?}");
    };
    let other = |version: &str| Upgrade {
        version: version.into(),
        ..next.clone()
    };
    refused(&other("0.0.1"), "newer");
    refused(&other("99.0.0"), "says it is");
    refused(&other("../../x"), "not one");
    let missing = Upgrade {
        sha256: [7; 32],
        ..next.clone()
    };
    refused(&missing, "not installed");
    refused(&installed.release(b"no program at all"), "did not take");
    let script = |text: &str| installed.release(format!("#!/bin/sh\n{text}\n").as_bytes());
    refused(&script("exit 1"), "did not take");
    if cfg!(target_os = "macos") {
        // It has five seconds.
        let began = Instant::now();
        refused(&script("exec sleep 60"), "did not take");
        assert!(began.elapsed() < Duration::from_secs(12));
    }

    // Whoever only watches cannot ask, and the connection stays.
    let mut watcher = held.proven(Role::Watch);
    watcher.send(&Frame::Upgrade(next.clone()));
    watcher.send(&Frame::InfoRequest);
    assert!(matches!(watcher.next(), Some(Frame::Info(_))));

    // The connection of the app never noticed.
    client.type_in("still\n");
    client.until("got still");
    assert!(!arguments(held.pid).contains("hold-resume"));
    held.upgrade(&next).unwrap();
    while client.next().is_some() {}
    let (mut client, again) = held.resume(&client);
    assert_eq!((again.pid, again.resume), (attached.pid, Resume::Exact));
    client.type_in("again\n");
    client.until("got again");
}

/// Linux starts the file it checked and not its name, which a script cannot
/// be.
#[cfg(target_os = "macos")]
#[test]
fn a_state_that_is_lost_costs_only_the_screen() {
    let installed = Installed::new();
    let launch = installed
        .place
        .sh("stty -echo; while read -r word; do echo \"got $word\"; done");
    let held = installed.start(&launch);
    let (mut client, attached) = held.attach();
    client.type_in("first\n");
    client.until("got first");
    // It says the state is fine and is gone when it is asked for it.
    let verdict = format!("{{\"version\":\"{VERSION}\",\"refused\":null}}");
    let len = format!("\\{:03o}", verdict.len());
    let guard = GUARD;
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = hold-check ]; then printf '\\1\\0\\0\\0\\0\\0\\0\\0{len}{verdict}' >&0; exec sleep 0.2; fi\nsleep 0.5; exec -a hold-resume '{guard}' \"$@\"\n"
    );
    let forgetful = installed.release(script.as_bytes());
    held.upgrade(&forgetful).unwrap();
    while client.next().is_some() {}
    let (mut client, again) = held.resume(&client);
    assert_eq!((again.pid, again.resume), (attached.pid, Resume::Exact));
    assert_eq!(again.input, 1, "what the program took is not typed again");
    client.type_in("second\n");
    client.until("got second");
    // Someone new gets what came since, and is told that it is not the screen.
    let mut late = held.proven(Role::Control);
    late.send(&Frame::Attach(Attach {
        control: false,
        ..asks(5)
    }));
    assert_eq!(late.attached().resume, Resume::Raw);
    late.until("got second");
    assert!(!late.sees("first"));
}

#[test]
fn nothing_secret_can_be_seen_while_it_changes() {
    let installed = Installed::new();
    let launch = installed.place.sh("echo ready; read -r x");
    let secret = hex(launch.secret.as_bytes());
    let held = installed.start(&launch);
    let (mut client, _) = held.attach();
    client.until("ready");
    held.upgrade(&installed.next()).unwrap();
    let mut command = Command::new("ps");
    let all = command
        .args(["-Eww", "-o", "command=", "-p", &held.pid.to_string()])
        .output();
    if let Ok(all) = all {
        assert!(!String::from_utf8_lossy(&all.stdout).contains(&secret));
    }
    for name in installed.place.files() {
        let path = installed.place.folder().join(&name);
        if path != held.socket {
            let content = std::fs::read(path).unwrap();
            assert!(
                !String::from_utf8_lossy(&content).contains(&secret),
                "{name}"
            );
        }
    }
    assert!(installed.place.record(&held).contains("\"version\""));
}

#[test]
fn a_holder_stays_small_over_many_updates() {
    let installed = Installed::new();
    let launch = installed
        .place
        .sh("stty -echo; while read -r word; do echo \"got $word\"; done");
    let held = installed.start(&launch);
    let next = installed.next();
    let (mut client, _) = held.attach();
    client.type_in("a\n");
    client.until("got a");
    let open = || {
        let out = Command::new("lsof")
            .args(["-p", &held.pid.to_string()])
            .output();
        out.map_or_else(
            |_| std::fs::read_dir(format!("/proc/{}/fd", held.pid)).map_or(0, Iterator::count),
            |out| String::from_utf8_lossy(&out.stdout).lines().count(),
        )
    };
    held.upgrade(&next).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let first = open();
    for _ in 0..15 {
        held.upgrade(&next).unwrap();
    }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(open(), first, "descriptors stay open");
    let children = Command::new("pgrep")
        .args(["-P", &held.pid.to_string()])
        .output();
    if let Ok(children) = children {
        let children = String::from_utf8(children.stdout).unwrap();
        assert_eq!(children.lines().count(), 1, "only the program: {children}");
    }
}
