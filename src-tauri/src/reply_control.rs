use std::{
    fs,
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{cli::NativeFailure, database::DbResult};

#[derive(Deserialize, Serialize)]
pub(crate) struct Completion {
    pub text: String,
    pub error: Option<String>,
    #[serde(skip)]
    native: bool,
}

impl Completion {
    pub(crate) fn native(text: String, error: Option<String>) -> Self {
        Self { text, error, native: true }
    }

    pub(crate) fn checked(mut self) -> DbResult<Self> {
        if let Some(error) = self.error.take() {
            return Err(if self.native { NativeFailure(error).into() } else { error.into() });
        }
        Ok(self)
    }
}

// This protocol is independent of the terminal's ANSI output. A successful
// completion must never overwrite a terminal task failure or an interrupted turn.
pub(crate) fn record_failure(directory: &Path, error: &str) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(if error.trim().is_empty() {
        "执行失败".as_bytes()
    } else {
        error.as_bytes()
    })?;
    match file.persist_noclobber(directory.join("failure")) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}

fn complete(directory: &Path, text: String, error: Option<String>) -> DbResult<()> {
    if text.trim().is_empty() && error.is_none() {
        return Err("回复不能为空".into());
    }
    let result = Completion { text, error, native: false };
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(file.as_file_mut(), &result)?;
    file.persist_noclobber(directory.join("completion.json"))?;
    Ok(())
}

pub(crate) fn result(directory: &Path) -> DbResult<Option<Completion>> {
    match fs::read_to_string(directory.join("failure")) {
        Ok(error) => {
            return Ok(Some(Completion::native(String::new(), Some(error))));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    match fs::read(directory.join("completion.json")) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn hook(directory: &Path) -> DbResult<()> {
    let input: Value = serde_json::from_reader(io::stdin().lock())?;
    let output = handle_hook(directory, &input)?;
    serde_json::to_writer(io::stdout().lock(), &output)?;
    Ok(())
}

pub(crate) fn session_id(directory: &Path) -> Option<String> {
    fs::read_to_string(directory.join("session"))
        .ok()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

pub(crate) fn bind_session(directory: &Path, id: &str) -> io::Result<()> {
    let path = directory.join("session");
    let id = id.trim();
    if id.is_empty() || path.is_file() {
        return Ok(());
    }
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(id.as_bytes())?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}

fn main_session(directory: &Path, value: &Value) -> io::Result<bool> {
    let current = value.as_str().map(str::trim).filter(|id| !id.is_empty());
    if let Some(id) = current {
        bind_session(directory, id)?;
    }
    Ok(session_id(directory).as_deref() == current)
}

pub(crate) fn mark_input_received(directory: &Path) -> io::Result<()> {
    let marker = directory.join("input-received");
    if !marker.is_file() {
        fs::File::create(marker)?;
    }
    Ok(())
}

pub(crate) fn input_received(directory: &Path) -> bool {
    directory.join("input-received").is_file()
}

fn agy_final_step(path: &Path) -> Option<Value> {
    const MAX_STEP_BYTES: u64 = 4 * 1024 * 1024;
    let mut file = fs::File::open(path).ok()?;
    let offset = file.metadata().ok()?.len().saturating_sub(MAX_STEP_BYTES);
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    let lines = tail.strip_suffix(b"\n").unwrap_or(&tail);
    let line = lines.rsplit(|byte| *byte == b'\n').next()?;
    if offset > 0 && line.len() == lines.len() {
        return None;
    }
    let step: Value = serde_json::from_slice(line).ok()?;
    if step["type"] != "PLANNER_RESPONSE"
        || step["source"] != "MODEL"
        || step["status"] != "DONE"
        || !step["error"].is_null()
        || (!step["tool_calls"].is_null() && !step["tool_calls"].as_array()?.is_empty())
    {
        return None;
    }
    Some(step)
}

fn agy_final_reply(input: &Value) -> Option<String> {
    if input["terminationReason"] != "NO_TOOL_CALL" {
        return None;
    }
    let id = input["conversationId"].as_str()?;
    let path = Path::new(input["transcriptPath"].as_str()?);
    let logs = path.parent()?;
    if !matches!(
        path.file_name()?.to_str()?,
        "transcript.jsonl" | "transcript_full.jsonl"
    ) || !logs.ends_with(".system_generated/logs")
        || logs.parent()?.parent()?.file_name()? != id
    {
        return None;
    }
    let mut step = agy_final_step(path)?;
    if step["truncated_fields"]
        .as_array()
        .is_some_and(|fields| fields.iter().any(|field| field == "content"))
    {
        if path.file_name()? != "transcript.jsonl" {
            return None;
        }
        let full = agy_final_step(&path.with_file_name("transcript_full.jsonl"))?;
        if full["step_index"] != step["step_index"].as_u64()? || !full["truncated_fields"].is_null()
        {
            return None;
        }
        step = full;
    }
    let text = step["content"].as_str()?;
    (!text.trim().is_empty()).then(|| text.to_owned())
}

fn hook_error(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return (!text.trim().is_empty()).then(|| text.trim().to_owned());
    }
    let code = value["code"].as_i64().map(|n| n.to_string())
        .or_else(|| value["code"].as_str().map(str::to_owned));
    let message = value["message"].as_str().unwrap_or_default().trim();
    match (code, message) {
        (Some(code), "") => Some(code),
        (Some(code), message) => Some(format!("{code} · {message}")),
        (None, "") => None,
        (None, message) => Some(message.to_owned()),
    }
}

pub(crate) fn handle_hook(directory: &Path, input: &Value) -> DbResult<Value> {
    // Agy uses camelCase native hooks. Its reply tool submits text, while Stop
    // confirms that the execution loop and all background commands have ended.
    if let Some(event) = input["hookEventName"].as_str() {
        if !matches!(event, "SessionStart" | "PreInvocation" | "Stop") {
            return Ok(json!({}));
        }
        let child = input["rootConversationId"]
            .as_str()
            .is_some_and(|root| !root.is_empty() && input["conversationId"] != root);
        if child || !main_session(directory, &input["conversationId"])? {
            return Ok(if event == "Stop" {
                json!({"decision":"stop"})
            } else {
                json!({})
            });
        }
        if matches!(event, "PreInvocation" | "Stop") {
            mark_input_received(directory)?;
        }
        if event == "Stop" {
            if matches!(input["terminationReason"].as_str(), Some("USER_CANCELED" | "USER_CANCELLED")) {
                record_failure(directory, "执行已中断")?;
            } else if let Some(error) = hook_error(&input["error"]) {
                record_failure(directory, &error)?;
            }
            if matches!(
                input["terminationReason"].as_str(),
                Some(
                    "ERROR"
                        | "MAX_INVOCATIONS"
                        | "MAX_FORCED_INVOCATIONS"
                        | "MAX_TOKEN_BUDGET_EXCEEDED"
                )
            ) {
                record_failure(directory, "Agy 任务未完成")?;
            }
            if input["fullyIdle"] == true {
                if result(directory)?.is_none() {
                    if let Some(text) = agy_final_reply(input) {
                        complete(directory, text, None)?;
                    } else {
                        record_failure(directory, "Agy 未提交回复")?;
                    }
                }
                let file = tempfile::NamedTempFile::new_in(directory)?;
                match file.persist_noclobber(directory.join("idle")) {
                    Ok(_) => (),
                    Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(error) => return Err(error.error.into()),
                }
            }
            return Ok(json!({"decision":"stop"}));
        }
        return Ok(json!({}));
    }
    let event = input["hook_event_name"].as_str();
    if !matches!(
        event,
        Some("SessionStart" | "UserPromptSubmit" | "Stop" | "StopFailure" | "Interrupt")
    )
        || input["agent_id"].as_str().is_some_and(|id| !id.is_empty())
        || !main_session(directory, &input["session_id"])?
    {
        return Ok(json!({}));
    }
    if event != Some("SessionStart") {
        mark_input_received(directory)?;
    }
    match event {
        Some("Stop") => {
            if result(directory)?.is_none() {
                let text = input["last_assistant_message"].as_str().unwrap_or_default();
                if text.trim().is_empty() {
                    record_failure(directory, "Claude 未返回回复")?;
                } else {
                    complete(directory, text.into(), None)?;
                }
            }
        }
        Some("Interrupt") => record_failure(directory, "执行已中断")?,
        Some("StopFailure") => {
            let kind = input["error"].as_str().unwrap_or("").trim();
            let detail = ["error_details", "last_assistant_message"]
                .into_iter()
                .filter_map(|field| input[field].as_str().map(str::trim))
                .find(|text| !text.is_empty() && *text != "unknown");
            let error = match (kind, detail) {
                ("" | "unknown", detail) => detail.unwrap_or("Claude 执行失败").to_owned(),
                (kind, Some(detail)) if kind != detail => format!("{kind} · {detail}"),
                (kind, _) => kind.to_owned(),
            };
            record_failure(directory, &error)?;
        }
        _ => (),
    }
    Ok(json!({}))
}

fn call_tool(directory: &Path, name: &str, args: &Value) -> Value {
    let saved = (|| -> DbResult<()> {
        if name != "finish_reply" {
            return Err("工具不存在".into());
        }
        let text = args["text"].as_str().ok_or("缺少回复内容")?;
        let error = match args["status"].as_str() {
            Some("success") => None,
            Some("failed") => Some(
                args["error"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("任务未完成")
                    .to_owned(),
            ),
            _ => return Err("任务状态无效".into()),
        };
        complete(directory, text.into(), error)
    })();
    match saved {
        Ok(()) => json!({"content":[{"type":"text","text":"回复已提交"}]}),
        Err(error) => json!({"isError":true,"content":[{"type":"text","text":error.to_string()}]}),
    }
}

pub(crate) fn serve(directory: Option<&Path>) -> DbResult<()> {
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let request: Value = match serde_json::from_str(&line?) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let Some(id) = request.get("id") else {
            continue;
        };
        let params = &request["params"];
        let result = match request["method"].as_str() {
            Some("initialize") => {
                json!({"protocolVersion":params["protocolVersion"].as_str().unwrap_or("2025-11-25"),"capabilities":{"tools":{}},"serverInfo":{"name":"agentgroup_reply","version":env!("CARGO_PKG_VERSION")}})
            }
            Some("ping") => json!({}),
            Some("tools/list") if directory.is_none() => json!({"tools":[]}),
            Some("tools/list") => json!({"tools":[{
                "name":"finish_reply",
                "description":"Submit this AgentGroup task's complete reply, including any agentgroup-collab or agentgroup-tasks block. Call once after all work has ended. Use failed for errors or incomplete work. The session ends when the CLI confirms all execution has stopped.",
                "inputSchema":{"type":"object","properties":{"status":{"type":"string","enum":["success","failed"]},"text":{"type":"string"},"error":{"type":"string"}},"required":["status","text"],"additionalProperties":false}
            }]}),
            Some("tools/call") => match directory {
                Some(directory) => call_tool(directory, params["name"].as_str().unwrap_or(""), &params["arguments"]),
                None => json!({"isError":true,"content":[{"type":"text","text":"当前会话没有群组任务"}]}),
            },
            _ => {
                writeln!(
                    output,
                    "{}",
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})
                )?;
                output.flush()?;
                continue;
            }
        };
        writeln!(
            output,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"result":result})
        )?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_never_masks_a_task_failure_and_is_written_once() {
        let directory = tempfile::tempdir().unwrap();
        assert!(result(directory.path()).unwrap().is_none());
        record_failure(directory.path(), "task failed").unwrap();
        complete(directory.path(), "done".into(), None).unwrap();
        assert_eq!(
            result(directory.path()).unwrap().unwrap().error.as_deref(),
            Some("task failed")
        );
        assert!(complete(directory.path(), "replacement".into(), None).is_err());
        record_failure(directory.path(), "another failure").unwrap();
        assert_eq!(
            result(directory.path()).unwrap().unwrap().error.as_deref(),
            Some("task failed")
        );
    }

    #[test]
    fn agy_native_hooks_require_idle_execution_and_allow_tool_recovery() {
        let directory = tempfile::tempdir().unwrap();
        handle_hook(
            directory.path(),
            &json!({"hookEventName":"PostToolUse","error":"list_directory failed"}),
        )
        .unwrap();
        assert!(result(directory.path()).unwrap().is_none());
        complete(directory.path(), "done".into(), None).unwrap();
        handle_hook(
            directory.path(),
            &json!({"hookEventName":"Stop","terminationReason":"NO_TOOL_CALL","fullyIdle":false}),
        )
        .unwrap();
        assert!(!directory.path().join("idle").exists());
        handle_hook(
            directory.path(),
            &json!({"hookEventName":"PostToolUse","error":"exit status 1"}),
        )
        .unwrap();
        handle_hook(
            directory.path(),
            &json!({"hookEventName":"Stop","terminationReason":"NO_TOOL_CALL","fullyIdle":true}),
        )
        .unwrap();
        assert!(directory.path().join("idle").exists());
        let completion = result(directory.path()).unwrap().unwrap();
        assert_eq!(completion.text, "done");
        assert!(completion.error.is_none());
        let missing = tempfile::tempdir().unwrap();
        handle_hook(
            missing.path(),
            &json!({"hookEventName":"Stop","terminationReason":"NO_TOOL_CALL","fullyIdle":true}),
        )
        .unwrap();
        assert!(result(missing.path()).unwrap().unwrap().error.is_some());
    }

    fn agy_stop(directory: &Path, step: &Value) -> Value {
        let logs = directory.join("main/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript_full.jsonl");
        fs::write(&path, format!("{step}\n")).unwrap();
        json!({
            "hookEventName":"Stop", "conversationId":"main", "transcriptPath":path,
            "terminationReason":"NO_TOOL_CALL", "fullyIdle":true
        })
    }

    #[test]
    fn agy_recovers_complete_dispatch_only_when_idle() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path();
        let text = "方案已完成\n```agentgroup-tasks\n[{\"recipient\":\"tester\",\"task\":\"验证变更\"}]\n```";
        let mut step = json!({
            "type":"PLANNER_RESPONSE", "source":"MODEL", "status":"DONE",
            "step_index":73, "content":text, "thinking":"private"
        });
        let mut stop = agy_stop(directory, &step);
        let path = directory.join("main/.system_generated/logs/transcript.jsonl");
        step["truncated_fields"] = json!(["content"]);
        step["content"] = json!("partial");
        step["step_index"] = json!(74);
        stop["transcriptPath"] = json!(path);
        fs::write(&path, format!("{step}\n")).unwrap();
        assert!(agy_final_reply(&stop).is_none());
        step["step_index"] = json!(73);
        fs::write(&path, format!("{step}\n")).unwrap();
        stop["fullyIdle"] = json!(false);
        handle_hook(directory, &stop).unwrap();
        assert!(result(directory).unwrap().is_none());
        stop["fullyIdle"] = json!(true);
        handle_hook(directory, &stop).unwrap();
        let completion = result(directory).unwrap().unwrap();
        assert_eq!(completion.text, text);
        assert!(completion.error.is_none());
        assert!(directory.join("idle").exists());
    }

    #[test]
    fn agy_ignores_incomplete_or_unrelated_transcript_steps() {
        let directory = tempfile::tempdir().unwrap();
        let final_step = json!({
            "type":"PLANNER_RESPONSE", "source":"MODEL", "status":"DONE", "content":"done"
        });
        let mut stop = agy_stop(directory.path(), &final_step);
        assert_eq!(agy_final_reply(&stop).as_deref(), Some("done"));
        stop["conversationId"] = json!("other");
        assert!(agy_final_reply(&stop).is_none());
        stop["conversationId"] = json!("main");
        let path = Path::new(stop["transcriptPath"].as_str().unwrap());
        for (key, value) in [
            ("type", json!("GENERIC")),
            ("status", json!("ERROR")),
            ("source", json!("SYSTEM")),
            ("content", json!(" ")),
            ("tool_calls", json!([{"name":"read_file"}])),
            ("truncated_fields", json!(["content"])),
        ] {
            let mut last = final_step.clone();
            last[key] = value;
            fs::write(path, format!("{final_step}\n{last}\n")).unwrap();
            assert!(agy_final_reply(&stop).is_none(), "{key}");
        }
    }

    #[test]
    fn agy_transcript_never_overrides_tool_submission_or_failed_turn() {
        let step = json!({
            "type":"PLANNER_RESPONSE", "source":"MODEL", "status":"DONE", "content":"fallback"
        });
        for error in [None, Some("task failed".to_owned())] {
            let directory = tempfile::tempdir().unwrap();
            let stop = agy_stop(directory.path(), &step);
            complete(directory.path(), "submitted".into(), error.clone()).unwrap();
            handle_hook(directory.path(), &stop).unwrap();
            let completion = result(directory.path()).unwrap().unwrap();
            assert_eq!(completion.text, "submitted");
            assert_eq!(completion.error, error);
        }
        for reason in ["USER_CANCELED", "ERROR", "UNKNOWN"] {
            let directory = tempfile::tempdir().unwrap();
            let mut stop = agy_stop(directory.path(), &step);
            stop["terminationReason"] = json!(reason);
            handle_hook(directory.path(), &stop).unwrap();
            assert!(result(directory.path()).unwrap().unwrap().error.is_some());
        }
    }

    #[test]
    fn only_the_main_turn_confirms_the_follow_up_input() -> DbResult<()> {
        for (start, child, submit) in [
            (
                json!({"hookEventName":"SessionStart","conversationId":"main"}),
                json!({"hookEventName":"PreInvocation","conversationId":"child","rootConversationId":"main"}),
                json!({"hookEventName":"PreInvocation","conversationId":"main"}),
            ),
            (
                json!({"hook_event_name":"SessionStart","session_id":"main"}),
                json!({"hook_event_name":"UserPromptSubmit","session_id":"main","agent_id":"child"}),
                json!({"hook_event_name":"UserPromptSubmit","session_id":"main"}),
            ),
        ] {
            let control = tempfile::tempdir()?;
            handle_hook(control.path(), &start)?;
            handle_hook(control.path(), &child)?;
            assert!(!input_received(control.path()));
            handle_hook(control.path(), &submit)?;
            assert!(input_received(control.path()));
            assert!(result(control.path())?.is_none());
        }
        Ok(())
    }

    #[test]
    fn claude_only_binds_the_main_session_and_accepts_its_final_reply() {
        let control = tempfile::tempdir().unwrap();
        let directory = control.path();
        handle_hook(
            directory,
            &json!({"hook_event_name":"SessionStart", "agent_id":"child", "session_id":"child"}),
        )
        .unwrap();
        assert!(session_id(directory).is_none());
        handle_hook(
            directory,
            &json!({"hook_event_name":"SessionStart", "session_id":"main"}),
        )
        .unwrap();
        assert_eq!(session_id(directory).as_deref(), Some("main"));
        for event in [
            json!({"hook_event_name":"Interrupt", "session_id":"other"}),
            json!({"hook_event_name":"StopFailure", "session_id":"main", "agent_id":"child"}),
            json!({"hook_event_name":"Stop", "session_id":"other", "last_assistant_message":"other"}),
        ] {
            handle_hook(directory, &event).unwrap();
        }
        assert!(result(directory).unwrap().is_none());
        handle_hook(
            directory,
            &json!({"hook_event_name":"Stop", "session_id":"main", "last_assistant_message":"done"}),
        )
        .unwrap();
        assert_eq!(result(directory).unwrap().unwrap().text, "done");
    }

    #[test]
    fn claude_interruption_keeps_the_session_even_without_a_start_event() {
        for event in ["StopFailure", "Interrupt"] {
            let control = tempfile::tempdir().unwrap();
            let directory = control.path();
            handle_hook(
                directory,
                &json!({"hook_event_name":event, "session_id":"main", "error":"interrupted"}),
            )
            .unwrap();
            assert_eq!(session_id(directory).as_deref(), Some("main"));
            assert_eq!(
                result(directory).unwrap().unwrap().error.as_deref(),
                Some(if event == "Interrupt" { "执行已中断" } else { "interrupted" })
            );
        }
    }

    #[test]
    fn claude_tool_failures_can_recover_before_the_final_reply() {
        let directory = tempfile::tempdir().unwrap();
        handle_hook(directory.path(), &json!({"hook_event_name":"PostToolUseFailure","error":"list_directory failed"})).unwrap();
        assert!(result(directory.path()).unwrap().is_none());
        handle_hook(directory.path(), &json!({"hook_event_name":"Stop","last_assistant_message":"recovered"})).unwrap();
        let completion = result(directory.path()).unwrap().unwrap();
        assert_eq!(completion.text, "recovered");
        assert!(completion.error.is_none());
    }

    #[test]
    fn only_native_errors_are_eligible_for_backoff() -> DbResult<()> {
        let control = tempfile::tempdir()?;
        call_tool(control.path(), "finish_reply", &json!({
            "status":"failed", "text":"接口检查未通过", "error":"API Error: 502"
        }));
        let error = result(control.path())?.unwrap().checked().err().unwrap();
        assert_eq!(error.to_string(), "API Error: 502");
        assert!(!error.is::<NativeFailure>());
        for event in [
            json!({"hook_event_name":"StopFailure","error":"unknown","error_details":"API Error: 502"}),
            json!({"hookEventName":"Stop","terminationReason":"ERROR","error":"API Error: 502"}),
        ] {
            let directory = tempfile::tempdir()?;
            handle_hook(directory.path(), &event)?;
            let error = result(directory.path())?.unwrap().checked().err().unwrap();
            assert!(error.is::<NativeFailure>());
            assert_eq!(error.to_string(), "API Error: 502");
        }
        Ok(())
    }

    #[test]
    fn structured_upstream_errors_preserve_the_code_and_detail() -> DbResult<()> {
        use crate::cli::Failure;
        for (code, message, expected) in [
            (503, "upstream failure", Failure::Transient),
            (429, "too many requests", Failure::RateLimited),
            (429, "insufficient_quota", Failure::Permanent),
        ] {
            let directory = tempfile::tempdir()?;
            handle_hook(directory.path(), &json!({
                "hookEventName":"Stop", "conversationId":"main", "terminationReason":"ERROR",
                "error":{"code":code, "message":message}
            }))?;
            let error = result(directory.path())?.unwrap().checked().err().unwrap();
            assert!(error.is::<NativeFailure>());
            assert_eq!(Failure::classify(&error.to_string()), expected);
        }
        Ok(())
    }

    #[test]
    fn user_cancellation_precedes_network_errors() -> DbResult<()> {
        for event in [
            json!({"hook_event_name":"Interrupt","error":"HTTP 502"}),
            json!({"hookEventName":"Stop","terminationReason":"USER_CANCELED","error":"HTTP 502"}),
        ] {
            let directory = tempfile::tempdir()?;
            handle_hook(directory.path(), &event)?;
            let error = result(directory.path())?.unwrap().checked().err().unwrap();
            assert_eq!(error.to_string(), "执行已中断");
        }
        Ok(())
    }

    #[test]
    fn native_task_failures_override_submitted_replies() {
        for event in [
            json!({"hook_event_name":"StopFailure","error_details":"API retries exhausted"}),
            json!({"hook_event_name":"Interrupt","error":"interrupted"}),
            json!({"hookEventName":"Stop","terminationReason":"ERROR","error":"retries exhausted","fullyIdle":true}),
            json!({"hookEventName":"Stop","terminationReason":"USER_CANCELED","fullyIdle":true}),
        ] {
            let directory = tempfile::tempdir().unwrap();
            complete(directory.path(), "done".into(), None).unwrap();
            handle_hook(directory.path(), &event).unwrap();
            assert!(result(directory.path()).unwrap().unwrap().error.is_some());
        }
    }

    #[test]
    fn an_invalid_reply_tool_call_can_be_corrected() {
        let directory = tempfile::tempdir().unwrap();
        for (name, arguments) in [
            ("unknown", json!({})),
            ("finish_reply", json!({"status":"success","text":""})),
            ("finish_reply", json!({"status":"invalid","text":"done"})),
        ] {
            assert_eq!(call_tool(directory.path(), name, &arguments)["isError"], true);
            assert!(result(directory.path()).unwrap().is_none());
        }
        assert!(call_tool(directory.path(), "finish_reply", &json!({"status":"success","text":"done"}))["isError"].is_null());
        assert!(call_tool(directory.path(), "finish_reply", &json!({"status":"success","text":"replacement"}))["isError"] == true);
        let completion = result(directory.path()).unwrap().unwrap();
        assert_eq!(completion.text, "done");
        assert!(completion.error.is_none());

        let failed = tempfile::tempdir().unwrap();
        call_tool(failed.path(), "finish_reply", &json!({"status":"failed","text":"unfinished","error":"task failed"}));
        assert_eq!(result(failed.path()).unwrap().unwrap().error.as_deref(), Some("task failed"));
    }

    #[test]
    fn agy_keeps_the_main_conversation_on_upstream_failure_even_without_session_start() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path();
        handle_hook(
            directory,
            &json!({"hookEventName":"Stop", "rootConversationId":"main", "conversationId":"main",
                "terminationReason":"ERROR", "error":"upstream failed"}),
        )
        .unwrap();
        assert_eq!(session_id(directory).as_deref(), Some("main"));
        assert_eq!(
            result(directory).unwrap().unwrap().error.as_deref(),
            Some("upstream failed")
        );
    }

    #[test]
    fn native_agy_subagents_do_not_end_the_main_task() {
        let directory = tempfile::tempdir().unwrap();
        for event in ["SessionStart", "Stop"] {
            handle_hook(
                directory.path(),
                &json!({
                    "hookEventName":event,"rootConversationId":"main","conversationId":"child",
                    "fullyIdle":true,"error":"child failed"
                }),
            )
            .unwrap();
        }
        assert!(!directory.path().join("session").exists());
        assert!(result(directory.path()).unwrap().is_none());
        for id in ["main", "child"] {
            handle_hook(directory.path(), &json!({"hookEventName":"SessionStart","conversationId":id})).unwrap();
        }
        assert_eq!(session_id(directory.path()).as_deref(), Some("main"));
        handle_hook(directory.path(), &json!({"hookEventName":"Stop","conversationId":"child","fullyIdle":true,"error":"child failed"})).unwrap();
        assert!(result(directory.path()).unwrap().is_none());
        assert!(!directory.path().join("idle").exists());
        complete(directory.path(), "main reply".into(), None).unwrap();
        handle_hook(directory.path(), &json!({"hookEventName":"Stop","conversationId":"main","fullyIdle":true,"terminationReason":"NO_TOOL_CALL"})).unwrap();
        assert!(directory.path().join("idle").exists());
        assert!(result(directory.path()).unwrap().unwrap().error.is_none());
    }
}
