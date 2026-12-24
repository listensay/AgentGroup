mod context;
mod executor;
mod parser;
mod progress;
mod prompt;
mod queue;
mod retry;
mod session;
mod submit;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use tauri::{AppHandle, Emitter, Manager};
use tokio::task::JoinSet;

use crate::{
    database::{Agent, Database},
    terminal::Terminals,
};

pub(crate) use context::{recover_context_summaries, run_context_summaries};
pub(crate) use executor::generate_group_name;
pub(crate) use parser::mention_assignments;
pub(crate) use queue::{ReplyQueue, stop_blocked_jobs};
pub(crate) use retry::{cancel_retry, requeue, session_matches, stop_orphaned_dependents};

pub(super) struct Job {
    pub(super) id: i64,
    pub(super) group_id: String,
    pub(super) agent_id: String,
    pub(super) request_id: String,
    pub(super) path: PathBuf,
    pub(super) agent: Agent,
    pub(super) members: Vec<(String, String)>,
    pub(super) prompt: String,
    pub(super) attachments: Vec<PathBuf>,
    pub(super) session_id: Option<String>,
    pub(super) resume_input: Option<String>,
    pub(super) resume_required: bool,
    pub(super) dispatcher_id: Option<String>,
    pub(super) collaboration_id: Option<i64>,
    pub(super) collaboration_task_id: Option<i64>,
    pub(super) group_session_resume: bool,
    pub(super) is_context_summary: bool,
}

impl Job {
    pub(super) fn clone_for_fresh_retry(&self) -> Self {
        Self {
            id: self.id,
            group_id: self.group_id.clone(),
            agent_id: self.agent_id.clone(),
            request_id: self.request_id.clone(),
            path: self.path.clone(),
            agent: Agent {
                name: self.agent.name.clone(),
                avatar: self.agent.avatar,
                role: self.agent.role.clone(),
                cli: self.agent.cli.clone(),
                model: self.agent.model.clone(),
                default_model: self.agent.default_model.clone(),
                collapsed: self.agent.collapsed,
                enabled: self.agent.enabled,
                position: self.agent.position,
                strengths: self.agent.strengths.clone(),
                taboos: self.agent.taboos.clone(),
            },
            members: self.members.clone(),
            prompt: self.prompt.clone(),
            attachments: self.attachments.clone(),
            session_id: None,
            resume_input: None,
            resume_required: false,
            dispatcher_id: self.dispatcher_id.clone(),
            collaboration_id: self.collaboration_id,
            collaboration_task_id: self.collaboration_task_id,
            group_session_resume: false,
            is_context_summary: self.is_context_summary,
        }
    }
}

pub(super) struct ExecutionOutput {
    pub(super) text: String,
    pub(super) model: Option<String>,
}

pub(crate) async fn run(app: AppHandle) {
    let mut changes = app.state::<ReplyQueue>().subscribe();
    let db = app.state::<Database>();
    let mut tasks = JoinSet::new();
    let mut active = HashMap::new();
    let mut pending_release: Vec<Arc<Job>> = Vec::new();
    loop {
        if !pending_release.is_empty() {
            let terminals = app.state::<Terminals>();
            pending_release.retain(|job| !terminals.stop_session(job.id));
        }
        if let Ok(mut jobs) = db.transaction(|tx| {
            let mut query = tx.prepare("SELECT id FROM reply_jobs")?;
            Ok(query
                .query_map([], |row| row.get(0))?
                .collect::<Result<HashSet<i64>, _>>()?)
        }) {
            for job in active.values().chain(pending_release.iter()) {
                jobs.insert(job.id);
            }
            app.state::<Terminals>().prune(&jobs);
        }
        match db.transaction(|tx| {
            // Read the next future deadline first so it cannot pass between claiming and sleeping.
            let delay = retry::next_delay(tx)?;
            let job = queue::claim_with_pending(
                tx,
                Some(db.data_dir()),
                &active,
                &pending_release,
            )?;
            Ok((job, delay))
        }) {
            Ok((Some(job), _)) => {
                app.state::<Terminals>().remove(job.id);
                let job = Arc::new(job);
                let task = tasks.spawn(submit::handle_job(app.clone(), job.clone()));
                active.insert(task.id(), job);
                let _ = app.emit("workspace-changed", ());
            }
            Ok((None, delay)) => {
                let wait_delay = if !pending_release.is_empty() {
                    Some(
                        delay
                            .map(|value| value.min(Duration::from_millis(200)))
                            .unwrap_or_else(|| Duration::from_millis(200)),
                    )
                } else {
                    delay
                };
                tokio::select! {
                _ = tokio::time::sleep(wait_delay.unwrap_or_default()), if wait_delay.is_some() => (),
                changed = changes.changed() => {
                    if changed.is_err() { break; }
                }
                Some(finished) = tasks.join_next_with_id(), if !tasks.is_empty() => {
                    match finished {
                        Ok((id, ())) => {
                            if let Some(job) = active.remove(&id)
                                && !app.state::<Terminals>().stop_session(job.id)
                            {
                                pending_release.push(job);
                            }
                        }
                        Err(error) => {
                            if let Some(job) = active.remove(&error.id()) {
                                if let Err(error) = db.transaction(|tx| {
                                    queue::stop_job_chain(tx, &job, "执行已中断")?;
                                    Ok(())
                                }) {
                                    eprintln!("保存中断状态失败：{error}");
                                }
                                if !app.state::<Terminals>().stop_session(job.id) {
                                    pending_release.push(job);
                                }
                                let _ = app.emit("workspace-changed", ());
                            }
                        }
                    }
                }
                }
            }
            Err(error) => {
                eprintln!("读取回复队列失败：{error}");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, HashSet},
        time::Duration,
    };

    use rusqlite::{Transaction, params, types::Value};

    use super::{
        Job,
        parser::Reply,
        queue::{claim, stop_job_chain},
        session::ReplySession,
        submit::save_reply,
    };
    use crate::{
        collaboration,
        database::{Database, DbResult},
        roles,
        terminal::{Execution, TerminalFrame, TerminalSnapshot, Terminals},
        terminal_storage::{self, EncodedTerminalSnapshot},
    };

    #[cfg(unix)]
    #[tokio::test]
    async fn completed_reply_keeps_terminal_history_after_pruning_and_restart() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        let job = database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute(
                    "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','programmer',0)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO messages(id,group_id,text) VALUES ('request','group','修改项目')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','programmer','request')",
                    [],
                )?;
                Ok(claim(tx, &HashMap::new())?.unwrap())
            })
            .unwrap();
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args([
            "-c",
            "printf '\\033[32m第一条记录\\033[0m\\n'; printf '最后一条记录\\n'",
        ]);
        command.current_dir(&job.path);
        let terminals = Terminals::default();
        let session = terminals.start(job.id, command).unwrap();
        let guard = Execution(session.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while session.status().unwrap().is_none() {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(guard);
        let terminal = terminals.finished_snapshot(job.id).await.unwrap();
        assert_eq!(serde_json::to_value(&terminal).unwrap()["closed"], true);
        let encoded = terminal_storage::encode_snapshot(&terminal).unwrap();
        let reply =
            Reply::parse("已完成\n@程序 再次执行".into(), "programmer", &job.members).unwrap();
        assert!(job.agent.avatar.is_some());
        let reply_id = database
            .transaction(|tx| {
                let evicted = save_reply(&reply, tx, &job, Some("gpt-5.4"), Some(&encoded))?;
                assert_eq!(evicted, 0);
                assert_eq!(
                    tx.query_row("SELECT count(*) FROM reply_jobs", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    0
                );
                let (stored_value, byte_size): (Value, i64) = tx.query_row(
                    "SELECT snapshot, byte_size FROM reply_terminals WHERE id=?",
                    [job.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                match stored_value {
                    Value::Blob(bytes) => {
                        assert!(bytes.starts_with(b"AGTS"));
                        assert_eq!(byte_size as usize, bytes.len());
                    }
                    other => panic!("expected compressed BLOB snapshot, got {other:?}"),
                }
                Ok(tx.query_row(
                    "SELECT message_id FROM reply_terminals WHERE id=?",
                    [job.id],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .unwrap();
        assert_ne!(reply_id, job.request_id);
        terminals.prune(&HashSet::new());
        assert!(terminals.finished_snapshot(job.id).await.is_none());
        drop(database);

        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                let saved = crate::terminal::saved_snapshot(tx, job.id)?.unwrap();
                let original = serde_json::to_value(&terminal)?;
                assert_eq!(serde_json::to_value(&saved)?, original);
                let bytes = original["frames"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|frame| {
                        frame["data"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|byte| byte.as_u64().unwrap() as u8)
                    })
                    .collect();
                let text = String::from_utf8(bytes).unwrap();
                assert!(text.contains("\x1b[32m第一条记录\x1b[0m"));
                assert!(text.contains("最后一条记录"));
                assert_eq!(
                    tx.query_row("SELECT text FROM messages WHERE id=?", [&reply_id], |row| {
                        row.get::<_, String>(0)
                    })?,
                    "已完成\n任务未派发（无派发权限）：程序"
                );
                assert_eq!(
                    tx.query_row(
                        "SELECT author_model FROM messages WHERE id=?",
                        [&reply_id],
                        |row| row.get::<_, Option<String>>(0)
                    )?,
                    Some("gpt-5.4".to_owned()),
                );
                assert_eq!(
                    tx.query_row(
                        "SELECT author_avatar FROM messages WHERE id=?",
                        [&reply_id],
                        |row| row.get::<_, Option<u16>>(0)
                    )?,
                    job.agent.avatar,
                );
                tx.execute("DELETE FROM chat_groups WHERE id='group'", [])?;
                assert!(crate::terminal::saved_snapshot(tx, job.id)?.is_none());
                Ok(())
            })
            .unwrap();
    }

    fn write_codex_session(config: &std::path::Path, job: &Job, id: &str) -> DbResult<()> {
        let sessions = config.join("sessions");
        std::fs::create_dir_all(&sessions)?;
        let metadata = serde_json::json!({
            "type": "session_meta", "payload": {"id": id, "cwd": job.path, "source": "cli"}
        });
        std::fs::write(
            sessions.join(format!("{id}.jsonl")),
            format!("{metadata}\n"),
        )?;
        Ok(())
    }

    #[test]
    fn retry_resumes_the_same_job_after_restart_for_every_cli() -> DbResult<()> {
        use crate::{database, reply_control, workbench::Workbench};
        use tokio::process::Command;

        for cli in ["codex", "claude", "agy"] {
            let root = tempfile::tempdir()?;
            let db = Database::open(root.path())?;
            let job = db.transaction(|tx| {
                setup_collab_group(tx, root.path())?;
                tx.execute("UPDATE agents SET cli=? WHERE id='programmer'", [cli])?;
                database::send_message(tx, "group", "@程序 修改首页标题")?;
                Ok(claim(tx, &HashMap::new())?.unwrap())
            })?;
            let control = tempfile::tempdir()?;
            let bench = Workbench::open(root.path().join(cli), cli)?;
            let mut session = ReplySession::open(&job, &bench, control.path())?;
            let mut fresh = Command::new(cli);
            session.configure(&mut fresh, cli == "codex", Some("test-model"), &[])?;
            let args: Vec<_> = fresh
                .as_std()
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect();
            assert!(args.last().unwrap().contains("修改首页标题"));
            assert!(
                !args
                    .iter()
                    .any(|arg| matches!(*arg, "--resume" | "--conversation" | "resume"))
            );
            if cli == "codex" {
                assert_eq!(args[0], "--no-daemon");
                assert!(args.contains(&"--dangerously-bypass-approvals-and-sandbox"));
                assert!(args.ends_with(&["--model", "test-model", "--no-alt-screen", &job.prompt]));
            }
            assert!(session.poll(&db)?.is_none());
            if cli == "codex" {
                write_codex_session(&bench.config_dir, &job, "main-42")?;
            } else {
                reply_control::bind_session(control.path(), "main-42")?;
            }
            session.persist_on_exit(&db)?;
            db.transaction(|tx| stop_job_chain(tx, &job, "执行已中断"))?;
            drop(control);
            drop(db);

            let db = Database::open(root.path())?;
            let retry = db.transaction(|tx| {
                database::apply_change(tx, database::Change::RetryJob { id: job.id })?;
                Ok(claim(tx, &HashMap::new())?.unwrap())
            })?;
            assert_eq!(retry.id, job.id);
            assert_eq!(retry.session_id, Some(format!("{cli}:main-42")));
            let control = tempfile::tempdir()?;
            let mut session = ReplySession::open(&retry, &bench, control.path())?;
            let mut resumed = Command::new(cli);
            session.configure(&mut resumed, cli == "codex", Some("test-model"), &[])?;
            let args: Vec<_> = resumed
                .as_std()
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect();
            assert!(!args.iter().any(|arg| arg.contains("修改首页标题")));
            assert!(
                args.windows(2)
                    .any(|args| args == ["--model", "test-model"])
            );
            match cli {
                "codex" => {
                    assert!(args.starts_with(&["resume", "--no-daemon"]));
                    assert!(args.contains(&"--dangerously-bypass-approvals-and-sandbox"));
                    assert!(args.ends_with(&["--no-alt-screen", "main-42", "继续"]));
                }
                "claude" => assert!(args.ends_with(&["--resume", "main-42", "继续"])),
                "agy" => {
                    let (prompt, options) = args.split_last().unwrap();
                    assert!(options.ends_with(&[
                        "--conversation",
                        "main-42",
                        "--prompt-interactive"
                    ]));
                    assert!(prompt.starts_with("继续\n"));
                    assert!(prompt.contains("agentgroup_reply.finish_reply"));
                }
                _ => unreachable!(),
            }
            if cli != "codex" {
                assert_eq!(
                    reply_control::session_id(control.path()).as_deref(),
                    Some("main-42")
                );
            }
            reply_control::record_failure(control.path(), "再次中断")?;
            let failure = session.poll(&db).err().unwrap();
            assert_eq!(failure.to_string(), "再次中断");
            session.persist_on_exit(&db)?;
            let next = db.transaction(|tx| {
                stop_job_chain(tx, &retry, "再次中断")?;
                database::apply_change(tx, database::Change::RetryJob { id: retry.id })?;
                Ok(claim(tx, &HashMap::new())?.unwrap())
            })?;
            assert_eq!(next.session_id, retry.session_id);
            let next_control = tempfile::tempdir()?;
            let mut next_session = ReplySession::open(&next, &bench, next_control.path())?;
            assert!(next_session.poll(&db)?.is_none());
        }
        Ok(())
    }

    #[test]
    fn native_502_recovers_the_same_turn_without_replaying_the_request() -> DbResult<()> {
        use crate::{database, reply_control, workbench::Workbench};
        use serde_json::json;
        use std::io::Write;

        for cli in ["codex", "claude", "agy"] {
            let root = tempfile::tempdir()?;
            let db = Database::open(root.path())?;
            let job = db.transaction(|tx| {
                setup_collab_group(tx, root.path())?;
                tx.execute("UPDATE agents SET cli=? WHERE id='programmer'", [cli])?;
                database::send_message(tx, "group", "@程序 修改标题")?;
                Ok(claim(tx, &HashMap::new())?.unwrap())
            })?;
            let bench = Workbench::open(root.path().join(cli), cli)?;
            let control = tempfile::tempdir()?;
            let mut session = ReplySession::open(&job, &bench, control.path())?;
            if cli == "codex" {
                write_codex_session(&bench.config_dir, &job, "original")?;
                let mut file = std::fs::OpenOptions::new().append(true)
                    .open(bench.config_dir.join("sessions/original.jsonl"))?;
                for event in [
                    json!({"type":"task_started","turn_id":"one"}),
                    json!({"type":"error","turn_id":"one","message":"unexpected status 502"}),
                    json!({"type":"task_complete","turn_id":"one","status":"failed"}),
                ] {
                    writeln!(file, "{}", json!({"type":"event_msg","payload":event}))?;
                }
            } else {
                let event = if cli == "claude" {
                    json!({"hook_event_name":"StopFailure","session_id":"original",
                        "error":"server_error","error_details":"API Error: 502"})
                } else {
                    json!({"hookEventName":"Stop","conversationId":"original",
                        "terminationReason":"ERROR","error":"HTTP 502","fullyIdle":true})
                };
                reply_control::handle_hook(control.path(), &event)?;
            }
            let failure = session.poll(&db).err().unwrap();
            let retry = db.transaction(|tx| {
                super::retry::handle_execution_error(tx, &job, failure.as_ref())?;
                assert!(super::retry::next_delay(tx)?.is_some());
                assert!(claim(tx, &HashMap::new())?.is_none());
                tx.execute("UPDATE reply_jobs SET retry_at=0 WHERE id=?", [job.id])?;
                Ok(claim(tx, &HashMap::new())?.unwrap())
            })?;
            assert_eq!(retry.id, job.id);
            let resumed = tempfile::tempdir()?;
            let session = ReplySession::open(&retry, &bench, resumed.path())?;
            let mut command = tokio::process::Command::new(cli);
            session.configure(&mut command, false, None, &[])?;
            let args: Vec<_> = command.as_std().get_args().map(|s| s.to_string_lossy()).collect();
            assert!(args.iter().any(|arg| arg == "original"));
            assert!(args.last().unwrap().starts_with("继续"));
            assert!(!args.iter().any(|arg| arg.contains("修改标题")));
            db.transaction(|tx| {
                let local = std::io::Error::other(failure.to_string());
                super::retry::handle_execution_error(tx, &retry, &local)?;
                assert!(super::retry::next_delay(tx)?.is_none());
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn retry_does_not_resume_a_session_from_another_project_directory() -> DbResult<()> {
        use crate::{database, reply_control, workbench::Workbench};

        let root = tempfile::tempdir()?;
        let db = Database::open(root.path())?;
        let first = db.transaction(|tx| {
            setup_collab_group(tx, root.path())?;
            tx.execute("UPDATE agents SET cli='agy' WHERE id='programmer'", [])?;
            database::send_message(tx, "group", "@程序 修改标题")?;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        })?;
        let bench = Workbench::open(root.path().join("bench"), "agy")?;
        let control = tempfile::tempdir()?;
        let mut session = ReplySession::open(&first, &bench, control.path())?;
        reply_control::bind_session(control.path(), "original")?;
        session.persist_on_exit(&db)?;
        let other = tempfile::tempdir()?;
        let retry = db.transaction(|tx| {
            stop_job_chain(tx, &first, "执行已中断")?;
            database::apply_change(
                tx,
                database::Change::SaveProject {
                    id: Some("project".into()),
                    name: "其他目录".into(),
                    path: other.path().to_string_lossy().into_owned(),
                },
            )?;
            database::apply_change(tx, database::Change::RetryJob { id: first.id })?;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        })?;
        let control = tempfile::tempdir()?;
        assert!(ReplySession::open(&retry, &bench, control.path()).is_err());
        let fresh = db.transaction(|tx| {
            stop_job_chain(tx, &retry, "原会话目录不匹配")?;
            database::apply_change(tx, database::Change::RestartJob { id: retry.id })?;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        })?;
        let session = ReplySession::open(&fresh, &bench, control.path())?;
        let mut command = tokio::process::Command::new("agy");
        session.configure(&mut command, false, None, &[])?;
        assert!(
            !command
                .as_std()
                .get_args()
                .any(|arg| arg == "--conversation")
        );
        assert!(
            command
                .as_std()
                .get_args()
                .last()
                .unwrap()
                .to_string_lossy()
                .contains("修改标题")
        );
        Ok(())
    }

    #[test]
    fn continuation_resumes_only_the_interrupted_collaboration_task() -> DbResult<()> {
        use crate::{database, reply_control, workbench::Workbench};

        let root = tempfile::tempdir()?;
        let db = Database::open(root.path())?;
        let first = db.transaction(|tx| {
            setup_collab_group(tx, root.path())?;
            tx.execute("UPDATE agents SET cli='claude' WHERE id='tester'", [])?;
            database::send_message(tx, "group", "@程序 @测试 检查首页")?;
            let plan = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &plan,
                "已完成调整\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"测试\",\"task\":\"验证首页\"},{\"id\":\"T2\",\"bot\":\"测试\",\"task\":\"验证详情页\",\"depends_on\":[\"T1\"]}]}\n```",
            )??;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        })?;
        assert_eq!(first.agent_id, "tester");
        let bench = Workbench::open(root.path().join("bench"), "claude")?;
        let control = tempfile::tempdir()?;
        let mut session = ReplySession::open(&first, &bench, control.path())?;
        reply_control::bind_session(control.path(), "first-step")?;
        session.persist_on_exit(&db)?;
        let follow_up = "已更新页面，请继续验证移动端";
        let next = db.transaction(|tx| {
            stop_job_chain(tx, &first, "执行已中断")?;
            database::send_message(tx, "group", follow_up)?;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        })?;
        assert_eq!(next.collaboration_task_id, first.collaboration_task_id);
        assert_eq!(next.session_id.as_deref(), Some("claude:first-step"));
        let control = tempfile::tempdir()?;
        let mut session = ReplySession::open(&next, &bench, control.path())?;
        let mut command = tokio::process::Command::new("claude");
        session.configure(&mut command, false, None, &[])?;
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert!(args.ends_with(&["--resume", "first-step", follow_up]));
        let settings = args[args.iter().position(|arg| *arg == "--settings").unwrap() + 1];
        let settings: serde_json::Value = serde_json::from_str(settings)?;
        assert!(settings["hooks"]["UserPromptSubmit"].is_array());
        session.persist_on_exit(&db)?;
        let interrupt_and_retry = |job: &Job| {
            db.transaction(|tx| {
                stop_job_chain(tx, job, "再次中断")?;
                database::apply_change(tx, database::Change::RetryJob { id: job.id })?;
                Ok(claim(tx, &HashMap::new())?.unwrap())
            })
        };
        let pending = interrupt_and_retry(&next)?;
        assert_eq!(pending.resume_input.as_deref(), Some(follow_up));
        let control = tempfile::tempdir()?;
        let mut session = ReplySession::open(&pending, &bench, control.path())?;
        reply_control::mark_input_received(control.path())?;
        session.persist_on_exit(&db)?;
        let retry = interrupt_and_retry(&pending)?;
        assert!(retry.resume_input.is_none());
        let control = tempfile::tempdir()?;
        let session = ReplySession::open(&retry, &bench, control.path())?;
        let mut command = tokio::process::Command::new("claude");
        session.configure(&mut command, false, None, &[])?;
        assert_eq!(command.as_std().get_args().last().unwrap(), "继续");
        db.transaction(|tx| {
            finish_collab_job(tx, &retry, "首页验证完成")??;
            let downstream = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(downstream.agent_id, retry.agent_id);
            assert_ne!(
                downstream.collaboration_task_id,
                retry.collaboration_task_id
            );
            assert!(downstream.session_id.is_none());
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn upgrading_v12_keeps_the_planner_session_and_only_sends_the_new_message() -> DbResult<()> {
        use crate::{attachments, database, workbench::Workbench};

        let root = tempfile::tempdir()?;
        let bench = Workbench::open(root.path().join("bench"), "codex")?;
        let db = Database::open(root.path())?;
        let first = db.transaction(|tx| {
            setup_collab_group(tx, root.path())?;
            database::send_message(tx, "group", "@程序 @测试 原始协作需求")?;
            let job = claim(tx, &HashMap::new())?.unwrap();
            assert!(job.collaboration_task_id.is_none());
            tx.execute_batch(
                "ALTER TABLE reply_jobs DROP COLUMN session_dir;
                 ALTER TABLE reply_jobs DROP COLUMN session_message_id;
                 UPDATE reply_jobs SET session_id='legacy-planner';
                 PRAGMA user_version=12;",
            )?;
            Ok(job)
        })?;
        write_codex_session(&bench.config_dir, &first, "legacy-planner")?;
        drop(db);
        let db = Database::open(root.path())?;
        let png = [
            0x89, b'P', b'N', b'G', 13, 10, 26, 10, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        let image = attachments::save_bytes(root.path(), "示例.png", Some("image/png"), &png)?;
        let next = db.transaction(|tx| {
            let (dir, message): (String, String) = tx.query_row(
                "SELECT session_dir,session_message_id FROM reply_jobs WHERE id=?",
                [first.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(std::path::Path::new(&dir), root.path());
            assert_eq!(message, first.request_id);
            database::send_message_with_options(
                tx,
                Some(root.path()),
                "group",
                "继续，按新图调整",
                &[image],
                Some(&first.request_id),
            )?;
            Ok(super::queue::claim_with_data_dir(tx, Some(root.path()), &HashMap::new())?.unwrap())
        })?;
        assert_eq!(next.session_id.as_deref(), Some("legacy-planner"));
        let control = tempfile::tempdir()?;
        let mut session = ReplySession::open(&next, &bench, control.path())?;
        let mut command = tokio::process::Command::new("codex");
        session.configure(&mut command, false, None, &[])?;
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        assert_eq!(args[0], "resume");
        assert_eq!(args[args.len() - 2], "legacy-planner");
        assert_eq!(
            args.iter()
                .filter(|arg| arg.starts_with("--image="))
                .count(),
            1
        );
        let prompt = args.last().unwrap();
        assert!(prompt.starts_with("继续，按新图调整"));
        assert!(prompt.contains("引用消息（用户）"));
        assert!(prompt.contains("示例.png"));
        assert!(!prompt.contains("用户原始需求："));
        use std::io::Write;
        let mut transcript = std::fs::OpenOptions::new()
            .append(true)
            .open(bench.config_dir.join("sessions/legacy-planner.jsonl"))?;
        writeln!(
            transcript,
            "{}",
            serde_json::json!({
                "type":"event_msg","payload":{"type":"task_started","turn_id":"next-turn"}
            })
        )?;
        session.persist_on_exit(&db)?;
        let retry = db.transaction(|tx| {
            stop_job_chain(tx, &next, "再次中断")?;
            database::apply_change(tx, database::Change::RetryJob { id: next.id })?;
            Ok(super::queue::claim_with_data_dir(tx, Some(root.path()), &HashMap::new())?.unwrap())
        })?;
        let control = tempfile::tempdir()?;
        let session = ReplySession::open(&retry, &bench, control.path())?;
        let mut command = tokio::process::Command::new("codex");
        session.configure(&mut command, false, None, &[])?;
        assert_eq!(command.as_std().get_args().last().unwrap(), "继续");
        assert!(
            !command
                .as_std()
                .get_args()
                .any(|arg| arg.to_string_lossy().starts_with("--image="))
        );
        Ok(())
    }

    #[test]
    fn a_missing_codex_transcript_requires_an_explicit_restart() -> DbResult<()> {
        use crate::{database, workbench::Workbench};

        let root = tempfile::tempdir()?;
        let db = Database::open(root.path())?;
        let job = db.transaction(|tx| {
            setup_collab_group(tx, root.path())?;
            database::send_message(tx, "group", "@程序 修改首页标题")?;
            tx.execute("UPDATE reply_jobs SET session_id='missing'", [])?;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        })?;
        let bench = Workbench::open(root.path().join("bench"), "codex")?;
        let control = tempfile::tempdir()?;
        assert!(ReplySession::open(&job, &bench, control.path()).is_err());
        let job = db.transaction(|tx| {
            stop_job_chain(tx, &job, "原会话记录不可用")?;
            database::apply_change(tx, database::Change::RestartJob { id: job.id })?;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        })?;
        let mut command = tokio::process::Command::new("codex");
        let mut session = ReplySession::open(&job, &bench, control.path())?;
        session.configure(&mut command, false, None, &[])?;
        let args: Vec<_> = command.as_std().get_args().collect();
        assert!(!args.iter().any(|arg| *arg == "resume"));
        assert_eq!(args.last().unwrap().to_str(), Some(job.prompt.as_str()));
        let stored = || {
            db.transaction(|tx| {
                Ok(tx.query_row(
                    "SELECT session_id FROM reply_jobs WHERE id=?",
                    [job.id],
                    |row| row.get::<_, Option<String>>(0),
                )?)
            })
        };
        assert!(stored()?.is_none());
        write_codex_session(&bench.config_dir, &job, "replacement")?;
        assert!(session.poll(&db)?.is_none());
        assert_eq!(stored()?.as_deref(), Some("codex:replacement"));
        Ok(())
    }

    #[test]
    fn each_member_receives_the_project_and_native_tool_instructions() {
        let root = tempfile::tempdir().unwrap();
        let mut connection = rusqlite::Connection::open_in_memory().unwrap();
        connection.execute_batch(include_str!("../schema.sql")).unwrap();
        let tx = connection.transaction().unwrap();
        roles::seed_members(&tx).unwrap();
        tx.execute(
            "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
            [root.path().to_str().unwrap()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO messages(id,group_id,text) VALUES ('request','group','修改项目')",
            [],
        )
        .unwrap();
        for (position, role) in roles::ROLES
            .iter()
            .filter(|role| role.id != "assistant")
            .enumerate()
        {
            tx.execute(
                "INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)",
                params![role.id, i64::try_from(position).unwrap()],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group',?,'request')",
                [role.id],
            )
            .unwrap();
        }
        for role in roles::ROLES.iter().filter(|role| role.id != "assistant") {
            let job = claim(&tx, &HashMap::new()).unwrap().unwrap();
            assert_eq!(job.agent_id, role.id);
            assert_eq!(job.path, root.path().canonicalize().unwrap());
            assert!(job.prompt.contains(role.boundary));
            assert!(!job.prompt.contains("项目目录："));
            assert!(!job.prompt.contains(&job.path.display().to_string()));
            assert!(job.prompt.contains("当前工作目录"));
            assert!(job.prompt.contains("在工作群里自然、简洁地沟通与交接"));
            assert!(job.prompt.contains("自行排查重试"));
            assert!(!job.prompt.contains("临时目录"));
            assert!(!job.prompt.contains("agentgroup_files"));
            assert!(!job.prompt.contains("不要通过 CLI 子代理"));
        }
    }

    #[test]
    fn dispatch_requires_valid_recipients_and_complete_json() {
        let reply = Reply::parse(
            "已完成\n```agentgroup-tasks\n[{\"recipient\":\"tester\",\"task\":\"测试变更\"}]\n```"
                .into(),
            "programmer",
            &[],
        )
        .unwrap();
        assert_eq!(reply.text, "已完成");
        assert_eq!(reply.assignments.len(), 1);
        assert!(
            Reply::parse(
                "```agentgroup-tasks\n[{\"recipient\":\"artist\",\"task\":\"绘制图标\"}]\n```"
                    .into(),
                "artist",
                &[]
            )
            .is_err()
        );
        assert!(Reply::parse("```agentgroup-tasks\n[".into(), "planner", &[]).is_err());
        let reply = Reply::parse(
            "```agentgroup-tasks\n[{\"recipient\":\"tester\",\"task\":\"A\"},{\"recipient\":\"tester\",\"task\":\"B\"}]\n```".into(),
            "planner",
            &[],
        )
        .unwrap();
        assert_eq!(reply.assignments.len(), 1);
        assert_eq!(reply.assignments[0].task, "A");
        assert!(reply.text.contains("重复派发"));
    }

    #[test]
    fn invalid_dispatch_blocks_keep_completed_work() {
        for block in [
            "[",
            "bad json\n```",
            "[{\"recipient\":\"tester\",\"task\":\" \"}]\n```",
        ] {
            let reply = Reply::parse(
                format!("已完成\n```agentgroup-tasks\n{block}"),
                "planner",
                &dispatch_members(),
            )
            .unwrap();
            assert!(reply.text.starts_with("已完成\n任务未派发"));
            assert!(reply.assignments.is_empty());
        }
        let reply = Reply::parse(
            "已完成\n```agentgroup-tasks\n[{\"recipient\":\"artist\"},{\"recipient\":\"tester\",\"task\":\"验收\"}]\n```".into(),
            "planner",
            &dispatch_members(),
        )
        .unwrap();
        assert_eq!(reply.text, "已完成\n任务未派发（格式无效）");
        assert_eq!(reply.assignments.len(), 1);
        assert_eq!(reply.assignments[0].recipient, "tester");
    }

    fn dispatch_members() -> Vec<(String, String)> {
        [
            ("planner", "策划"),
            ("programmer", "程序"),
            ("artist", "美术"),
            ("tester", "测试"),
            ("designer", "程序 设计"),
            ("assistant", "群助手AI"),
        ]
        .into_iter()
        .map(|(id, name)| (id.to_owned(), name.to_owned()))
        .collect()
    }

    #[test]
    fn mention_dispatch_uses_complete_names_and_dependency_order() {
        let reply = Reply::parse(
            "已整理需求。\n\n@美术：制作图标\n@程序 设计，调整布局\n@程序, 实现网页\n@测试 执行验收\n"
                .into(),
            "planner",
            &dispatch_members(),
        )
        .unwrap();
        assert_eq!(reply.text, "已整理需求。");
        assert_eq!(
            reply
                .assignments
                .iter()
                .map(|task| task.recipient.as_str())
                .collect::<Vec<_>>(),
            ["artist", "designer", "programmer", "tester"]
        );
        assert_eq!(reply.assignments[0].task, "制作图标");
        assert_eq!(reply.assignments[1].task, "调整布局");
        assert_eq!(reply.assignments[2].task, "实现网页");
    }

    #[test]
    fn inline_handoffs_keep_each_members_task_separate() {
        let text = "布局已确定，请 @程序 设计 调整配色，再请 @程序 实现网页。";
        let reply = Reply::parse(text.into(), "planner", &dispatch_members()).unwrap();
        assert_eq!(reply.text, text);
        assert_eq!(reply.assignments.len(), 2);
        assert_eq!(reply.assignments[0].recipient, "designer");
        assert_eq!(reply.assignments[0].task, "调整配色");
        assert_eq!(reply.assignments[1].recipient, "programmer");
        assert_eq!(reply.assignments[1].task, "实现网页。");
    }

    #[test]
    fn ordinary_mentions_and_code_examples_do_not_dispatch() {
        for text in [
            "请 @程序员 实现网页。",
            "已请 @程序 处理网页。",
            "无需请 @程序 处理网页。",
            "示例：请 @程序 处理网页。",
            "`请 @程序 处理网页。`",
            "> 请 @程序 处理网页。",
            "Bot 包括 @程序 和 @测试。",
            "@程序",
            "@程序员 实现网页",
            "@程序实现网页",
            "`@程序 实现网页`",
            "\\@程序 实现网页",
            "> @程序 实现网页",
            "- @程序 实现网页",
            "1. @程序 实现网页",
            "@程序 实现网页\n以上为示例",
            "    @程序 实现网页",
            "\t@程序 实现网页",
            "```text\n@程序 实现网页\n```",
            "~~~text\n@程序 实现网页\n~~~",
            "```text\n@程序 实现网页",
            "````markdown\n```agentgroup-tasks\n[{\"recipient\":\"programmer\",\"task\":\"示例任务\"}]\n```\n````",
        ] {
            let reply = Reply::parse(text.into(), "planner", &dispatch_members()).unwrap();
            assert!(
                reply.assignments.is_empty(),
                "unexpected dispatch for {text:?}"
            );
            assert_eq!(reply.text, text);
        }
        let reply = Reply::parse(
            "示例：\n```text\n@程序 示例任务\n```\n\n@测试 验收网页".into(),
            "programmer",
            &dispatch_members(),
        )
        .unwrap();
        assert_eq!(reply.assignments.len(), 1);
        assert_eq!(reply.assignments[0].recipient, "tester");
        assert!(reply.text.ends_with("```"));
    }

    #[test]
    fn mention_dispatch_keeps_first_task_and_rejects_role_violations() {
        let reply = Reply::parse(
            "@测试 执行测试\n@测试 再次测试".into(),
            "planner",
            &dispatch_members(),
        )
        .unwrap();
        assert_eq!(reply.assignments.len(), 1);
        assert_eq!(reply.assignments[0].task, "执行测试");
        assert!(reply.text.contains("重复派发"));
        assert!(Reply::parse("@美术 绘制图标".into(), "tester", &dispatch_members()).is_ok());
        assert!(Reply::parse("@程序 修改实现".into(), "programmer", &dispatch_members()).is_err());
        assert!(Reply::parse(" \n ".into(), "planner", &dispatch_members()).is_err());
        assert!(Reply::parse("@群助手AI 生成群名".into(), "planner", &dispatch_members()).is_err());
        assert!(Reply::parse("@程序 修改实现".into(), "assistant", &dispatch_members()).is_err());
        assert!(
            Reply::parse(
                "```agentgroup-tasks\n[{\"recipient\":\"assistant\",\"task\":\"生成群名\"}]\n```"
                    .into(),
                "planner",
                &dispatch_members()
            )
            .is_err()
        );
    }

    #[test]
    fn custom_bots_can_return_work_within_their_group() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute_batch(
                    "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group');
                     INSERT INTO agents(id,name,role,cli) VALUES ('git','Git助手','版本管理','codex'),
                        ('devops','构建与发布（DevOps）','构建与发布','codex'),('outside','群外成员','运维','codex');
                     INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','git',0),
                        ('group','devops',1),('group','tester',2),('group','assistant',3);
                     INSERT INTO messages(id,group_id,text) VALUES ('request','group','推送并发布');
                     INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','git','request');",
                )?;
                let git = claim(tx, &HashMap::new())?.unwrap();
                assert!(git.prompt.contains("@构建与发布（DevOps）：构建与发布"));
                assert!(git.prompt.contains("@测试："));
                for name in ["Git助手", "群助手AI", "群外成员"] {
                    assert!(!git.prompt.contains(&format!("@{name}：")));
                }
                let reply = Reply::parse(
                    "标签已推送\n@Git助手 重新推送\n@群助手AI 重命名\n@构建与发布（DevOps） 跟进发布\n@构建与发布（DevOps） 再次发布".into(),
                    &git.agent_id,
                    &git.members,
                )?;
                save_reply(&reply, tx, &git, None, None)?;
                let saved: String = tx.query_row(
                    "SELECT text FROM messages WHERE author_id='git'",
                    [],
                    |row| row.get(0),
                )?;
                assert!(saved.starts_with("标签已推送"));
                assert!(saved.contains("无派发权限"));
                assert!(saved.contains("重复派发"));
                let devops = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(devops.agent_id, "devops");
                assert!(devops.prompt.contains("Git助手交办给你的任务：跟进发布"));
                let reply = Reply::parse(
                    "缺少标签，请 @Git助手 重新推送".into(),
                    &devops.agent_id,
                    &devops.members,
                )?;
                assert_eq!(reply.assignments.len(), 1);
                save_reply(&reply, tx, &devops, None, None)?;
                assert_eq!(group_messages(tx)?.last().unwrap().1, "缺少标签，请 @Git助手 重新推送");
                let git = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(git.agent_id, "git");
                assert!(git.prompt.contains("交办给你的任务：重新推送"));
                let reply = Reply::parse("已推送".into(), &git.agent_id, &git.members)?;
                save_reply(&reply, tx, &git, None, None)?;
                assert_eq!(
                    tx.query_row("SELECT count(*) FROM reply_jobs", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    0
                );

                tx.execute_batch(
                    "INSERT INTO messages(id,group_id,text) VALUES ('next','group','检查发布');
                     INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','devops','next');",
                )?;
                let devops = claim(tx, &HashMap::new())?.unwrap();
                let reply = Reply::parse(
                    "已检查\n```agentgroup-tasks\n[{\"recipient\":\"git\",\"task\":\"核对标签\"},{\"recipient\":\"outside\",\"task\":\"检查环境\"}]\n```".into(),
                    &devops.agent_id,
                    &devops.members,
                )?;
                save_reply(&reply, tx, &devops, None, None)?;
                let saved: String = tx.query_row(
                    "SELECT text FROM messages WHERE reply_to='next'",
                    [],
                    |row| row.get(0),
                )?;
                assert!(saved.contains("任务未派发（Bot 不在群内）"));
                let git = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(git.agent_id, "git");
                assert_eq!(git.request_id, "next");
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn planner_queues_only_the_member_assigned_for_text_changes() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute(
                    "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')",
                    [],
                )?;
                for (position, role) in roles::ROLES.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)",
                        params![role.id, position as i64],
                    )?;
                }
                tx.execute_batch(
                    "INSERT INTO messages(id,group_id,text) VALUES ('request','group','把首页标题改成产品中心');
                     INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','planner','request');",
                )?;
                let job = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(job.agent_id, "planner");
                assert!(
                    job.prompt
                        .contains("仅在当前需求确实需要对应职责时派发具体任务")
                );
                assert!(job.prompt.contains("不派发美术"));
                assert!(!job.prompt.contains("@群助手AI："));
                let reply = Reply::parse(
                    "修改首页标题即可。\n@程序 将首页标题改成产品中心".into(),
                    &job.agent_id,
                    &job.members,
                )?;
                save_reply(&reply, tx, &job, None, None)?;
                let queued: Vec<(String, String)> = tx
                    .prepare("SELECT agent_id,task FROM reply_jobs ORDER BY id")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                assert_eq!(
                    queued,
                    [("programmer".to_owned(), "将首页标题改成产品中心".to_owned())]
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn planner_can_reply_without_dispatching_members() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute(
                    "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')",
                    [],
                )?;
                for (position, role) in roles::ROLES.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)",
                        params![role.id, position as i64],
                    )?;
                }
                tx.execute_batch(
                    "INSERT INTO messages(id,group_id,text) VALUES ('request','group','介绍现有功能');
                     INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','planner','request');",
                )?;
                let job = claim(tx, &HashMap::new())?.unwrap();
                let reply = Reply::parse(
                    "支持项目、群聊与任务派发。".into(),
                    &job.agent_id,
                    &job.members,
                )?;
                save_reply(&reply, tx, &job, None, None)?;
                assert_eq!(
                    tx.query_row("SELECT count(*) FROM reply_jobs", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    0
                );
                assert_eq!(
                    tx.query_row(
                        "SELECT text FROM messages WHERE author_id='planner'",
                        [],
                        |row| row.get::<_, String>(0)
                    )?,
                    "支持项目、群聊与任务派发。"
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn saved_mentions_do_not_repeat_queued_or_completed_members_for_the_same_request() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute(
                    "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')",
                    [],
                )?;
                for (position, role) in roles::ROLES.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)",
                        params![role.id, position as i64],
                    )?;
                }
                tx.execute_batch(
                    "INSERT INTO messages(id,group_id,text) VALUES ('request','group','实现网页');
                     INSERT INTO messages(id,group_id,reply_to,author_id,author_name,text) VALUES ('tested','group','request','tester','测试','已验收');
                     INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','planner','request');
                     INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','programmer','request');",
                )?;
                let job = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(job.agent_id, "planner");
                assert!(job.prompt.contains("@美术："));
                assert!(job.prompt.contains("正文无需 @"));
                assert!(job.prompt.contains("本轮已安排："));
                assert!(!job.prompt.contains("已有任务："));
                assert!(job.prompt.contains("```agentgroup-tasks"));
                let reply = Reply::parse(
                    "已整理需求\n@美术 制作图标\n@程序 实现网页\n@测试 验收网页".into(),
                    &job.agent_id,
                    &job.members,
                )?;
                save_reply(&reply, tx, &job, None, None)?;
                let queued: Vec<(String, String)> = tx
                    .prepare("SELECT agent_id,coalesce(task,'') FROM reply_jobs ORDER BY id")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                assert_eq!(
                    queued,
                    [
                        ("programmer".to_owned(), String::new()),
                        ("artist".to_owned(), "制作图标".to_owned())
                    ]
                );
                let text: String = tx.query_row(
                    "SELECT text FROM messages WHERE author_id='planner'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(
                    text,
                    "已整理需求\n@美术 制作图标\n@程序 实现网页\n@测试 验收网页"
                );
                assert_eq!(
                    tx.query_row(
                        "SELECT reply_to FROM messages WHERE author_id='planner'",
                        [],
                        |row| row.get::<_, String>(0)
                    )?,
                    "request"
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn relayed_member_receives_scoped_handoff_without_prior_history_or_other_assignments() {
        let root = tempfile::tempdir().unwrap();
        let mut connection = rusqlite::Connection::open_in_memory().unwrap();
        connection.execute_batch(include_str!("../schema.sql")).unwrap();
        let tx = connection.transaction().unwrap();
        roles::seed_members(&tx).unwrap();
        tx.execute(
            "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
            [root.path().to_str().unwrap()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO chat_groups(id,project_id,name,topic) VALUES ('group','project','记账网页','')",
            [],
        )
        .unwrap();
        for (position, role) in roles::ROLES.iter().enumerate() {
            tx.execute(
                "INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)",
                params![role.id, i64::try_from(position).unwrap()],
            )
            .unwrap();
        }
        tx.execute_batch(
            "INSERT INTO messages(id,group_id,text) VALUES ('old-req','group','旧轮次：搭建项目脚手架');
             INSERT INTO messages(id,group_id,reply_to,author_id,author_name,text) VALUES ('old-reply','group','old-req','programmer','程序','旧轮次已完成脚手架');
             INSERT INTO messages(id,group_id,text) VALUES ('req','group','做一个记账网页，支持快速记一笔、月度统计和导出 CSV');
             INSERT INTO messages(id,group_id,reply_to,author_id,author_name,text) VALUES (
                 'plan',
                 'group',
                 'req',
                 'planner',
                 '策划',
                 '先跑通记账核心闭环，数据放 localStorage。\n@美术，定配色和 5 个分类图标\n@程序，实现记账录入、月度统计和 CSV 导出\n@测试，验证增删改与 CSV 中文编码'
             );
             INSERT INTO messages(id,group_id,reply_to,author_id,author_name,text) VALUES (
                 'art',
                 'group',
                 'req',
                 'artist',
                 '美术',
                 '已完成配色和 SVG 图标，路径在 src/assets/icons/'
             );
             INSERT INTO reply_jobs(group_id,agent_id,message_id,task) VALUES ('group','programmer','plan','实现记账录入、月度统计和 CSV 导出');
             INSERT INTO reply_jobs(group_id,agent_id,message_id,task) VALUES ('group','tester','plan','验证增删改与 CSV 中文编码');",
        )
        .unwrap();

        let job = claim(&tx, &HashMap::new()).unwrap().unwrap();
        assert_eq!(job.agent_id, "programmer");
        assert!(!job.prompt.contains("项目目录："));
        assert!(!job.prompt.contains("群组背景："));
        assert!(!job.prompt.contains("旧轮次：搭建项目脚手架"));
        assert!(!job.prompt.contains("旧轮次已完成脚手架"));
        assert!(
            job.prompt
                .contains("用户原始需求：做一个记账网页，支持快速记一笔、月度统计和导出 CSV")
        );
        assert!(
            job.prompt
                .contains("策划交办给你的任务：实现记账录入、月度统计和 CSV 导出")
        );
        assert!(job.prompt.contains("本轮 Bot 交接："));
        assert!(
            job.prompt
                .contains("- 策划：先跑通记账核心闭环，数据放 localStorage。")
        );
        assert!(
            job.prompt
                .contains("- 美术：已完成配色和 SVG 图标，路径在 src/assets/icons/")
        );
        assert!(!job.prompt.contains("@美术，定配色和 5 个分类图标"));
        assert!(!job.prompt.contains("验证增删改与 CSV 中文编码"));
        assert!(job.prompt.contains("本轮已安排："));
        assert!(job.prompt.contains("美术"));
        assert!(job.prompt.contains("测试"));
    }

    #[test]
    fn first_responder_keeps_recent_prior_summary_without_agent_dispatch_lines() {
        let root = tempfile::tempdir().unwrap();
        let mut connection = rusqlite::Connection::open_in_memory().unwrap();
        connection.execute_batch(include_str!("../schema.sql")).unwrap();
        let tx = connection.transaction().unwrap();
        roles::seed_members(&tx).unwrap();
        tx.execute(
            "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
            [root.path().to_str().unwrap()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO chat_groups(id,project_id,name,topic) VALUES ('group','project','记账网页','纯前端本地记账')",
            [],
        )
        .unwrap();
        for (position, role) in roles::ROLES.iter().enumerate() {
            tx.execute(
                "INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)",
                params![role.id, i64::try_from(position).unwrap()],
            )
            .unwrap();
        }
        tx.execute_batch(
            "INSERT INTO messages(id,group_id,text) VALUES ('req1','group','@策划 做一个记账网页');
             INSERT INTO messages(id,group_id,reply_to,author_id,author_name,text) VALUES (
                 'plan1',
                 'group',
                 'req1',
                 'planner',
                 '策划',
                 '第一版包含记账表单与月度汇总。\n@程序 实现第一版'
             );
             INSERT INTO messages(id,group_id,text) VALUES ('req2','group','把导出 CSV 的表头改成中文');
             INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','planner','req2');",
        )
        .unwrap();

        let job = claim(&tx, &HashMap::new()).unwrap().unwrap();
        assert_eq!(job.agent_id, "planner");
        assert!(job.prompt.contains("群组背景：纯前端本地记账"));
        assert!(job.prompt.contains("近期群聊背景："));
        assert!(job.prompt.contains("用户：@策划 做一个记账网页"));
        assert!(job.prompt.contains("策划：第一版包含记账表单与月度汇总。"));
        assert!(!job.prompt.contains("@程序 实现第一版"));
        assert!(job.prompt.contains("用户需求：把导出 CSV 的表头改成中文"));
    }

    fn setup_collab_group(tx: &Transaction<'_>, dir: &std::path::Path) -> DbResult<()> {
        tx.execute(
            "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
            [dir.to_str().unwrap()],
        )?;
        tx.execute_batch(
            "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','研发发布群');
             INSERT INTO agents(id,name,role,cli) VALUES
                 ('git','Git助手','版本控制、代码提交、分支管理','codex'),
                 ('devops','DevOps','构建、部署、版本发布','codex');
             INSERT INTO group_members(group_id,agent_id,position) VALUES
                 ('group','programmer',0),
                 ('group','tester',1),
                 ('group','git',2),
                 ('group','devops',3);",
        )?;
        Ok(())
    }

    fn finish_collab_job(
        tx: &Transaction<'_>,
        job: &Job,
        output: &str,
    ) -> DbResult<Result<usize, String>> {
        finish_collab_job_with_terminal(tx, job, output, None)
    }

    fn finish_collab_job_with_terminal(
        tx: &Transaction<'_>,
        job: &Job,
        output: &str,
        terminal: Option<&EncodedTerminalSnapshot>,
    ) -> DbResult<Result<usize, String>> {
        let ctx = collaboration::JobContext {
            job_id: job.id,
            group_id: &job.group_id,
            agent_id: &job.agent_id,
            agent: &job.agent,
            collaboration_id: job.collaboration_id.expect("collaboration job"),
            collaboration_task_id: job.collaboration_task_id,
        };
        collaboration::handle_output(tx, &ctx, output.to_owned(), None, terminal)
    }

    fn group_messages(tx: &Transaction<'_>) -> DbResult<Vec<(Option<String>, String)>> {
        Ok(tx
            .prepare("SELECT author_name, text FROM messages WHERE group_id='group' ORDER BY rowid")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?)
    }

    const REPAIR_REPORT: &str = "@程序 主需求验收通过，另有两处异步提示问题需要修复。\n\n- 文件切换正常。\n- **待修复** 快速切换后出现上个文件的错误提示。\n\n测试文件已更新。";

    #[test]
    fn tester_handoff_ignores_status_updates_and_examples() {
        for text in [
            "@程序 验收通过。",
            "@程序 问题已修复。\n复测通过。",
            "@程序 不需要修复。\n测试已通过。",
            "@程序 修复后验收通过。",
            "程序已收到反馈，感谢 @程序 处理切换问题。",
            "```text\n@程序 请修复切换问题\n```",
            "    @程序 请修复切换问题\n示例",
        ] {
            let reply = Reply::parse(text.into(), "tester", &dispatch_members()).unwrap();
            assert!(reply.assignments.is_empty(), "{text}");
            assert_eq!(reply.text, text);
        }
    }

    #[test]
    fn withheld_release_does_not_queue_git_or_devops() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@测试 验收后再安排提交和发布")?;
            let tester = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(tester.agent_id, "tester");
            let text = "验收未通过，暂不交给 @Git助手 提交并推送。\n请勿交给 @DevOps 发布正式版。";
            let reply = Reply::parse(text.into(), &tester.agent_id, &tester.members)?;
            save_reply(&reply, tx, &tester, None, None)?;
            assert_eq!(group_messages(tx)?.last().unwrap().1, text);
            let mut queued = tx.prepare("SELECT agent_id, task FROM reply_jobs ORDER BY id")?;
            let jobs = queued
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            assert!(jobs.is_empty(), "否定交接不应创建任务：{jobs:?}");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn collaboration_worker_does_not_delegate_a_withheld_release() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@测试 验收通过后再由 @DevOps 发布")?;
            let coordinator = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &coordinator,
                "```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"bot\":\"测试\",\"task\":\"执行验收\"}]}\n```",
            )?
            .unwrap();
            let tester = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(tester.agent_id, "tester");
            finish_collab_job(tx, &tester, "验收失败，请勿交给 @DevOps 发布正式版。")?.unwrap();
            let next = claim(tx, &HashMap::new())?.map(|job| job.agent_id);
            assert_eq!(next, None);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn withheld_release_still_allows_tester_to_request_a_fix() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@测试 复验派发逻辑")?;
            let tester = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(tester.agent_id, "tester");
            let text = "复测未通过，暂不交给 @Git助手 提交，请 @程序 修复误派发。\n@DevOps 请勿发布。";
            let reply = Reply::parse(text.into(), &tester.agent_id, &tester.members)?;
            assert_eq!(reply.assignments.len(), 1);
            assert_eq!(reply.assignments[0].task, "修复误派发。");
            save_reply(&reply, tx, &tester, None, None)?;
            assert_eq!(group_messages(tx)?.last().unwrap().1, text);
            let fix = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(fix.agent_id, "programmer");
            assert!(fix.prompt.contains("修复误派发"));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn coordinator_fallback_excludes_withheld_members() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@测试 @Git助手 @DevOps 验收通过后提交并发布")?;
            let coordinator = claim(tx, &HashMap::new())?.unwrap();
            let text = "暂不交给 @Git助手 提交。请勿交给 @DevOps 发布。";
            finish_collab_job(tx, &coordinator, text)?.unwrap();
            assert_eq!(group_messages(tx)?.last().unwrap().1, text);
            assert!(claim(tx, &HashMap::new())?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn withheld_release_blocks_an_already_planned_dependent_task() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@测试 @程序 @DevOps 验收通过后发布")?;
            let coordinator = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &coordinator,
                "```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"测试\",\"task\":\"验收\"},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"发布\",\"depends_on\":[\"T1\"]}]}\n```",
            )?.unwrap();
            let tester = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(tx, &tester, "验收未通过，暂不交给 @DevOps 发布。")?.unwrap();
            assert!(claim(tx, &HashMap::new())?.is_none());
            crate::database::send_message(tx, "group", "继续复验")?;
            let retest = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(retest.agent_id, "tester");
            finish_collab_job(tx, &retest, "请勿交给 @DevOps 发布，请 @程序 修复误派发。")?.unwrap();
            let fix = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(fix.agent_id, "programmer");
            finish_collab_job(tx, &fix, "问题已修复。")?.unwrap();
            let retest = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(retest.agent_id, "tester");
            finish_collab_job(tx, &retest, "验收通过。")?.unwrap();
            assert_eq!(claim(tx, &HashMap::new())?.unwrap().agent_id, "devops");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn tester_handoff_continues_until_acceptance() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@程序 修改文件切换")?;
            let programmer = claim(tx, &HashMap::new())?.unwrap();
            let initial = Reply::parse("@测试 验证文件切换".into(), &programmer.agent_id, &programmer.members)?;
            save_reply(&initial, tx, &programmer, None, None)?;
            for _ in 0..6 {
                let tester = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(tester.agent_id, "tester");
                let reply = Reply::parse(
                    "切换后出现上个文件的错误提示。\n@程序 请修复提示".into(),
                    &tester.agent_id,
                    &tester.members,
                )?;
                save_reply(&reply, tx, &tester, None, None)?;
                let fix = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(fix.agent_id, "programmer");
                assert!(fix.prompt.contains("切换后出现上个文件的错误提示"));
                assert!(!fix.prompt.contains("本轮已安排：测试"));
                let reply = Reply::parse("@测试 复测".into(), &fix.agent_id, &fix.members)?;
                save_reply(&reply, tx, &fix, None, None)?;
            }
            let tester = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(tester.agent_id, "tester");
            let reply = Reply::parse("验收通过。".into(), &tester.agent_id, &tester.members)?;
            save_reply(&reply, tx, &tester, None, None)?;
            assert!(claim(tx, &HashMap::new())?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn tester_handoff_requeues_programmer_with_full_report_and_allows_retest() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@程序 修改文件切换")?;
            let programmer = claim(tx, &HashMap::new())?.unwrap();
            let submit = |job: &Job, text: &str| -> DbResult<()> {
                let reply = Reply::parse(text.into(), &job.agent_id, &job.members)?;
                save_reply(&reply, tx, job, None, None)?;
                Ok(())
            };
            submit(&programmer, "已实现。\n@测试 验收文件切换")?;
            let tester = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(tester.agent_id, "tester");
            submit(&tester, REPAIR_REPORT)?;
            let fix = claim(tx, &HashMap::new())?.expect("测试反馈应触发程序返工");
            assert_eq!(fix.agent_id, "programmer");
            assert_eq!(fix.request_id, programmer.request_id);
            assert!(fix.prompt.contains("测试交办给你的任务：主需求验收通过"));
            assert!(fix.prompt.contains("快速切换后出现上个文件的错误提示"));
            assert_eq!(group_messages(tx)?.last().unwrap().1, REPAIR_REPORT);
            submit(&fix, "已修复。\n@测试 复测文件切换")?;
            let retest = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(retest.agent_id, "tester");
            assert!(retest.prompt.contains("程序交办给你的任务：复测文件切换"));
            submit(&retest, "@程序 验收通过，无需修复。")?;
            assert!(claim(tx, &HashMap::new())?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn structured_tasks_use_member_names_without_mentions_and_override_prose() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "整理版本并核对标签")?;
            for (expected, output) in [
                ("programmer", "版本已整理。\n```agentgroup-tasks\n[{\"recipient\":\"Git助手\",\"task\":\"核对标签\"}]\n```"),
                ("git", "请 @测试 验证。\n```agentgroup-tasks\n[{\"recipient\":\"程序\",\"task\":\"更正版本号\"}]\n```"),
                ("programmer", "版本号已更正。\n```agentgroup-tasks\n[{\"recipient\":\"Git助手\",\"task\":\"复核标签\"}]\n```"),
                ("git", "标签与版本一致。"),
            ] {
                let job = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(job.agent_id, expected);
                let reply = Reply::parse(output.into(), &job.agent_id, &job.members)?;
                save_reply(&reply, tx, &job, None, None)?;
            }
            assert!(claim(tx, &HashMap::new())?.is_none());
            assert!(!group_messages(tx)?.iter().any(|(_, text)| text.contains("agentgroup-tasks")));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn explicit_delegation_can_revisit_a_completed_participant_without_resuming_sender() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@Git助手 @DevOps 检查构建并记录结果")?;
            let git = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(tx, &git, "提交已创建。\n@DevOps 验证构建")?.unwrap();
            for round in 1..=4 {
                let build = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(build.agent_id, "devops");
                finish_collab_job(tx, &build, "构建完成。\n```agentgroup-collab\n{\"action\":\"delegate\",\"delegate\":[{\"bot\":\"Git助手\",\"task\":\"记录构建结果\"}]}\n```")?.unwrap();
                let record = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(record.agent_id, "git");
                assert!(record.prompt.contains("记录构建结果"));
                let output = if round == 4 {
                    "已记录。"
                } else {
                    "已记录。\n```agentgroup-collab\n{\"action\":\"delegate\",\"delegate\":[{\"bot\":\"DevOps\",\"task\":\"验证下一个版本\"}]}\n```"
                };
                finish_collab_job(tx, &record, output)?.unwrap();
            }
            assert!(claim(tx, &HashMap::new())?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn custom_collaboration_returns_to_requester_after_inline_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "请 @Git助手 和 @DevOps 检查构建")?;
            let git = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(tx, &git, "标签已创建，请 @DevOps 验证构建。")?.unwrap();
            let build = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(build.agent_id, "devops");
            assert!(build.prompt.contains("验证构建。"));
            finish_collab_job(tx, &build, "构建失败，麻烦 @Git助手 补充标签。\n缺少 v2。")?.unwrap();
            let fix = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(fix.agent_id, "git");
            assert!(fix.prompt.contains("补充标签。\n缺少 v2。"));
            finish_collab_job(tx, &fix, "已补充标签。")?.unwrap();
            let check = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(check.agent_id, "devops");
            finish_collab_job(tx, &check, "构建通过。")?.unwrap();
            assert!(claim(tx, &HashMap::new())?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn collaboration_worker_queues_unassigned_participant_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@程序 @测试 修改并验收文件切换")?;
            let coordinator = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &coordinator,
                "```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"bot\":\"程序\",\"task\":\"修改文件切换\"}]}\n```",
            )?
            .unwrap();
            let programmer = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(tx, &programmer, "@测试 请验收文件切换\n\n- 验证错误提示")?.unwrap();
            let tester = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(tester.agent_id, "tester");
            assert!(tester.prompt.contains("请验收文件切换\n\n- 验证错误提示"));
            finish_collab_job(tx, &tester, "验收通过。")?.unwrap();
            assert!(claim(tx, &HashMap::new())?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn collaboration_tester_handoff_repairs_before_resuming_validation() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@程序 @测试 修改并验收文件切换")?;
            let programmer = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(tx, &programmer, "已实现。\n@测试 验收文件切换")?.unwrap();
            let tester = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(tx, &tester, REPAIR_REPORT)?.unwrap();
            let fix = claim(tx, &HashMap::new())?.expect("协作中应先修复再验收");
            assert_eq!(fix.agent_id, "programmer");
            assert!(fix.prompt.contains("快速切换后出现上个文件的错误提示"));
            finish_collab_job(tx, &fix, "已修复。")?.unwrap();
            let retest = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(retest.agent_id, "tester");
            finish_collab_job(tx, &retest, "验收通过。")?.unwrap();
            assert!(claim(tx, &HashMap::new())?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn collaboration_reply_stores_compressed_terminal_snapshot_blob() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let snapshot = TerminalSnapshot {
            frames: vec![TerminalFrame {
                sequence: 1,
                data: b"\x1b[32mgit commit ok\x1b[0m\n".to_vec(),
                cols: Some(100),
                rows: Some(30),
                closed: true,
            }],
            sequence: 1,
            closed: true,
        };
        let encoded = terminal_storage::encode_snapshot(&snapshot).unwrap();

        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@Git助手 @DevOps 提交并发版")?;
            let git_job = claim(tx, &HashMap::new())?.unwrap();
            let evicted = finish_collab_job_with_terminal(
                tx,
                &git_job,
                "已提交。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"提交代码\",\"depends_on\":[],\"status\":\"done\"}]}\n```",
                Some(&encoded),
            )?
            .unwrap();
            assert_eq!(evicted, 0);
            let (stored_value, byte_size): (Value, i64) = tx.query_row(
                "SELECT snapshot, byte_size FROM reply_terminals WHERE id=?",
                [git_job.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            match stored_value {
                Value::Blob(bytes) => {
                    assert!(bytes.starts_with(b"AGTS"));
                    assert_eq!(byte_size as usize, bytes.len());
                }
                other => panic!("expected compressed BLOB snapshot, got {other:?}"),
            }
            let loaded = crate::terminal::saved_snapshot(tx, git_job.id)?.unwrap();
            assert_eq!(
                serde_json::to_value(&loaded)?,
                serde_json::to_value(&snapshot)?
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn scenario1_out_of_order_devops_first_plans_silently_then_resumes_with_git_result() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@DevOps @Git助手 进行提交git与发版")?;

            let devops_plan = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops_plan.agent_id, "devops");
            assert!(devops_plan.collaboration_id.is_some());
            assert!(devops_plan.collaboration_task_id.is_none());
            assert!(devops_plan.prompt.contains("DevOps（你）：构建、部署、版本发布"));
            assert!(devops_plan.prompt.contains("Git助手：版本控制、代码提交、分支管理"));
            assert!(devops_plan.prompt.contains("临时协调者"));

            finish_collab_job(
                tx,
                &devops_plan,
                "```agentgroup-collab\n{\"claim\":\"构建并发布新版本\",\"delegate\":[{\"bot\":\"Git助手\",\"task\":\"检查变更并提交代码\"}],\"wait_for\":[\"Git助手\"]}\n```",
            )?
            .unwrap();

            assert_eq!(group_messages(tx)?.len(), 1);

            let git_job = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(git_job.agent_id, "git");
            assert!(git_job.collaboration_task_id.is_some());
            assert!(git_job.prompt.contains("你当前负责的任务：[T1] 检查变更并提交代码"));
            assert!(git_job.prompt.contains("DevOps"));
            finish_collab_job(
                tx,
                &git_job,
                "代码已提交并推送至 main 分支，提交版本为 a3f82cd。",
            )?
            .unwrap();

            let devops_exec = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops_exec.agent_id, "devops");
            assert!(devops_exec.prompt.contains("a3f82cd"));
            assert!(devops_exec.prompt.contains("你当前负责的任务：[T2] 构建并发布新版本"));
            finish_collab_job(
                tx,
                &devops_exec,
                "v0.2.5 已构建并发布，发布版本对应提交 a3f82cd。",
            )?
            .unwrap();

            assert!(claim(tx, &HashMap::new())?.is_none());
            assert_eq!(
                tx.query_row("SELECT status FROM collaborations", [], |row| {
                    row.get::<_, String>(0)
                })?,
                "completed"
            );
            assert_eq!(
                group_messages(tx)?,
                vec![
                    (None, "@DevOps @Git助手 进行提交git与发版".into()),
                    (
                        Some("Git助手".into()),
                        "代码已提交并推送至 main 分支，提交版本为 a3f82cd。".into()
                    ),
                    (
                        Some("DevOps".into()),
                        "v0.2.5 已构建并发布，发布版本对应提交 a3f82cd。".into()
                    ),
                ]
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn scenario2_git_first_executes_immediately_in_two_total_calls() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@Git助手 @DevOps 进行提交git与发版")?;

            let git_job = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(git_job.agent_id, "git");
            finish_collab_job(
                tx,
                &git_job,
                "代码已提交并推送至 main 分支，提交版本为 a3f82cd。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"检查变更并提交代码\",\"depends_on\":[],\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"构建并发布新版本\",\"depends_on\":[\"T1\"]}]}\n```",
            )?
            .unwrap();

            let devops_job = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops_job.agent_id, "devops");
            assert!(devops_job.prompt.contains("a3f82cd"));
            finish_collab_job(tx, &devops_job, "v0.2.5 已构建并发布。")?.unwrap();

            assert!(claim(tx, &HashMap::new())?.is_none());
            assert_eq!(
                group_messages(tx)?,
                vec![
                    (None, "@Git助手 @DevOps 进行提交git与发版".into()),
                    (
                        Some("Git助手".into()),
                        "代码已提交并推送至 main 分支，提交版本为 a3f82cd。".into()
                    ),
                    (Some("DevOps".into()), "v0.2.5 已构建并发布。".into()),
                ]
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn scenario3_four_bots_out_of_order_with_repeated_rework() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(
                tx,
                "group",
                "@DevOps @测试 @Git助手 @程序 修复登录失败的问题，测试通过后提交并发版。",
            )?;

            let coord = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(coord.agent_id, "devops");
            finish_collab_job(
                tx,
                &coord,
                "好的，已规划分工。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"程序\",\"task\":\"修复登录失败问题\",\"depends_on\":[]},{\"id\":\"T2\",\"bot\":\"测试\",\"task\":\"验证登录功能\",\"depends_on\":[\"T1\"]},{\"id\":\"T3\",\"bot\":\"Git助手\",\"task\":\"提交代码\",\"depends_on\":[\"T2\"]},{\"id\":\"T4\",\"bot\":\"DevOps\",\"task\":\"构建发布\",\"depends_on\":[\"T3\"]}]}\n```",
            )?
            .unwrap();
            assert_eq!(group_messages(tx)?.len(), 1);

            let prog = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(prog.agent_id, "programmer");
            finish_collab_job(tx, &prog, "已修复登录凭证过期后无法重新登录的问题。")?.unwrap();

            let test1 = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(test1.agent_id, "tester");
            finish_collab_job(
                tx,
                &test1,
                "凭证过期场景仍失败：401 未触发重新认证。\n```agentgroup-collab\n{\"action\":\"rework\",\"target\":\"程序\",\"task\":\"补充 401 重新认证处理\",\"resume_self\":true}\n```",
            )?
            .unwrap();

            let prog_fix = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(prog_fix.agent_id, "programmer");
            assert!(prog_fix.prompt.contains("401 未触发重新认证"));
            assert!(prog_fix.prompt.contains("补充 401 重新认证处理"));
            finish_collab_job(tx, &prog_fix, "已补充 401 异常处理并触发重新认证。")?.unwrap();

            let test2 = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(test2.agent_id, "tester");
            assert!(test2.prompt.contains("已补充 401 异常处理并触发重新认证"));
            finish_collab_job(tx, &test2, "登录、退出及凭证过期场景测试通过。")?.unwrap();

            let git = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(git.agent_id, "git");
            finish_collab_job(tx, &git, "已提交修复，提交版本为 b72c891。")?.unwrap();

            let devops = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops.agent_id, "devops");
            assert!(devops.prompt.contains("b72c891"));
            finish_collab_job(tx, &devops, "v0.2.5 已发布。")?.unwrap();

            assert!(claim(tx, &HashMap::new())?.is_none());
            assert_eq!(
                tx.query_row("SELECT status FROM collaborations", [], |row| {
                    row.get::<_, String>(0)
                })?,
                "completed"
            );

            crate::database::send_message(tx, "group", "@程序 @测试 修复并验证支付")?;
            let coord2 = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &coord2,
                "已修改。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"程序\",\"task\":\"修复支付\",\"depends_on\":[],\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"测试\",\"task\":\"验证支付\",\"depends_on\":[\"T1\"]}]}\n```",
            )?
            .unwrap();
            for round in 1..=6 {
                let test_job = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(test_job.agent_id, "tester");
                finish_collab_job(
                    tx,
                    &test_job,
                    &format!(
                        "第 {round} 轮失败\n```agentgroup-collab\n{{\"action\":\"rework\",\"target\":\"程序\",\"task\":\"继续修\",\"resume_self\":true}}\n```"
                    ),
                )?
                .unwrap();
                let fix = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(fix.agent_id, "programmer");
                finish_collab_job(tx, &fix, "已尝试修复")?.unwrap();
            }
            let retest = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(retest.agent_id, "tester");
            finish_collab_job(tx, &retest, "支付验证通过。")?.unwrap();
            assert!(claim(tx, &HashMap::new())?.is_none());
            let (status, count): (String, i64) = tx.query_row(
                "SELECT status, rework_count FROM collaborations ORDER BY id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(status, "completed");
            assert_eq!(count, 6);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn scenario4_unrelated_mentioned_bots_are_cancelled_or_exit_silently() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(
                tx,
                "group",
                "@程序 @测试 @Git助手 @DevOps 帮我分析一下为什么登录失败，暂时不要修改代码。",
            )?;

            let prog = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(prog.agent_id, "programmer");
            finish_collab_job(
                tx,
                &prog,
                "登录失败由刷新凭证过期导致，当前异常处理未触发重新认证。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"程序\",\"task\":\"分析登录失败原因\",\"depends_on\":[],\"status\":\"done\"}]}\n```",
            )?
            .unwrap();
            assert!(claim(tx, &HashMap::new())?.is_none());
            assert_eq!(group_messages(tx)?.len(), 2);

            crate::database::send_message(tx, "group", "@程序 @Git助手 只排查日志不提交")?;
            let prog2 = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(tx, &prog2, "已排查日志，属于上游超时。")?.unwrap();
            let git_check = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(git_check.agent_id, "git");
            finish_collab_job(
                tx,
                &git_check,
                "```agentgroup-collab\n{\"action\":\"skip\",\"reason\":\"无需提交代码\"}\n```",
            )?
            .unwrap();
            assert!(claim(tx, &HashMap::new())?.is_none());
            assert!(
                !group_messages(tx)?
                    .iter()
                    .any(|(author, _)| author.as_deref() == Some("Git助手"))
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn scenario5_duplicate_claim_and_cyclic_plans_are_rejected_programmatically() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@DevOps @Git助手 提交代码并发布")?;
            let coord = claim(tx, &HashMap::new())?.unwrap();

            let cyclic = finish_collab_job(
                tx,
                &coord,
                "```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"提交\",\"depends_on\":[\"T2\"]},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"发布\",\"depends_on\":[\"T1\"]}]}\n```",
            )?;
            assert!(cyclic.is_err());

            finish_collab_job(
                tx,
                &coord,
                "```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"提交代码\",\"depends_on\":[]},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"构建发布\",\"depends_on\":[\"T1\"]}]}\n```",
            )?
            .unwrap();
            let collab_id = coord.collaboration_id.unwrap();
            let claim_attempt = collaboration::claim_task(tx, collab_id, "T1", "devops")?;
            assert_eq!(
                claim_attempt,
                collaboration::ClaimResult::RejectedAlreadyOwned {
                    owner_id: "git".into(),
                    owner_name: "Git助手".into(),
                }
            );

            let git = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &git,
                "已提交\n```agentgroup-collab\n{\"action\":\"delegate\",\"delegate\":[{\"bot\":\"DevOps\",\"task\":\"再次构建发布\"}]}\n```",
            )?
            .unwrap();
            let tasks = collaboration::load_tasks(tx, collab_id)?;
            assert_eq!(tasks.len(), 2);
            assert_eq!(tasks[1].agent_id.as_deref(), Some("devops"));
            assert_eq!(tasks[1].status, "queued");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn scenario6_failed_release_resumes_only_failed_and_waiting_tasks_on_continuation() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@Git助手 @DevOps 提交代码并发版。")?;

            let git = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &git,
                "代码已提交并推送至 main 分支。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"Git 提交并推送\",\"depends_on\":[],\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"版本构建\",\"depends_on\":[\"T1\"]},{\"id\":\"T3\",\"bot\":\"DevOps\",\"task\":\"版本发布\",\"depends_on\":[\"T2\"]}]}\n```",
            )?
            .unwrap();

            let devops_build = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops_build.agent_id, "devops");
            finish_collab_job(
                tx,
                &devops_build,
                "构建失败，缺少签名证书，版本尚未发布。\n```agentgroup-collab\n{\"action\":\"fail\",\"reason\":\"缺少签名证书\"}\n```",
            )?
            .unwrap();
            assert!(claim(tx, &HashMap::new())?.is_none());
            assert_eq!(
                tx.query_row("SELECT status FROM collaborations", [], |row| {
                    row.get::<_, String>(0)
                })?,
                "failed"
            );

            crate::database::send_message(tx, "group", "证书已经配置好了，继续。")?;
            let resumed_build = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(resumed_build.agent_id, "devops");
            assert!(resumed_build.prompt.contains("代码已提交并推送至 main 分支"));
            assert!(resumed_build.prompt.contains("缺少签名证书"));
            assert!(resumed_build.prompt.contains("证书已经配置好了，继续。"));
            assert!(
                resumed_build
                    .prompt
                    .contains("请先验证前序已完成结果当前是否仍然有效")
            );
            finish_collab_job(tx, &resumed_build, "签名构建完成。")?.unwrap();

            let release = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(release.agent_id, "devops");
            assert!(release.prompt.contains("你当前负责的任务：[T3] 版本发布"));
            finish_collab_job(tx, &release, "v0.2.5 已发布。")?.unwrap();

            assert!(claim(tx, &HashMap::new())?.is_none());
            assert_eq!(
                tx.query_row("SELECT status FROM collaborations", [], |row| {
                    row.get::<_, String>(0)
                })?,
                "completed"
            );
            let git_replies: i64 = tx.query_row(
                "SELECT count(*) FROM messages WHERE author_id='git'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(git_replies, 1);

            crate::database::send_message(tx, "group", "@Git助手 @DevOps 再次发布")?;
            let git2 = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &git2,
                "已提交新版本\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"提交\",\"depends_on\":[],\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"构建\",\"depends_on\":[\"T1\"]},{\"id\":\"T3\",\"bot\":\"DevOps\",\"task\":\"发布\",\"depends_on\":[\"T2\"]}]}\n```",
            )?
            .unwrap();
            let devops_crash = claim(tx, &HashMap::new())?.unwrap();
            stop_job_chain(tx, &devops_crash, "构建命令退出码 1")?;

            crate::database::apply_change(
                tx,
                crate::database::Change::RetryJob {
                    id: devops_crash.id,
                },
            )?;
            let retried = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(retried.agent_id, "devops");
            stop_job_chain(tx, &retried, "仍然失败")?;

            crate::database::apply_change(
                tx,
                crate::database::Change::DismissJob { id: retried.id },
            )?;
            let collab2_id = retried.collaboration_id.unwrap();
            let tasks = collaboration::load_tasks(tx, collab2_id)?;
            assert_eq!(tasks[0].status, "completed");
            assert_eq!(tasks[1].status, "cancelled");
            assert_eq!(tasks[2].status, "cancelled");

            crate::database::send_message(tx, "group", "@Git助手 @DevOps 发版三")?;
            let git3 = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &git3,
                "已提交\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"提交\",\"depends_on\":[],\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"发布\",\"depends_on\":[\"T1\"]}]}\n```",
            )?
            .unwrap();
            let devops3 = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &devops3,
                "网络超时。\n```agentgroup-collab\n{\"action\":\"fail\",\"reason\":\"网络超时\"}\n```",
            )?
            .unwrap();
            crate::database::send_message(tx, "group", "把首页标题改成产品中心")?;
            let fresh = claim(tx, &HashMap::new())?.unwrap();
            assert!(fresh.collaboration_id.is_none());
            assert_eq!(fresh.agent_id, "programmer");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn collaboration_retries_only_the_current_step_and_counts_actual_attempts() -> DbResult<()> {
        use crate::database::{self, Change};

        let root = tempfile::tempdir()?;
        let db = Database::open(root.path())?;
        let first = db.transaction(|tx| {
            setup_collab_group(tx, root.path())?;
            tx.execute("UPDATE agents SET cli='agy' WHERE id='tester'", [])?;
            database::send_message(tx, "group", "@程序 @测试 修改并验证标题")?;
            let planner = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &planner,
                "标题已修改\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"程序\",\"task\":\"修改标题\",\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"测试\",\"task\":\"验证标题\",\"depends_on\":[\"T1\"]},{\"id\":\"T3\",\"bot\":\"测试\",\"task\":\"验证详情\",\"depends_on\":[\"T2\"]}]}\n```",
            )??;
            let first = claim(tx, &HashMap::new())?.unwrap();
            tx.execute(
                "UPDATE reply_jobs SET session_id='agy:main',session_dir=?,session_message_id=? WHERE id=?",
                params![first.path.to_string_lossy(), first.request_id, first.id],
            )?;
            super::retry::retry_or_stop(tx, &first, "HTTP 429")?;
            Ok(first)
        })?;
        drop(db);
        let reopened = Database::open(root.path())?;
        reopened.transaction(|tx| {
            let steps = || collaboration::load_tasks(tx, first.collaboration_id.unwrap());
            let tasks = steps()?;
            assert_eq!(tasks[0].status, "completed");
            assert_eq!(tasks[1].status, "queued");
            assert_eq!(tasks[1].attempt, 1);
            assert_eq!(tasks[2].status, "waiting");
            assert!(claim(tx, &HashMap::new())?.is_none());
            tx.execute("UPDATE reply_jobs SET retry_at=0 WHERE id=?", [first.id])?;
            let second = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(second.id, first.id);
            assert_eq!(second.session_id.as_deref(), Some("agy:main"));
            assert_eq!(steps()?[1].attempt, 2);
            super::retry::retry_or_stop(tx, &second, "HTTP 503")?;
            database::apply_change(tx, Change::CancelRetry { id: first.id })?;
            assert_eq!(steps()?[1].attempt, 2);
            assert_eq!(steps()?[1].status, "failed");
            assert!(claim(tx, &HashMap::new())?.is_none());
            database::apply_change(tx, Change::RetryJob { id: first.id })?;
            let third = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(third.session_id, second.session_id);
            assert_eq!(steps()?[1].attempt, 3);
            finish_collab_job(tx, &third, "标题验证通过")??;
            let next = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(next.collaboration_task_id, Some(tasks[2].id));
            assert!(next.session_id.is_none());
            finish_collab_job(tx, &next, "详情验证通过")??;
            assert!(steps()?.iter().all(|task| task.status == "completed"));
            assert_eq!(group_messages(tx)?.len(), 4);
            assert!(claim(tx, &HashMap::new())?.is_none());
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn interrupted_collaboration_recovers_on_reopen_and_resumes_from_failed_task() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let collab_id = db
            .transaction(|tx| {
                setup_collab_group(tx, dir.path())?;
                crate::database::send_message(tx, "group", "@Git助手 @DevOps 提交并发布")?;
                let git = claim(tx, &HashMap::new())?.unwrap();
                finish_collab_job(
                    tx,
                    &git,
                    "已提交至 main。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"提交\",\"depends_on\":[],\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"发布\",\"depends_on\":[\"T1\"]}]}\n```",
                )?
                .unwrap();
                let devops = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(devops.agent_id, "devops");
                Ok(devops.collaboration_id.unwrap())
            })
            .unwrap();
        drop(db);

        let reopened = Database::open(dir.path()).unwrap();
        reopened
            .transaction(|tx| {
                let tasks = collaboration::load_tasks(tx, collab_id)?;
                assert_eq!(tasks[0].status, "completed");
                assert_eq!(tasks[1].status, "failed");
                assert_eq!(tasks[1].error.as_deref(), Some("上次执行已中断"));
                assert_eq!(
                    tx.query_row(
                        "SELECT status FROM collaborations WHERE id=?",
                        [collab_id],
                        |row| row.get::<_, String>(0)
                    )?,
                    "failed"
                );

                crate::database::send_message(tx, "group", "继续")?;
                let resumed = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(resumed.agent_id, "devops");
                assert!(resumed.prompt.contains("已提交至 main"));
                assert!(resumed.prompt.contains("上次执行已中断"));
                finish_collab_job(tx, &resumed, "发布完成。")?.unwrap();
                assert_eq!(
                    tx.query_row(
                        "SELECT status FROM collaborations WHERE id=?",
                        [collab_id],
                        |row| row.get::<_, String>(0)
                    )?,
                    "completed"
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn quote_and_image_attachments_are_included_in_agent_prompt_and_codex_args() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let png = [
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        let staged = crate::attachments::save_bytes(dir.path(), "报错截图.png", Some("image/png"), &png).unwrap();
        let expected_path = crate::attachments::resolve_path(dir.path(), &staged.storage_name).unwrap();

        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO projects(id,name,path) VALUES ('project','项目',?)",
                [dir.path().to_str().unwrap()],
            )?;
            tx.execute(
                "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','排查群')",
                [],
            )?;
            tx.execute_batch(
                "INSERT INTO group_members(group_id,agent_id,position) VALUES
                   ('group','planner',0),
                   ('group','programmer',1);
                 INSERT INTO messages(id,group_id,author_id,author_name,text) VALUES
                   ('bot-msg','group','programmer','程序','请确认报错堆栈细节');",
            )?;
            crate::database::send_message_with_options(
                tx,
                Some(db.data_dir()),
                "group",
                "见截图 #src/App.tsx",
                &[staged.clone()],
                Some("bot-msg"),
            )?;

            let mut job = super::queue::claim_with_data_dir(tx, Some(db.data_dir()), &HashMap::new())?.unwrap();
            assert_eq!(job.agent_id, "programmer");
            assert!(job.prompt.contains("引用消息（程序）："));
            assert!(job.prompt.contains("请确认报错堆栈细节"));
            assert!(job.prompt.contains("随附图片（请直接查看分析）："));
            assert!(job.prompt.contains("报错截图.png"));
            assert!(job.prompt.contains("见截图 #src/App.tsx"));
            assert_eq!(job.attachments, vec![expected_path.clone()]);

            let mut fresh = tokio::process::Command::new("codex");
            let control = tempfile::tempdir()?;
            let bench = crate::workbench::Workbench::open(dir.path().join("bench"), "codex")?;
            ReplySession::open(&job, &bench, control.path())?
                .configure(&mut fresh, true, Some("gpt-5.4"), &[])?;
            let args: Vec<String> = fresh
                .as_std()
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            let image_arg = format!("--image={}", expected_path.display());
            let image_pos = args.iter().position(|arg| arg == &image_arg).unwrap();
            let alt_screen_pos = args.iter().position(|arg| arg == "--no-alt-screen").unwrap();
            assert!(image_pos < alt_screen_pos);
            assert_eq!(args.last().unwrap(), &job.prompt);

            let mut resumed = tokio::process::Command::new("codex");
            write_codex_session(&bench.config_dir, &job, "sess-1")?;
            job.session_id = Some("sess-1".into());
            ReplySession::open(&job, &bench, control.path())?
                .configure(&mut resumed, true, Some("gpt-5.4"), &[])?;
            let resume_args: Vec<String> = resumed
                .as_std()
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            assert!(!resume_args.iter().any(|arg| arg.starts_with("--image=")));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn concurrent_messages_claim_immediately_without_queue_blocking_and_isolate_busy_sessions() -> DbResult<()> {
        use std::sync::Arc;
        use crate::database;

        let root = tempfile::tempdir()?;
        let main_project = root.path().join("project");
        let sub_dir = main_project.join("packages/web");
        let worktree_a = root.path().join("wt-a");
        let worktree_b = root.path().join("wt-b");
        std::fs::create_dir_all(&sub_dir)?;
        std::fs::create_dir_all(&worktree_a)?;
        std::fs::create_dir_all(&worktree_b)?;

        let db = Database::open(root.path())?;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO projects(id,name,path) VALUES ('p-main','主项目',?),('p-sub','子目录项目',?)",
                (main_project.to_string_lossy(), sub_dir.to_string_lossy()),
            )?;
            tx.execute_batch(
                "INSERT INTO chat_groups(id,project_id,name) VALUES
                     ('g-read-1','p-main','主项目群'),
                     ('g-read-2','p-sub','子目录群'),
                     ('g-write','p-main','写入群'),
                     ('g-agy','p-main','Agy群');
                 INSERT INTO group_members(group_id,agent_id,position) VALUES
                     ('g-read-1','programmer',0),
                     ('g-read-1','tester',1),
                     ('g-read-2','programmer',0),
                     ('g-write','programmer',0),
                     ('g-agy','tester',0);
                 UPDATE agents SET cli='claude' WHERE id='programmer';
                 UPDATE agents SET cli='agy' WHERE id='tester';",
            )?;
            tx.execute(
                "INSERT INTO chat_groups(id,project_id,name,worktree_path,worktree_branch) VALUES
                     ('g-wt-a','p-main','WT A',?,'feat/a'),
                     ('g-wt-b','p-main','WT B',?,'feat/b')",
                (worktree_a.to_string_lossy(), worktree_b.to_string_lossy()),
            )?;
            tx.execute_batch(
                "INSERT INTO group_members(group_id,agent_id,position) VALUES
                     ('g-wt-a','programmer',0),
                     ('g-wt-b','programmer',0);",
            )?;
            tx.execute(
                "INSERT INTO group_cli_sessions(group_id, agent_id, cli, session_id, working_dir)
                 VALUES ('g-read-1', 'programmer', 'claude', 'claude:busy-sess-1', ?)",
                [main_project.to_string_lossy()],
            )?;

            database::send_message(tx, "g-read-1", "@程序 分析代码架构")?;
            let read1 = Arc::new(claim(tx, &HashMap::new())?.unwrap());
            assert_eq!(read1.group_id, "g-read-1");
            assert!(read1.group_session_resume);
            assert_eq!(read1.session_id.as_deref(), Some("claude:busy-sess-1"));

            // Same group + same bot while read1 is running: claimed immediately, but starts a fresh session.
            database::send_message(tx, "g-read-1", "@程序 再看一次模块列表")?;
            let same_bot_concurrent = Arc::new(
                super::queue::claim_with_pending(tx, None, &HashMap::new(), std::slice::from_ref(&read1))?
                    .expect("same-group same-bot message should claim immediately"),
            );
            assert_eq!(same_bot_concurrent.group_id, "g-read-1");
            assert_eq!(same_bot_concurrent.agent_id, "programmer");
            assert!(!same_bot_concurrent.group_session_resume);
            assert_eq!(same_bot_concurrent.session_id, None);
            assert!(same_bot_concurrent.prompt.contains("再看一次模块列表"));

            // Same group + another bot while read1 is running: claimed immediately.
            database::send_message(tx, "g-read-1", "@测试 检查回归")?;
            let same_group_other_bot = Arc::new(
                super::queue::claim_with_pending(tx, None, &HashMap::new(), &[read1.clone(), same_bot_concurrent.clone()])?
                    .expect("same-group different-bot message should claim immediately"),
            );
            assert_eq!(same_group_other_bot.group_id, "g-read-1");
            assert_eq!(same_group_other_bot.agent_id, "tester");

            // Overlapping paths (sub-directory & same project) claim immediately too.
            database::send_message(tx, "g-read-2", "@程序 查看子目录实现")?;
            database::send_message(tx, "g-write", "@程序 修改登录逻辑")?;
            database::send_message(tx, "g-agy", "@测试 查看代码")?;
            let in_flight = vec![read1.clone(), same_bot_concurrent, same_group_other_bot];
            let sub_job = super::queue::claim_with_pending(tx, None, &HashMap::new(), &in_flight)?.unwrap();
            assert_eq!(sub_job.group_id, "g-read-2");
            let write_job = super::queue::claim_with_pending(tx, None, &HashMap::new(), &in_flight)?.unwrap();
            assert_eq!(write_job.group_id, "g-write");
            let agy_job = super::queue::claim_with_pending(tx, None, &HashMap::new(), &in_flight)?.unwrap();
            assert_eq!(agy_job.group_id, "g-agy");

            // Independent worktrees continue to claim concurrently.
            database::send_message(tx, "g-wt-a", "@程序 修改分支A代码")?;
            database::send_message(tx, "g-wt-b", "@程序 修改分支B代码")?;
            let wt_job_a = Arc::new(
                super::queue::claim_with_pending(tx, None, &HashMap::new(), &in_flight)?.unwrap(),
            );
            assert_eq!(wt_job_a.group_id, "g-wt-a");
            let wt_job_b = super::queue::claim_with_pending(
                tx,
                None,
                &HashMap::new(),
                &[read1, wt_job_a],
            )?
            .unwrap();
            assert_eq!(wt_job_b.group_id, "g-wt-b");

            // A future retry_at backoff job stays deferred, while a brand-new message for the same
            // group/bot claims immediately; once no same-agent jobs are in flight, group session resumes again.
            database::send_message(tx, "g-read-1", "@程序 退避中的任务")?;
            let backoff_job_id: i64 = tx.query_row(
                "SELECT id FROM reply_jobs WHERE group_id='g-read-1' AND status='queued' ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )?;
            tx.execute(
                "UPDATE reply_jobs SET retry_at=CAST(unixepoch('subsec')*1000 AS INTEGER)+60000 WHERE id=?",
                [backoff_job_id],
            )?;
            assert!(claim(tx, &HashMap::new())?.is_none());

            database::send_message(tx, "g-read-1", "@程序 空闲后恢复会话")?;
            let resumed = claim(tx, &HashMap::new())?.expect("new message should bypass future retry_at job");
            assert_ne!(resumed.id, backoff_job_id);
            assert!(resumed.group_session_resume);
            assert_eq!(resumed.session_id.as_deref(), Some("claude:busy-sess-1"));
            assert!(claim(tx, &HashMap::new())?.is_none());
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn missing_worktree_fails_job_without_falling_back_to_main_project() -> DbResult<()> {
        use crate::database;

        let root = tempfile::tempdir()?;
        let main_project = root.path().join("project");
        std::fs::create_dir_all(&main_project)?;
        let missing_wt = root.path().join("deleted-worktree");

        let db = Database::open(root.path())?;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO projects(id,name,path) VALUES ('p1','主项目',?)",
                [main_project.to_string_lossy()],
            )?;
            tx.execute(
                "INSERT INTO chat_groups(id,project_id,name,worktree_path,worktree_branch) VALUES ('g-bad','p1','失效WT群',?,'feat/gone')",
                [missing_wt.to_string_lossy()],
            )?;
            tx.execute(
                "INSERT INTO group_members(group_id,agent_id,position) VALUES ('g-bad','programmer',0)",
                [],
            )?;
            database::send_message(tx, "g-bad", "@程序 修改页面")?;
            assert!(claim(tx, &HashMap::new())?.is_none());
            let (status, error): (String, Option<String>) = tx.query_row(
                "SELECT status, error FROM reply_jobs WHERE group_id='g-bad'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(status, "failed");
            assert!(error.unwrap_or_default().contains("Worktree"));
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn layered_prompt_deduplicates_summary_coverage_and_falls_back_cleanly() -> DbResult<()> {
        use crate::database;

        let root = tempfile::tempdir()?;
        let db = Database::open(root.path())?;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO projects(id,name,path) VALUES ('p1','项目',?)",
                [root.path().to_string_lossy()],
            )?;
            tx.execute(
                "INSERT INTO chat_groups(id,project_id,name) VALUES ('g1','p1','长会话群')",
                [],
            )?;
            tx.execute(
                "INSERT INTO group_members(group_id,agent_id,position) VALUES ('g1','programmer',0)",
                [],
            )?;
            for idx in 1..=8 {
                tx.execute(
                    "INSERT INTO messages(id,group_id,text) VALUES (?,?,?)",
                    params![format!("m{idx}"), "g1", format!("历史消息第{idx}条")],
                )?;
            }
            let m5_rowid: i64 = tx.query_row(
                "SELECT rowid FROM messages WHERE id='m5'",
                [],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT INTO group_context_summaries(group_id,summary,covered_until_rowid,covered_message_count,last_attempted_rowid,status)
                 VALUES ('g1','- 已确定前五条背景结论',?,5,?,'idle')",
                params![m5_rowid, m5_rowid],
            )?;
            database::send_message(tx, "g1", "@程序 继续排查")?;
            let job = claim(tx, &HashMap::new())?.unwrap();
            assert!(job.prompt.contains("历史对话摘要："));
            assert!(job.prompt.contains("已确定前五条背景结论"));
            assert!(!job.prompt.contains("历史消息第5条"));
            assert!(job.prompt.contains("历史消息第6条"));
            assert!(job.prompt.contains("历史消息第8条"));

            // Now verify graceful fallback when summary failed and is empty.
            tx.execute("DELETE FROM reply_jobs", [])?;
            tx.execute(
                "UPDATE group_context_summaries SET summary='', covered_until_rowid=0, status='failed', error='超时' WHERE group_id='g1'",
                [],
            )?;
            database::send_message(tx, "g1", "@程序 再次排查")?;
            let fallback = claim(tx, &HashMap::new())?.unwrap();
            assert!(!fallback.prompt.contains("历史对话摘要："));
            assert!(fallback.prompt.contains("历史消息第8条"));
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn cross_turn_group_session_resumes() -> DbResult<()> {
        use crate::{database, reply_control, workbench::Workbench};
        use tokio::process::Command;

        let root = tempfile::tempdir()?;
        let db = Database::open(root.path())?;
        let first = db.transaction(|tx| {
            setup_collab_group(tx, root.path())?;
            tx.execute("UPDATE agents SET cli='claude' WHERE id='programmer'", [])?;
            database::send_message(tx, "group", "@程序 分析项目结构")?;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        })?;
        assert!(!first.group_session_resume);
        let bench = Workbench::open(root.path().join("claude"), "claude")?;
        let control = tempfile::tempdir()?;
        let mut session = ReplySession::open(&first, &bench, control.path())?;
        let mut cmd = Command::new("claude");
        session.configure(&mut cmd, false, None, &[])?;
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert!(args.contains(&"--dangerously-skip-permissions"));

        reply_control::bind_session(control.path(), "grp-sess-1")?;
        session.persist_on_exit(&db)?;

        let second = db.transaction(|tx| {
            let reply = Reply::parse("分析完成".into(), &first.agent_id, &first.members)?;
            save_reply(&reply, tx, &first, None, None)?;
            database::send_message(tx, "group", "@程序 修改首页样式")?;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        })?;
        assert!(second.group_session_resume);
        assert_eq!(second.session_id.as_deref(), Some("claude:grp-sess-1"));
        assert!(second.resume_input.as_deref().unwrap().contains("修改首页样式"));
        assert!(!second.resume_input.as_deref().unwrap().contains("群组："));

        let control2 = tempfile::tempdir()?;
        let session2 = ReplySession::open(&second, &bench, control2.path())?;
        let mut cmd2 = Command::new("claude");
        session2.configure(&mut cmd2, false, None, &[])?;
        let args2: Vec<_> = cmd2
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert!(args2.contains(&"--dangerously-skip-permissions"));
        assert!(args2.windows(2).any(|pair| pair == ["--resume", "grp-sess-1"]));
        assert_eq!(args2.last().copied(), second.resume_input.as_deref());

        let codex_job = db.transaction(|tx| {
            tx.execute("DELETE FROM reply_jobs", [])?;
            tx.execute("UPDATE agents SET cli='codex' WHERE id='programmer'", [])?;
            database::send_message(tx, "group", "@程序 评审代码")?;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        })?;
        let codex_bench = Workbench::open(root.path().join("codex"), "codex")?;
        let codex_ctrl = tempfile::tempdir()?;
        let codex_session = ReplySession::open(&codex_job, &codex_bench, codex_ctrl.path())?;
        let mut codex_cmd = Command::new("codex");
        codex_session.configure(&mut codex_cmd, true, None, &[])?;
        let codex_args: Vec<_> = codex_cmd
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert!(codex_args.contains(&"--dangerously-bypass-approvals-and-sandbox"));
        Ok(())
    }
}
