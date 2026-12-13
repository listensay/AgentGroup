use std::{
    fs,
    io::{self, BufRead, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::database::DbResult;

#[derive(Deserialize, Serialize)]
pub(crate) struct Completion {
    pub text: String,
    pub error: Option<String>,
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
    let result = Completion { text, error };
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(file.as_file_mut(), &result)?;
    file.persist_noclobber(directory.join("completion.json"))?;
    Ok(())
}

pub(crate) fn result(directory: &Path) -> DbResult<Option<Completion>> {
    match fs::read_to_string(directory.join("failure")) {
        Ok(error) => {
            return Ok(Some(Completion {
                text: String::new(),
                error: Some(error),
            }));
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

fn handle_hook(directory: &Path, input: &Value) -> DbResult<Value> {
    // Agy uses camelCase native hooks. Its reply tool submits text, while Stop
    // confirms that the execution loop and all background commands have ended.
    if let Some(event) = input["hookEventName"].as_str() {
        if event == "SessionStart" {
            if let Some(id) = input["conversationId"].as_str().filter(|id| !id.is_empty()) {
                let mut file = tempfile::NamedTempFile::new_in(directory)?;
                file.write_all(id.as_bytes())?;
                match file.persist_noclobber(directory.join("session")) {
                    Ok(_) => (),
                    Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(error) => return Err(error.error.into()),
                }
            }
            return Ok(json!({}));
        }
        if event == "Stop" {
            // Native subagents can share workspace hooks. Only the main CLI
            // conversation may finish or fail this group's task.
            if let Ok(id) = fs::read_to_string(directory.join("session"))
                && input["conversationId"].as_str().is_some_and(|current| current != id)
            {
                return Ok(json!({"decision":"stop"}));
            }
            if let Some(error) = input["error"].as_str().filter(|s| !s.trim().is_empty()) {
                record_failure(directory, error)?;
            }
            if matches!(
                input["terminationReason"].as_str(),
                Some(
                    "ERROR"
                        | "USER_CANCELED"
                        | "MAX_INVOCATIONS"
                        | "MAX_FORCED_INVOCATIONS"
                        | "MAX_TOKEN_BUDGET_EXCEEDED"
                )
            ) {
                record_failure(directory, "Agy 任务未完成")?;
            }
            if input["fullyIdle"] == true {
                if result(directory)?.is_none() {
                    record_failure(directory, "Agy 未提交回复")?;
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
    match input["hook_event_name"].as_str() {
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
        Some("StopFailure" | "Interrupt") => {
            let error = input["error_details"]
                .as_str()
                .or_else(|| input["error"].as_str())
                .or_else(|| input["last_assistant_message"].as_str())
                .unwrap_or("执行已中断");
            record_failure(directory, error)?;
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
    fn native_agy_subagents_do_not_end_the_main_task() {
        let directory = tempfile::tempdir().unwrap();
        for id in ["main", "child"] {
            handle_hook(directory.path(), &json!({"hookEventName":"SessionStart","conversationId":id})).unwrap();
        }
        handle_hook(directory.path(), &json!({"hookEventName":"Stop","conversationId":"child","fullyIdle":true,"error":"child failed"})).unwrap();
        assert!(result(directory.path()).unwrap().is_none());
        assert!(!directory.path().join("idle").exists());
        complete(directory.path(), "main reply".into(), None).unwrap();
        handle_hook(directory.path(), &json!({"hookEventName":"Stop","conversationId":"main","fullyIdle":true,"terminationReason":"NO_TOOL_CALL"})).unwrap();
        assert!(directory.path().join("idle").exists());
        assert!(result(directory.path()).unwrap().unwrap().error.is_none());
    }
}
