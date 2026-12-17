use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
#[cfg(test)]
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, ipc::Channel};

const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
const MERGE_CHUNK_LIMIT: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TerminalFrame {
    pub(crate) sequence: usize,
    pub(crate) data: Vec<u8>,
    pub(crate) cols: Option<u16>,
    pub(crate) rows: Option<u16>,
    pub(crate) closed: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TerminalSnapshot {
    pub(crate) frames: Vec<TerminalFrame>,
    pub(crate) sequence: usize,
    pub(crate) closed: bool,
}

struct Output {
    frames: VecDeque<TerminalFrame>,
    size: usize,
    limit: usize,
    sequence: usize,
    base_size: Option<(u16, u16)>,
    subscriber: Option<Channel<TerminalFrame>>,
    error: Option<String>,
    closed: bool,
}

impl Output {
    fn new(limit: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            size: 0,
            limit,
            sequence: 0,
            base_size: None,
            subscriber: None,
            error: None,
            closed: false,
        }
    }

    fn trim_leading_utf8_continuations(data: &mut Vec<u8>) -> usize {
        let skip = data
            .iter()
            .take(3)
            .take_while(|&&byte| (byte & 0b1100_0000) == 0b1000_0000)
            .count();
        if skip > 0 {
            data.drain(..skip);
        }
        skip
    }

    fn record(&mut self, mut frame: TerminalFrame) {
        if frame.data.len() > self.limit {
            while let Some(oldest) = self.frames.pop_front() {
                if let (Some(cols), Some(rows)) = (oldest.cols, oldest.rows) {
                    self.base_size = Some((cols, rows));
                }
            }
            self.size = 0;
            let drop_len = frame.data.len() - self.limit;
            frame.data.drain(..drop_len);
            Self::trim_leading_utf8_continuations(&mut frame.data);
            self.size = frame.data.len();
            self.frames.push_back(frame);
            return;
        }

        let mut evicted_bytes = false;
        while self.size + frame.data.len() > self.limit {
            let Some(oldest) = self.frames.pop_front() else {
                break;
            };
            if !oldest.data.is_empty() {
                evicted_bytes = true;
            }
            self.size = self.size.saturating_sub(oldest.data.len());
            if let (Some(cols), Some(rows)) = (oldest.cols, oldest.rows) {
                self.base_size = Some((cols, rows));
            }
        }
        if evicted_bytes {
            if let Some(front) = self.frames.iter_mut().find(|frame| !frame.data.is_empty()) {
                let trimmed = Self::trim_leading_utf8_continuations(&mut front.data);
                self.size = self.size.saturating_sub(trimmed);
            }
        }

        let pure_data = frame.cols.is_none() && frame.rows.is_none() && !frame.closed && !frame.data.is_empty();
        if pure_data {
            if let Some(back) = self.frames.back_mut() {
                if back.cols.is_none()
                    && back.rows.is_none()
                    && !back.closed
                    && back.data.len() + frame.data.len() <= MERGE_CHUNK_LIMIT
                {
                    self.size += frame.data.len();
                    back.data.extend_from_slice(&frame.data);
                    back.sequence = frame.sequence;
                    return;
                }
            }
        }
        self.size += frame.data.len();
        self.frames.push_back(frame);
    }

    fn snapshot(&self) -> TerminalSnapshot {
        let mut frames = Vec::new();
        let first_has_size = self
            .frames
            .front()
            .is_some_and(|frame| frame.cols.is_some() && frame.rows.is_some());
        if let Some((cols, rows)) = self.base_size {
            if !first_has_size {
                frames.push(TerminalFrame {
                    sequence: 0,
                    data: Vec::new(),
                    cols: Some(cols),
                    rows: Some(rows),
                    closed: false,
                });
            }
        }
        frames.extend(self.frames.iter().cloned());
        TerminalSnapshot {
            frames: compact_frames(frames),
            sequence: self.sequence,
            closed: self.closed,
        }
    }
}

pub(crate) fn compact_frames(frames: impl IntoIterator<Item = TerminalFrame>) -> Vec<TerminalFrame> {
    let mut compacted: Vec<TerminalFrame> = Vec::new();
    for frame in frames {
        let has_size = frame.cols.is_some() && frame.rows.is_some();
        if frame.data.is_empty() && !has_size && !frame.closed {
            continue;
        }
        if let Some(last) = compacted.last_mut() {
            let last_has_size = last.cols.is_some() && last.rows.is_some();
            if !last_has_size && !last.closed && !has_size && !frame.closed {
                last.data.extend_from_slice(&frame.data);
                last.sequence = frame.sequence;
                continue;
            }
            if last.data.is_empty() && last_has_size && !last.closed && frame.data.is_empty() && has_size && !frame.closed {
                last.cols = frame.cols;
                last.rows = frame.rows;
                last.sequence = frame.sequence;
                continue;
            }
        }
        compacted.push(frame);
    }
    compacted
}

pub(crate) struct Session {
    output: Mutex<Output>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    size: Mutex<PtySize>,
    exited: AtomicBool,
    group_kill_failed: AtomicBool,
}

impl Session {
    fn spawn(command: std::process::Command) -> Result<Arc<Self>, String> {
        let mut builder = CommandBuilder::new(command.get_program());
        builder.args(command.get_args());
        if let Some(cwd) = command.get_current_dir() {
            builder.cwd(cwd);
        }
        for (key, value) in command.get_envs() {
            if let Some(value) = value {
                builder.env(key, value);
            } else {
                builder.env_remove(key);
            }
        }
        builder.env_remove("NO_COLOR");
        builder.env("TERM", "xterm-256color");
        builder.env("COLORTERM", "truecolor");
        builder.env("CLICOLOR", "1");
        let size = PtySize::default();
        let pair = native_pty_system()
            .openpty(size)
            .map_err(|e| e.to_string())?;
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let child = pair
            .slave
            .spawn_command(builder)
            .map_err(|e| e.to_string())?;
        drop(pair.slave);
        let session = Arc::new(Self {
            output: Mutex::new(Output::new(OUTPUT_LIMIT)),
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            child: Mutex::new(child),
            size: Mutex::new(size),
            exited: AtomicBool::new(false),
            group_kill_failed: AtomicBool::new(false),
        });
        let reading = session.clone();
        std::thread::spawn(move || {
            let mut buffer = [0; 16 * 1024];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => reading.push(buffer[..count].to_vec(), None, false),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    // Linux PTYs report EIO when the last slave closes.
                    Err(error) if error.raw_os_error() == Some(5) => break,
                    Err(error) => {
                        reading.output.lock().unwrap().error =
                            Some(format!("读取终端失败：{error}"));
                        break;
                    }
                }
            }
            reading.push(Vec::new(), None, true);
        });
        Ok(session)
    }

    fn send_to_subscriber(output: &mut Output, frame: &TerminalFrame) {
        if output
            .subscriber
            .as_ref()
            .is_some_and(|subscriber| subscriber.send(frame.clone()).is_err())
        {
            output.subscriber = None;
        }
    }

    fn push(&self, data: Vec<u8>, size: Option<PtySize>, closed: bool) {
        let mut output = self.output.lock().unwrap();
        if output.closed {
            return;
        }
        output.closed = closed;
        output.sequence += 1;
        let frame = TerminalFrame {
            sequence: output.sequence,
            data,
            cols: size.map(|s| s.cols),
            rows: size.map(|s| s.rows),
            closed,
        };
        Self::send_to_subscriber(&mut output, &frame);
        output.record(frame);
    }

    fn attach(&self, subscriber: Channel<TerminalFrame>) -> TerminalSnapshot {
        let mut output = self.output.lock().unwrap();
        output.subscriber = Some(subscriber);
        output.snapshot()
    }

    fn snapshot(&self) -> TerminalSnapshot {
        self.output.lock().unwrap().snapshot()
    }

    fn detach(&self, channel_id: u32) {
        let mut output = self.output.lock().unwrap();
        if output
            .subscriber
            .as_ref()
            .is_some_and(|subscriber| subscriber.id() == channel_id)
        {
            output.subscriber = None;
        }
    }

    fn write(&self, data: &[u8]) -> Result<(), String> {
        if data.len() > 64 * 1024 {
            return Err("终端输入过长".into());
        }
        if self.output.lock().unwrap().closed {
            return Err("终端已关闭".into());
        }
        self.writer
            .lock()
            .unwrap()
            .write_all(data)
            .map_err(|e| e.to_string())?;
        if data == b"\x03" {
            self.output.lock().unwrap().error = Some("执行已中断".into());
        }
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        if !(2..=500).contains(&cols) || !(2..=200).contains(&rows) {
            return Err("终端尺寸无效".into());
        }
        if self.output.lock().unwrap().closed {
            return Ok(());
        }
        let mut current = self.size.lock().unwrap();
        if current.cols == cols && current.rows == rows {
            return Ok(());
        }
        let size = PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        };
        // Record the resize before the CLI's redraw arrives on the reader.
        let mut output = self.output.lock().unwrap();
        if output.closed {
            return Ok(());
        }
        self.master
            .lock()
            .unwrap()
            .resize(size)
            .map_err(|e| e.to_string())?;
        *current = size;
        output.sequence += 1;
        let frame = TerminalFrame {
            sequence: output.sequence,
            data: Vec::new(),
            cols: Some(cols),
            rows: Some(rows),
            closed: false,
        };
        Self::send_to_subscriber(&mut output, &frame);
        output.record(frame);
        Ok(())
    }

    pub(crate) fn error(&self) -> Option<String> {
        self.output.lock().unwrap().error.clone()
    }

    pub(crate) fn closed(&self) -> bool {
        self.output.lock().unwrap().closed
    }

    pub(crate) fn status(&self) -> Result<Option<portable_pty::ExitStatus>, String> {
        self.child
            .lock()
            .unwrap()
            .try_wait()
            .map_err(|e| e.to_string())
    }

    pub(crate) fn stop(&self) -> bool {
        let Ok(mut child) = self.child.lock() else {
            return false;
        };
        if self.exited.load(Ordering::SeqCst) {
            return true;
        }
        let child_status = child.try_wait();
        #[cfg(unix)]
        let mut killed_child_group = false;
        #[cfg(not(unix))]
        let killed_child_group = false;

        #[cfg(unix)]
        {
            let current_pid = std::process::id() as i32;
            let foreground_group = match self.master.lock() {
                Ok(master) => master
                    .process_group_leader()
                    .filter(|&group| group > 0 && group != current_pid),
                Err(_) => {
                    self.group_kill_failed.store(true, Ordering::SeqCst);
                    None
                }
            };
            let child_group = if matches!(child_status, Ok(None)) {
                child
                    .process_id()
                    .and_then(|pid| i32::try_from(pid).ok())
                    .filter(|&pid| pid > 0 && pid != current_pid)
            } else {
                None
            };
            let mut kill_group = |group: i32| {
                let killed = unsafe { libc::kill(-group, libc::SIGKILL) == 0 };
                if killed {
                    if Some(group) == child_group {
                        killed_child_group = true;
                    }
                } else if std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                    self.group_kill_failed.store(true, Ordering::SeqCst);
                }
            };
            if let Some(group) = foreground_group {
                kill_group(group);
            }
            if let Some(group) = child_group
                && Some(group) != foreground_group
            {
                kill_group(group);
            }
        }

        let child_exited = if matches!(child_status, Ok(Some(_))) {
            true
        } else if killed_child_group || child.kill().is_ok() {
            child.wait().is_ok()
        } else {
            matches!(child.try_wait(), Ok(Some(_)))
        };

        let confirmed = child_exited && !self.group_kill_failed.load(Ordering::SeqCst);
        if confirmed {
            self.exited.store(true, Ordering::SeqCst);
        }
        confirmed
    }
}

#[derive(Default)]
pub(crate) struct Terminals {
    sessions: Mutex<HashMap<i64, Arc<Session>>>,
    attachments: Mutex<HashMap<i64, (u64, bool)>>,
}

impl Terminals {
    pub(crate) fn start(
        &self,
        id: i64,
        command: tokio::process::Command,
    ) -> Result<Arc<Session>, String> {
        let session = Session::spawn(command.into_std())?;
        if let Some(previous) = self.sessions.lock().unwrap().insert(id, session.clone()) {
            previous.stop();
        }
        Ok(session)
    }

    fn session(&self, id: i64) -> Option<Arc<Session>> {
        self.sessions.lock().unwrap().get(&id).cloned()
    }

    pub(crate) async fn finished_snapshot(&self, id: i64) -> Option<TerminalSnapshot> {
        let session = self.session(id)?;
        // Process exit can precede the reader's last frame. Keep those final
        // bytes before the queue removes the live session.
        for _ in 0..200 {
            if session.closed() { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Some(session.snapshot())
    }

    pub(crate) fn remove(&self, id: i64) {
        if let Some(session) = self.sessions.lock().unwrap().remove(&id) {
            session.stop();
        }
    }

    pub(crate) fn stop_session(&self, id: i64) -> bool {
        let session = self.sessions.lock().unwrap().get(&id).cloned();
        match session {
            Some(session) => session.stop(),
            None => true,
        }
    }

    pub(crate) fn prune(&self, jobs: &HashSet<i64>) {
        self.sessions.lock().unwrap().retain(|id, session| {
            if *id < 0 || jobs.contains(id) {
                true
            } else {
                session.stop();
                false
            }
        });
        self.attachments
            .lock()
            .unwrap()
            .retain(|id, _| *id < 0 || jobs.contains(id));
    }

    pub(crate) fn stop_all(&self) {
        for session in self.sessions.lock().unwrap().values() {
            session.stop();
        }
    }
}

#[cfg(test)]
pub(crate) struct Execution(pub Arc<Session>);
#[cfg(test)]
impl Drop for Execution {
    fn drop(&mut self) {
        let _ = self.0.stop();
    }
}

#[cfg(test)]
pub(crate) fn saved_snapshot(tx: &Transaction, id: i64) -> crate::database::DbResult<Option<TerminalSnapshot>> {
    crate::terminal_storage::load_raw_snapshot(tx, id)?
        .map(crate::terminal_storage::decode_snapshot)
        .transpose()
}

#[tauri::command]
pub(crate) async fn attach_reply_terminal(
    app: AppHandle,
    job_id: i64,
    attachment_id: u64,
    on_data: Channel<TerminalFrame>,
) -> Result<Option<TerminalSnapshot>, String> {
    let terminals = app.state::<Terminals>();
    {
        let mut attachments = terminals.attachments.lock().unwrap();
        let request = attachments.entry(job_id).or_insert((attachment_id, true));
        if attachment_id > request.0 {
            *request = (attachment_id, true);
        }
    }
    // The queue announces running before CLI environment discovery completes.
    for _ in 0..100 {
        {
            let attachments = terminals.attachments.lock().unwrap();
            if attachments.get(&job_id) != Some(&(attachment_id, true)) {
                return Ok(None);
            }
            if let Some(session) = terminals.session(job_id) {
                return Ok(Some(session.attach(on_data)));
            }
        }
        let (raw_saved, available) = app
            .state::<crate::database::Database>()
            .transaction(|tx| {
                Ok((crate::terminal_storage::load_raw_snapshot(tx, job_id)?, tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM reply_jobs WHERE id=? AND status='running')",
                    [job_id],
                    |r| r.get::<_, bool>(0),
                )?))
            })
            .map_err(|e| e.to_string())?;
        if let Some(raw) = raw_saved {
            let snapshot = tauri::async_runtime::spawn_blocking(move || {
                crate::terminal_storage::decode_snapshot(raw).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())??;
            return Ok(Some(snapshot));
        }
        if !available {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("连接终端超时".into())
}

#[tauri::command]
pub(crate) async fn write_reply_terminal(
    app: AppHandle,
    job_id: i64,
    data: Vec<u8>,
) -> Result<(), String> {
    let session = app
        .state::<Terminals>()
        .session(job_id)
        .ok_or("终端不可用")?;
    tauri::async_runtime::spawn_blocking(move || session.write(&data))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) fn detach_reply_terminal(
    app: AppHandle,
    job_id: i64,
    attachment_id: u64,
    channel_id: u32,
) {
    let terminals = app.state::<Terminals>();
    let mut attachments = terminals.attachments.lock().unwrap();
    let request = attachments.entry(job_id).or_insert((attachment_id, false));
    if request.0 == attachment_id {
        request.1 = false;
    }
    if let Some(session) = terminals.session(job_id) {
        session.detach(channel_id);
    }
}

#[tauri::command]
pub(crate) fn resize_reply_terminal(
    app: AppHandle,
    job_id: i64,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    app.state::<Terminals>()
        .session(job_id)
        .ok_or("终端不可用")?
        .resize(cols, rows)
}

#[tauri::command]
pub(crate) async fn stop_reply_terminal(app: AppHandle, job_id: i64) -> Result<(), String> {
    let session = app
        .state::<Terminals>()
        .session(job_id)
        .ok_or("终端不可用")?;
    session.output.lock().unwrap().error = Some("执行已中断".into());
    tauri::async_runtime::spawn_blocking(move || session.stop())
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn native_pty_preserves_ansi_input_resize_and_exit() {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", r#"test -t 0 && test -t 1 || exit 42; printf '\033[32mREADY\033[0m\n'; read answer; stty size; printf '%s\n' "$answer"; exit 7"#]);
        let session = Session::spawn(command).unwrap();
        let guard = Execution(session.clone());
        session.resize(96, 32).unwrap();
        session.write(b"terminal-input\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = session.status().unwrap() {
                break status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "PTY child did not exit"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        while !session.output.lock().unwrap().closed {
            assert!(
                std::time::Instant::now() < deadline,
                "PTY output did not drain"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = session.output.lock().unwrap();
        let bytes: Vec<u8> = output
            .frames
            .iter()
            .flat_map(|f| f.data.iter().copied())
            .collect();
        let text = String::from_utf8(bytes).unwrap();
        assert!(
            text.contains("\x1b[32mREADY\x1b[0m"),
            "ANSI was lost: {text:?}"
        );
        assert!(text.contains("32 96"), "PTY did not resize: {text:?}");
        assert!(text.contains("terminal-input"));
        assert_eq!(status.exit_code(), 7);
        assert!(
            output
                .frames
                .iter()
                .any(|f| f.cols == Some(96) && f.rows == Some(32))
        );
        assert!(output.frames.back().unwrap().closed);
        drop(output);
        drop(guard);
    }

    #[test]
    fn stopping_a_terminal_closes_its_tool_processes() {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "sleep 60 & printf 'READY\\n'; wait"]);
        let session = Session::spawn(command).unwrap();
        let _guard = Execution(session.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while session.output.lock().unwrap().size == 0 {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        session.write(b"\x03").unwrap();
        assert_eq!(session.error().as_deref(), Some("执行已中断"));
        session.stop();
        while !session.output.lock().unwrap().closed {
            assert!(
                std::time::Instant::now() < deadline,
                "PTY tool process retained the terminal"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(session.status().unwrap().is_some());
        session.stop();
    }

    #[test]
    fn reply_pruning_preserves_independent_naming_sessions() {
        let terminals = Terminals::default();
        let start_session = |id| {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", "read answer"]);
            terminals.start(id, command).unwrap()
        };
        let active = start_session(1);
        let _active_guard = Execution(active.clone());
        let expired = start_session(2);
        let _expired_guard = Execution(expired.clone());
        let naming = start_session(-2);
        let _naming_guard = Execution(naming.clone());
        terminals.attachments.lock().unwrap().extend([
            (1, (1, true)),
            (2, (2, true)),
            (-2, (3, true)),
        ]);

        terminals.prune(&HashSet::from([1]));

        assert!(terminals.session(1).is_some());
        assert!(active.status().unwrap().is_none());
        assert!(terminals.session(2).is_none());
        assert!(expired.status().unwrap().is_some());
        assert!(terminals.session(-2).is_some());
        assert!(naming.status().unwrap().is_none());
        let attachments = terminals.attachments.lock().unwrap();
        assert_eq!(attachments.get(&1), Some(&(1, true)));
        assert!(!attachments.contains_key(&2));
        assert_eq!(attachments.get(&-2), Some(&(3, true)));
        drop(attachments);

        terminals.remove(-2);
        assert!(terminals.session(-2).is_none());
        assert!(naming.status().unwrap().is_some());
    }

    #[test]
    fn rolling_output_retains_latest_bytes_and_base_size_without_failing() {
        let mut output = Output::new(16);
        output.sequence += 1;
        output.record(TerminalFrame {
            sequence: output.sequence,
            data: Vec::new(),
            cols: Some(120),
            rows: Some(40),
            closed: false,
        });
        for chunk in [b"1234567890".as_slice(), b"abcdefghij".as_slice(), b"klmnop".as_slice()] {
            output.sequence += 1;
            output.record(TerminalFrame {
                sequence: output.sequence,
                data: chunk.to_vec(),
                cols: None,
                rows: None,
                closed: false,
            });
        }
        output.closed = true;
        output.sequence += 1;
        output.record(TerminalFrame {
            sequence: output.sequence,
            data: Vec::new(),
            cols: None,
            rows: None,
            closed: true,
        });

        assert!(output.error.is_none());
        assert!(output.size <= 16);
        let snapshot = output.snapshot();
        assert!(snapshot.closed);
        assert_eq!(snapshot.sequence, output.sequence);
        assert_eq!(snapshot.frames[0].cols, Some(120));
        assert_eq!(snapshot.frames[0].rows, Some(40));
        let bytes: Vec<u8> = snapshot.frames.iter().flat_map(|f| f.data.iter().copied()).collect();
        assert_eq!(String::from_utf8(bytes).unwrap(), "abcdefghijklmnop");
        assert!(snapshot.frames.last().unwrap().closed);
    }

    #[test]
    fn oversized_single_chunk_keeps_valid_utf8_tail() {
        let mut output = Output::new(8);
        output.sequence += 1;
        output.record(TerminalFrame {
            sequence: output.sequence,
            data: "你好世界终端".as_bytes().to_vec(),
            cols: None,
            rows: None,
            closed: false,
        });
        let snapshot = output.snapshot();
        let bytes: Vec<u8> = snapshot.frames.iter().flat_map(|f| f.data.iter().copied()).collect();
        let text = String::from_utf8(bytes).unwrap();
        assert_eq!(text, "终端");
    }
}
