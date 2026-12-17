use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use serde_json::Value;

use crate::{
    database::DbResult,
    reply_control::{Completion, mark_input_received, record_failure},
};

#[derive(Default)]
struct ActiveRollouts {
    claimed_files: HashSet<PathBuf>,
    unpinned_counts: HashMap<(PathBuf, PathBuf), usize>,
}

static ACTIVE_ROLLOUTS: OnceLock<Mutex<ActiveRollouts>> = OnceLock::new();

fn active_rollouts() -> &'static Mutex<ActiveRollouts> {
    ACTIVE_ROLLOUTS.get_or_init(|| Mutex::new(ActiveRollouts::default()))
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) struct Rollout {
    root: PathBuf,
    cwd: PathBuf,
    target_session_id: Option<String>,
    expected_prompt: Option<String>,
    unpinned_key: Option<(PathBuf, PathBuf)>,
    claimed_paths: Vec<PathBuf>,
    checked: HashSet<PathBuf>,
    files: Vec<BufReader<File>>,
    session_id: Option<String>,
    model: Option<String>,
    turn: Option<String>,
    text: String,
    error: Option<String>,
}

impl Drop for Rollout {
    fn drop(&mut self) {
        if let Ok(mut guard) = active_rollouts().lock() {
            for path in self.claimed_paths.drain(..) {
                guard.claimed_files.remove(&path);
            }
            if let Some(key) = self.unpinned_key.take()
                && let Some(count) = guard.unpinned_counts.get_mut(&key)
            {
                if *count <= 1 {
                    guard.unpinned_counts.remove(&key);
                } else {
                    *count -= 1;
                }
            }
        }
    }
}

fn files(directory: &Path, output: &mut Vec<PathBuf>) -> io::Result<()> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            files(&entry.path(), output)?;
        } else if entry.path().extension().is_some_and(|s| s == "jsonl") {
            output.push(entry.path());
        }
    }
    Ok(())
}

fn task_error(value: &Value, last_error: Option<&str>) -> Option<String> {
    match value["type"].as_str()? {
        "turn_aborted" => Some("执行已中断".into()),
        "task_complete" | "turn_complete" => {
            if matches!(value["status"].as_str(), Some("cancelled" | "canceled")) {
                Some("执行已中断".into())
            } else if value["error"].is_null() {
                matches!(value["status"].as_str(), Some("failed" | "incomplete"))
                    .then(|| last_error.unwrap_or("Codex 任务未完成").to_owned())
            } else {
                Some(
                    value["error"]["message"]
                        .as_str()
                        .or_else(|| value["error"].as_str())
                        .unwrap_or("Codex 执行失败")
                        .into(),
                )
            }
        }
        _ => None,
    }
}

fn is_root_session_meta(value: &Value) -> bool {
    value["type"] == "session_meta"
        && value["payload"]["parent_thread_id"].is_null()
        && value["payload"]["source"]["subagent"].is_null()
        && value["payload"]["source"]["internal"].is_null()
        && value["payload"]["thread_source"] != "subagent"
}

fn session_meta_id(value: &Value) -> Option<&str> {
    value["payload"]["id"]
        .as_str()
        .or_else(|| value["payload"]["session_id"].as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

fn extract_user_prompt_from_record(value: &Value) -> Option<String> {
    if value["type"] == "event_msg" && value["payload"]["type"] == "user_message" {
        return value["payload"]["message"]
            .as_str()
            .or_else(|| value["payload"]["text"].as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
    }
    if value["type"] == "response_item" {
        let message = &value["payload"];
        if message["type"] == "message" && message["role"] == "user" {
            let joined = message["content"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let trimmed = joined.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

enum PromptMatch {
    Pending,
    Matched,
    Mismatched,
}

fn peek_prompt_match(file: &mut BufReader<File>, expected_prompt: &str) -> io::Result<PromptMatch> {
    let start_pos = file.stream_position()?;
    let expected = expected_prompt.trim();
    let mut result = PromptMatch::Pending;
    for _ in 0..32 {
        let mut line = String::new();
        file.read_line(&mut line)?;
        if !line.ends_with('\n') {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(observed) = extract_user_prompt_from_record(&value) {
            let matched = observed == expected
                || observed.contains(expected)
                || expected.contains(&observed);
            result = if matched {
                PromptMatch::Matched
            } else {
                PromptMatch::Mismatched
            };
            break;
        }
    }
    file.seek(SeekFrom::Start(start_pos))?;
    Ok(result)
}

impl Rollout {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(config: &Path, cwd: &Path) -> DbResult<Self> {
        Self::new_for_prompt(config, cwd, None)
    }

    pub(crate) fn new_for_prompt(
        config: &Path,
        cwd: &Path,
        expected_prompt: Option<&str>,
    ) -> DbResult<Self> {
        let root = config.join("sessions");
        let mut existing = Vec::new();
        files(&root, &mut existing)?;
        let key = (canonical_or_owned(&root), canonical_or_owned(cwd));
        if let Ok(mut guard) = active_rollouts().lock() {
            *guard.unpinned_counts.entry(key.clone()).or_insert(0) += 1;
        }
        Ok(Self {
            root,
            cwd: cwd.into(),
            target_session_id: None,
            expected_prompt: expected_prompt
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
            unpinned_key: Some(key),
            claimed_paths: Vec::new(),
            checked: existing.into_iter().collect(),
            files: Vec::new(),
            session_id: None,
            model: None,
            turn: None,
            text: String::new(),
            error: None,
        })
    }

    pub(crate) fn resume(config: &Path, cwd: &Path, session_id: &str) -> DbResult<Option<Self>> {
        let root = config.join("sessions");
        let mut existing = Vec::new();
        files(&root, &mut existing)?;
        let mut checked = HashSet::with_capacity(existing.len());
        let mut watched = Vec::new();
        let mut claimed_paths = Vec::new();
        for path in existing {
            checked.insert(path.clone());
            let mut file = BufReader::new(File::open(&path)?);
            let mut line = String::new();
            file.read_line(&mut line)?;
            if !line.ends_with('\n') {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if is_root_session_meta(&value) && session_meta_id(&value) == Some(session_id) {
                file.seek(SeekFrom::End(0))?;
                watched.push(file);
                claimed_paths.push(canonical_or_owned(&path));
            }
        }
        if watched.is_empty() {
            return Ok(None);
        }
        if let Ok(mut guard) = active_rollouts().lock() {
            for path in &claimed_paths {
                guard.claimed_files.insert(path.clone());
            }
        }
        Ok(Some(Self {
            root,
            cwd: cwd.into(),
            target_session_id: Some(session_id.to_owned()),
            expected_prompt: None,
            unpinned_key: None,
            claimed_paths,
            checked,
            files: watched,
            session_id: Some(session_id.to_owned()),
            model: None,
            turn: None,
            text: String::new(),
            error: None,
        }))
    }

    pub(crate) fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub(crate) fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn release_unpinned_slot(&mut self, guard: &mut ActiveRollouts) {
        if let Some(key) = self.unpinned_key.take()
            && let Some(count) = guard.unpinned_counts.get_mut(&key)
        {
            if *count <= 1 {
                guard.unpinned_counts.remove(&key);
            } else {
                *count -= 1;
            }
        }
    }

    pub(crate) fn discover_files(&mut self) -> DbResult<()> {
        if self.target_session_id.is_none() && !self.files.is_empty() {
            return Ok(());
        }
        let mut candidates = Vec::new();
        files(&self.root, &mut candidates)?;
        for path in candidates {
            if self.checked.contains(&path) {
                continue;
            }
            let canonical_path = canonical_or_owned(&path);
            let (already_claimed, concurrent_unpinned) = active_rollouts()
                .lock()
                .map(|guard| {
                    let claimed = guard.claimed_files.contains(&canonical_path);
                    let count = self
                        .unpinned_key
                        .as_ref()
                        .and_then(|key| guard.unpinned_counts.get(key).copied())
                        .unwrap_or(1);
                    (claimed, count > 1)
                })
                .unwrap_or((false, false));
            if self.target_session_id.is_none() && already_claimed {
                self.checked.insert(path);
                continue;
            }
            let mut file = BufReader::new(File::open(&path)?);
            let mut line = String::new();
            file.read_line(&mut line)?;
            // A new rollout may be visible before its metadata is flushed.
            if !line.ends_with('\n') {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                self.checked.insert(path);
                continue;
            };
            if !is_root_session_meta(&value) {
                self.checked.insert(path);
                continue;
            }
            if let Some(target) = &self.target_session_id {
                self.checked.insert(path);
                if session_meta_id(&value) == Some(target.as_str()) {
                    if let Ok(mut guard) = active_rollouts().lock() {
                        guard.claimed_files.insert(canonical_path.clone());
                    }
                    self.claimed_paths.push(canonical_path);
                    self.files.push(file);
                }
            } else if let Some(cwd) = value["payload"]["cwd"].as_str().map(Path::new)
                && (cwd == self.cwd || same_directory(cwd, &self.cwd))
            {
                if concurrent_unpinned
                    && let Some(expected) = self.expected_prompt.as_deref()
                {
                    match peek_prompt_match(&mut file, expected)? {
                        PromptMatch::Pending => continue,
                        PromptMatch::Mismatched => {
                            self.checked.insert(path);
                            continue;
                        }
                        PromptMatch::Matched => (),
                    }
                }
                let claimed = active_rollouts()
                    .lock()
                    .map(|mut guard| {
                        if guard.claimed_files.insert(canonical_path.clone()) {
                            self.release_unpinned_slot(&mut guard);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(true);
                self.checked.insert(path);
                if !claimed {
                    continue;
                }
                self.claimed_paths.push(canonical_path);
                self.session_id = session_meta_id(&value).map(str::to_owned);
                self.files.push(file);
                break;
            } else {
                self.checked.insert(path);
            }
        }
        Ok(())
    }

    pub(crate) fn poll(&mut self, control: &Path) -> DbResult<Option<Completion>> {
        self.discover_files()?;
        for index in 0..self.files.len() {
            loop {
                let offset = self.files[index].stream_position()?;
                let mut line = String::new();
                self.files[index].read_line(&mut line)?;
                if !line.ends_with('\n') {
                    self.files[index].seek(SeekFrom::Start(offset))?;
                    break;
                }
                if line.trim().is_empty() {
                    continue;
                }
                let value: Value = serde_json::from_str(&line)?;
                if value["type"] == "turn_context" {
                    if let Some(model) = value["payload"]["model"]
                        .as_str()
                        .map(str::trim)
                        .filter(|model| !model.is_empty())
                    {
                        self.model = Some(model.to_owned());
                    }
                    continue;
                }
                if value["type"] == "response_item" {
                    let message = &value["payload"];
                    if message["type"] == "message"
                        && message["role"] == "assistant"
                        && message["channel"] == "final"
                    {
                        self.text = message["content"]
                            .as_array()
                            .map(|content| {
                                content
                                    .iter()
                                    .filter_map(|c| c["text"].as_str())
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default();
                    }
                    continue;
                }
                if value["type"] != "event_msg" {
                    continue;
                }
                let event = &value["payload"];
                if self.target_session_id.is_some()
                    && matches!(
                        event["type"].as_str(),
                        Some("task_started" | "turn_started" | "user_message")
                    )
                {
                    mark_input_received(control)?;
                }
                if matches!(
                    event["type"].as_str(),
                    Some("task_started" | "turn_started")
                ) {
                    self.turn = event["turn_id"].as_str().map(str::to_owned);
                    self.text.clear();
                    self.error = None;
                }
                if let Some(turn) = &self.turn
                    && event["turn_id"].as_str().is_some_and(|id| id != turn)
                {
                    continue;
                }
                // The CLI owns tool recovery and request retries. An error event
                // alone cannot end the task; retain it only for an empty final turn.
                if event["type"] == "error" {
                    self.error = event["message"].as_str().map(str::to_owned);
                }
                let failure = task_error(event, self.error.as_deref());
                if let Some(error) = &failure {
                    record_failure(control, error)?;
                }
                if matches!(
                    event["type"].as_str(),
                    Some("task_complete" | "turn_complete")
                ) {
                    let text = event["last_agent_message"].as_str().unwrap_or(&self.text).to_owned();
                    let error = failure
                        .or_else(|| text.trim().is_empty().then(|| self.error.clone()).flatten());
                    return Ok(Some(Completion::native(text, error)));
                }
            }
        }
        Ok(None)
    }
}

fn same_directory(first: &Path, second: &Path) -> bool {
    matches!((first.canonicalize(), second.canonicalize()), (Ok(left), Ok(right)) if left == right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn follows_naming_rollout_when_the_temp_directory_is_a_symlink() {
        let root = tempfile::tempdir().unwrap();
        let directory = crate::workbench::session_directory().unwrap();
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(directory.path(), &alias).unwrap();
        let mut rollout = Rollout::new(root.path(), &alias).unwrap();
        let sessions = root.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        let metadata = json!({"type":"session_meta","payload":{"cwd":directory.path().canonicalize().unwrap(),"source":"cli"}});
        let completion = json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"首页文案优化"}});
        fs::write(sessions.join("naming.jsonl"), format!("{metadata}\n{completion}\n")).unwrap();
        let result = rollout.poll(root.path()).unwrap().unwrap();
        assert_eq!(result.text, "首页文案优化");
    }

    #[test]
    fn follows_only_the_tasks_rollout_and_waits_for_complete_records() {
        let root = tempfile::tempdir().unwrap();
        let control = tempfile::tempdir().unwrap();
        let session = root.path().join("sessions");
        fs::create_dir(&session).unwrap();
        let mut rollout = Rollout::new(root.path(), Path::new("/task")).unwrap();
        let records = [
            json!({"type":"session_meta","payload":{"cwd":"/task"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"turn","item":{"type":"CommandExecution","exit_code":101,"aggregated_output":"test failed"}}}),
            json!({"type":"event_msg","payload":{"type":"exec_command_end","turn_id":"turn","exit_code":1,"aggregated_output":"command failed"}}),
            json!({"type":"event_msg","payload":{"type":"mcp_tool_call_end","turn_id":"turn","result":{"Ok":{"isError":true}}}}),
            json!({"type":"event_msg","payload":{"type":"mcp_tool_call_end","turn_id":"turn","result":{"Err":"list_directory failed"}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"turn","item":{"type":"McpToolCall","status":"failed","tool":"list_directory"}}}),
            json!({"type":"event_msg","payload":{"type":"stream_error","turn_id":"turn","message":"retrying request"}}),
            json!({"type":"event_msg","payload":{"type":"error","turn_id":"turn","message":"request failed"}}),
        ];
        let path = session.join("task.jsonl");
        let mut contents = records.iter().map(|v| format!("{v}\n")).collect::<String>();
        let finish = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn","last_agent_message":"reply"}}).to_string();
        contents.push_str(&finish);
        fs::write(&path, contents).unwrap();
        fs::write(session.join("other.jsonl"), format!("{}\n{}\n", json!({"type":"session_meta","payload":{"cwd":"/other"}}), json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"wrong"}}))).unwrap();
        assert!(rollout.poll(control.path()).unwrap().is_none());
        assert!(crate::reply_control::result(control.path()).unwrap().is_none());
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        let completion = rollout.poll(control.path()).unwrap().unwrap();
        assert_eq!(completion.text, "reply");
        assert!(completion.error.is_none());
        assert!(crate::reply_control::result(control.path()).unwrap().is_none());
    }

    #[test]
    fn ignores_native_subagent_rollouts_in_the_same_directory() {
        let root = tempfile::tempdir().unwrap();
        let control = tempfile::tempdir().unwrap();
        let session = root.path().join("sessions");
        fs::create_dir(&session).unwrap();
        let mut rollout = Rollout::new(root.path(), Path::new("/task")).unwrap();
        for (name, metadata) in [
            ("child", json!({"cwd":"/task","parent_thread_id":"parent"})),
            ("review", json!({"cwd":"/task","source":{"subagent":"review"}})),
        ] {
            fs::write(session.join(format!("{name}.jsonl")), format!("{}\n{}\n",
                json!({"type":"session_meta","payload":metadata}),
                json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"child reply"}}),
            )).unwrap();
        }
        assert!(rollout.poll(control.path()).unwrap().is_none());
        fs::write(session.join("root.jsonl"), format!("{}\n{}\n",
            json!({"type":"session_meta","payload":{"cwd":"/task","source":"cli"}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"root reply"}}),
        )).unwrap();
        assert_eq!(rollout.poll(control.path()).unwrap().unwrap().text, "root reply");
    }

    #[test]
    fn terminal_task_errors_and_interruptions_still_fail() {
        for event in [
            json!({"type":"turn_aborted","turn_id":"turn"}),
            json!({"type":"task_complete","turn_id":"turn","last_agent_message":"done","error":{"message":"retries exhausted"}}),
            json!({"type":"turn_complete","turn_id":"turn","last_agent_message":"done","error":"task failed"}),
        ] {
            let root = tempfile::tempdir().unwrap();
            let control = tempfile::tempdir().unwrap();
            let session = root.path().join("sessions");
            fs::create_dir(&session).unwrap();
            let mut rollout = Rollout::new(root.path(), Path::new("/task")).unwrap();
            fs::write(session.join("task.jsonl"), format!("{}\n{}\n{}\n",
                json!({"type":"session_meta","payload":{"cwd":"/task"}}),
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn"}}),
                json!({"type":"event_msg","payload":event}),
            )).unwrap();
            let completion = rollout.poll(control.path()).unwrap();
            assert!(crate::reply_control::result(control.path()).unwrap().unwrap().error.is_some());
            if let Some(completion) = completion {
                assert!(completion.error.is_some());
            }
        }
    }

    #[test]
    fn an_empty_final_turn_preserves_the_native_error() {
        let root = tempfile::tempdir().unwrap();
        let control = tempfile::tempdir().unwrap();
        let session = root.path().join("sessions");
        fs::create_dir(&session).unwrap();
        let mut rollout = Rollout::new(root.path(), Path::new("/task")).unwrap();
        fs::write(session.join("task.jsonl"), format!("{}\n{}\n{}\n",
            json!({"type":"session_meta","payload":{"cwd":"/task"}}),
            json!({"type":"event_msg","payload":{"type":"error","message":"retries exhausted"}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":null}}),
        )).unwrap();
        assert_eq!(rollout.poll(control.path()).unwrap().unwrap().error.as_deref(), Some("retries exhausted"));
    }

    #[test]
    fn ignores_previous_tasks_in_the_same_project_directory() {
        let root = tempfile::tempdir().unwrap();
        let control = tempfile::tempdir().unwrap();
        let session = root.path().join("sessions");
        fs::create_dir(&session).unwrap();
        fs::write(session.join("previous.jsonl"), format!("{}\n{}\n",
            json!({"type":"session_meta","payload":{"cwd":"/project"}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"previous reply","error":"previous failure"}}),
        )).unwrap();
        let mut rollout = Rollout::new(root.path(), Path::new("/project")).unwrap();
        assert!(rollout.poll(control.path()).unwrap().is_none());
        assert!(crate::reply_control::result(control.path()).unwrap().is_none());
        fs::write(session.join("current.jsonl"), format!("{}\n{}\n",
            json!({"type":"session_meta","payload":{"cwd":"/project","source":"cli"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"current"}}),
        )).unwrap();
        assert!(rollout.poll(control.path()).unwrap().is_none());
        use std::io::Write;
        writeln!(fs::OpenOptions::new().append(true).open(session.join("current.jsonl")).unwrap(), "{}",
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"current","last_agent_message":"current reply"}}),
        ).unwrap();
        let completion = rollout.poll(control.path()).unwrap().unwrap();
        assert_eq!(completion.text, "current reply");
        assert!(completion.error.is_none());
        assert!(crate::reply_control::result(control.path()).unwrap().is_none());
    }

    #[test]
    fn captures_session_id_and_model_from_rollout() {
        let root = tempfile::tempdir().unwrap();
        let control = tempfile::tempdir().unwrap();
        let session = root.path().join("sessions");
        fs::create_dir(&session).unwrap();
        let mut rollout = Rollout::new(root.path(), Path::new("/project")).unwrap();
        fs::write(session.join("task.jsonl"), format!("{}\n{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":"sess-42","cwd":"/project","source":"cli"}}),
            json!({"type":"turn_context","payload":{"model":"gpt-5.4"}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"done"}}),
        )).unwrap();
        let completion = rollout.poll(control.path()).unwrap().unwrap();
        assert_eq!(completion.text, "done");
        assert_eq!(rollout.session_id(), Some("sess-42"));
        assert_eq!(rollout.model(), Some("gpt-5.4"));
    }

    #[test]
    fn resume_ignores_previous_abort_and_follows_appended_or_continuation_rollout() {
        use std::io::Write;

        let root = tempfile::tempdir().unwrap();
        let control = tempfile::tempdir().unwrap();
        let session = root.path().join("sessions");
        fs::create_dir(&session).unwrap();
        let original = session.join("rollout-2026-sess-1.jsonl");
        fs::write(&original, format!("{}\n{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":"sess-1","cwd":"/project","source":"cli"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"old-turn"}}),
            json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"old-turn"}}),
        )).unwrap();

        assert!(Rollout::resume(root.path(), Path::new("/project"), "missing").unwrap().is_none());

        // Case 1: Codex appends to the original rollout file.
        let mut rollout = Rollout::resume(root.path(), Path::new("/project"), "sess-1").unwrap().unwrap();
        assert!(rollout.poll(control.path()).unwrap().is_none());
        assert!(crate::reply_control::result(control.path()).unwrap().is_none());
        let mut file = fs::OpenOptions::new().append(true).open(&original).unwrap();
        writeln!(file, "{}", json!({"type":"turn_context","payload":{"model":"gpt-5.4-codex"}})).unwrap();
        writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"resumed"}})).unwrap();
        writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"resumed","last_agent_message":"resumed in place"}})).unwrap();
        let completion = rollout.poll(control.path()).unwrap().unwrap();
        assert_eq!(completion.text, "resumed in place");
        assert!(completion.error.is_none());
        assert_eq!(rollout.model(), Some("gpt-5.4-codex"));

        // Case 2: Codex writes a continuation rollout file sharing the same session id.
        let control2 = tempfile::tempdir().unwrap();
        let mut rollout2 = Rollout::resume(root.path(), Path::new("/project"), "sess-1").unwrap().unwrap();
        assert!(rollout2.poll(control2.path()).unwrap().is_none());
        fs::write(session.join("rollout-2026-sess-1_seg2.jsonl"), format!("{}\n{}\n{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":"sess-1","cwd":"/project","source":"cli"}}),
            json!({"type":"turn_context","payload":{"model":"gpt-5.4"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"seg2"}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"seg2","last_agent_message":"resumed in continuation"}}),
        )).unwrap();
        let completion2 = rollout2.poll(control2.path()).unwrap().unwrap();
        assert_eq!(completion2.text, "resumed in continuation");
        assert!(completion2.error.is_none());
        assert_eq!(rollout2.model(), Some("gpt-5.4"));
    }
}
