// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Serial ports as terminal streams, and the ports the system lists.
//!
//! `serialport` blocks, so as for the local PTY a reader and a writer each
//! run on a thread of their own. The reader wakes every 100 ms to see
//! whether the session was closed; a port unplugged mid-session ends it.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use tauminus_app::ports::{
    LaunchError, SerialPorts, TerminalEvent, TerminalInput, TerminalStream, Terminator,
};
use tauminus_charset::Transcoder;
use tauminus_domain::{Parity, SerialFlow, SerialPortInfo, SerialSettings, StopBits};
use tokio::sync::mpsc;
use tracing::debug;

const EVENT_QUEUE: usize = 4;
const INPUT_QUEUE: usize = 64;
const READ_BUFFER: usize = 4096;
/// How often a waiting read looks up to see whether the session closed.
const POLL: Duration = Duration::from_millis(100);
/// Most ports listed; a system with more shows the first ones.
const MAX_PORTS: usize = 256;

/// The system's serial ports through `serialport`. Only a real serial
/// device opens: a character device on Unix, not a terminal of this user's
/// (`/dev/tty`, `/dev/pts/N`), and a `COMn` name on Windows, never a share
/// or a pipe.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeSerialPorts {
    pseudo_terminals: bool,
}

impl NativeSerialPorts {
    /// Also opens pseudo-terminals, as a virtual port pair is; for tests.
    pub fn allowing_pseudo_terminals() -> Self {
        Self {
            pseudo_terminals: true,
        }
    }
}

impl SerialPorts for NativeSerialPorts {
    fn list(&self) -> Vec<SerialPortInfo> {
        let ports = serialport::available_ports().unwrap_or_default();
        ports
            .into_iter()
            .take(MAX_PORTS)
            .map(|port| SerialPortInfo {
                path: port.port_name,
                description: describe(&port.port_type),
            })
            .collect()
    }

    fn open(&self, settings: &SerialSettings) -> Result<TerminalStream, LaunchError> {
        let failed = |source: std::io::Error| LaunchError::Spawn {
            program: settings.path().to_owned(),
            source,
        };
        check_device(settings.path(), self.pseudo_terminals).map_err(failed)?;
        let builder = serialport::new(settings.path(), settings.baud())
            .data_bits(data_bits(settings.data_bits()))
            .parity(match settings.parity {
                Parity::None => serialport::Parity::None,
                Parity::Odd => serialport::Parity::Odd,
                Parity::Even => serialport::Parity::Even,
            })
            .stop_bits(match settings.stop_bits {
                StopBits::One => serialport::StopBits::One,
                StopBits::Two => serialport::StopBits::Two,
            })
            .flow_control(match settings.flow {
                SerialFlow::None => serialport::FlowControl::None,
                SerialFlow::Software => serialport::FlowControl::Software,
                SerialFlow::Hardware => serialport::FlowControl::Hardware,
            })
            .timeout(POLL);
        let port = builder
            .open_native()
            .map_err(|e| failed(std::io::Error::other(e)))?;
        let writer = port
            .try_clone_native()
            .map_err(|e| failed(std::io::Error::other(e)))?;
        #[cfg(unix)]
        let writer = {
            use nix::fcntl::{FcntlArg, OFlag, fcntl};
            use serialport::SerialPort as _;
            use std::os::fd::AsRawFd as _;
            let mut writer = writer;
            let fd = writer.as_raw_fd();
            let flags = fcntl(fd, FcntlArg::F_GETFL).map_err(|e| failed(e.into()))?;
            fcntl(
                fd,
                FcntlArg::F_SETFL(OFlag::from_bits_retain(flags) | OFlag::O_NONBLOCK),
            )
            .map_err(|e| failed(e.into()))?;
            writer
                .set_timeout(Duration::ZERO)
                .map_err(|e| failed(e.into()))?;
            writer
        };
        let writer: Box<dyn serialport::SerialPort> = Box::new(writer);
        let (events_tx, events_rx) = mpsc::channel(EVENT_QUEUE);
        let (input_tx, input_rx) = mpsc::channel(INPUT_QUEUE);
        let closed = Arc::new(AtomicBool::new(false));
        // Made first: if a thread fails to start, dropping it stops the
        // other, and the port is let go.
        let terminator = SerialTerminator(Arc::clone(&closed));
        let encoding = settings.encoding;
        let writer_events = events_tx.clone();
        let reading = Arc::clone(&closed);
        thread::Builder::new()
            .name("serial-reader".into())
            .spawn(move || {
                read_loop(
                    Box::new(port),
                    &events_tx,
                    &reading,
                    Transcoder::new(encoding),
                );
            })
            .map_err(failed)?;
        let writing = Arc::clone(&closed);
        thread::Builder::new()
            .name("serial-writer".into())
            .spawn(move || {
                write_loop(
                    writer,
                    input_rx,
                    &writing,
                    &Transcoder::new(encoding),
                    &writer_events,
                );
            })
            .map_err(failed)?;
        Ok(TerminalStream {
            input: input_tx,
            events: events_rx,
            terminator: Box::new(terminator),
        })
    }
}

fn data_bits(bits: u8) -> serialport::DataBits {
    match bits {
        5 => serialport::DataBits::Five,
        6 => serialport::DataBits::Six,
        7 => serialport::DataBits::Seven,
        _ => serialport::DataBits::Eight,
    }
}

fn describe(kind: &serialport::SerialPortType) -> String {
    match kind {
        serialport::SerialPortType::UsbPort(usb) => {
            let name = [usb.manufacturer.as_deref(), usb.product.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            if name.is_empty() {
                format!("USB {:04x}:{:04x}", usb.vid, usb.pid)
            } else {
                format!("USB: {name}")
            }
        }
        serialport::SerialPortType::BluetoothPort => "Bluetooth".into(),
        serialport::SerialPortType::PciPort => "PCI".into(),
        serialport::SerialPortType::Unknown => String::new(),
    }
}

/// Closes the port: the reader stops within [`POLL`] and the session ends.
struct SerialTerminator(Arc<AtomicBool>);

impl Terminator for SerialTerminator {
    fn terminate(&self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Drop for SerialTerminator {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn read_loop(
    mut port: Box<dyn serialport::SerialPort>,
    events: &mpsc::Sender<TerminalEvent>,
    closed: &AtomicBool,
    mut output: Transcoder,
) {
    let mut buffer = [0_u8; READ_BUFFER];
    while !closed.load(Ordering::Acquire) {
        match port.read(&mut buffer) {
            Ok(0) => {}
            Ok(n) => {
                let shown = output.decode(&buffer[..n], false);
                if !shown.is_empty() && events.blocking_send(TerminalEvent::Output(shown)).is_err()
                {
                    return;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            // A hangup with bytes still waiting: what the device sent last
            // is shown before the session ends.
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                let waiting = port.bytes_to_read().unwrap_or(0);
                let take = usize::try_from(waiting).unwrap_or(0).min(READ_BUFFER);
                if take > 0
                    && let Ok(n) = port.read(&mut buffer[..take])
                {
                    let shown = output.decode(&buffer[..n], false);
                    let _ = events.blocking_send(TerminalEvent::Output(shown));
                }
                break;
            }
            Err(e) => {
                // Unplugged, or the driver gave up.
                debug!(error = %e, "serial read failed");
                break;
            }
        }
    }
    let rest = output.decode(&[], true);
    if !rest.is_empty() {
        let _ = events.blocking_send(TerminalEvent::Output(rest));
    }
    // A serial line has no exit status.
    let _ = events.blocking_send(TerminalEvent::Exited { code: None });
}

/// What the writer needs of a port, so a test can hold the line.
trait Line {
    /// Bytes written and not sent yet: a held line keeps them.
    fn queued(&self) -> std::io::Result<u32>;
    /// Whether the device lets the line send now, before anything is queued:
    /// under RTS/CTS, whether CTS is up. Under XON/XOFF no signal says it,
    /// so None. A prompt-gated write requires a positive signal.
    fn clear(&mut self) -> std::io::Result<Option<bool>>;
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize>;
    fn write_first(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.write(bytes)
    }
}

impl Line for Box<dyn serialport::SerialPort> {
    fn queued(&self) -> std::io::Result<u32> {
        Ok(self.bytes_to_write()?)
    }

    fn clear(&mut self) -> std::io::Result<Option<bool>> {
        Ok(match self.flow_control()? {
            serialport::FlowControl::None => Some(true),
            serialport::FlowControl::Hardware => Some(self.read_clear_to_send()?),
            serialport::FlowControl::Software => None,
        })
    }

    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        std::io::Write::write(self.as_mut(), bytes)
    }
    #[cfg(windows)]
    fn write_first(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        // The cloned handles share COMMTIMEOUTS. Keep the reader's normal
        // timeout between attempts; zero means an unlimited Windows write.
        let timeout = self.timeout();
        self.set_timeout(Duration::from_millis(1))?;
        let sent = Line::write(self, bytes);
        if let Err(e) = self.set_timeout(timeout) {
            if !matches!(sent, Ok(n) if n > 0) {
                return Err(e.into());
            }
            debug!(error = %e, "serial timeout could not be restored after a write");
        }
        sent
    }
}

fn write_loop<L: Line>(
    mut port: L,
    mut input: mpsc::Receiver<TerminalInput>,
    closed: &AtomicBool,
    codec: &Transcoder,
    events: &mpsc::Sender<TerminalEvent>,
) {
    'input: while let Some(message) = input.blocking_recv() {
        let (message, delivery) = message.split_delivery();
        let bytes = match message {
            TerminalInput::Pending(..) => unreachable!("delivery split above"),
            TerminalInput::Text(text) => zeroize::Zeroizing::new(codec.encode(&text)),
            TerminalInput::Secret(secret) | TerminalInput::ControlLine(secret) => {
                zeroize::Zeroizing::new(codec.encode(&secret))
            }
            TerminalInput::Data(bytes) => zeroize::Zeroizing::new(bytes),
            TerminalInput::SecretBytes(bytes) => bytes,
            // A serial line carries no PTY size. Only its terminal renderer resizes.
            TerminalInput::Resize(size) => {
                if let Some(guard) = &delivery {
                    if !guard.begin() {
                        continue;
                    }
                    guard.finished();
                }
                if events.blocking_send(TerminalEvent::Resized(size)).is_err() {
                    return;
                }
                continue;
            }
        };
        let mut rest: &[u8] = &bytes;
        if let Some(delivery) = delivery
            .as_ref()
            .filter(|d| d.is_conditional() || d.is_controller())
        {
            if rest.is_empty() {
                delivery.finished();
                continue;
            }
            loop {
                let first = delivery.poll_start(
                    || first_write(&mut port, rest, delivery.is_controller()),
                    |written| matches!(written, Ok(n) if *n > 0),
                );
                match first {
                    std::task::Poll::Ready(Some(Ok(n))) => {
                        rest = &rest[n..];
                        break;
                    }
                    std::task::Poll::Ready(Some(Err(e))) => {
                        debug!(error = %e, "serial write failed");
                        return;
                    }
                    std::task::Poll::Pending
                        if delivery.is_controller() && !closed.load(Ordering::Acquire) =>
                    {
                        thread::park_timeout(Duration::from_millis(4));
                    }
                    std::task::Poll::Ready(None) | std::task::Poll::Pending => continue 'input,
                }
            }
        }
        if let Err(e) = write_held(&mut port, rest, closed) {
            if let Some(delivery) = &delivery {
                delivery.failed_tail();
            }
            debug!(error = %e, "serial write failed");
            return;
        }
        if let Some(delivery) = &delivery {
            delivery.finished();
        }
    }
}

/// Prompt input needs an empty queue and a positive flow signal. Some drivers
/// cannot report queue depth or CTS; a controller can use its bounded first
/// write to determine readiness while the grant is held.
fn first_write<L: Line>(
    port: &mut L,
    bytes: &[u8],
    controller: bool,
) -> std::task::Poll<std::io::Result<usize>> {
    use std::task::Poll;
    let queue_empty = port.queued().map_or(controller, |bytes| bytes == 0);
    if !queue_empty || !port.clear().ok().flatten().unwrap_or(controller) {
        return Poll::Pending;
    }
    let first = if controller { &bytes[..1] } else { bytes };
    match port.write_first(first) {
        Ok(0) => Poll::Pending,
        Err(e) if is_held(&e) => Poll::Pending,
        written => Poll::Ready(written),
    }
}

/// The line is held or the write timed out: nothing is wrong with it.
fn is_held(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
    )
}

/// Writes all of `bytes`, waiting as long as the device holds the line
/// (XOFF, or CTS low): each wait is one poll, and only a close or a real
/// error gives up. No drain: a held line would block one forever.
fn write_held<L: Line>(port: &mut L, mut bytes: &[u8], closed: &AtomicBool) -> std::io::Result<()> {
    while !bytes.is_empty() {
        if closed.load(Ordering::Acquire) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        match port.write(bytes) {
            Ok(0) => thread::park_timeout(Duration::from_millis(4)),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if is_held(&e) => thread::park_timeout(Duration::from_millis(4)),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Refuses what is not a serial device, before anything opens it.
#[cfg(unix)]
fn check_device(path: &str, pseudo_terminals: bool) -> std::io::Result<()> {
    use std::os::unix::fs::FileTypeExt;
    let refuse = |why: &str| {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            why.to_owned(),
        ))
    };
    let real = std::fs::canonicalize(path)?;
    if !std::fs::metadata(&real)?.file_type().is_char_device() {
        return refuse("not a serial device");
    }
    let name = real.to_string_lossy();
    // This user's own terminals: opening one would take its keystrokes
    // and print the pane's input there.
    let own_terminal = name == "/dev/tty"
        || name == "/dev/console"
        || name.starts_with("/dev/pts/")
        || name
            .strip_prefix("/dev/ttys")
            .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
        || name
            .strip_prefix("/dev/tty")
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    if own_terminal && !pseudo_terminals {
        return refuse("a terminal, not a serial port");
    }
    Ok(())
}

/// `COM3` or `\\.\COM3`: nothing that names a share, a pipe, or a disk.
#[cfg(windows)]
fn check_device(path: &str, _pseudo_terminals: bool) -> std::io::Result<()> {
    if is_com_name(path) {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a COM port",
        ))
    }
}

/// Whether `path` names a Windows COM port, with or without `\\.\`.
#[cfg_attr(not(windows), allow(dead_code, reason = "tested on every platform"))]
fn is_com_name(path: &str) -> bool {
    let name = path.strip_prefix(r"\\.\").unwrap_or(path);
    name.get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("COM"))
        && name
            .get(3..)
            .is_some_and(|n| (1..=3).contains(&n.len()) && n.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    use tauminus_app::ports::{InputDelivery, TerminalInput, TestOutcome};
    use tauminus_charset::Transcoder;
    use tauminus_domain::Encoding;
    use tokio::sync::mpsc;

    use super::{Line, is_com_name, write_loop};

    /// Readiness reports and the result of each write can vary independently.
    struct FakeLine {
        queued: Result<u32, ErrorKind>,
        clear: Result<Option<bool>, ErrorKind>,
        write_error: Option<ErrorKind>,
        sent: std::sync::Arc<Mutex<Vec<u8>>>,
    }

    impl Default for FakeLine {
        fn default() -> Self {
            Self {
                queued: Ok(0),
                clear: Ok(Some(true)),
                write_error: None,
                sent: std::sync::Arc::default(),
            }
        }
    }

    impl Line for FakeLine {
        fn queued(&self) -> std::io::Result<u32> {
            self.queued.map_err(Into::into)
        }

        fn clear(&mut self) -> std::io::Result<Option<bool>> {
            self.clear.map_err(Into::into)
        }

        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if let Some(error) = self.write_error {
                return Err(error.into());
            }
            self.sent.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
    }

    /// Runs one conditional write through the writer; what the delivery
    /// reported and what the line took.
    fn write_one(line: FakeLine, allow: bool) -> (Option<TestOutcome>, Vec<u8>) {
        let sent = std::sync::Arc::clone(&line.sent);
        let (tx, rx) = mpsc::channel(4);
        let (delivery, outcome) = InputDelivery::for_test(false, move || allow);
        tx.try_send(TerminalInput::Pending(
            Box::new(TerminalInput::Text("ls\r".into())),
            delivery,
        ))
        .unwrap();
        drop(tx);
        write_loop(
            line,
            rx,
            &AtomicBool::new(false),
            &Transcoder::new(Encoding::default()),
            &mpsc::channel(1).0,
        );
        let seen = outcome.try_recv().ok();
        let bytes = sent.lock().unwrap().clone();
        (seen, bytes)
    }

    #[test]
    fn only_the_current_controller_resizes_both_serial_output_taps() {
        use std::sync::Arc;
        use tauminus_app::ports::{OutputSink, OutputTap, SinkClosed, TerminalStream};
        use tauminus_app::{SessionConfig, SessionManager, TapKind};
        use tauminus_domain::{SessionKind, SessionMeta, TerminalSize};

        #[derive(Default)]
        struct Sizes(Mutex<Vec<TerminalSize>>);
        impl OutputTap for Sizes {
            fn output(&self, _: &[u8]) {}
            fn resize(&self, size: TerminalSize) {
                self.0.lock().unwrap().push(size);
            }
            fn end(&self) {}
        }
        struct Sink(mpsc::Sender<()>);
        impl OutputSink for Sink {
            fn send_output(&self, _: Vec<u8>) -> Result<(), SinkClosed> {
                Ok(())
            }
            fn send_exit(&self, _: Option<u32>) {
                self.0.try_send(()).unwrap();
            }
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let sessions = SessionManager::new(SessionConfig::default());
        let (input, mut queued) = mpsc::channel(2);
        let (events_tx, events) = mpsc::channel(2);
        let (finished, mut drained) = mpsc::channel(1);
        let closed = Arc::new(AtomicBool::new(false));
        let recorder = Arc::new(Sizes::default());
        let screen = Arc::new(Sizes::default());
        let size = TerminalSize::new(110, 37).unwrap();
        rt.block_on(async {
            let stream = TerminalStream {
                input,
                events,
                terminator: Box::new(super::SerialTerminator(Arc::clone(&closed))),
            };
            let id = sessions.attach(
                sessions.reserve().unwrap(),
                stream,
                Sink(finished),
                SessionMeta::of(SessionKind::Serial),
            );
            sessions
                .set_tap(id, TapKind::Recording, Some(recorder.clone()))
                .unwrap();
            sessions
                .set_tap(id, TapKind::Agent, Some(screen.clone()))
                .unwrap();
            let former = sessions.take_control(id).unwrap();
            sessions
                .resize_from_peer(id, Some(&former), TerminalSize::default())
                .await
                .unwrap();
            let current = sessions.take_control(id).unwrap();
            sessions
                .resize_from_peer(id, Some(&current), size)
                .await
                .unwrap();
        });
        queued.close();
        let line = FakeLine::default();
        let sent = Arc::clone(&line.sent);
        write_loop(
            line,
            queued,
            &closed,
            &Transcoder::new(Encoding::default()),
            &events_tx,
        );
        drop(events_tx);
        assert_eq!(rt.block_on(drained.recv()), Some(()));
        assert_eq!(*recorder.0.lock().unwrap(), [size]);
        assert_eq!(*screen.0.lock().unwrap(), [size]);
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_held_serial_line_rechecks_control_before_delivering_peer_bytes() {
        let first = AtomicBool::new(true);
        let guard = InputDelivery::controller_for_test(move |effect| {
            let granted = first.swap(false, std::sync::atomic::Ordering::AcqRel);
            if granted {
                effect();
            }
            granted
        });
        let line = FakeLine {
            clear: Ok(Some(false)),
            ..FakeLine::default()
        };
        let sent = std::sync::Arc::clone(&line.sent);
        let (tx, rx) = mpsc::channel(2);
        tx.try_send(TerminalInput::Pending(
            Box::new(TerminalInput::Data(b"peer".to_vec())),
            guard,
        ))
        .unwrap();
        tx.try_send(TerminalInput::Data(b"local".to_vec())).unwrap();
        drop(tx);
        write_loop(
            line,
            rx,
            &AtomicBool::new(false),
            &Transcoder::new(Encoding::default()),
            &mpsc::channel(1).0,
        );
        assert_eq!(*sent.lock().unwrap(), b"local");
    }

    #[test]
    fn a_held_line_makes_the_write_busy_and_keeps_nothing_for_later() {
        let (outcome, sent) = write_one(
            FakeLine {
                queued: Ok(3),
                ..FakeLine::default()
            },
            true,
        );
        assert_eq!(outcome, Some(TestOutcome::Busy));
        assert_eq!(sent, b"");
        let (outcome, sent) = write_one(
            FakeLine {
                write_error: Some(ErrorKind::TimedOut),
                ..FakeLine::default()
            },
            true,
        );
        assert_eq!(outcome, Some(TestOutcome::Busy));
        assert_eq!(sent, b"");
    }

    #[test]
    fn a_device_holding_an_empty_line_makes_the_write_busy() {
        // CTS low with nothing queued: the bytes would wait in the driver
        // for whatever prompt shows when the device lets the line go.
        let (outcome, sent) = write_one(
            FakeLine {
                clear: Ok(Some(false)),
                ..FakeLine::default()
            },
            true,
        );
        assert_eq!(outcome, Some(TestOutcome::Busy));
        assert_eq!(sent, b"");
    }

    #[test]
    fn a_prompt_change_while_the_line_was_held_refuses_the_retry() {
        // The line frees after the busy refusal, and a sign-in prompt has
        // come meanwhile: the retry is refused before any byte.
        let (outcome, sent) = write_one(FakeLine::default(), false);
        assert_eq!(outcome, Some(TestOutcome::Refused));
        assert_eq!(sent, b"");
    }

    #[test]
    fn unavailable_serial_status_preserves_prompt_checks_and_reports_the_controller_write() {
        use std::task::Poll;

        for (queued, clear) in [
            (Err(ErrorKind::Unsupported), Ok(Some(true))),
            (Ok(0), Err(ErrorKind::Other)),
        ] {
            let line = || FakeLine {
                queued,
                clear,
                ..FakeLine::default()
            };
            let (outcome, sent) = write_one(line(), true);
            assert_eq!(outcome, Some(TestOutcome::Busy));
            assert_eq!(sent, b"");

            let mut line = line();
            assert!(matches!(
                super::first_write(&mut line, b"ab", true),
                Poll::Ready(Ok(1))
            ));
            assert_eq!(*line.sent.lock().unwrap(), b"a");
            line.write_error = Some(ErrorKind::WouldBlock);
            assert!(super::first_write(&mut line, b"b", true).is_pending());
            line.write_error = Some(ErrorKind::BrokenPipe);
            assert!(matches!(super::first_write(&mut line, b"b", true),
                Poll::Ready(Err(e)) if e.kind() == ErrorKind::BrokenPipe));
        }
        let mut held = FakeLine {
            queued: Err(ErrorKind::Unsupported),
            clear: Ok(Some(false)),
            ..FakeLine::default()
        };
        assert!(super::first_write(&mut held, b"x", true).is_pending());
        assert_eq!(*held.sent.lock().unwrap(), b"");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unavailable_serial_status_on_a_pty_allows_controller_and_following_input() {
        use std::io::Read as _;
        use std::time::Duration;

        use serialport::{FlowControl, SerialPort as _, TTYPort};
        use tauminus_app::ports::SerialPorts as _;
        use tauminus_domain::{SerialFlow, SerialSettings};

        let (mut master, mut slave) = TTYPort::pair().unwrap();
        slave.set_flow_control(FlowControl::Hardware).unwrap();
        assert_eq!(slave.flow_control().unwrap(), FlowControl::Hardware);
        assert!(slave.read_clear_to_send().is_err());
        let mut settings = SerialSettings::new(&slave.name().unwrap(), 9600, 8).unwrap();
        settings.flow = SerialFlow::Hardware;
        drop(slave);
        master.set_timeout(Duration::from_secs(2)).unwrap();
        let stream = super::NativeSerialPorts::allowing_pseudo_terminals()
            .open(&settings)
            .unwrap();
        let granted = InputDelivery::controller_for_test(|write| {
            write();
            true
        });
        stream
            .input
            .try_send(TerminalInput::Pending(
                Box::new(TerminalInput::Data(b"peer".to_vec())),
                granted,
            ))
            .unwrap();
        stream
            .input
            .try_send(TerminalInput::Data(b"next".to_vec()))
            .unwrap();
        let mut bytes = [0; 8];
        master.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"peernext");
    }

    #[test]
    fn a_free_line_takes_the_write_and_reports_it_sent() {
        let (outcome, sent) = write_one(FakeLine::default(), true);
        assert_eq!(outcome, Some(TestOutcome::Sent));
        assert_eq!(sent, b"ls\r");
    }

    #[test]
    fn only_com_names_pass_on_windows() {
        for good in ["COM1", "com12", r"\\.\COM256"] {
            assert!(is_com_name(good), "{good}");
        }
        for bad in [
            r"\\host\share\x",
            r"\\.\pipe\name",
            r"\\.\PhysicalDrive0",
            "COM",
            "COM1234",
            "COM1:",
            "LPT1",
        ] {
            assert!(!is_com_name(bad), "{bad}");
        }
    }
}
