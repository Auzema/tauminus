// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One PTY per reviewed, interactive assignment. A view borrows a bounded byte
//! history and can detach without affecting the process. Input is scoped to a
//! particular generation, including when a follow-up reuses the worker id.
use super::process::Failure;
use super::{AgentCli, CommandError, Destination, Job, Target, invalid, refused};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauminus_agents::{LaunchPlan, Screen};
use tauminus_app::ports::{AgentLink, TerminalEvent, TerminalInput, TerminalStream};
use tauminus_app::{LocalShells, SshHosts};
use tauminus_domain::{HostRef, TerminalSize, agent_status::Source};
use tokio::sync::{Semaphore, mpsc};

const COLS: u16 = 100;
const ROWS: u16 = 28;
const RETAIN: usize = 128 * 1024;
const CHUNK: usize = 32 * 1024;
// This limit is shared across parent tabs and runs. A slot is held until
// the old terminal has been closed, even if the user has collapsed its row.
static SLOTS: Semaphore = Semaphore::const_new(2);

pub(super) struct Launch {
    pub shells: LocalShells,
    pub ssh: Option<Arc<SshHosts>>,
    pub link: Option<AgentLink>,
    pub binding: Option<String>,
}

#[derive(Default)]
struct Console {
    generation: u64,
    end: u64,
    bytes: VecDeque<u8>,
    input: Option<mpsc::Sender<TerminalInput>>,
    attention: bool,
}

#[derive(Default)]
pub(super) struct Group {
    consoles: Mutex<HashMap<String, Console>>,
    notices: Mutex<VecDeque<serde_json::Value>>,
    signal: tokio::sync::Notify,
}

impl Group {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Console>> {
        self.consoles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub(super) fn notice(&self, id: &str, kind: &str) {
        let mut messages = self
            .notices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if messages.len() == 64 {
            messages.pop_front();
        }
        messages.push_back(json!({"id":id,"event":kind}));
        drop(messages);
        self.signal.notify_one();
    }
    pub(super) fn wake(&self) {
        self.signal.notify_one();
    }
    pub(super) fn take(&self) -> Vec<serde_json::Value> {
        self.notices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect()
    }
    pub(super) async fn wait(&self, job: &Job, batch: bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            let notified = self.signal.notified();
            if !job.working.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            let ready = self
                .notices
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|msg| !batch || msg["event"] != "completed");
            if ready || tokio::time::timeout_at(deadline, notified).await.is_err() {
                break;
            }
        }
    }
    fn attach(&self, id: &str, input: mpsc::Sender<TerminalInput>) {
        let mut map = self.lock();
        let c = map.entry(id.to_owned()).or_default();
        // Leave a gap between generations, so an old reader gets a reset.
        c.end += 1;
        c.generation += 1;
        c.bytes.clear();
        c.input = Some(input);
        c.attention = false;
    }
    fn append(&self, id: &str, data: &[u8]) {
        let mut map = self.lock();
        let Some(c) = map.get_mut(id) else { return };
        c.end += data.len() as u64;
        let tail = &data[data.len().saturating_sub(RETAIN)..];
        let drop = (c.bytes.len() + tail.len()).saturating_sub(RETAIN);
        c.bytes.drain(..drop);
        c.bytes.extend(tail);
    }
    fn detach(&self, id: &str) {
        if let Some(c) = self.lock().get_mut(id) {
            c.input = None;
            c.attention = false;
        }
    }
    pub(super) fn attention(&self, id: &str) -> bool {
        self.lock().get(id).is_some_and(|c| c.attention)
    }
    pub(super) fn screen(&self, id: &str, offset: u64) -> Result<String, CommandError> {
        let map = self.lock();
        let c = map
            .get(id)
            .ok_or_else(|| invalid("The worker terminal is not attached."))?;
        let first = c.end - c.bytes.len() as u64;
        let reset = offset < first || offset > c.end;
        let cursor = if reset { first } else { offset };
        let bytes = c
            .bytes
            .iter()
            .skip((cursor - first) as usize)
            .take(CHUNK)
            .copied()
            .collect::<Vec<u8>>();
        Ok(
            json!({"generation":c.generation,"offset":cursor+bytes.len() as u64,
            "reset":reset,"data":STANDARD.encode(bytes),"live":c.input.is_some(),
            "cols":COLS,"rows":ROWS})
            .to_string(),
        )
    }
    pub(super) fn keys(&self, id: &str, generation: u64, text: String) -> Result<(), CommandError> {
        if text.is_empty() || text.len() > 8192 || text.contains('\0') {
            return Err(invalid("Enter up to 8192 bytes in the worker terminal."));
        }
        let mut map = self.lock();
        let c = map
            .get_mut(id)
            .filter(|c| c.generation == generation)
            .ok_or_else(|| refused("The terminal has changed. Reopen the worker."))?;
        c.input
            .as_ref()
            .ok_or_else(|| refused("This worker has finished."))?
            .try_send(TerminalInput::Text(text))
            .map_err(|_| refused("Worker unavailable or busy. Input was not sent."))?;
        c.attention = false;
        Ok(())
    }
}

// Keep the end marker out of the launch prompt so that the TUI echoing
// its arguments cannot be mistaken for an answer.
fn prompt(input: &str, tag: &str) -> String {
    format!(
        "You are a Tauminus worker. Your turn code is {tag}. Complete the following assignment. Finish with a plain-text summary of at most 600 characters. On a new line put the word RESULT followed immediately by your turn code. Write your summary, then on a new line put the word END followed immediately by your turn code. For a question, use ASK followed immediately by the code and your question. Do not quote these instructions. Assignment: {input}"
    )
}
fn plan(
    dest: &Destination,
    t: &Target,
    input: &str,
    tag: &str,
    resume: Option<&str>,
) -> Result<LaunchPlan, Failure> {
    let mut argv = vec![dest.program.clone()];
    let mut task = prompt(input, tag);
    if cfg!(windows)
        && dest.host == HostRef::Local
        && matches!(
            dest.program.to_ascii_lowercase().rsplit('.').next(),
            Some("cmd" | "bat")
        )
    {
        task = task.replace("\r\n", "\n").replace(['\r', '\n'], " ⏎ ");
    }
    let mut args = Vec::new();
    match dest.cli {
        AgentCli::ClaudeCode => args.extend(["--permission-mode", "default"]),
        AgentCli::Codex => args.extend([
            "--ask-for-approval",
            "untrusted",
            "--sandbox",
            "workspace-write",
        ]),
        AgentCli::Antigravity => args.push("--sandbox"),
        AgentCli::OpenCode => {
            if let Some(session) = resume {
                args.extend(["--session", session]);
            }
        }
        _ => {
            return Err(Failure::Other(
                "This CLI has no interactive worker adapter.".into(),
            ));
        }
    }
    if !t.model.is_empty() {
        args.extend(["--model", &t.model]);
    }
    if !t.profile.is_empty() {
        args.extend([
            if dest.cli == AgentCli::Codex {
                "--profile"
            } else {
                "--agent"
            },
            &t.profile,
        ]);
    }
    match dest.cli {
        AgentCli::Antigravity => args.push("--prompt-interactive"),
        AgentCli::OpenCode => args.push("--prompt"),
        _ => {}
    }
    argv.extend(args.into_iter().map(str::to_owned));
    argv.push(task);
    Ok(LaunchPlan {
        cli: dest.cli,
        mode: None,
        argv,
        env: vec![],
        status: Source::Screen,
    })
}

// A marker can be split at the right edge of a PTY or styled by the CLI.
// Match only this turn, leaving spaces and line breaks in the answer intact.
fn marker(text: &str, label: &str, tag: &str) -> Option<(usize, usize)> {
    let expected = format!("{label}{tag}");
    let mut position = 0;
    let mut start = 0;
    let mut found = None;
    for (i, ch) in text.char_indices() {
        if ch.is_whitespace() {
            continue;
        }
        if Some(ch) != expected.as_bytes().get(position).copied().map(char::from) {
            position = 0;
        }
        if position == 0 {
            if ch != char::from(expected.as_bytes()[0]) {
                continue;
            }
            start = i;
        }
        position += 1;
        if position == expected.len() {
            found = Some((start, i + 1));
            position = 0;
        }
    }
    found
}

fn report(screen: &str, tag: &str) -> Option<String> {
    let (_, start) = marker(screen, "RESULT", tag)?;
    let (end, _) = marker(&screen[start..], "END", tag)?;
    let result = screen[start..start + end]
        .trim_matches(|c: char| c.is_whitespace() || c == ':' || c == '*');
    (!result.is_empty()).then(|| result.to_owned())
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn room() -> bool {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut info = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: info is a live, sized output struct for the duration of this call.
    let ok = unsafe { GlobalMemoryStatusEx(&raw mut info) };
    ok != 0 && info.ullAvailPageFile >= 3 * 1024 * 1024 * 1024
}
#[cfg(not(windows))]
fn room() -> bool {
    true
}

fn fail(reason: &str) -> Failure {
    Failure::Other(reason.to_owned())
}

pub(super) async fn admit(
    job: &Job,
    index: usize,
    host: &HostRef,
) -> Result<tokio::sync::SemaphorePermit<'static>, String> {
    let mut stop = job.stop[index].subscribe();
    let permit = tokio::select! {
        biased;
        _=stop.wait_for(|cancel|*cancel)=>return Err("Stopped.".into()),
        permit=SLOTS.acquire()=>permit.map_err(|_|"Worker slots unavailable.".to_owned())?,
    };
    if host == &HostRef::Local && !room() {
        return Err(
            "Low Windows commit headroom. Free memory before starting another local worker.".into(),
        );
    }
    Ok(permit)
}

pub(super) async fn run(
    job: &Arc<Job>,
    index: usize,
    dest: &Destination,
    launch: &Launch,
    path: &str,
    t: &Target,
    input: &str,
    resume: Option<&str>,
) -> Result<String, Failure> {
    if dest.host != HostRef::Local {
        let ssh = launch
            .ssh
            .as_ref()
            .ok_or_else(|| fail("SSH unavailable."))?;
        let lease = ssh
            .install_lease(&dest.host)
            .await
            .map_err(|_| fail("Reconnect this host."))?;
        if Some(&lease.binding) != launch.binding.as_ref()
            || launch.link.as_ref().is_none_or(AgentLink::retired)
        {
            return Err(fail(
                "Host connection changed. Review the destination again.",
            ));
        }
    }
    let tag = format!("{:08X}", rand::random::<u32>());
    let plan = plan(dest, t, input, &tag, resume)?;
    let size = TerminalSize::new(COLS, ROWS).expect("valid worker grid");
    if job.stopped(index) {
        return Err(fail("Stopped."));
    }
    let stream = crate::agents::plain::open_worker(
        plan,
        &dest.host,
        path,
        &launch.shells,
        launch.ssh.as_ref(),
        launch.link.as_ref(),
        size,
    )
    .await
    .map_err(|e| Failure::Other(e.message))?;
    drive(
        job,
        index,
        stream,
        &tag,
        size,
        cfg!(windows) && dest.host == HostRef::Local,
    )
    .await
}

/// Windows starts each local pseudoconsole with INHERIT_CURSOR. ConPTY
/// blocks the child until the terminal replies to its initial DSR. A worker
/// can have no viewer, so handle that one query on the owning side. Never
/// answer queries from SSH, history, or later application output.
struct InitialCursor {
    matched: usize,
    remaining: usize,
}

impl InitialCursor {
    fn new(local_windows: bool) -> Self {
        Self {
            matched: 0,
            remaining: if local_windows { 4096 } else { 0 },
        }
    }

    fn feed(&mut self, bytes: &[u8]) -> Option<TerminalInput> {
        const QUERY: &[u8] = b"\x1b[6n";
        for &byte in bytes.iter().take(self.remaining) {
            self.remaining -= 1;
            if byte == QUERY[self.matched] {
                self.matched += 1;
                if self.matched == QUERY.len() {
                    self.remaining = 0;
                    // A fresh worker grid starts in its top-left cell.
                    return Some(TerminalInput::Data(b"\x1b[1;1R".to_vec()));
                }
            } else {
                self.matched = usize::from(byte == QUERY[0]);
            }
        }
        None
    }
}

async fn drive(
    job: &Arc<Job>,
    index: usize,
    mut stream: TerminalStream,
    tag: &str,
    size: TerminalSize,
    local_windows: bool,
) -> Result<String, Failure> {
    let mut cursor = InitialCursor::new(local_windows);
    let id = job.node(index, |n| n.id.clone());
    job.terminals.attach(&id, stream.input.clone());
    job.node(index, |n| {
        n.terminal = true;
        n.event("Interactive terminal open.");
    });
    let mut stop = job.stop[index].subscribe();
    let mut screen = Screen::new(size);
    let deadline = tokio::time::sleep(Duration::from_mins(30));
    tokio::pin!(deadline);
    let mut inspect = tokio::time::interval(Duration::from_millis(240));
    inspect.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut dirty = false;
    let mut notified = false;

    let mut exited = false;
    let result = loop {
        tokio::select! {
            biased;
            _=stop.wait_for(|cancel|*cancel)=>break Err(fail("Stopped.")),
            ()=&mut deadline=>break Err(fail("Worker reached the 30 minute limit.")),
            _=inspect.tick(),if dirty=>{
                dirty=false;
                let text=screen.text();
                if let Some(reply)=report(&text,tag){break Ok(reply);}
                let lower=text.to_ascii_lowercase();
                let needs=marker(&text,"ASK",tag).is_some()||["allow this action?", "permission required", "do you trust the files", "approve this command", "press enter to confirm", "yes, allow once", "do you want to proceed?"].iter().any(|p|lower.contains(p));
                if needs && !notified {
                    if let Some(c)=job.terminals.lock().get_mut(&id){c.attention=true;}
                    job.node(index,|n|n.event("Needs input. Open this worker's terminal."));
                    job.terminals.notice(&id,"needsInput");
                }
                notified=needs;
            },
            event=stream.events.recv()=>match event{
                Some(TerminalEvent::Output(bytes))=>{
                    if let Some(reply) = cursor.feed(&bytes)
                        && stream.input.try_send(reply).is_err()
                    {
                        break Err(fail("Could not initialize the Windows worker terminal."));
                    }
                    job.terminals.append(&id,&bytes);
                    screen.feed(&bytes);
                    dirty=true;
                }
                Some(TerminalEvent::Drawn)=>{}
                Some(TerminalEvent::Exited{code})=>{
                    exited=true;
                    let text=screen.text();
                    if let Some(reply)=report(&text,tag){break Ok(reply);}
                    // A clean exit can follow a login prompt or echo. Only return explicit reports.
                    break Err(Failure::Other(format!("Worker exited ({code:?}) without a report. See the terminal.")));
                }
                Some(TerminalEvent::Lost|TerminalEvent::Closed)|None=>break Err(fail("Terminal disconnected. Verify the process before retrying.")),
            }
        }
    };
    job.terminals.detach(&id);
    if !exited {
        stream.terminator.terminate();
        let done = async {
            while let Some(event) = stream.events.recv().await {
                if matches!(
                    event,
                    TerminalEvent::Exited { .. } | TerminalEvent::Closed | TerminalEvent::Lost
                ) {
                    return;
                }
            }
        };
        if tokio::time::timeout(Duration::from_secs(2), done)
            .await
            .is_err()
        {
            stream.terminator.kill();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::super::tests::job;
    use super::*;
    use tauminus_app::ports::{PtyLauncher, Terminator};
    use tauminus_domain::LocalShell;

    #[test]
    fn does_not_treat_the_assignment_or_other_worker_report_as_a_reply() {
        let task = prompt("Reply in Vietnamese", "789ABC");
        assert!(report(&task, "789ABC").is_none());
        assert!(report("RESULT0123 hi END0123", "789ABC").is_none());
        assert!(report("RESULT789ABC still writing", "789ABC").is_none());
        assert_eq!(
            report("RE\nSULT 789ABC\nĐã xong\nEND789A\nBC", "789ABC").as_deref(),
            Some("Đã xong")
        );
        assert_eq!(
            report("junk RESULT789ABC xin chào END789ABC prompt", "789ABC").as_deref(),
            Some("xin chào")
        );
    }

    #[tokio::test]
    async fn reattachment_has_a_new_generation_and_bounded_history() {
        let stream = Group::default();
        let (tx, mut inbox) = mpsc::channel(2);
        stream.attach("worker-1", tx.clone());
        stream.append("worker-1", &vec![42; RETAIN + 100]);
        let page: serde_json::Value =
            serde_json::from_str(&stream.screen("worker-1", 0).unwrap()).unwrap();
        assert_eq!(page["generation"], 1);
        assert_eq!(page["reset"], true);
        assert_eq!(
            STANDARD
                .decode(page["data"].as_str().unwrap())
                .unwrap()
                .len(),
            CHUNK
        );
        let cursor = page["offset"].as_u64().unwrap();
        let next: serde_json::Value =
            serde_json::from_str(&stream.screen("worker-1", cursor).unwrap()).unwrap();
        assert_eq!(next["reset"], false);
        assert!(stream.keys("worker-2", 1, "wrong session".into()).is_err());
        stream.detach("worker-1");
        assert!(stream.keys("worker-1", 1, "old".into()).is_err());
        stream.attach("worker-1", tx);
        assert!(stream.keys("worker-1", 1, "late".into()).is_err());
        stream.keys("worker-1", 2, "ok".into()).unwrap();
        assert_eq!(inbox.recv().await, Some(TerminalInput::Text("ok".into())));
    }

    #[tokio::test]
    async fn waiting_parent_is_woken_only_by_its_own_workers() {
        let first = job("/tmp");
        let second = job("/tmp");
        let listener = first.terminals.wait(&first, false);
        tokio::pin!(listener);
        second.terminals.notice("worker-1", "failed");
        assert!(
            tokio::time::timeout(Duration::from_millis(15), &mut listener)
                .await
                .is_err()
        );
        first.terminals.notice("worker-1", "needsInput");
        tokio::time::timeout(Duration::from_secs(1), listener)
            .await
            .unwrap();
        assert_eq!(
            first.terminals.take(),
            vec![json!({"id":"worker-1","event":"needsInput"})]
        );
        assert!(first.terminals.take().is_empty());
        assert_eq!(second.terminals.take()[0]["event"], "failed");
    }

    #[tokio::test]
    async fn batch_wait_ignores_partial_success_but_wakes_for_input_and_cancellation() {
        let batch = job("/tmp");
        batch.terminals.notice("worker-1", "completed");
        let wait = batch.terminals.wait(&batch, true);
        tokio::pin!(wait);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut wait)
                .await
                .is_err()
        );
        batch.terminals.notice("worker-2", "needsInput");
        tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .unwrap();
        assert_eq!(batch.terminals.take().len(), 2);
        batch.stop(1);
        assert!(admit(&batch, 1, &HostRef::Local).await.is_err());
        assert_eq!(
            batch.terminals.take(),
            vec![json!({"id":"worker-1","event":"stopped"})]
        );
    }

    #[test]
    fn local_conpty_gets_one_startup_reply_even_without_a_viewer() {
        let prefix = b"\x1b[?25l\x1b[6n";
        for cut in 0..prefix.len() {
            let mut cursor = InitialCursor::new(true);
            assert_eq!(cursor.feed(&prefix[..cut]), None);
            assert_eq!(
                cursor.feed(&prefix[cut..]),
                Some(TerminalInput::Data(b"\x1b[1;1R".to_vec()))
            );
            assert_eq!(cursor.feed(prefix), None);
        }
        let mut remote = InitialCursor::new(false);
        assert_eq!(remote.feed(prefix), None);
        let mut late = InitialCursor::new(true);
        assert_eq!(late.feed(&[b' '; 4096]), None);
        assert_eq!(late.feed(prefix), None);
    }

    #[tokio::test]
    async fn startup_query_unblocks_the_cli_before_a_viewer_subscribes() {
        let job = job("/tmp");
        let (tx, events) = mpsc::channel(5);
        let (input, mut keys) = mpsc::channel(4);
        let stream = TerminalStream {
            input,
            events,
            terminator: Box::new(Closed),
        };
        tx.send(TerminalEvent::Output(b"\x1b[".to_vec()))
            .await
            .unwrap();
        tx.send(TerminalEvent::Output(b"6n".to_vec()))
            .await
            .unwrap();
        let task = tokio::spawn(async move {
            drive(
                &job,
                1,
                stream,
                "T1",
                TerminalSize::new(COLS, ROWS).unwrap(),
                true,
            )
            .await
        });
        let response = tokio::time::timeout(Duration::from_secs(3), keys.recv())
            .await
            .unwrap();
        assert_eq!(response, Some(TerminalInput::Data(b"\x1b[1;1R".to_vec())));
        tx.send(TerminalEvent::Output(b"RESULTT1 started ENDT1".to_vec()))
            .await
            .unwrap();
        tx.send(TerminalEvent::Exited { code: Some(0) })
            .await
            .unwrap();
        assert_eq!(task.await.unwrap().unwrap(), "started");
    }

    struct Closed;
    impl Terminator for Closed {
        fn terminate(&self) {}
    }
    #[tokio::test]
    async fn a_lost_channel_does_not_report_completion() {
        let job = job("/test");
        let (tx, events) = mpsc::channel(4);
        let (input, _keys) = mpsc::channel(4);
        tx.send(TerminalEvent::Lost).await.unwrap();
        let stream = TerminalStream {
            input,
            events,
            terminator: Box::new(Closed),
        };
        drop(tx);
        let result = drive(
            &job,
            1,
            stream,
            "T1",
            TerminalSize::new(COLS, ROWS).unwrap(),
            false,
        )
        .await;
        assert!(result.unwrap_err().message().contains("disconnected"));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_terminal_streams_a_question_and_accepts_an_answer_without_a_shell_tab() {
        let job = job("/tmp");
        let size = TerminalSize::new(COLS, ROWS).unwrap();
        let shell=LocalShell{program:Some("/bin/sh".into()),
            args:vec!["-c".into(),r#"test -t 0 && test -t 1 || exit 42; printf 'ASKT1 What is the answer?\r\n'; read -r reply; printf 'RESULTT1 %s ENDT1\r\n' "$reply"; sleep 5"#.into()],
            cwd:None,env:vec![],integration:false};
        let stream = tauminus_pty::NativePtyLauncher
            .launch(&shell, size)
            .unwrap();
        let copy = job.clone();
        let task = tokio::spawn(async move { drive(&copy, 1, stream, "T1", size, false).await });
        tokio::time::timeout(Duration::from_secs(4), job.terminals.wait(&job, false))
            .await
            .unwrap();
        assert!(job.terminals.attention("worker-1"));
        let page: serde_json::Value =
            serde_json::from_str(&job.terminals.screen("worker-1", 0).unwrap()).unwrap();
        let data = STANDARD.decode(page["data"].as_str().unwrap()).unwrap();
        assert!(String::from_utf8_lossy(&data).contains("What is the answer?"));
        job.terminals
            .keys("worker-1", 1, "xin chao\r".into())
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result, "xin chao");
        assert!(job.terminals.keys("worker-1", 1, "late".into()).is_err());
    }
}
