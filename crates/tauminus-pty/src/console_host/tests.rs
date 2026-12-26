// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The shipped console host: what is refused, and what real terminals do with
//! it. Where a fresh process is needed, this test binary runs itself.

use std::fmt::Debug;
use std::io::Write as _;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use portable_pty::{PtySize, native_pty_system};
use tauminus_app::ports::{PtyLauncher, TerminalEvent, TerminalInput, TerminalStream};
use tauminus_domain::{LocalShell, TerminalSize};
use tracing::field::{Field, Visit};
use windows_sys::Win32::System::Console::{
    ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

use super::*;
use crate::NativePtyLauncher;
use crate::foreground::probe::System as _;
use crate::foreground::windows::Win32;

const HELPER: &str = "TAUMINUS_CONSOLE_HOST_HELPER";
const HELPER_TEST: &str = "console_host::tests::a_helper_program";
const RESOURCES: &str = "TAUMINUS_CONSOLE_HOST_RESOURCES";
const QUERY: &[u8] = b"\x1b]7501;?\x1b\\";
const ANSWER: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";
const WAIT: Duration = Duration::from_secs(20);

/// The resource folder in the repository, laid out as the bundle is.
fn shipped_resources() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate is two folders below the workspace")
        .join("apps")
        .join("desktop")
        .join("src-tauri")
}

/// Picks the shipped host. Every test of this crate that opens a terminal
/// comes through here first.
pub(crate) fn pick_for_tests() {
    static PICKED: OnceLock<()> = OnceLock::new();
    PICKED.get_or_init(|| {
        use_shipped_console_host(&shipped_resources()).expect("the shipped console host is used");
    });
}

/// The pinned names, relative to the folder of the pins.
fn pinned(extension: &str) -> &'static str {
    pins()
        .map(|(_, name)| name)
        .find(|name| name.ends_with(extension))
        .expect("a pinned file")
}

/// A resource folder of its own, with a copy of each shipped file.
fn copy_of_the_resources() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (_, name) in pins() {
        let to = dir.path().join(FOLDER).join(name);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(shipped_resources().join(FOLDER).join(name), to).unwrap();
    }
    dir
}

/// Collects the warnings of one thread.
#[derive(Clone, Default)]
struct Warnings(Arc<Mutex<String>>);

struct Line<'a>(&'a mut String);

impl Visit for Line<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl tracing::Subscriber for Warnings {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() == tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut Line(&mut self.0.lock().unwrap()));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Runs the decision, with `load` in place of the vendored crate, and gives
/// what it logged.
fn decide(
    resources: &Path,
    load: impl FnOnce(&Path) -> io::Result<()>,
) -> (io::Result<Vec<File>>, String) {
    let warnings = Warnings::default();
    let log = Arc::clone(&warnings.0);
    let decided = tracing::subscriber::with_default(warnings, || checked(resources, load));
    let log = log.lock().unwrap().clone();
    (decided, log)
}

/// `resources` is refused for `reason`, the log says so, and nothing is loaded.
fn refused(resources: &Path, reason: &str) {
    let (decided, log) = decide(resources, |dll| panic!("loaded {}", dll.display()));
    let error = decided.expect_err(reason).to_string();
    assert!(error.contains(reason), "{error:?} lacks {reason:?}");
    assert!(
        log.contains(reason) && log.contains("built into Windows"),
        "{log:?}"
    );
}

#[test]
fn the_pins_name_one_library_and_one_host_in_one_folder() {
    let names: Vec<_> = pins().map(|(_, name)| Path::new(name)).collect();
    assert_eq!(names.len(), 2);
    assert_eq!(names[0].parent(), names[1].parent());
    assert!(pinned(".dll").ends_with("/conpty.dll"));
    assert!(pinned(".exe").ends_with("/OpenConsole.exe"));
}

#[test]
fn only_the_windows_bundle_holds_the_console_host() {
    let config = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let windows = config(include_str!(
        "../../../../apps/desktop/src-tauri/tauri.windows.conf.json"
    ));
    assert_eq!(
        windows["bundle"]["resources"][format!("{FOLDER}/")],
        format!("{FOLDER}/")
    );
    // The other systems' bundles read these two only.
    for other in [
        include_str!("../../../../apps/desktop/src-tauri/tauri.conf.json"),
        include_str!("../../../../apps/desktop/src-tauri/tauri.macos.conf.json"),
    ] {
        assert!(!other.contains(FOLDER));
    }
}

#[test]
fn checked_files_are_loaded_and_held_against_change() {
    let dir = copy_of_the_resources();
    let folder = dir.path().join(FOLDER);
    let mut loaded = None;
    let (held, log) = decide(dir.path(), |dll| {
        loaded = Some(dll.to_owned());
        Ok(())
    });
    let held = held.unwrap();
    assert_eq!(log, "");
    let loaded = loaded.expect("the library is handed over");
    assert!(loaded.is_absolute());
    assert_eq!(
        std::fs::canonicalize(&loaded).unwrap(),
        std::fs::canonicalize(folder.join(pinned(".dll"))).unwrap()
    );
    for (_, name) in pins() {
        let file = folder.join(name);
        assert!(std::fs::OpenOptions::new().write(true).open(&file).is_err());
        assert!(std::fs::remove_file(&file).is_err());
        assert!(std::fs::rename(&file, file.with_extension("old")).is_err());
        // Reading, which loading and starting need, stays possible.
        assert!(std::fs::read(&file).is_ok());
    }
    drop(held);
    std::fs::remove_file(folder.join(pinned(".dll"))).unwrap();
}

/// Tauri gives the resource folder canonicalized, as a `\\?\` path.
#[test]
fn a_canonicalized_resource_folder_is_accepted() {
    let dir = copy_of_the_resources();
    let verbatim = std::fs::canonicalize(dir.path()).unwrap();
    assert!(verbatim.to_str().unwrap().starts_with(r"\\?\"));
    let mut loaded = None;
    let (held, log) = decide(&verbatim, |dll| {
        loaded = Some(dll.to_owned());
        Ok(())
    });
    assert!(held.is_ok(), "{log}");
    assert!(loaded.unwrap().is_file());
}

#[test]
fn a_file_with_another_hash_is_refused() {
    for extension in [".dll", ".exe"] {
        let dir = copy_of_the_resources();
        let file = dir.path().join(FOLDER).join(pinned(extension));
        let mut bytes = std::fs::read(&file).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&file, bytes).unwrap();
        let name = file.file_name().unwrap().to_str().unwrap();
        refused(
            dir.path(),
            &format!("{name} does not have the pinned SHA-256"),
        );
    }
}

#[test]
fn a_missing_file_is_refused() {
    for extension in [".dll", ".exe"] {
        let dir = copy_of_the_resources();
        let file = dir.path().join(FOLDER).join(pinned(extension));
        std::fs::remove_file(&file).unwrap();
        refused(dir.path(), file.file_name().unwrap().to_str().unwrap());
    }
}

/// Nothing has loaded the files yet, so only the handles kept stop a change.
#[test]
fn the_files_stay_held_after_the_host_is_picked() {
    let dir = copy_of_the_resources();
    run_helper("held", |command| {
        command.env(RESOURCES, dir.path());
    });
}

/// A file someone can still write to is not one that was checked.
#[test]
fn a_file_open_for_writing_is_refused() {
    let dir = copy_of_the_resources();
    let file = dir.path().join(FOLDER).join(pinned(".exe"));
    let _writer = std::fs::OpenOptions::new().write(true).open(file).unwrap();
    refused(dir.path(), "OpenConsole.exe");
}

#[test]
fn a_relative_path_is_refused() {
    refused(Path::new("."), "is not an absolute path");
    let relative = portable_pty::win::set_conpty_dll(Path::new("conpty.dll"));
    assert!(relative.unwrap_err().to_string().contains("not absolute"));
}

#[test]
fn a_library_the_loader_refuses_is_logged() {
    let dir = copy_of_the_resources();
    let (decided, log) = decide(dir.path(), |_| {
        Err(io::Error::other("too late to name one"))
    });
    assert!(decided.is_err());
    assert!(log.contains("too late to name one"), "{log:?}");
}

fn helper_shell(mode: &str) -> LocalShell {
    LocalShell {
        program: Some(std::env::current_exe().unwrap().to_str().unwrap().into()),
        args: [HELPER_TEST, "--exact", "--nocapture", "--test-threads=1"]
            .map(String::from)
            .to_vec(),
        cwd: None,
        env: vec![(HELPER.into(), mode.into())],
        integration: false,
        typed: false,
    }
}

/// Reads until `done` gives a value, answering as a terminal does the queries
/// a console host starts with.
async fn read_until<T>(
    handle: &mut TerminalStream,
    seen: &mut Vec<u8>,
    done: impl Fn(&[u8]) -> Option<T>,
) -> T {
    let has = |bytes: &[u8], needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    let found = tokio::time::timeout(WAIT, async {
        loop {
            if let Some(value) = done(seen) {
                return Some(value);
            }
            let Some(TerminalEvent::Output(chunk)) = handle.events.recv().await else {
                return None;
            };
            for (query, reply) in [
                (&b"\x1b[6n"[..], &b"\x1b[1;1R"[..]),
                (b"\x1b[c", b"\x1b[?1;2c"),
            ] {
                if has(&chunk, query) {
                    let _ = handle.input.send(TerminalInput::Data(reply.to_vec())).await;
                }
            }
            seen.extend(chunk);
        }
    })
    .await;
    found
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("not seen in {:?}", String::from_utf8_lossy(seen)))
}

/// What a helper printed between `marker` and the `;` after it.
async fn printed(handle: &mut TerminalStream, marker: &str, seen: &mut Vec<u8>) -> String {
    read_until(handle, seen, |output| {
        let text = String::from_utf8_lossy(output);
        let (value, _) = text.split_once(marker)?.1.split_once(';')?;
        Some(value.to_owned())
    })
    .await
}
/// Wide enough that nothing a helper prints wraps.
fn wide() -> TerminalSize {
    TerminalSize::new(400, 24).unwrap()
}

/// The console host built into Windows drops an OSC that arrives as input.
#[tokio::test]
async fn an_answer_to_osc_7501_reaches_the_program_whole() {
    let mut handle = NativePtyLauncher
        .launch(&helper_shell("ask"), wide())
        .unwrap();
    let mut seen = Vec::new();
    read_until(&mut handle, &mut seen, |output| {
        output
            .windows(QUERY.len())
            .any(|w| w == QUERY)
            .then_some(())
    })
    .await;
    handle
        .input
        .send(TerminalInput::Data(ANSWER.to_vec()))
        .await
        .unwrap();
    let got = printed(&mut handle, "GOT=", &mut seen).await;
    assert_eq!(got, hex(ANSWER), "the program read other bytes");
}

#[tokio::test]
async fn the_shipped_open_console_hosts_the_terminal() {
    let mut handle = NativePtyLauncher
        .launch(&helper_shell("host"), wide())
        .unwrap();
    let mut seen = Vec::new();
    let host = printed(&mut handle, "HOST=", &mut seen).await;
    let shipped = shipped_resources().join(FOLDER).join(pinned(".exe"));
    let shipped = shipped.to_str().unwrap().replace('/', "\\");
    assert!(host.eq_ignore_ascii_case(&shipped), "hosted by {host}");
}

/// Quitting leaves no `OpenConsole.exe` behind, not even when nothing closed
/// its terminal.
#[tokio::test]
async fn the_host_ends_with_the_process_that_opened_it() {
    let text = run_helper("orphan", |_| {});
    let pid = text.split_once("PID=").unwrap().1;
    let pid: u32 = pid.split_once(';').unwrap().0.parse().unwrap();
    let system = Win32::default();
    let gone = tokio::time::timeout(WAIT, async {
        while system.inspect(pid, false).is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(gone.is_ok(), "OpenConsole.exe {pid} still runs");
}

/// Opens a terminal, names its host and exits without closing it.
#[expect(
    clippy::print_stdout,
    reason = "the test that runs a helper reads this"
)]
fn orphan() {
    pick_for_tests();
    let mut command = portable_pty::CommandBuilder::new("cmd.exe");
    command.args(["/d", "/q", "/k"]);
    let size = PtySize {
        rows: 24,
        cols: 80,
        pixel_width: 0,
        pixel_height: 0,
    };
    let pair = native_pty_system().openpty(size).unwrap();
    let _shell = pair.slave.spawn_command(command).unwrap();
    let me = std::process::id();
    let host = Win32::default()
        .processes()
        .unwrap()
        .into_iter()
        .find(|p| p.parent == me && p.name.eq_ignore_ascii_case("OpenConsole.exe"))
        .expect("the shipped host is a child of this process");
    println!("PID={};\nCHECKED;", host.pid);
    io::stdout().flush().unwrap();
    // The process ends here, so no destructor runs.
    std::process::exit(0);
}

/// Runs this binary as the helper `mode`, outside any terminal of the test.
#[expect(
    clippy::disallowed_methods,
    reason = "a plain test thread, not a runtime worker: blocking stalls nothing"
)]
fn run_helper(mode: &str, prepare: impl FnOnce(&mut Command)) -> String {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([HELPER_TEST, "--exact", "--nocapture", "--test-threads=1"])
        .env(HELPER, mode);
    prepare(&mut command);
    let output = command.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("CHECKED;"),
        "{}: {text}{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    text.into_owned()
}

#[test]
fn a_conpty_dll_in_the_current_folder_or_on_path_is_never_loaded() {
    let (current, search) = (copy_of_the_resources(), copy_of_the_resources());
    let beside = |dir: &tempfile::TempDir| {
        let dll = dir.path().join(FOLDER).join(pinned(".dll"));
        dll.parent().unwrap().to_owned()
    };
    let mut path = beside(&search).into_os_string();
    path.push(";");
    path.push(std::env::var_os("PATH").unwrap());
    run_helper("unnamed", |command| {
        command.current_dir(beside(&current)).env("PATH", path);
    });
}

#[test]
fn a_library_that_does_not_load_leaves_the_built_in_host() {
    run_helper("broken", |_| {});
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// Prints the query, reads the answer in virtual terminal input mode and
/// prints what arrived.
#[expect(unsafe_code, reason = "console modes have no safe binding")]
fn ask() {
    // SAFETY: the standard handles of this process, and a live mode.
    unsafe {
        let output = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        assert_ne!(GetConsoleMode(output, &raw mut mode), 0);
        let mode = mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        assert_ne!(SetConsoleMode(output, mode), 0);
        // No line input and no echo.
        let input = GetStdHandle(STD_INPUT_HANDLE);
        assert_ne!(SetConsoleMode(input, ENABLE_VIRTUAL_TERMINAL_INPUT), 0);
    }
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut chunk = [0; 256];
        while let Ok(count @ 1..) = io::stdin().read(&mut chunk) {
            if sender.send(chunk[..count].to_vec()).is_err() {
                return;
            }
        }
    });
    let mut stdout = io::stdout();
    stdout.write_all(QUERY).unwrap();
    stdout.flush().unwrap();
    let mut got = Vec::new();
    while !got.ends_with(b"\x1b\\") {
        // A host that drops part of the answer sends no terminator.
        let Ok(chunk) = receiver.recv_timeout(Duration::from_secs(5)) else {
            break;
        };
        got.extend(chunk);
    }
    writeln!(stdout, "GOT={};", hex(&got)).unwrap();
}

/// The library this process loaded under the name `conpty.dll`, if any.
#[expect(unsafe_code, reason = "asks the loader, by a NUL-terminated name")]
fn conpty_is_loaded() -> bool {
    let name: Vec<u16> = "conpty.dll\0".encode_utf16().collect();
    // SAFETY: `name` is NUL-terminated and lives across the call.
    !unsafe { GetModuleHandleW(name.as_ptr()) }.is_null()
}

/// Opens a pseudo console without picking a host, as the vendored crate does.
fn open_unpicked() {
    let size = PtySize {
        rows: 24,
        cols: 80,
        pixel_width: 0,
        pixel_height: 0,
    };
    let pair = native_pty_system().openpty(size).unwrap();
    assert!(!conpty_is_loaded(), "a conpty.dll was loaded");
    drop(pair);
}

#[test]
#[expect(
    clippy::print_stdout,
    reason = "the test that runs a helper reads this"
)]
fn a_helper_program() {
    let Ok(mode) = std::env::var(HELPER) else {
        return;
    };
    match mode.as_str() {
        "ask" => ask(),
        "orphan" => orphan(),
        "held" => {
            let resources = PathBuf::from(std::env::var_os(RESOURCES).unwrap());
            use_shipped_console_host(&resources).unwrap();
            for (_, name) in pins() {
                let file = resources.join(FOLDER).join(name);
                let written = std::fs::OpenOptions::new().write(true).open(&file);
                assert!(written.is_err(), "{name} can be written");
            }
            println!("CHECKED;");
        }
        "host" => {
            let system = Win32::default();
            let own = system.inspect(std::process::id(), false).unwrap();
            let host = system.inspect(own.console.unwrap(), false).unwrap();
            println!("HOST={};", host.image);
        }
        "unnamed" => {
            open_unpicked();
            println!("CHECKED;");
        }
        "broken" => {
            let missing = std::env::temp_dir().join("tauminus-no-such-folder\\conpty.dll");
            portable_pty::win::set_conpty_dll(&missing).unwrap();
            open_unpicked();
            // Too late for another one.
            assert!(portable_pty::win::set_conpty_dll(&missing).is_err());
            println!("CHECKED;");
        }
        other => panic!("unknown helper {other}"),
    }
}
