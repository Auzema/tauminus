// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! These tests start real processes on a real PTY.

use std::time::Duration;

use super::*;

const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn default_pty_pipeline_bound_is_832_kib_per_stream() {
    let config = tauminus_app::SessionConfig::default();
    let queued = EVENT_QUEUE * READ_BUFFER_BYTES;
    let in_flight = config.watermarks.high() + config.flush_bytes + READ_BUFFER_BYTES;
    let pipeline = queued + 2 * READ_BUFFER_BYTES + config.flush_bytes + in_flight;
    assert_eq!(pipeline, 832 * 1024);
}

#[test]
fn queued_exit_follows_the_complete_final_read() {
    struct Burst {
        next: usize,
        tail: io::Cursor<Vec<u8>>,
        ready: Option<std_mpsc::Sender<()>>,
        delivered: Option<std_mpsc::Sender<()>>,
        resume: std_mpsc::Receiver<()>,
        eof: bool,
    }
    impl Read for Burst {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            assert!(!self.eof, "read past EOF");
            if self.next < EVENT_QUEUE {
                dst[0] = u8::try_from(self.next).unwrap();
                self.next += 1;
                return Ok(1);
            }
            if let Some(ready) = self.ready.take() {
                ready.send(()).unwrap();
            } else if let Some(delivered) = self.delivered.take() {
                // read_loop has queued the preceding chunk. Hold the next
                // OS read until the waiter's exit event has its queue slot.
                delivered.send(()).unwrap();
                self.resume.recv_timeout(TIMEOUT).unwrap();
            }
            let n = self.tail.read(dst)?;
            self.eof = n == 0;
            Ok(n)
        }
    }
    let mut tail = vec![b'a'; 4096];
    tail.extend_from_slice(&[b'b'; 4096]);
    let (ready, final_read) = std_mpsc::channel();
    let (delivered, enqueued) = std_mpsc::channel();
    let (go, resume) = std_mpsc::channel();
    let source = Burst {
        next: 0,
        tail: io::Cursor::new(tail.clone()),
        ready: Some(ready),
        delivered: Some(delivered),
        resume,
        eof: false,
    };
    let (tx, mut rx) = mpsc::channel(EVENT_QUEUE);
    let output = Mutex::new(tx.clone());
    let (drained, done) = std_mpsc::channel();
    let reader = thread::spawn(move || {
        read_loop(Box::new(source), &output, drained, &PtyReadiness::default());
    });
    final_read.recv_timeout(TIMEOUT).unwrap();
    assert!(matches!(
        done.recv_timeout(EXIT_DRAIN),
        Err(std_mpsc::RecvTimeoutError::Timeout)
    ));
    let Some(TerminalEvent::Output(mut received)) = rx.blocking_recv() else {
        panic!("missing first output");
    };
    // Only the reader can refill this slot. Observe its pending output before
    // the waiter gets to send Exited, regardless of thread scheduling.
    enqueued.recv_timeout(TIMEOUT).unwrap();
    let Ok(TerminalEvent::Output(bytes)) = rx.try_recv() else {
        panic!("missing second output");
    };
    received.extend(bytes);
    tx.try_send(TerminalEvent::Exited { code: Some(0) })
        .unwrap();
    go.send(()).unwrap();
    loop {
        let event = rx.try_recv().unwrap();
        match event {
            TerminalEvent::Output(chunk) => received.extend(chunk),
            TerminalEvent::Exited { code: Some(0) } => break,
            other => panic!("unexpected PTY event: {other:?}"),
        }
    }
    drop(rx);
    reader.join().unwrap();
    assert_eq!(received.len(), EVENT_QUEUE + tail.len());
    assert_eq!(&received[..EVENT_QUEUE], &[0, 1, 2, 3]);
    assert_eq!(&received[EVENT_QUEUE..], tail);
}

fn shell(program: &str, args: &[&str]) -> LocalShell {
    LocalShell {
        program: Some(program.into()),
        args: args.iter().map(ToString::to_string).collect(),
        cwd: None,
        env: Vec::new(),
        integration: false,
        typed: false,
    }
}

/// Reads events until the transport reports an exit.
#[cfg(unix)]
async fn collect_until_exit(events: &mut mpsc::Receiver<TerminalEvent>) -> (Vec<u8>, Option<u32>) {
    let mut output = Vec::new();
    let result = tokio::time::timeout(TIMEOUT, async {
        loop {
            match events.recv().await {
                Some(TerminalEvent::Output(chunk)) => output.extend(chunk),
                Some(TerminalEvent::Exited { code }) => return code,
                Some(TerminalEvent::Closed) => return None,
                Some(TerminalEvent::Lost) => panic!("a local shell has no connection to lose"),
                Some(
                    TerminalEvent::Resized(_) | TerminalEvent::Repaint(_) | TerminalEvent::Away(_),
                ) => {}
                None => panic!("event channel closed before exit"),
            }
        }
    })
    .await;
    let code = result.expect("process exits before timeout");
    (output, code)
}

/// Reads events until `needle` appears in the output.
#[cfg(unix)]
async fn read_until(events: &mut mpsc::Receiver<TerminalEvent>, needle: &str) -> String {
    let mut output = Vec::new();
    tokio::time::timeout(TIMEOUT, async {
        while !String::from_utf8_lossy(&output).contains(needle) {
            match events.recv().await {
                Some(TerminalEvent::Output(chunk)) => output.extend(chunk),
                other => panic!("expected {needle:?}, got {other:?} after {output:?}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {needle:?}; got {:?}",
            String::from_utf8_lossy(&output)
        )
    });
    String::from_utf8_lossy(&output).into_owned()
}

#[test]
fn a_directory_removed_after_selection_refuses_the_native_launch() {
    let selected = std::env::temp_dir().join(format!("tauminus-pty-gone-{}", std::process::id()));
    std::fs::create_dir(&selected).unwrap();
    let spec = LocalShell {
        cwd: Some(selected.clone()),
        ..LocalShell::default()
    };
    std::fs::remove_dir(&selected).unwrap();
    let result = NativePtyLauncher.launch(&spec, TerminalSize::default());
    assert!(
        matches!(result, Err(LaunchError::FolderUnavailable { ref path, .. }) if path == &selected),
        "expected the missing folder, got {result:?}"
    );
}

#[test]
fn missing_program_fails_to_launch() {
    let result = NativePtyLauncher.launch(
        &shell("/nonexistent/tauminus-no-such-shell", &[]),
        TerminalSize::default(),
    );
    assert!(
        matches!(result, Err(LaunchError::Spawn { .. })),
        "{result:?}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_refused_pty_releases_descriptors_and_the_next_shell_keeps_its_limit() {
    use std::os::fd::AsRawFd as _;

    // Run with a private limit so other tests can still open files.
    if std::env::var_os("TAUMINUS_TEST_LOW_NOFILE").is_none() {
        let status = tokio::process::Command::new("/bin/sh")
            .args(["-c", r#"ulimit -n 128 && exec "$@" "#, "sh"])
            .arg(std::env::current_exe().unwrap())
            .arg("a_refused_pty_releases_descriptors_and_the_next_shell_keeps_its_limit")
            .env("TAUMINUS_TEST_LOW_NOFILE", "1")
            .status()
            .await
            .unwrap();
        assert!(status.success());
        return;
    }
    child_file_limit(16, 128);
    let mut files: Vec<_> = (0..128)
        .map_while(|_| std::fs::File::open("/dev/null").ok())
        .collect();
    // A program would inherit this one. The shell must not.
    files.pop();
    let inherited = nix::unistd::dup(files[0].as_raw_fd()).unwrap();
    let script = format!("ulimit -n; [ -e /dev/fd/{inherited} ] && echo inherited; exit 0");
    let open =
        || NativePtyLauncher.launch(&shell("/bin/sh", &["-c", &script]), TerminalSize::default());
    assert!(open().is_err());
    files.truncate(files.len() - 64);
    let error = open().unwrap_err();
    assert!(error.to_string().contains("os error 24"), "{error}");
    files.pop();
    let mut stream = open().unwrap();
    let (out, status) = collect_until_exit(&mut stream.events).await;
    assert_eq!(status, Some(0));
    assert_eq!(String::from_utf8_lossy(&out).trim(), "16");
}

#[test]
fn appimage_launcher_variables_do_not_reach_the_shell() {
    let mut command = CommandBuilder::new("sh");
    command.env("APPIMAGE", "/tmp/Tauminus.AppImage");
    command.env("LD_LIBRARY_PATH", "/tmp/.mount/usr/lib");
    command.env("HOME_MARKER", "kept");
    remove_launcher_environment(&mut command);
    assert_eq!(command.get_env("APPIMAGE"), None);
    assert_eq!(command.get_env("LD_LIBRARY_PATH"), None);
    assert!(command.get_env("HOME_MARKER").is_some());
}

#[test]
fn user_library_path_is_kept_outside_appimage() {
    let mut command = CommandBuilder::new("sh");
    command.env_remove("APPIMAGE");
    command.env("LD_LIBRARY_PATH", "/opt/lib");
    remove_launcher_environment(&mut command);
    assert!(command.get_env("LD_LIBRARY_PATH").is_some());
}

/// Only a shell a person types in, on this machine's own process tree, gets
/// a root for the passive observer.
#[test]
fn only_typed_in_local_shells_are_observable() {
    let typed = |program: Option<&str>| LocalShell {
        program: program.map(Into::into),
        args: Vec::new(),
        cwd: None,
        env: Vec::new(),
        integration: true,
        typed: true,
    };
    for program in [
        None,
        Some("powershell.exe"),
        Some(r"C:\Program Files\PowerShell\7\pwsh.exe"),
        Some(r"C:\Windows\System32\cmd.exe"),
        Some(r"C:\Program Files\Git\bin\bash.exe"),
        Some("C:/Program Files/Git/usr/bin/bash.exe"),
        // PowerShell from the Store runs through its alias.
        Some(r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\pwsh.exe"),
        Some("nu.exe"),
    ] {
        assert!(observable(&typed(program)), "{program:?}");
    }
    for program in [
        "wsl.exe",
        r"C:\Windows\System32\wsl.exe",
        r"C:\Windows\System32\bash.exe",
        "C:/Windows/Sysnative/bash.exe",
        r"C:\Windows\SysWOW64\bash.exe",
        // App execution aliases: WSL's bash and wsl, and distro launchers.
        r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\bash.exe",
        r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\wsl.exe",
        r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\ubuntu.exe",
        r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\ubuntu2404.exe",
        r"C:\Users\me\AppData\Local\Microsoft\WindowsApps\debian.exe",
        r"C:\Program Files\WindowsApps\CanonicalGroupLimited.Ubuntu_2404.1.0_x64__79rhkp1fndgsc\ubuntu.exe",
        r"C:\Program Files\WSL\wsl.exe",
        r"C:\Windows\System32\OpenSSH\ssh.exe",
        "mosh-client",
    ] {
        assert!(!observable(&typed(Some(program))), "{program}");
    }
    // On Windows `PATH` finds the bash Windows ships; elsewhere it is the
    // system's own.
    for bare in ["bash", "bash.exe"] {
        assert_eq!(observable(&typed(Some(bare))), !cfg!(windows), "{bare}");
    }
    // With Shell integration off, a typed-in shell is still observed.
    assert!(observable(&LocalShell {
        integration: false,
        ..typed(Some("/usr/bin/bash"))
    }));
    assert!(observable(&LocalShell {
        integration: false,
        ..typed(Some("powershell.exe"))
    }));
    // A transport client or an agent is never typed in, whatever it asks.
    assert!(!observable(&shell("powershell.exe", &[])));
    assert!(!observable(&LocalShell {
        integration: true,
        ..shell("powershell.exe", &[])
    }));
}

#[cfg(unix)]
mod unix {
    use super::*;
    use tauminus_app::ports::{OutputSink, SinkClosed};
    use tauminus_app::{
        DeviceAccess, DeviceAuthorizer, DeviceSession, DeviceSessionError, LocalShells,
        SessionConfig, SessionError, SessionManager,
    };
    use tauminus_domain::SessionId;

    struct Desktop;
    impl OutputSink for Desktop {
        fn send_output(&self, _: u64, _: Vec<u8>) -> Result<(), SinkClosed> {
            Ok(())
        }
        fn send_exit(&self, _: Option<u32>) {}
    }

    async fn read_line(device: &mut DeviceSession, mut bytes: Vec<u8>) -> String {
        tokio::time::timeout(TIMEOUT, async {
            while !bytes.ends_with(b"\n") {
                bytes.extend_from_slice(&device.next_output().await.unwrap());
            }
        })
        .await
        .expect("the running shell reported a line");
        String::from_utf8(bytes).unwrap().trim_end().to_owned()
    }

    #[tokio::test]
    async fn recovered_device_control_reaches_the_same_native_pty() {
        #[derive(Debug)]
        struct Authorized(SessionId);
        impl DeviceAuthorizer for Authorized {
            fn with_access(
                &self,
                connection: u64,
                session: SessionId,
                visit: &mut dyn FnMut(DeviceAccess),
            ) {
                if session == self.0 && matches!(connection, 1 | 2) {
                    visit(DeviceAccess::MayTakeControl);
                }
            }
        }

        let manager = Arc::new(SessionManager::new(SessionConfig::default()));
        let shells = LocalShells::new(Arc::new(NativePtyLauncher), Arc::clone(&manager));
        let script = "stty -echo || exit 1; echo ready; while IFS= read -r line; do printf '%s %s ' \"$$\" \"$line\"; stty size; done";
        let id = shells
            .open(
                &shell("/bin/sh", &["-c", script]),
                TerminalSize::default(),
                Desktop,
            )
            .unwrap();
        manager
            .set_device_authorizer(Arc::new(Authorized(id)))
            .unwrap();
        let (tail, mut first) = manager.attach_authorized_device(1, id).unwrap();
        assert_eq!(read_line(&mut first, tail).await, "ready");
        first.take_control().unwrap();
        let (_, mut second) = manager.attach_authorized_device(2, id).unwrap();

        // A refresh must keep the holder's lease. Observe both operations at the child.
        assert!(first.recover_output().unwrap().ends_with(b"ready\r\n"));
        first
            .resize(TerminalSize::new(83, 27).unwrap())
            .await
            .unwrap();
        first.write(b"first\n".to_vec()).await.unwrap();
        let report = read_line(&mut second, Vec::new()).await;
        let pid = report
            .strip_suffix(" first 27 83")
            .expect("child saw input and size")
            .parse::<u32>()
            .unwrap();
        assert_ne!(pid, 0);

        second.take_control().unwrap();
        let tail = first.recover_output().unwrap();
        assert!(String::from_utf8(tail).unwrap().contains(&report));
        assert!(matches!(
            first.write(b"old\n".to_vec()).await,
            Err(DeviceSessionError::Session(SessionError::Watching))
        ));
        assert!(matches!(
            first.resize(TerminalSize::default()).await,
            Err(DeviceSessionError::Session(SessionError::Watching))
        ));
        second
            .resize(TerminalSize::new(71, 19).unwrap())
            .await
            .unwrap();
        second.write(b"second\n".to_vec()).await.unwrap();
        assert_eq!(
            read_line(&mut first, Vec::new()).await,
            format!("{pid} second 19 71")
        );
        manager.close_and_wait(id).await.unwrap();
    }

    #[tokio::test]
    async fn queued_device_operations_need_control_at_the_native_writer() {
        use tauminus_domain::SessionMeta;

        #[derive(Debug)]
        struct Rights(Mutex<bool>);
        impl DeviceAuthorizer for Rights {
            fn with_access(
                &self,
                connection: u64,
                _: SessionId,
                visit: &mut dyn FnMut(DeviceAccess),
            ) {
                let authorized = self.0.lock().unwrap();
                match connection {
                    1 if *authorized => visit(DeviceAccess::MayTakeControl),
                    2 => visit(DeviceAccess::Watch),
                    _ => {}
                }
            }
        }

        let manager = Arc::new(SessionManager::new(SessionConfig::default()));
        let rights = Arc::new(Rights(Mutex::new(true)));
        manager.set_device_authorizer(rights.clone()).unwrap();
        let size = TerminalSize::new(80, 24).unwrap();
        let script = "stty -echo || exit 1; echo ready; while IFS= read -r line; do printf '%s ' \"$line\"; stty size; done";
        let mut stream = NativePtyLauncher
            .launch(&shell("/bin/sh", &["-c", script]), size)
            .unwrap();
        let (input, mut queued) = mpsc::channel(4);
        let native = std::mem::replace(&mut stream.input, input);
        let id = manager.attach(
            manager.reserve().unwrap(),
            stream,
            Desktop,
            SessionMeta::local(),
        );
        let (tail, mut viewer) = manager.attach_authorized_device(2, id).unwrap();
        assert_eq!(read_line(&mut viewer, tail).await, "ready");
        let (_, mut controller) = manager.attach_authorized_device(1, id).unwrap();
        controller.take_control().unwrap();
        controller.write(b"old\n".to_vec()).await.unwrap();
        controller
            .resize(TerminalSize::new(99, 33).unwrap())
            .await
            .unwrap();
        *rights.0.lock().unwrap() = false;
        for _ in 0..2 {
            native.send(queued.recv().await.unwrap()).await.unwrap();
        }
        // A line behind both operations witnesses the native writer's progress and dimensions.
        native
            .send(TerminalInput::Text("ready\n".into()))
            .await
            .unwrap();
        assert_eq!(read_line(&mut viewer, Vec::new()).await, "ready 24 80");
        manager.take_local_control(id).unwrap();
        manager.write(id, b"local\n".to_vec()).await.unwrap();
        native.send(queued.recv().await.unwrap()).await.unwrap();
        assert_eq!(read_line(&mut viewer, Vec::new()).await, "local 24 80");
        manager.close_and_wait(id).await.unwrap();
    }

    #[test]
    fn a_zero_first_pty_write_reports_write_zero_without_sending_a_tail() {
        struct ZeroOnce(bool);
        impl Write for ZeroOnce {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(if std::mem::take(&mut self.0) {
                    0
                } else {
                    bytes.len()
                })
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let guard = InputDelivery::controller_for_test(|effect| {
            effect();
            true
        });
        let readiness = PtyReadiness {
            descriptor: Some(Arc::new(std::fs::File::open("/dev/null").unwrap().into())),
        };
        let error =
            write_input(&mut ZeroOnce(true), b"peer", Some(&guard), &readiness).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    }

    #[test]
    fn a_pty_write_that_encounters_backpressure_rechecks_its_controller() {
        struct FullOnce {
            full: bool,
            sent: Vec<u8>,
        }
        impl Write for FullOnce {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if std::mem::take(&mut self.full) {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                self.sent.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let first = std::sync::atomic::AtomicBool::new(true);
        let guard = InputDelivery::controller_for_test(move |effect| {
            let granted = first.swap(false, std::sync::atomic::Ordering::AcqRel);
            if granted {
                effect();
            }
            granted
        });
        let readiness = PtyReadiness {
            descriptor: Some(Arc::new(std::fs::File::open("/dev/null").unwrap().into())),
        };
        let mut writer = FullOnce {
            full: true,
            sent: Vec::new(),
        };
        write_input(&mut writer, b"peer", Some(&guard), &readiness).unwrap();
        write_input(&mut writer, b"local", None, &readiness).unwrap();
        assert_eq!(writer.sent, b"local");
    }

    #[tokio::test]
    async fn reports_output_and_exit_code() {
        let mut handle = NativePtyLauncher
            .launch(
                &shell("/bin/sh", &["-c", "printf hello; exit 7"]),
                TerminalSize::default(),
            )
            .unwrap();
        let (output, code) = collect_until_exit(&mut handle.events).await;
        assert_eq!(String::from_utf8_lossy(&output), "hello");
        assert_eq!(code, Some(7));
    }

    #[tokio::test]
    async fn input_reaches_the_shell() {
        let mut handle = NativePtyLauncher
            .launch(
                &shell("/bin/sh", &["-c", "read line; echo got:$line"]),
                TerminalSize::default(),
            )
            .unwrap();
        handle
            .input
            .send(TerminalInput::Data(b"ping\n".to_vec()))
            .await
            .unwrap();
        read_until(&mut handle.events, "got:ping").await;
    }

    #[tokio::test]
    async fn initial_size_and_resize_are_visible_to_the_shell() {
        let size = TerminalSize::new(100, 30).unwrap();
        let mut handle = NativePtyLauncher
            .launch(
                &shell("/bin/sh", &["-c", "stty size; read x; stty size"]),
                size,
            )
            .unwrap();
        read_until(&mut handle.events, "30 100").await;

        let resized = TerminalSize::new(132, 40).unwrap();
        handle
            .input
            .send(TerminalInput::Resize(resized))
            .await
            .unwrap();
        let applied = tokio::time::timeout(TIMEOUT, async {
            loop {
                match handle.events.recv().await {
                    Some(TerminalEvent::Resized(size)) => return size,
                    Some(TerminalEvent::Output(_)) => {}
                    event => panic!("PTY ended before its resize acknowledgement: {event:?}"),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(applied, resized);
        handle
            .input
            .send(TerminalInput::Data(b"\n".to_vec()))
            .await
            .unwrap();
        read_until(&mut handle.events, "40 132").await;
    }

    #[tokio::test]
    async fn terminate_kills_a_running_shell() {
        let mut handle = NativePtyLauncher
            .launch(
                &shell("/bin/sh", &["-c", "echo ready; sleep 60"]),
                TerminalSize::default(),
            )
            .unwrap();
        read_until(&mut handle.events, "ready").await;
        handle.terminator.terminate();
        let (_, code) = collect_until_exit(&mut handle.events).await;
        assert_ne!(code, Some(0), "killed shell does not report success");
    }

    #[tokio::test]
    async fn dropping_the_terminator_kills_the_shell() {
        let TerminalStream {
            input,
            mut events,
            terminator,
        } = NativePtyLauncher
            .launch(
                &shell("/bin/sh", &["-c", "echo ready; sleep 60"]),
                TerminalSize::default(),
            )
            .unwrap();
        read_until(&mut events, "ready").await;
        drop(terminator);
        collect_until_exit(&mut events).await;
        drop(input);
    }

    #[tokio::test]
    async fn terminate_works_while_the_writer_is_blocked() {
        // `sleep` never reads stdin, so 4 MiB of input fills the PTY buffer and
        // blocks the writer thread. Termination must not wait behind it.
        let mut handle = NativePtyLauncher
            .launch(
                &shell("/bin/sh", &["-c", "echo ready; sleep 60"]),
                TerminalSize::default(),
            )
            .unwrap();
        read_until(&mut handle.events, "ready").await;
        for _ in 0..64 {
            if handle
                .input
                .try_send(TerminalInput::Data(vec![b'a'; 64 * 1024]))
                .is_err()
            {
                break;
            }
        }
        handle.terminator.terminate();
        collect_until_exit(&mut handle.events).await;
    }

    #[tokio::test]
    async fn kill_ends_a_shell_that_ignores_hangup() {
        let mut handle = NativePtyLauncher
            .launch(
                &shell(
                    "/bin/sh",
                    &["-c", "trap '' HUP; echo ready; while :; do sleep 1; done"],
                ),
                TerminalSize::default(),
            )
            .unwrap();
        read_until(&mut handle.events, "ready").await;
        handle.terminator.terminate();
        let hung_up = tokio::time::timeout(
            Duration::from_millis(500),
            collect_until_exit(&mut handle.events),
        )
        .await;
        assert!(
            hung_up.is_err(),
            "SIGHUP is ignored, so the shell keeps running"
        );

        handle.terminator.kill();
        let (_, code) = collect_until_exit(&mut handle.events).await;
        assert_eq!(code, None, "killed by a signal");
    }

    #[tokio::test]
    async fn session_ends_when_the_shell_exits_even_if_a_job_holds_the_pty() {
        // The background job keeps the PTY open for 30 s after the shell exits.
        let mut handle = NativePtyLauncher
            .launch(
                &shell(
                    "/bin/sh",
                    &["-c", "nohup sleep 30 >/dev/null 2>&1 & echo bye; exit 4"],
                ),
                TerminalSize::default(),
            )
            .unwrap();
        let started = std::time::Instant::now();
        let (output, code) = collect_until_exit(&mut handle.events).await;
        assert_eq!(code, Some(4));
        assert!(String::from_utf8_lossy(&output).contains("bye"));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "exit is not held back by EOF"
        );
        handle.terminator.kill();
    }

    #[tokio::test]
    async fn terminator_does_nothing_after_the_shell_is_reaped() {
        let mut handle = NativePtyLauncher
            .launch(
                &shell("/bin/sh", &["-c", "exit 0"]),
                TerminalSize::default(),
            )
            .unwrap();
        collect_until_exit(&mut handle.events).await;
        // The pid is released now; these must not signal anything.
        handle.terminator.terminate();
        handle.terminator.kill();
    }

    #[tokio::test]
    async fn sets_term_for_full_color_programs() {
        let mut handle = NativePtyLauncher
            .launch(
                &shell(
                    "/bin/sh",
                    &["-c", "printf '%s %s' \"$TERM\" \"$COLORTERM\""],
                ),
                TerminalSize::default(),
            )
            .unwrap();
        let (output, _) = collect_until_exit(&mut handle.events).await;
        assert_eq!(String::from_utf8_lossy(&output), "xterm-256color truecolor");
    }

    #[tokio::test]
    async fn runs_in_requested_working_directory() {
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let mut spec = shell("/bin/sh", &["-c", "pwd -P"]);
        spec.cwd = Some(dir.clone());
        let mut handle = NativePtyLauncher
            .launch(&spec, TerminalSize::default())
            .unwrap();
        let (output, _) = collect_until_exit(&mut handle.events).await;
        assert_eq!(
            String::from_utf8_lossy(&output).trim(),
            dir.to_string_lossy()
        );
    }

    #[tokio::test]
    async fn large_output_arrives_complete() {
        // 4 MiB through a 1 MiB queue: the reader must block and resume.
        let mut handle = NativePtyLauncher
            .launch(
                &shell("/bin/sh", &["-c", "head -c 4194304 /dev/zero | tr '\\0' x"]),
                TerminalSize::default(),
            )
            .unwrap();
        let (output, code) = collect_until_exit(&mut handle.events).await;
        assert_eq!(code, Some(0));
        assert_eq!(output.len(), 4 * 1024 * 1024);
        assert!(output.iter().all(|&b| b == b'x'));
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use super::*;
    use tauminus_app::ports::ForegroundAgent;

    /// Copies a system program's bytes under another name. The copy keeps
    /// Apple's signature for its old path, and the kernel kills it on launch,
    /// so it is signed ad hoc. Only the bytes are copied: `codesign` can fail
    /// on extended attributes that `fs::copy` carries over.
    async fn copy_as(program: &str, to: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(to, std::fs::read(program).unwrap()).unwrap();
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755)).unwrap();
        let signed = tokio::process::Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(to)
            .output()
            .await
            .unwrap();
        assert!(signed.status.success(), "{signed:?}");
    }

    struct Shell {
        terminator: Arc<Box<dyn Terminator>>,
        input: mpsc::Sender<TerminalInput>,
        events: mpsc::Receiver<TerminalEvent>,
        output: Vec<u8>,
    }

    impl Shell {
        fn start() -> Self {
            let handle = NativePtyLauncher
                .launch(&shell("/bin/sh", &["-i"]), TerminalSize::default())
                .unwrap();
            Self {
                terminator: Arc::new(handle.terminator),
                input: handle.input,
                events: handle.events,
                output: Vec::new(),
            }
        }

        async fn type_line(&self, line: &str) {
            let line = format!("{line}\r").into_bytes();
            self.input.send(TerminalInput::Data(line)).await.unwrap();
        }

        fn drain(&mut self) {
            while let Ok(event) = self.events.try_recv() {
                if let TerminalEvent::Output(chunk) = event {
                    self.output.extend(chunk);
                }
            }
        }

        /// Waits until the output holds `marker` twice: once echoed with the
        /// command line, once printed by the command.
        async fn printed(&mut self, marker: &str) {
            let seen = tokio::time::timeout(TIMEOUT, async {
                loop {
                    self.drain();
                    if String::from_utf8_lossy(&self.output)
                        .matches(marker)
                        .count()
                        >= 2
                    {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await;
            assert!(
                seen.is_ok(),
                "no {marker}: {}",
                String::from_utf8_lossy(&self.output)
            );
        }

        async fn probe(&self) -> Foreground {
            let probe = Arc::clone(&self.terminator);
            tokio::task::spawn_blocking(move || probe.foreground())
                .await
                .unwrap()
        }

        /// Waits until the foreground probe reports `want`.
        async fn shows(&mut self, want: Foreground) {
            let mut last = Foreground::Idle;
            let seen = tokio::time::timeout(TIMEOUT, async {
                loop {
                    self.drain();
                    last = self.probe().await;
                    if last == want {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await;
            assert!(seen.is_ok(), "wanted {want:?}, last saw {last:?}");
        }

        /// Ctrl+C ends the program and the shell takes the terminal back.
        async fn interrupt(&mut self) {
            self.input.send(TerminalInput::Data(vec![3])).await.unwrap();
            self.shows(Foreground::Idle).await;
        }
    }

    impl Drop for Shell {
        fn drop(&mut self) {
            self.terminator.kill();
        }
    }

    fn quoted(path: &Path) -> String {
        format!("'{}'", path.display())
    }

    /// A command typed in an interactive shell gets its own foreground group,
    /// and its executable's name alone marks an agent.
    #[tokio::test]
    async fn a_typed_agent_is_identified_from_its_own_executable() {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex");
        copy_as("/bin/sleep", &codex).await;
        let mut shell = Shell::start();
        shell.shows(Foreground::Idle).await;
        shell.type_line(&format!("{} 30", quoted(&codex))).await;
        shell.shows(Foreground::Agent(ForegroundAgent::Codex)).await;
        shell.interrupt().await;
    }

    /// Once a lookalike program has certainly started, it only shows that
    /// something runs.
    #[tokio::test]
    async fn a_lookalike_name_is_only_running() {
        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join("codex-notes");
        copy_as("/bin/sleep", &notes).await;
        let mut shell = Shell::start();
        shell.shows(Foreground::Idle).await;
        // The marker prints before the shell starts the program; the pause
        // covers the shell's fork and exec.
        shell
            .type_line(&format!("echo lookalike-ready; {} 30", quoted(&notes)))
            .await;
        shell.printed("lookalike-ready").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        for _ in 0..5 {
            assert_eq!(shell.probe().await, Foreground::Running);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        shell.interrupt().await;
    }

    /// An interpreter named like Node with an agent script under `bin` is read
    /// through the kernel's real argument buffer.
    #[tokio::test]
    async fn an_interpreter_running_an_installed_agent_script_is_identified() {
        let dir = tempfile::tempdir().unwrap();
        let node = dir.path().join("node");
        copy_as("/bin/bash", &node).await;
        let bin: PathBuf = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let script = bin.join("codex");
        // The trailing command keeps bash from replacing itself with sleep.
        std::fs::write(&script, "sleep 30\n:\n").unwrap();
        let mut shell = Shell::start();
        shell.shows(Foreground::Idle).await;
        shell
            .type_line(&format!("{} {}", quoted(&node), quoted(&script)))
            .await;
        shell.shows(Foreground::Agent(ForegroundAgent::Codex)).await;
        shell.interrupt().await;
    }

    /// With an empty `argv[0]`, the interpreter runs its first argument, here
    /// commands from the terminal, and the agent script after it is only an
    /// operand. Counting from the wrong argument would take it for the script.
    #[tokio::test]
    async fn an_empty_first_argument_does_not_shift_the_script() {
        let dir = tempfile::tempdir().unwrap();
        let node = dir.path().join("node");
        copy_as("/bin/bash", &node).await;
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let script = bin.join("codex");
        std::fs::write(&script, "sleep 30\n:\n").unwrap();
        let mut shell = Shell::start();
        shell.shows(Foreground::Idle).await;
        shell
            .type_line(&format!(
                "echo empty-ready; (exec -a '' {} /dev/stdin {})",
                quoted(&node),
                quoted(&script)
            ))
            .await;
        shell.printed("empty-ready").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        for _ in 0..5 {
            assert_eq!(shell.probe().await, Foreground::Running);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        shell.interrupt().await;
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use tauminus_app::ports::TestOutcome;

    /// MSYS2's and Cygwin's profile stay in the folder asked for only when
    /// told to; other shells are not told anything.
    #[test]
    fn a_posix_shell_port_is_told_to_stay_in_its_folder() {
        let at = |program: &str, cwd: Option<&str>| {
            let mut spec = shell(program, &["-l"]);
            spec.cwd = cwd.map(Into::into);
            command_for(&spec)
                .get_env("CHERE_INVOKING")
                .map(|v| v.to_string_lossy().into_owned())
        };
        assert_eq!(
            at(r"C:\msys64\usr\bin\bash.exe", Some(r"C:\work")),
            Some("1".into())
        );
        assert_eq!(
            at(r"C:\cygwin64\bin\ZSH.EXE", Some(r"C:\work")),
            Some("1".into())
        );
        assert_eq!(at(r"C:\msys64\usr\bin\bash.exe", None), None);
        assert_eq!(at("powershell.exe", Some(r"C:\work")), None);
    }

    /// What a command typed in the shell runs shows as its foreground,
    /// which is how a plain shell running `claude` gets Claude Code's mark.
    #[tokio::test]
    async fn an_ordinary_child_reports_activity_without_a_program_name() {
        let mut handle = NativePtyLauncher
            .launch(
                &shell("cmd.exe", &["/D", "/Q", "/C", "ping -n 30 127.0.0.1 >NUL"]),
                TerminalSize::default(),
            )
            .unwrap();
        let terminator = Arc::new(handle.terminator);
        let seen = tokio::time::timeout(TIMEOUT, async {
            loop {
                if let Ok(Some(TerminalEvent::Output(chunk))) =
                    tokio::time::timeout(Duration::from_millis(100), handle.events.recv()).await
                    && chunk.windows(4).any(|w| w == b"\x1b[6n")
                {
                    let _ = handle
                        .input
                        .send(TerminalInput::Data(b"\x1b[1;1R".to_vec()))
                        .await;
                }
                let probe = Arc::clone(&terminator);
                let state = tokio::task::spawn_blocking(move || probe.foreground())
                    .await
                    .unwrap();
                if state != Foreground::Idle {
                    return state;
                }
            }
        })
        .await
        .expect("ping shows in front of the shell");
        assert_eq!(seen, Foreground::Running);
        terminator.kill();
    }

    /// A launcher can start the app ignoring Ctrl+C, which its shells would
    /// inherit. Ctrl+C typed in the terminal still stops the running program.
    #[tokio::test]
    #[expect(
        unsafe_code,
        reason = "the test starts ignoring Ctrl+C, as the app's launcher can"
    )]
    async fn ctrl_c_stops_a_program_even_when_the_app_was_started_ignoring_it() {
        // SAFETY: a null handler with TRUE only sets this process's
        // ignore-Ctrl+C flag; no callback is registered.
        unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 1) };
        let mut handle = NativePtyLauncher
            .launch(&shell("cmd.exe", &["/D", "/Q"]), TerminalSize::default())
            .unwrap();
        let mut seen = Vec::new();
        let mut started = false;
        let mut interrupted_at = None;
        let stopped = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let Some(TerminalEvent::Output(chunk)) = handle.events.recv().await else {
                    panic!("the shell ended: {}", String::from_utf8_lossy(&seen));
                };
                if chunk.windows(4).any(|w| w == b"\x1b[6n") {
                    let _ = handle
                        .input
                        .send(TerminalInput::Data(b"\x1b[1;1R".to_vec()))
                        .await;
                }
                seen.extend(chunk);
                let text = String::from_utf8_lossy(&seen).into_owned();
                if !started && text.contains('>') {
                    started = true;
                    let ping = b"ping -n 30 127.0.0.1\r".to_vec();
                    handle.input.send(TerminalInput::Data(ping)).await.unwrap();
                } else if interrupted_at.is_none() && text.matches("Reply from").count() >= 2 {
                    interrupted_at = Some(seen.len());
                    let ctrl_c = TerminalInput::Data(vec![3]);
                    handle.input.send(ctrl_c).await.unwrap();
                } else if let Some(at) = interrupted_at
                    && String::from_utf8_lossy(&seen[at..]).contains("Control-C")
                {
                    break;
                }
            }
        })
        .await;
        handle.terminator.kill();
        assert!(
            stopped.is_ok(),
            "ping went on after Ctrl+C: {}",
            String::from_utf8_lossy(&seen)
        );
    }

    #[tokio::test]
    async fn an_idle_conpty_accepts_guarded_input() {
        let mut handle = NativePtyLauncher
            .launch(&shell("cmd.exe", &["/D", "/Q"]), TerminalSize::default())
            .unwrap();
        let (guard, outcome) = InputDelivery::for_test(|| true);
        handle
            .input
            .send(TerminalInput::Pending(
                Box::new(TerminalInput::Text("exit 37\r".into())),
                guard,
            ))
            .await
            .unwrap();
        let (_, code) = collect_answering_cursor_queries(&mut handle).await;
        assert_eq!(code, Some(37));
        assert_eq!(outcome.recv_timeout(TIMEOUT).unwrap(), TestOutcome::Sent);
    }

    #[test]
    fn a_full_windows_input_pipe_never_delivers_a_busy_interrupt_after_drain() {
        let mut pipe = filedescriptor::Pipe::new().unwrap();
        portable_pty::win::conpty::set_pipe_nowait(&pipe.write).unwrap();
        let readiness = PtyReadiness { immediate: true };
        let (admitted, outcome) = InputDelivery::for_test(|| true);
        write_input(&mut pipe.write, b"a", Some(&admitted), &readiness).unwrap();
        assert_eq!(outcome.recv_timeout(TIMEOUT).unwrap(), TestOutcome::Sent);
        let mut filled = 0;
        loop {
            let n = pipe.write.write(&[b'm'; 1024]).unwrap();
            if n == 0 {
                break;
            }
            filled += n;
        }
        while pipe.write.write(b"m").unwrap() == 1 {
            filled += 1;
        }
        assert!(filled > 0);
        for byte in [b'x', 3] {
            let (guard, outcome) = InputDelivery::for_test(|| true);
            write_input(&mut pipe.write, &[byte], Some(&guard), &readiness).unwrap();
            assert_eq!(outcome.recv_timeout(TIMEOUT).unwrap(), TestOutcome::Busy);
        }
        let drain = thread::spawn(move || {
            let mut initial = vec![0; filled + 1];
            pipe.read.read_exact(&mut initial).unwrap();
            assert_eq!(initial[0], b'a');
            assert!(initial[1..].iter().all(|byte| *byte == b'm'));
            let mut tail = Vec::new();
            pipe.read.read_to_end(&mut tail).unwrap();
            tail
        });
        write_input(&mut pipe.write, b"tail", Some(&admitted), &readiness).unwrap();
        let (stale, outcome) = InputDelivery::for_test(|| false);
        write_input(&mut pipe.write, b"x", Some(&stale), &readiness).unwrap();
        assert_eq!(outcome.recv_timeout(TIMEOUT).unwrap(), TestOutcome::Refused);
        write_input(&mut pipe.write, b"end", None, &readiness).unwrap();
        drop(pipe.write);
        assert_eq!(drain.join().unwrap(), b"tailend");
    }

    #[test]
    fn cmd_refuses_a_unc_working_directory_for_explicit_and_default_shells() {
        for folder in [r"\\server\share\project", r"\\?\UNC\server\share\project"] {
            let mut explicit = CommandBuilder::new(r"C:\Windows\System32\CMD.EXE");
            explicit.cwd(folder);
            assert!(matches!(
                check_cmd_working_directory(&explicit),
                Err(LaunchError::FolderUnavailable { .. })
            ));
            let mut default = CommandBuilder::new_default_prog();
            default.cwd(folder);
            default.env("ComSpec", "cmd.exe");
            assert!(matches!(
                check_cmd_working_directory(&default),
                Err(LaunchError::FolderUnavailable { .. })
            ));
            default.env("ComSpec", "pwsh.exe");
            assert!(check_cmd_working_directory(&default).is_ok());
            explicit.cwd(r"C:\local");
            assert!(check_cmd_working_directory(&explicit).is_ok());
        }
    }

    /// `ConPTY` asks for the cursor position (`ESC[6n`) at startup and holds the
    /// client until the terminal answers. xterm.js answers in the app; here the
    /// test plays the terminal.
    async fn collect_answering_cursor_queries(
        handle: &mut TerminalStream,
    ) -> (Vec<u8>, Option<u32>) {
        let mut output = Vec::new();
        let code = tokio::time::timeout(TIMEOUT, async {
            loop {
                match handle.events.recv().await {
                    Some(TerminalEvent::Output(chunk)) => {
                        if chunk.windows(4).any(|w| w == b"\x1b[6n") {
                            handle
                                .input
                                .send(TerminalInput::Data(b"\x1b[1;1R".to_vec()))
                                .await
                                .expect("pty accepts input");
                        }
                        output.extend(chunk);
                    }
                    Some(TerminalEvent::Exited { code }) => return code,
                    Some(TerminalEvent::Closed) => return None,
                    Some(TerminalEvent::Lost) => panic!("a local shell has no connection to lose"),
                    Some(
                        TerminalEvent::Resized(_)
                        | TerminalEvent::Repaint(_)
                        | TerminalEvent::Away(_),
                    ) => {}
                    None => panic!("event channel closed before exit"),
                }
            }
        })
        .await
        .expect("process exits before timeout");
        (output, code)
    }

    #[tokio::test]
    async fn reports_output_and_exit_code() {
        let mut handle = NativePtyLauncher
            .launch(
                &shell("cmd.exe", &["/C", "echo hello && exit 7"]),
                TerminalSize::default(),
            )
            .unwrap();
        let (output, code) = collect_answering_cursor_queries(&mut handle).await;
        assert!(String::from_utf8_lossy(&output).contains("hello"));
        assert_eq!(code, Some(7));
    }

    #[tokio::test]
    async fn runs_in_requested_working_directory() {
        let directory = std::env::temp_dir().join(format!("tauminus cwd {}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let mut spec = shell("cmd.exe", &["/D", "/C", "cd"]);
        spec.cwd = Some(directory.clone());
        let mut handle = NativePtyLauncher
            .launch(&spec, TerminalSize::default())
            .unwrap();
        let (output, code) = collect_answering_cursor_queries(&mut handle).await;
        std::fs::remove_dir(&directory).unwrap();
        assert_eq!(code, Some(0));
        assert!(String::from_utf8_lossy(&output).contains(directory.to_str().unwrap()));
    }

    /// An interactive cmd.exe prints its prompt only once the cursor query is
    /// answered; the app's input path must not drop that answer.
    #[tokio::test]
    async fn an_interactive_shell_prompts_after_the_cursor_query_is_answered() {
        let mut handle = NativePtyLauncher
            .launch(&shell("cmd.exe", &[]), TerminalSize::default())
            .unwrap();
        let mut output = Vec::new();
        let prompted = tokio::time::timeout(TIMEOUT, async {
            while let Some(TerminalEvent::Output(chunk)) = handle.events.recv().await {
                if chunk.windows(4).any(|w| w == b"\x1b[6n") {
                    handle
                        .input
                        .send(TerminalInput::Data(b"\x1b[1;1R".to_vec()))
                        .await
                        .expect("pty accepts input");
                }
                output.extend(chunk);
                if output.contains(&b'>') {
                    return true;
                }
            }
            false
        })
        .await;
        assert_eq!(prompted, Ok(true), "{}", String::from_utf8_lossy(&output));
        handle.terminator.terminate();
    }

    #[tokio::test]
    async fn terminate_ends_a_running_shell() {
        let mut handle = NativePtyLauncher
            .launch(
                &shell("cmd.exe", &["/C", "ping -n 60 127.0.0.1 >NUL"]),
                TerminalSize::default(),
            )
            .unwrap();
        handle.terminator.terminate();
        collect_answering_cursor_queries(&mut handle).await;
    }
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a plain test thread, not a runtime worker: blocking stalls nothing"
)]
fn full_native_pty_refuses_guarded_keys_before_drain_and_preserves_manual_input() {
    use std::fs::OpenOptions;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tauminus_app::ports::TestOutcome;

    let pair = native_pty_system()
        .openpty(pty_size(TerminalSize::new(80, 24).unwrap()))
        .unwrap();
    let mut slave = OpenOptions::new()
        .read(true)
        .write(true)
        .open(pair.master.tty_name().unwrap())
        .unwrap();
    assert!(
        Command::new("stty")
            .arg("raw")
            .arg("-echo")
            .stdin(slave.try_clone().unwrap())
            .status()
            .unwrap()
            .success()
    );
    let readiness = PtyReadiness::new(&*pair.master);
    assert!(readiness.nonblocking());
    let mut writer = pair.master.take_writer().unwrap();
    let mut count = 0;
    let mut quiet = 0;
    while quiet < 3 {
        match writer.write(&[b'm'; 1024]) {
            Ok(n) if n > 0 => {
                count += n;
                quiet = 0;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                quiet += 1;
                thread::sleep(Duration::from_millis(10));
            }
            result => panic!("unexpected fill result {result:?}"),
        }
    }
    let (sender, receiver) = mpsc::channel(INPUT_QUEUE);
    let master = Mutex::new(pair.master);
    let (events, _output) = mpsc::channel(8);
    let worker = thread::spawn(move || {
        write_loop(
            |size| master.lock().unwrap().resize(pty_size(size)),
            writer,
            receiver,
            &readiness,
            &Mutex::new(events),
        );
    });
    let active = Arc::new(AtomicBool::new(true));
    for key in [b'x', 3] {
        let valid = Arc::clone(&active);
        let (guard, outcome) = InputDelivery::for_test(move || valid.load(Ordering::Acquire));
        sender
            .blocking_send(TerminalInput::Pending(
                Box::new(TerminalInput::Data(vec![key])),
                guard,
            ))
            .unwrap();
        assert_eq!(outcome.recv_timeout(TIMEOUT).unwrap(), TestOutcome::Busy);
    }
    active.store(false, Ordering::Release);
    let mut only_manual = vec![0; count];
    slave.read_exact(&mut only_manual).unwrap();
    assert!(only_manual.iter().all(|b| *b == b'm'));
    let (guard, outcome) = InputDelivery::for_test(move || active.load(Ordering::Acquire));
    sender
        .blocking_send(TerminalInput::Pending(
            Box::new(TerminalInput::Data(vec![3])),
            guard,
        ))
        .unwrap();
    assert_eq!(outcome.recv_timeout(TIMEOUT).unwrap(), TestOutcome::Refused);
    sender
        .blocking_send(TerminalInput::Text("end".into()))
        .unwrap();
    let mut final_bytes = [0; 3];
    slave.read_exact(&mut final_bytes).unwrap();
    assert_eq!(&final_bytes, b"end");
    drop(sender);
    worker.join().unwrap();
}

#[test]
fn writer_reports_only_the_resizes_the_pty_accepted() {
    let wide = TerminalSize::new(120, 40).unwrap();
    let narrow = TerminalSize::new(80, 40).unwrap();
    let refused = TerminalSize::new(100, 40).unwrap();
    let (tx, rx) = mpsc::channel(8);
    let (events, mut display) = mpsc::channel(8);
    for size in [wide, refused, narrow, wide] {
        tx.blocking_send(TerminalInput::Resize(size)).unwrap();
    }
    drop(tx);
    write_loop(
        |size| {
            if size == refused {
                Err(io::Error::other("injected PTY resize refusal"))
            } else {
                Ok(())
            }
        },
        Box::new(io::sink()),
        rx,
        &PtyReadiness::default(),
        &Mutex::new(events.clone()),
    );
    drop(events);
    let mut observed = Vec::new();
    while let Some(TerminalEvent::Resized(size)) = display.blocking_recv() {
        observed.push(size);
    }
    assert_eq!(observed, [wide, narrow, wide]);
}

/// Shells started with [`IntegratedPtyLauncher`] mark their prompts and
/// commands on a real PTY, after the user's own startup files.
mod integrated {
    use std::path::Path;

    use super::*;

    const START: Duration = Duration::from_secs(30);
    const PROMPT_END: &[u8] = b"\x1b]133;B\x07";

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    /// Reads output into `seen` until `needle` arrives, answering the cursor
    /// queries `ConPTY` sends before it draws.
    async fn read_to(handle: &mut TerminalStream, needle: &[u8], seen: &mut Vec<u8>) {
        let found = tokio::time::timeout(START, async {
            while find(seen, needle).is_none() {
                match handle.events.recv().await {
                    Some(TerminalEvent::Output(chunk)) => {
                        if find(&chunk, b"\x1b[6n").is_some() {
                            let _ = handle
                                .input
                                .send(TerminalInput::Data(b"\x1b[1;1R".to_vec()))
                                .await;
                        }
                        seen.extend(chunk);
                    }
                    other => panic!("expected {needle:?}, got {other:?}"),
                }
            }
        })
        .await;
        assert!(
            found.is_ok(),
            "timed out waiting for {:?}; got {:?}",
            String::from_utf8_lossy(needle),
            String::from_utf8_lossy(seen)
        );
    }

    /// Runs `line` at the prompt and returns what it printed through the
    /// end of its command, which must carry `status`.
    async fn run(handle: &mut TerminalStream, line: &str, status: i32) -> Vec<u8> {
        handle
            .input
            .send(TerminalInput::Data(format!("{line}\r").into_bytes()))
            .await
            .unwrap();
        let mut seen = Vec::new();
        let end = format!("\x1b]133;D;{status}\x07");
        read_to(handle, end.as_bytes(), &mut seen).await;
        let started = find(&seen, b"\x1b]133;C\x07").expect("the command start is marked");
        assert!(started < find(&seen, end.as_bytes()).unwrap());
        read_to(handle, PROMPT_END, &mut seen).await;
        seen
    }

    fn launcher(dir: &Path) -> IntegratedPtyLauncher {
        IntegratedPtyLauncher::new(ShellIntegration::new(dir.join("shell-integration")))
    }

    #[tokio::test]
    async fn a_shell_that_does_not_ask_starts_as_asked() {
        let dir = tempfile::tempdir().unwrap();
        let program = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
        let args: &[&str] = if cfg!(windows) {
            &["/D", "/C", "exit 0"]
        } else {
            &["-c", "exit 0"]
        };
        let handle = launcher(dir.path())
            .launch(&shell(program, args), TerminalSize::default())
            .unwrap();
        drop(handle);
        assert!(!dir.path().join("shell-integration").exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn powershell_marks_its_prompts_and_commands_through_conpty() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let program = format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe");
        let mut spec = shell(&program, &["-NoLogo", "-NoProfile"]);
        spec.integration = true;
        spec.cwd = Some(dir.path().to_owned());
        let mut handle = launcher(dir.path())
            .launch(&spec, TerminalSize::default())
            .unwrap();
        let mut seen = Vec::new();
        read_to(&mut handle, PROMPT_END, &mut seen).await;
        assert!(find(&seen, b"\x1b]133;A\x07").is_some());
        assert!(find(&seen, b"\x1b]7;file://").is_some());
        assert!(
            find(
                &seen,
                b"\x1b]1337;ShellIntegrationVersion=1;shell=powershell\x07"
            )
            .is_some()
        );
        run(&mut handle, "cmd /c exit 3", 3).await;
        run(&mut handle, "Write-Output ok", 0).await;
        handle.terminator.kill();
    }

    /// Git Bash as the app starts it (`-l`): its own programs on PATH, its
    /// folders by their Windows names, even /tmp, and still running after a
    /// failed list under set -e. Skipped where Git is not installed.
    #[cfg(windows)]
    #[tokio::test]
    async fn git_bash_reports_windows_folders_and_keeps_running() {
        let program = r"C:\Program Files\Git\bin\bash.exe";
        if !Path::new(program).exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut spec = shell(program, &["-l"]);
        spec.integration = true;
        spec.cwd = Some(dir.path().to_owned());
        let mut handle = launcher(dir.path())
            .launch(&spec, TerminalSize::default())
            .unwrap();
        read_to(&mut handle, PROMPT_END, &mut Vec::new()).await;
        let out = run(&mut handle, "type -p tr", 0).await;
        assert!(
            find(&out, b"/usr/bin/tr").is_some(),
            "{}",
            String::from_utf8_lossy(&out)
        );
        let out = run(&mut handle, "cd /tmp", 0).await;
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("\x1b]7;file://") && text.contains("/C:/"),
            "{text}"
        );
        let out = run(&mut handle, "cd /c/Windows", 0).await;
        assert!(String::from_utf8_lossy(&out).contains("/C:/Windows\x07"));
        run(&mut handle, "set -e; [ -f /nope ] && echo y", 1).await;
        let out = run(&mut handle, "echo alive", 0).await;
        assert!(find(&out, b"alive").is_some());
        handle.terminator.kill();
    }

    /// A profile that turns strict mode on and has its own prompt, which
    /// reads the command's `$?` and `$LASTEXITCODE`: the script still marks
    /// every command, a program that fails with the same code twice has it
    /// both times, and a cmdlet that fails after it is a failure of its
    /// own, not the program's code again.
    #[cfg(windows)]
    #[tokio::test]
    async fn powershell_keeps_a_strict_profile_and_its_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("it\u{2019}s.ps1");
        std::fs::write(&script, include_str!("integration/powershell.ps1")).unwrap();
        let path = script
            .to_str()
            .unwrap()
            .replace('\u{2019}', "\u{2019}\u{2019}");
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let program = format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe");
        let profile = format!(
            "Set-StrictMode -Version Latest; \
             function prompt {{ \"[ok=$? code=$(Get-Variable LASTEXITCODE -ValueOnly -ErrorAction Ignore)] \" }}; \
             . ([scriptblock]::Create([IO.File]::ReadAllText('{path}')))"
        );
        let spec = shell(
            &program,
            &["-NoLogo", "-NoProfile", "-NoExit", "-Command", &profile],
        );
        let mut handle = NativePtyLauncher
            .launch(&spec, TerminalSize::default())
            .unwrap();
        let mut seen = Vec::new();
        read_to(&mut handle, PROMPT_END, &mut seen).await;
        let text = String::from_utf8_lossy(&seen);
        assert!(!text.contains("cannot be retrieved"), "{text}");
        assert!(text.contains("[ok=True code=] "), "{text}");
        let after = run(&mut handle, "cmd /c exit 5", 5).await;
        assert!(String::from_utf8_lossy(&after).contains("[ok=False code=5] "));
        run(&mut handle, "cmd /c exit 5", 5).await;
        let after = run(&mut handle, "Get-Item C:\\no-such-folder-here", 1).await;
        assert!(String::from_utf8_lossy(&after).contains("[ok=False code=5] "));
        // Windows PowerShell keeps a redirected program's errors as records.
        run(&mut handle, "cmd /c \"echo e 1>&2 & exit 5\" 2>$null", 5).await;
        run(&mut handle, "Write-Output ok", 0).await;
        handle.terminator.kill();
    }

    fn home_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = home.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        home
    }

    #[expect(
        clippy::print_stderr,
        reason = "a skipped shell test says which shell is missing"
    )]
    fn installed(candidates: &[&str]) -> Option<String> {
        let found = candidates
            .iter()
            .find(|p| Path::new(p).exists())
            .map(ToString::to_string);
        if found.is_none() {
            // CI installs them: a missing one there is a failure, not a skip.
            assert!(
                std::env::var_os("TAUMINUS_REQUIRE_SHELLS").is_none(),
                "none of {candidates:?} is installed"
            );
            eprintln!("skipped: none of {candidates:?} is installed");
        }
        found
    }

    /// Starts `program` with integration in `home`, at its first prompt.
    async fn start(
        program: &str,
        args: &[&str],
        home: &Path,
        extra: &[(&str, &str)],
    ) -> TerminalStream {
        let mut spec = shell(program, args);
        spec.integration = true;
        spec.cwd = Some(home.to_owned());
        spec.env = user_env(home, extra);
        let mut handle = launcher(home)
            .launch(&spec, TerminalSize::default())
            .unwrap();
        read_to(&mut handle, PROMPT_END, &mut Vec::new()).await;
        handle
    }

    /// The environment of a user whose files are in `home`, and `extra`.
    /// Ubuntu's /etc/zsh/zshrc runs compinit, which stops at a question
    /// when it finds a completion folder insecure, as on CI's runner; a
    /// user there sees it in any terminal. The switch Ubuntu gives for it
    /// keeps the machine's completion folders out of these tests.
    fn user_env(home: &Path, extra: &[(&str, &str)]) -> Vec<(String, String)> {
        [
            ("HOME", home.to_str().unwrap()),
            ("skip_global_compinit", "1"),
        ]
        .iter()
        .chain(extra)
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
    }

    /// Starts `program` with `args` in `home` and checks that the user's
    /// files ran, that commands are marked with their status, and that
    /// `line` prints `expected`.
    #[cfg(unix)]
    async fn check(
        program: &str,
        args: &[&str],
        home: &Path,
        extra: &[(&str, &str)],
        (line, expected): (&str, &str),
    ) {
        let mut spec = shell(program, args);
        spec.integration = true;
        spec.cwd = Some(home.to_owned());
        spec.env = user_env(home, extra);
        let mut handle = launcher(home)
            .launch(&spec, TerminalSize::default())
            .unwrap();
        let mut seen = Vec::new();
        read_to(&mut handle, PROMPT_END, &mut seen).await;
        assert!(find(&seen, b"\x1b]133;A\x07").is_some());
        assert!(find(&seen, b"\x1b]7;file://").is_some());
        let name = Path::new(program).file_name().unwrap().to_str().unwrap();
        let named = format!("\x1b]1337;ShellIntegrationVersion=1;shell={name}\x07");
        assert!(find(&seen, named.as_bytes()).is_some());
        let out = run(&mut handle, "echo rc=$FROM_RC", 0).await;
        assert!(
            find(&out, b"rc=yes").is_some(),
            "{}",
            String::from_utf8_lossy(&out)
        );
        run(&mut handle, "false", 1).await;
        let out = run(&mut handle, line, 0).await;
        assert!(
            find(&out, expected.as_bytes()).is_some(),
            "{}",
            String::from_utf8_lossy(&out)
        );
        handle.terminator.kill();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_reads_the_users_login_files_and_marks_commands() {
        let Some(bash) = bash() else {
            return;
        };
        // A system profile can make PROMPT_COMMAND an array. Its first
        // element alone cannot tell us whether the user's hook ran.
        let home = home_with(&[
            (
                ".bash_profile",
                "export FROM_RC=yes\nPROMPT_COMMAND='mine=$?'\n",
            ),
            (".bashrc", "export FROM_RC=no\n"),
        ]);
        // check runs false immediately before this successful command.
        let line = r#"printf 'hook=%s\n' "$mine""#;
        check(&bash, &["-l"], home.path(), &[], (line, "hook=1")).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bash_prompt_hooks_follow_failed_and_successful_commands() {
        let Some(bash) = bash() else {
            return;
        };
        // Unset the system hook to force a scalar. Bash 5.1 added execution
        // of every array element. Earlier versions run both actions together.
        let scalar = "unset PROMPT_COMMAND\nPROMPT_COMMAND='mine=$?'\n";
        let two_actions = r"
unset PROMPT_COMMAND
if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )); then
    PROMPT_COMMAND=('saved=$?' 'mine=$saved')
else
    PROMPT_COMMAND='saved=$?; mine=$saved'
fi
";
        for (case, rc) in [("scalar", scalar), ("two actions", two_actions)] {
            let home = home_with(&[(".bashrc", rc)]);
            let mut handle = start(&bash, &["-i"], home.path(), &[]).await;
            // Erase the startup effect. Neither expected value occurs in
            // the echoed command, and the second read must see a new prompt.
            run(&mut handle, "unset mine saved; false", 1).await;
            let line = r#"printf 'hook=%s\n' "$mine""#;
            let failed = run(&mut handle, line, 0).await;
            let succeeded = run(&mut handle, line, 0).await;
            handle.terminator.kill();
            assert!(find(&failed, b"hook=1").is_some(), "{case} after false");
            assert!(find(&succeeded, b"hook=0").is_some(), "{case} after printf");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn zsh_reads_the_users_files_and_hands_zdotdir_back() {
        let Some(zsh) = installed(&["/usr/bin/zsh", "/bin/zsh"]) else {
            return;
        };
        let home = home_with(&[
            (".zshenv", "export ZDOTDIR=$HOME/conf\n"),
            ("conf/.zshrc", "export FROM_RC=yes\nPS1='me%# '\n"),
        ]);
        // The user's ZDOTDIR, where their .zshenv put it, and a login shell.
        let conf = format!("zd={}/conf:on", home.path().display());
        let line = "echo zd=$ZDOTDIR:${options[login]}";
        check(&zsh, &["-l"], home.path(), &[], (line, &conf)).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fish_3_reads_the_users_config_and_marks_commands() {
        let Some(fish) = installed(&["/usr/bin/fish", "/bin/fish"]) else {
            return;
        };
        let home = home_with(&[(".config/fish/config.fish", "set -gx FROM_RC yes\n")]);
        let line = "status is-login; and echo login=yes";
        check(
            &fish,
            &["-l"],
            home.path(),
            &[("XDG_CONFIG_HOME", "")],
            (line, "login=yes"),
        )
        .await;
    }

    /// A failed `&&` list leaves a failed status without ending a shell
    /// under set -e; the hooks that keep that status must not end it
    /// either. zsh also has nounset on.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_shell_that_exits_on_errors_keeps_running() {
        let home = home_with(&[
            (".bashrc", "set -eu\n"),
            (".zshrc", "setopt err_exit nounset\n"),
        ]);
        let mut shells = Vec::new();
        if let Some(bash) = bash() {
            shells.push((bash, "[ -f /nope ] && echo y"));
        }
        if let Some(zsh) = installed(&["/usr/bin/zsh", "/bin/zsh"]) {
            shells.push((zsh, "[[ -f /nope ]] && echo y"));
        }
        for (program, failing) in shells {
            let mut handle = start(&program, &["-i"], home.path(), &[]).await;
            run(&mut handle, failing, 1).await;
            let out = run(&mut handle, "echo alive", 0).await;
            assert!(find(&out, b"alive").is_some(), "{program}");
            handle.terminator.kill();
        }
    }

    /// Without promptvars, bash would print PS0 as written: it is left
    /// alone, and the prompts are still marked.
    #[cfg(unix)]
    #[tokio::test]
    async fn bash_without_promptvars_prints_nothing_of_the_script() {
        let home = home_with(&[(".bashrc", "shopt -u promptvars\nPS1='$ '\n")]);
        let mut handle = start("/bin/bash", &["-i"], home.path(), &[]).await;
        handle
            .input
            .send(TerminalInput::Data(b"echo hi\r".to_vec()))
            .await
            .unwrap();
        let mut seen = Vec::new();
        read_to(&mut handle, PROMPT_END, &mut seen).await;
        let text = String::from_utf8_lossy(&seen);
        assert!(text.contains("hi") && !text.contains("tauminus"), "{text}");
        handle.terminator.kill();
    }

    /// A system file read while ZDOTDIR is the app's folder (macOS
    /// /etc/zshrc) puts the history there; it goes back to the user's.
    #[cfg(unix)]
    #[tokio::test]
    async fn zsh_keeps_the_history_in_the_users_folder() {
        let Some(zsh) = installed(&["/usr/bin/zsh", "/bin/zsh"]) else {
            return;
        };
        let home = home_with(&[(".zshrc", "export FROM_RC=yes\n")]);
        let ours = home.path().join("shell-integration/zsh/.zsh_history");
        let expected = format!("hf={}/.zsh_history", home.path().display());
        check(
            &zsh,
            &["-l"],
            home.path(),
            &[("HISTFILE", ours.to_str().unwrap())],
            ("echo hf=$HISTFILE", &expected),
        )
        .await;
    }

    /// zsh gives each precmd hook the command's status itself: a user's
    /// ZERR trap fires once for a failed command, and a shell started from
    /// the pane does not inherit the marked prompt.
    #[cfg(unix)]
    #[tokio::test]
    async fn zsh_leaves_the_users_trap_and_children_alone() {
        let Some(zsh) = installed(&["/usr/bin/zsh", "/bin/zsh"]) else {
            return;
        };
        let home = home_with(&[(
            ".zshrc",
            "TRAPZERR() { echo ZERR-TRAP }\nexport PS1='[rc=%?] %# '\n",
        )]);
        let mut handle = start(&zsh, &["-i"], home.path(), &[]).await;
        let out = run(&mut handle, "false", 1).await;
        let text = String::from_utf8_lossy(&out);
        assert_eq!(text.matches("ZERR-TRAP").count(), 1, "{text}");
        assert!(text.contains("[rc=1] "), "{text}");
        let out = run(&mut handle, "printenv PS1; echo kid=$?", 0).await;
        assert!(
            find(&out, b"kid=1").is_some(),
            "{}",
            String::from_utf8_lossy(&out)
        );
        handle.terminator.kill();
    }

    /// Git Bash, where Git is installed.
    const GIT_BASH: &str = r"C:\Program Files\Git\bin\bash.exe";

    /// A bash that marks its commands, which takes PS0 (4.4): Git Bash on
    /// Windows, when Git is installed, and Homebrew's on macOS, whose own
    /// /bin/bash is 3.2.
    fn bash() -> Option<String> {
        if cfg!(windows) {
            return Path::new(GIT_BASH).exists().then(|| GIT_BASH.to_owned());
        }
        if cfg!(target_os = "macos") {
            return installed(&["/opt/homebrew/bin/bash", "/usr/local/bin/bash"]);
        }
        installed(&["/bin/bash"])
    }

    /// Where `needle` last starts in `haystack`.
    fn rfind(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).rposition(|w| w == needle)
    }

    /// Reads until the folder `name` is reported and the prompt it is part
    /// of is drawn, and checks that the prompt, from its start (A) to its
    /// input's (B), reports that folder and no other, where the app takes it.
    /// zsh draws the line it accepts again first, which does not count.
    async fn read_folder(handle: &mut TerminalStream, name: &str, shell: &str) {
        let report = format!("/{name}\x07");
        let mut seen = Vec::new();
        read_to(handle, report.as_bytes(), &mut seen).await;
        let at = find(&seen, report.as_bytes()).unwrap();
        let mut rest = seen.split_off(at);
        read_to(handle, PROMPT_END, &mut rest).await;
        seen.extend(rest);
        let end = at + find(&seen[at..], PROMPT_END).unwrap();
        let text = String::from_utf8_lossy(&seen[..end]).into_owned();
        let start = rfind(&seen[..end], b"\x1b]133;A\x07")
            .unwrap_or_else(|| panic!("{shell}: no prompt start in {text}"));
        let prompt = &seen[start..end];
        // Each report it has, up to its BEL, and the folder each names.
        let reports: Vec<&[u8]> = (0..prompt.len())
            .filter(|&i| prompt[i..].starts_with(b"\x1b]7;"))
            .map(|i| {
                let rest = &prompt[i..];
                &rest[..rest.iter().position(|&b| b == 0x07).unwrap_or(rest.len())]
            })
            .collect();
        let tail = format!("/{name}");
        // A host name of letters, digits, dots and dashes, or none.
        let host_ok = |r: &&[u8]| {
            r.strip_prefix(b"\x1b]7;file://").is_some_and(|url| {
                url.iter()
                    .take_while(|&&b| b != b'/')
                    .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(b))
            })
        };
        assert!(
            !reports.is_empty()
                && reports.iter().all(|r| r.ends_with(tail.as_bytes()))
                && reports.iter().all(host_ok),
            "{shell} {name}: {}",
            String::from_utf8_lossy(prompt)
        );
    }

    /// macOS's own bash is 3.2, without PS0: its prompts are marked and its
    /// commands run, with no marks of a command.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn the_system_bash_of_macos_marks_its_prompts() {
        let home = home_with(&[]);
        let mut handle = start("/bin/bash", &["-l"], home.path(), &[]).await;
        handle
            .input
            .send(TerminalInput::Data(b"echo hi-$((40 + 2))\r".to_vec()))
            .await
            .unwrap();
        let mut seen = Vec::new();
        read_to(&mut handle, b"hi-42", &mut seen).await;
        read_to(&mut handle, PROMPT_END, &mut seen).await;
        let text = String::from_utf8_lossy(&seen);
        assert!(find(&seen, b"\x1b]133;A\x07").is_some(), "{text}");
        assert!(find(&seen, b"\x1b]133;C\x07").is_none(), "{text}");
        handle.terminator.kill();
    }

    /// The app takes a folder report only after a command's end (D) or a
    /// prompt's start (A). A line that runs nothing ends no command, nor does
    /// any line in a bash without PS0 (here, without promptvars, as macOS's
    /// 3.2 is): every shell reports its folder inside its prompt, so the next
    /// one still has it, and a cd there is seen. A host name the app would
    /// not take is left out, and a virtualenv's PS1, which keeps a copy of
    /// the marks and exports it, leaves no old report and passes none on.
    /// Text that is a mark but for its case is left alone.
    #[tokio::test]
    async fn a_prompt_reports_its_folder_after_a_line_that_ran_nothing() {
        // Each shell, its arguments, and the .bashrc its home has.
        let mut shells: Vec<(String, &[&str], &str)> = Vec::new();
        if let Some(bash) = bash() {
            shells.push((bash, &["-i"], "HOSTNAME=my_box\nshopt -s nocasematch\n"));
        }
        let plain = if cfg!(windows) { GIT_BASH } else { "/bin/bash" };
        if Path::new(plain).exists() {
            shells.push((plain.to_owned(), &["-i"], "shopt -u promptvars\nPS1='$ '\n"));
        }
        if cfg!(unix) {
            if let Some(zsh) = installed(&["/usr/bin/zsh", "/bin/zsh"]) {
                shells.push((zsh, &["-i"], ""));
            }
            if let Some(fish) = installed(&["/usr/bin/fish", "/bin/fish"]) {
                shells.push((fish, &["-i"], ""));
            }
        }
        if cfg!(windows) {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
            let program = format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe");
            shells.push((program, &["-NoLogo", "-NoProfile"], ""));
        }
        for (program, args, rc) in shells {
            // glob_subst would read zsh's marks as a pattern.
            let zshrc = "setopt glob_subst\nHOST=my_box\n";
            let home = home_with(&[(".bashrc", rc), (".zshrc", zshrc)]);
            std::fs::create_dir(home.path().join("sub")).unwrap();
            let mut handle = start(&program, args, home.path(), &[]).await;
            let home_name = home
                .path()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            let home_name = home_name.as_str();
            // Each line, the folder its prompt reports, and what it prints first.
            let mut lines = vec![("\r", home_name, None), ("cd sub\r", "sub", None)];
            if program.contains("bash") || program.contains("zsh") {
                lines.extend([
                    // A virtualenv puts its name before the prompt the hooks
                    // marked, keeping the PS1 it had, and exports it.
                    (
                        "S=$PS1; PS1=\"(venv) $PS1\"; export PS1; cd ..\r",
                        home_name,
                        None,
                    ),
                    (
                        "echo \"exported=$(env | grep -c '^PS1=')\"\r",
                        home_name,
                        Some("exported=0"),
                    ),
                    // Its deactivate puts back the PS1 it kept in another folder.
                    ("PS1=$S\r", home_name, None),
                    // Text like a mark but for its case, which nocasematch
                    // matches in [[ ]] and ${x//...}: the prompt is still
                    // drawn, and the text stays in it.
                    (
                        "PS1=\"\\[\\e]133;a\\a\\]\\[\\e]133;b\\a\\]$PS1\"\r",
                        home_name,
                        None,
                    ),
                    (
                        "echo \"kept=$(printf %s \"$PS1\" | grep -o '133;[ab]' | tr -d '\\n')\"\r",
                        home_name,
                        Some("kept=133;a133;b"),
                    ),
                ]);
            }
            for (line, name, first) in lines {
                handle
                    .input
                    .send(TerminalInput::Data(line.as_bytes().to_vec()))
                    .await
                    .unwrap();
                if let Some(first) = first {
                    read_to(&mut handle, first.as_bytes(), &mut Vec::new()).await;
                }
                read_folder(&mut handle, name, &program).await;
            }
            // A prompt fish's user defines later has none of the marks, but
            // the folder is still reported, after the command's end.
            if program.contains("fish") {
                let line = "function fish_prompt; echo -n '> '; end; cd ..\r";
                handle
                    .input
                    .send(TerminalInput::Data(line.as_bytes().to_vec()))
                    .await
                    .unwrap();
                let report = format!("/{home_name}\x07");
                let mut seen = Vec::new();
                read_to(&mut handle, report.as_bytes(), &mut seen).await;
                let at = find(&seen, report.as_bytes()).unwrap();
                let end = rfind(&seen[..at], b"\x1b]133;D;").expect("no command end");
                assert!(find(&seen[end..at], b"\x1b]133;A").is_none());
            }
            handle.terminator.kill();
        }
    }

    /// A user's ERR trap fires once for a failed command, and their prompt
    /// command and PS1 still see its status; a bash started from the pane
    /// inherits none of the hooks, which it would run without having them.
    #[tokio::test]
    async fn bash_leaves_the_users_trap_prompt_and_children_alone() {
        let Some(bash) = bash() else {
            return;
        };
        let bash = bash.as_str();
        let home = home_with(&[(
            ".bash_profile",
            "export PROMPT_COMMAND='seen=$?'\nexport PS1='[rc=$?] $ '\ntrap 'echo ERR-TRAP' ERR\n",
        )]);
        let mut handle = start(bash, &["-l"], home.path(), &[]).await;
        // Twice: the trap set aside for the first prompt is back for the next.
        for _ in 0..2 {
            let out = run(&mut handle, "false", 1).await;
            let text = String::from_utf8_lossy(&out);
            assert_eq!(text.matches("ERR-TRAP").count(), 1, "{text}");
            assert!(text.contains("[rc=1] $ "), "{text}");
        }
        let out = run(&mut handle, "echo \"seen=$seen\"", 0).await;
        assert!(
            find(&out, b"seen=1").is_some(),
            "{}",
            String::from_utf8_lossy(&out)
        );
        let kid = "bash -c 'echo \"kid=[${PROMPT_COMMAND-}|${PS0-}|${PS1-}]\"'";
        let out = run(&mut handle, kid, 0).await;
        assert!(
            find(&out, b"kid=[||]").is_some(),
            "{}",
            String::from_utf8_lossy(&out)
        );
        handle.terminator.kill();
    }
}
