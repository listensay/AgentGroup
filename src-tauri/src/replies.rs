use std::{
    collections::{HashMap, HashSet}, fmt::Write, path::PathBuf, sync::Arc, time::Duration,
};

use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tokio::{
    sync::watch,
    task::{Id, JoinSet},
};

use crate::{
    codex_rollout::Rollout,
    collaboration,
    database::{Agent, Database, DbResult},
    database::{group_members, mentions},
    environment::{cli_environment, default_model},
    reply_control, roles,
    terminal::{Execution, TerminalSnapshot, Terminals},
    workbench::{Workbench, session_directory},
};

const CODEX_RESUME_PROMPT: &str = "继续";
const PRIOR_HISTORY_LIMIT: i64 = 6;
const PRIOR_MESSAGE_MAX_CHARS: usize = 500;
const DISPATCHER_HANDOFF_MAX_CHARS: usize = 600;
const TEAMMATE_HANDOFF_MAX_CHARS: usize = 400;

pub(crate) struct ReplyQueue(watch::Sender<()>);

impl ReplyQueue {
    pub(crate) fn new() -> Self {
        Self(watch::channel(()).0)
    }
    pub(crate) fn wake(&self) {
        self.0.send_replace(());
    }
    pub(crate) fn subscribe(&self) -> watch::Receiver<()> {
        self.0.subscribe()
    }
}

struct Job {
    id: i64,
    group_id: String,
    agent_id: String,
    request_id: String,
    path: PathBuf,
    agent: Agent,
    members: Vec<(String, String)>,
    prompt: String,
    session_id: Option<String>,
    collaboration_id: Option<i64>,
    collaboration_task_id: Option<i64>,
}

struct ExecutionOutput {
    text: String,
    model: Option<String>,
}

fn stop_job_chain(tx: &Transaction, job: &Job, error: &str) -> DbResult<()> {
    tx.execute(
        "UPDATE reply_jobs SET status='failed',error=? WHERE id=?",
        (error, job.id),
    )?;
    if let Some(collaboration_id) = job.collaboration_id {
        collaboration::fail_job(tx, collaboration_id, job.collaboration_task_id, error)?;
    }
    tx.execute(
        "UPDATE reply_jobs SET status='failed',error='前序任务执行失败，后续任务已停止'
         WHERE status='queued' AND id<>? AND EXISTS (
             SELECT 1 FROM messages m
             WHERE m.id=reply_jobs.message_id AND coalesce(m.reply_to,m.id)=?
         )",
        params![job.id, job.request_id],
    )?;
    Ok(())
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ReplyProgress {
    job_id: i64,
    agent_id: String,
    message_id: String,
    kind: &'static str,
    text: String,
}

fn clean_progress(text: &str) -> Option<String> {
    let mut clean = String::with_capacity(text.len());
    let mut escape = false;
    for character in text.chars() {
        if escape {
            if character.is_ascii_alphabetic() {
                escape = false;
            }
            continue;
        }
        if character == '\u{1b}' {
            escape = true;
            continue;
        }
        if character == '\r' {
            continue;
        }
        clean.push(character);
    }
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() { return None; }
    Some(clean.chars().take(500).collect())
}

fn emit_progress(app: &AppHandle, job: &Job, text: &str) {
    let Some(text) = clean_progress(text) else { return; };
    let _ = app.emit("reply-progress", ReplyProgress {
        job_id: job.id,
        agent_id: job.agent_id.clone(),
        message_id: job.request_id.clone(),
        kind: "step",
        text,
    });
}

pub(crate) fn stop_blocked_jobs(tx: &Transaction<'_>) -> DbResult<()> {
    tx.execute(
        "UPDATE reply_jobs SET status='failed',error='前序任务执行失败，后续任务已停止'
         WHERE status='queued' AND EXISTS (
             SELECT 1 FROM reply_jobs failed
             JOIN messages failed_message ON failed_message.id=failed.message_id
             JOIN messages failed_request ON failed_request.id=coalesce(failed_message.reply_to,failed_message.id)
             JOIN messages queued_message ON queued_message.id=reply_jobs.message_id
             WHERE failed.status='failed'
               AND failed.error<>'前序任务执行失败，后续任务已停止'
               AND failed_request.id=coalesce(queued_message.reply_to,queued_message.id)
         )",
        [],
    )?;
    Ok(())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    match trimmed.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", trimmed[..end].trim_end()),
        None => trimmed.to_owned(),
    }
}

fn strip_dispatch_lines(text: &str, members: &[(String, String)]) -> String {
    let normalized = collaboration::strip_collab_block(&text.replace("\r\n", "\n"));
    if let Some((body, _)) = normalized.rsplit_once("```agentgroup-tasks\n") {
        return body.trim().to_owned();
    }
    Reply::mention_tasks(normalized, members)
        .0
        .trim()
        .to_owned()
}

fn claim(tx: &Transaction, active: &HashMap<Id, Arc<Job>>) -> DbResult<Option<Job>> {
    stop_blocked_jobs(tx)?;
    let mut candidates = tx.prepare(
        "SELECT j.id, j.group_id, p.path FROM reply_jobs j
         JOIN chat_groups g ON g.id=j.group_id JOIN projects p ON p.id=g.project_id
         JOIN messages m ON m.id=j.message_id JOIN messages request ON request.id=coalesce(m.reply_to,m.id)
         WHERE j.status='queued' ORDER BY request.rowid,j.id",
    )?;
    let mut rows = candidates.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let group_id: String = row.get(1)?;
        let mut path = PathBuf::from(row.get::<_, String>(2)?);
        if path.is_absolute() {
            path = path.canonicalize().unwrap_or(path);
        }
        // A live process retains its working directory even if the user edits or deletes the project.
        if active
            .values()
            .any(|job| job.group_id == group_id || job.path == path)
        {
            continue;
        }

        let (mut job, turn, request, task, source_message_id, dispatcher_name) = tx.query_row(
            "SELECT j.agent_id, request.id, a.name, a.role, a.cli, a.model, g.name, g.topic,
                    request.rowid, request.text, j.task, j.session_id, m.id, coalesce(m.author_name, '用户'), a.avatar,
                    j.collaboration_id, j.collaboration_task_id
             FROM reply_jobs j JOIN agents a ON a.id=j.agent_id JOIN chat_groups g ON g.id=j.group_id
             JOIN messages m ON m.id=j.message_id JOIN messages request ON request.id=coalesce(m.reply_to,m.id) WHERE j.id=?",
            [id],
            |row| {
                let agent = Agent {
                    name: row.get(2)?,
                    avatar: row.get(14)?,
                    role: row.get(3)?,
                    cli: row.get(4)?,
                    model: row.get(5)?,
                    default_model: None,
                };
                let name: String = row.get(6)?;
                let topic: String = row.get(7)?;
                let agent_id: String = row.get(0)?;
                let session_id = row
                    .get::<_, Option<String>>(11)?
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty());
                let mut prompt = String::new();
                if let Some(role) = roles::role(&agent_id) {
                    writeln!(prompt, "{}", role.instructions(&name, &agent.name, &agent.role))
                        .expect("writing to String cannot fail");
                } else {
                    writeln!(prompt, "你在「{name}」工作群里是「{}」，负责{}。", agent.name, agent.role)
                        .expect("writing to String cannot fail");
                }
                prompt.push_str("在工作群里自然、简洁地沟通与交接，不写官腔或长篇报告；完成后简要说明做了什么、关键改动和需要下游留意的细节。\n");
                prompt.push_str("仅在当前工作目录内操作，遵守用户范围限制；单次工具报错时自行排查重试，只有最终无法完成时才停止派发并说明原因。\n");
                if !topic.trim().is_empty() {
                    writeln!(prompt, "群组背景：{}", topic.trim())
                        .expect("writing to String cannot fail");
                }
                let job = Job {
                    id,
                    group_id,
                    path,
                    agent_id,
                    request_id: row.get(1)?,
                    agent,
                    members: Vec::new(),
                    prompt,
                    session_id,
                    collaboration_id: row.get(15)?,
                    collaboration_task_id: row.get(16)?,
                };
                Ok((
                    job,
                    row.get::<_, i64>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, Option<String>>(10)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, String>(13)?,
                ))
            },
        )?;
        let mut member_query = tx.prepare("SELECT a.id,a.name,a.role FROM group_members m JOIN agents a ON a.id=m.agent_id WHERE m.group_id=? ORDER BY m.position")?;
        let mut recipients = member_query.query([&job.group_id])?;
        let mut targets = String::new();
        while let Some(row) = recipients.next()? {
            let member_id: String = row.get(0)?;
            let name: String = row.get(1)?;
            job.members.push((member_id.clone(), name.clone()));
            if roles::can_assign(&job.agent_id, &member_id) {
                let specialty: String = row.get(2)?;
                let boundary = roles::role(&member_id).map_or(specialty.as_str(), |role| role.boundary);
                writeln!(targets, "@{name}：{boundary}")?;
            }
        }
        if let Some(collaboration_id) = job.collaboration_id {
            let collab_ctx = collaboration::load_context(
                tx,
                collaboration_id,
                job.collaboration_task_id,
                &job.agent_id,
            )?;
            let prior_lines = if job.collaboration_task_id.is_none() {
                let mut prior_query = tx.prepare(
                    "SELECT coalesce(m.author_name,'用户'), m.author_id IS NOT NULL, m.text FROM messages m
                     LEFT JOIN messages original ON original.id=m.reply_to
                     WHERE m.group_id=? AND coalesce(original.rowid,m.rowid)<?
                     ORDER BY m.rowid DESC LIMIT ?",
                )?;
                let prior_messages: Vec<(String, bool, String)> = prior_query
                    .query_map(params![job.group_id, turn, PRIOR_HISTORY_LIMIT], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?
                    .collect::<Result<_, _>>()?;
                let mut lines = Vec::new();
                for (author, is_agent, text) in prior_messages.into_iter().rev() {
                    let cleaned = if is_agent {
                        strip_dispatch_lines(&text, &job.members)
                    } else {
                        text.trim().to_owned()
                    };
                    if !cleaned.is_empty() {
                        lines.push(format!(
                            "{author}：{}",
                            truncate_chars(&cleaned, PRIOR_MESSAGE_MAX_CHARS)
                        ));
                    }
                }
                lines
            } else {
                Vec::new()
            };
            let handoff_lines = collaboration::collect_handoff_lines(
                tx,
                &collab_ctx,
                &job.members,
                strip_dispatch_lines,
                DISPATCHER_HANDOFF_MAX_CHARS,
            )?;
            job.prompt.push_str(&collaboration::build_prompt_section(
                &collab_ctx,
                &prior_lines,
                &handoff_lines,
            ));
            if let Some(task_id) = job.collaboration_task_id {
                collaboration::mark_task_running(tx, task_id)?;
            }
            tx.execute("UPDATE reply_jobs SET status='running' WHERE id=?", [id])?;
            return Ok(Some(job));
        }
        let task = task
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        if task.is_none() {
            let mut prior_query = tx.prepare(
                "SELECT coalesce(m.author_name,'用户'), m.author_id IS NOT NULL, m.text FROM messages m
                 LEFT JOIN messages original ON original.id=m.reply_to
                 WHERE m.group_id=? AND coalesce(original.rowid,m.rowid)<?
                 ORDER BY m.rowid DESC LIMIT ?",
            )?;
            let prior_messages: Vec<(String, bool, String)> = prior_query
                .query_map(params![job.group_id, turn, PRIOR_HISTORY_LIMIT], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<Result<_, _>>()?;
            let mut prior_lines = Vec::new();
            for (author, is_agent, text) in prior_messages.into_iter().rev() {
                let cleaned = if is_agent {
                    strip_dispatch_lines(&text, &job.members)
                } else {
                    text.trim().to_owned()
                };
                if !cleaned.is_empty() {
                    prior_lines.push(format!(
                        "{author}：{}",
                        truncate_chars(&cleaned, PRIOR_MESSAGE_MAX_CHARS)
                    ));
                }
            }
            if !prior_lines.is_empty() {
                writeln!(job.prompt, "\n近期群聊背景：")?;
                for line in prior_lines {
                    writeln!(job.prompt, "{line}")?;
                }
            }
            writeln!(job.prompt, "\n用户需求：{request}")?;
        } else {
            writeln!(job.prompt, "\n用户原始需求：{request}")?;
            writeln!(
                job.prompt,
                "{dispatcher_name}交办给你的任务：{}",
                task.as_deref().unwrap_or_default()
            )?;
        }
        let mut handoff_query = tx.prepare(
            "SELECT m.id, coalesce(m.author_name,'Bot'), m.text FROM messages m
             WHERE m.group_id=? AND m.reply_to=?
             ORDER BY m.rowid",
        )?;
        let handoffs: Vec<(String, String, String)> = handoff_query
            .query_map(params![job.group_id, job.request_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<_, _>>()?;
        let mut handoff_lines = Vec::new();
        for (message_id, author, text) in handoffs {
            let cleaned = strip_dispatch_lines(&text, &job.members);
            if cleaned.is_empty() {
                continue;
            }
            let limit = if message_id == source_message_id {
                DISPATCHER_HANDOFF_MAX_CHARS
            } else {
                TEAMMATE_HANDOFF_MAX_CHARS
            };
            handoff_lines.push(format!("- {author}：{}", truncate_chars(&cleaned, limit)));
        }
        if !handoff_lines.is_empty() {
            writeln!(job.prompt, "\n本轮 Bot 交接：")?;
            for line in handoff_lines {
                writeln!(job.prompt, "{line}")?;
            }
        }
        if !targets.is_empty() {
            writeln!(job.prompt, "\n可协作派发的 Bot：\n{targets}")?;
            job.prompt.push_str("以上是可用 Bot，不是必须安排的任务清单。仅在当前需求确实需要对应职责时派发具体任务；未派发的 Bot 不参与本轮。无需协作时直接回复，后续阶段的任务在需要交接时再派发。\n");
            if job.agent_id == "planner" {
                job.prompt.push_str("先理解用户需求和已有交付，再决定派发对象。修改文字内容不涉及绘图或素材制作时，只安排负责修改的 Bot，不派发美术；不因 Bot 在群内而为其安排等待任务。\n");
            }
            let mut assigned_query = tx.prepare(
                "SELECT a.name FROM reply_jobs j
                 JOIN agents a ON a.id=j.agent_id JOIN messages m ON m.id=j.message_id
                 WHERE j.group_id=? AND coalesce(m.reply_to,m.id)=? AND j.agent_id<>?
                 UNION ALL
                 SELECT coalesce(m.author_name,a.name) FROM messages m
                 LEFT JOIN agents a ON a.id=m.author_id
                 WHERE m.group_id=? AND m.reply_to=? AND m.author_id IS NOT NULL AND m.author_id<>?",
            )?;
            let mut assigned_rows = assigned_query.query(params![
                job.group_id,
                job.request_id,
                job.agent_id,
                job.group_id,
                job.request_id,
                job.agent_id
            ])?;
            let mut seen_assigned = HashSet::new();
            let mut assigned_names = Vec::new();
            while let Some(row) = assigned_rows.next()? {
                let name: String = row.get(0)?;
                if seen_assigned.insert(name.clone()) {
                    assigned_names.push(name);
                }
            }
            if !assigned_names.is_empty() {
                writeln!(
                    job.prompt,
                    "本轮已安排：{}（勿重复派发）",
                    assigned_names.join("、")
                )?;
            }
            job.prompt.push_str("需要交接任务时，在回复末尾按依赖顺序另起一行，直接使用 @Bot名称 具体交代与交付物（每项一行、用上方完整名称、每个 Bot 只写一次，不加列表符号、代码块或标题；正文里的普通提及不会触发派发）。\n");
        }
        tx.execute("UPDATE reply_jobs SET status='running' WHERE id=?", [id])?;
        return Ok(Some(job));
    }
    Ok(None)
}

async fn cancelled(app: &AppHandle, id: i64) {
    let db = app.state::<Database>();
    let mut changes = app.state::<ReplyQueue>().0.subscribe();
    loop {
        if matches!(db.transaction(|tx| running(tx, id)), Ok(false))
            || changes.changed().await.is_err()
        {
            return;
        }
    }
}

fn configure_codex_command(
    command: &mut tokio::process::Command,
    no_daemon: bool,
    model: Option<&str>,
    prompt: &str,
    resume_session: Option<&str>,
    configure_task: impl FnOnce(&mut tokio::process::Command) -> DbResult<()>,
) -> DbResult<()> {
    if resume_session.is_some() {
        command.arg("resume");
    }
    if no_daemon {
        command.arg("--no-daemon");
    }
    configure_task(command)?;
    if let Some(model) = model {
        command.arg("--model").arg(model);
    }
    command.arg("--no-alt-screen");
    if let Some(session_id) = resume_session {
        command.arg(session_id).arg(CODEX_RESUME_PROMPT);
    } else {
        command.arg(prompt);
    }
    Ok(())
}

fn persist_session_id(
    app: &AppHandle,
    job_id: i64,
    rollout: &mut Option<Rollout>,
    saved_session_id: &mut Option<String>,
) {
    if job_id < 0 { return; }
    let Some(rollout) = rollout.as_mut() else {
        return;
    };
    let _ = rollout.discover_files();
    let Some(session_id) = rollout.session_id() else {
        return;
    };
    if saved_session_id.as_deref() == Some(session_id) {
        return;
    }
    let db = app.state::<Database>();
    if db
        .transaction(|tx| {
            tx.execute(
                "UPDATE reply_jobs SET session_id=? WHERE id=?",
                params![session_id, job_id],
            )?;
            Ok(())
        })
        .is_ok()
    {
        *saved_session_id = Some(session_id.to_owned());
    }
}

pub(crate) async fn generate_group_name(
    app: &AppHandle,
    id: i64,
    group_id: &str,
    agent: &Agent,
    prompt: String,
) -> DbResult<String> {
    let directory = session_directory()?;
    let job = Job {
        id: -id,
        group_id: group_id.to_owned(),
        agent_id: "assistant".to_owned(),
        request_id: String::new(),
        path: directory.path().to_owned(),
        agent: Agent {
            name: agent.name.clone(),
            avatar: agent.avatar,
            role: agent.role.clone(),
            cli: agent.cli.clone(),
            model: agent.model.clone(),
            default_model: None,
        },
        members: Vec::new(),
        prompt,
        session_id: None,
        collaboration_id: None,
        collaboration_task_id: None,
    };
    Ok(execute(app, &job).await?.text)
}

async fn execute(
    app: &AppHandle,
    job: &Job,
) -> Result<ExecutionOutput, Box<dyn std::error::Error + Send + Sync>> {
    if !job.path.is_absolute() || !job.path.is_dir() {
        return Err("项目目录不可用，请编辑项目目录".into());
    }
    let cancellation = cancelled(app, job.id);
    tokio::pin!(cancellation);
    let environment = tokio::select! {
        biased;
        _ = &mut cancellation => return Err("任务已取消".into()),
        environment = cli_environment() => environment?,
    };
    let cli = job.agent.cli.as_str();
    let configured_model = job
        .agent
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty());
    let mut command = environment.command(cli)?;
    let bench = Workbench::member(app, &job.agent_id, cli)?;
    let control = session_directory()?;
    // Snapshot existing rollouts before launch: this member can have older
    // sessions with the same project cwd, which must not complete a new job.
    let mut resumed_session = None;
    let mut saved_session_id = None;
    let mut rollout = if cli == "codex" {
        if let Some(session_id) = job.session_id.as_deref() {
            if let Some(existing) = Rollout::resume(&bench.config_dir, &job.path, session_id)? {
                resumed_session = Some(session_id);
                saved_session_id = Some(session_id.to_owned());
                Some(existing)
            } else {
                let _ = app.state::<Database>().transaction(|tx| {
                    tx.execute("UPDATE reply_jobs SET session_id=NULL WHERE id=?", [job.id])?;
                    Ok(())
                });
                Some(Rollout::new(&bench.config_dir, &job.path)?)
            }
        } else {
            Some(Rollout::new(&bench.config_dir, &job.path)?)
        }
    } else {
        None
    };
    if cli == "codex" {
        let mut help = environment.command(cli)?;
        if resumed_session.is_some() {
            help.arg("resume");
        }
        help.arg("--help");
        let supported = tokio::select! {
            biased;
            _ = &mut cancellation => return Err("任务已取消".into()),
            output = tokio::time::timeout(Duration::from_secs(5), help.output()) => {
                matches!(output, Ok(Ok(output)) if String::from_utf8_lossy(&output.stdout).contains("--no-daemon"))
            }
        };
        configure_codex_command(
            &mut command,
            supported,
            configured_model,
            &job.prompt,
            resumed_session,
            |cmd| bench.for_task(cmd, &job.path, control.path()),
        )?;
    } else {
        bench.for_task(&mut command, &job.path, control.path())?;
        if let Some(model) = configured_model {
            command.arg("--model").arg(model);
        }
        match cli {
            "claude" => { command.arg(&job.prompt); }
            "agy" => {
                command.arg("--prompt-interactive").arg(format!(
                    "{}\n工作结束后必须调用 agentgroup_reply.finish_reply，以 text 提交完整最终回复（含 agentgroup-collab 协作决策块或需要派发的 @Bot任务）。仅在任务完成时使用 success，执行失败或未完成时使用 failed。提交后本次会话结束。",
                    job.prompt
                ));
            }
            _ => return Err("不支持的 CLI".into()),
        }
    }
    let terminal = app.state::<Terminals>().start(job.id, command)
        .map_err(|error| format!("启动 {cli} 失败：{error}"))?;
    let _execution = Execution(terminal.clone());
    let mut interval = tokio::time::interval(Duration::from_millis(150));
    let mut exited = None;
    let result: Result<String, Box<dyn std::error::Error + Send + Sync>> = async {
        loop {
            tokio::select! {
                biased;
                _ = &mut cancellation => return Err("任务已取消".into()),
                _ = interval.tick() => (),
            }
            if let Some(error) = terminal.error() { return Err(error.into()); }
            let native = match &mut rollout {
                Some(rollout) => rollout.poll(control.path())?,
                None => None,
            };
            persist_session_id(app, job.id, &mut rollout, &mut saved_session_id);
            // Only terminal task failures and interruptions invalidate a reply.
            // Recoverable tool and request errors remain inside the native CLI.
            let controlled = reply_control::result(control.path())?;
            if let Some(error) = controlled.as_ref().and_then(|result| result.error.as_ref()) {
                return Err(error.clone().into());
            }
            let status = terminal.status()?;
            if let Some(status) = &status {
                if !status.success() {
                    return Err(format!("{cli} 执行失败（退出码 {}）", status.exit_code()).into());
                }
            }
            let completion = match cli {
                "codex" => native,
                "agy" if !control.path().join("idle").is_file() => None,
                _ => controlled,
            };
            if let Some(completion) = completion {
                if let Some(error) = completion.error { return Err(error.into()); }
                if completion.text.trim().is_empty() { return Err(format!("{cli} 未返回回复").into()); }
                // Stop before allowing another member to work in this project.
                // Execution also stops the process on cancellation and all errors.
                terminal.stop();
                if let Some(error) = reply_control::result(control.path())?.and_then(|result| result.error) {
                    return Err(error.into());
                }
                return Ok(completion.text.trim().to_owned());
            }
            if status.is_some() || terminal.closed() {
                let since = exited.get_or_insert_with(std::time::Instant::now);
                // Native hooks / rollout writers can flush just after process exit.
                if since.elapsed() > Duration::from_secs(2) {
                    return Err(format!("{cli} 已停止，任务未完成").into());
                }
            }
        }
    }
    .await;
    persist_session_id(app, job.id, &mut rollout, &mut saved_session_id);
    let text = result?;
    let db = app.state::<Database>();
    let model = configured_model
        .map(str::to_owned)
        .or_else(|| rollout.as_ref().and_then(|r| r.model()).map(str::to_owned))
        .or_else(|| default_model(db.data_dir(), &job.agent_id, cli));
    Ok(ExecutionOutput { text, model })
}

fn running(tx: &Transaction, id: i64) -> DbResult<bool> {
    if id < 0 {
        return Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM group_naming_jobs WHERE id=? AND status='running')",
            [-id],
            |row| row.get(0),
        )?);
    }
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM reply_jobs WHERE id=? AND status='running')",
        [id],
        |r| r.get(0),
    )?)
}

#[derive(Deserialize)]
struct Assignment {
    recipient: String,
    task: String,
}

struct Reply {
    text: String,
    assignments: Vec<Assignment>,
}

impl Reply {
    fn parse(text: String, sender: &str, members: &[(String, String)]) -> Result<Self, String> {
        let text = text.replace("\r\n", "\n");
        let mut warnings = Vec::new();
        let (mut body, candidates) = if let Some((body, block)) = text.rsplit_once("```agentgroup-tasks\n")
            .filter(|(body, _)| {
                if !body.is_empty() && !body.ends_with('\n') { return false; }
                let mut fence = None;
                for line in body.lines() { Self::code_line(line, &mut fence); }
                fence.is_none()
            })
        {
            let entries = block.trim_end().strip_suffix("\n```")
                .and_then(|json| serde_json::from_str::<Vec<serde_json::Value>>(json).ok());
            let mut candidates = Vec::new();
            if let Some(entries) = entries {
                for entry in entries {
                    match serde_json::from_value::<Assignment>(entry) {
                        Ok(assignment) => candidates.push(assignment),
                        Err(_) => warnings.push("任务未派发（格式无效）".to_owned()),
                    }
                }
            } else {
                warnings.push("任务未派发（格式无效）".to_owned());
            }
            (body.trim_end().to_owned(), candidates)
        } else {
            Self::mention_tasks(text, members)
        };
        let mut recipients = HashSet::new();
        let mut assignments = Vec::new();
        for assignment in candidates {
            let recipient = &assignment.recipient;
            let reason = if recipient.trim().is_empty() || assignment.task.trim().is_empty() {
                "对象或任务为空"
            } else if !roles::can_assign(sender, recipient) {
                "无派发权限"
            } else if !recipients.insert(recipient.clone()) {
                "重复派发"
            } else {
                assignments.push(assignment);
                continue;
            };
            let mut warning = format!("任务未派发（{reason}）");
            if let Some((_, name)) = members.iter().find(|(id, _)| id == recipient) {
                warning.push_str(&format!("：{name}"));
            }
            warnings.push(warning);
        }
        if assignments.is_empty() && body.trim().is_empty() {
            return Err(warnings.into_iter().next().unwrap_or_else(|| "CLI 未返回回复".to_owned()));
        }
        for warning in warnings {
            if !body.is_empty() { body.push('\n'); }
            body.push_str(&warning);
        }
        Ok(Self { text: body, assignments })
    }

    fn code_line(line: &str, fence: &mut Option<(char, usize)>) -> bool {
        let trimmed = line.trim();
        let indented = line.starts_with('\t') || line.starts_with("    ");
        let mut code = fence.is_some() || indented;
        if !indented {
            if let Some(marker) = trimmed.chars().next().filter(|c| *c == '`' || *c == '~') {
                let length = trimmed.chars().take_while(|c| *c == marker).count();
                if length >= 3 {
                    match *fence {
                        None => { *fence = Some((marker, length)); code = true; }
                        Some((open, minimum)) if marker == open && length >= minimum
                            && trimmed[length..].trim().is_empty() => { *fence = None; }
                        _ => {}
                    }
                }
            }
        }
        code
    }

    fn mention_tasks(mut text: String, members: &[(String, String)]) -> (String, Vec<Assignment>) {
        let mut lines = Vec::new();
        let mut offset = 0;
        let mut fence: Option<(char, usize)> = None;
        for line in text.split_inclusive('\n') {
            let code = Self::code_line(line, &mut fence);
            lines.push((offset, line.trim(), code));
            offset += line.len();
        }
        let mut assignments = Vec::new();
        let mut body_end = text.len();
        for (offset, line, code) in lines.into_iter().rev() {
            if line.is_empty() { continue; }
            if code { break; }
            let Some((range, recipient)) = mentions(line, members).into_iter().next()
                .filter(|(range, _)| range.start == 1)
            else { break; };
            let suffix = &line[range.end..];
            if !suffix
                .chars()
                .next()
                .is_some_and(|character| {
                    character.is_whitespace() || matches!(character, ':' | '：' | ',' | '，')
                })
            {
                break;
            }
            let task = suffix
                .trim_start()
                .trim_start_matches([':', '：', ',', '，'])
                .trim();
            if task.is_empty() { break; }
            assignments.push(Assignment { recipient: recipient.to_owned(), task: task.to_owned() });
            body_end = offset;
        }
        assignments.reverse();
        text.truncate(body_end);
        (text.trim_end().to_owned(), assignments)
    }

    fn save(
        &self,
        tx: &Transaction,
        job: &Job,
        model: Option<&str>,
        terminal: Option<&TerminalSnapshot>,
    ) -> DbResult<()> {
        let members = group_members(tx, &job.group_id)?;
        let mut text = self.text.clone();
        let mut tasks = Vec::new();
        for assignment in &self.assignments {
            if !text.is_empty() { text.push('\n'); }
            if let Some((id, name)) = members.iter().find(|(id, _)| id == &assignment.recipient) {
                write!(text, "@{name} {}", assignment.task.trim())?;
                let already_assigned: bool = tx.query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM messages WHERE group_id=? AND reply_to=? AND author_id=?
                         UNION ALL
                         SELECT 1 FROM reply_jobs j JOIN messages m ON m.id=j.message_id
                         WHERE j.group_id=? AND j.agent_id=? AND coalesce(m.reply_to,m.id)=?
                     )",
                    params![job.group_id, job.request_id, id, job.group_id, id, job.request_id],
                    |row| row.get(0),
                )?;
                if !already_assigned {
                    tasks.push((id, assignment.task.trim()));
                }
            } else {
                write!(text, "任务未派发（Bot 不在群内）：{}", assignment.task.trim())?;
            }
        }
        let message_id: String = tx.query_row(
            "INSERT INTO messages(group_id,reply_to,author_id,author_name,author_role,author_cli,author_model,text,author_avatar)
             VALUES (?,?,?,?,?,?,?,?,?) RETURNING id",
            params![job.group_id, job.request_id, job.agent_id, job.agent.name, job.agent.role, job.agent.cli, model, text, job.agent.avatar],
            |r| r.get(0),
        )?;
        if let Some(terminal) = terminal {
            tx.execute(
                "INSERT INTO reply_terminals(id,message_id,snapshot) VALUES (?,?,?)",
                params![job.id, message_id, serde_json::to_string(terminal)?],
            )?;
        }
        for (id, task) in tasks {
            tx.execute("INSERT INTO reply_jobs(group_id,agent_id,message_id,task) VALUES (?,?,?,?)",
                params![job.group_id, id, message_id, task])?;
        }
        tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.id])?;
        Ok(())
    }
}

async fn handle_job(app: AppHandle, job: Arc<Job>) {
    let db = app.state::<Database>();
    emit_progress(&app, &job, "已开始执行");
    if let Some(collaboration_id) = job.collaboration_id {
        let result = execute(&app, &job).await.map_err(|error| error.to_string());
        let terminal = if result.is_ok() {
            app.state::<Terminals>().finished_snapshot(job.id).await
        } else {
            None
        };
        loop {
            let saved = db.transaction(|tx| {
                if !running(tx, job.id)? {
                    return Ok(());
                }
                match &result {
                    Ok(output) => {
                        let ctx = collaboration::JobContext {
                            job_id: job.id,
                            group_id: &job.group_id,
                            agent_id: &job.agent_id,
                            agent: &job.agent,
                            collaboration_id,
                            collaboration_task_id: job.collaboration_task_id,
                        };
                        if let Err(error) = collaboration::handle_output(
                            tx,
                            &ctx,
                            output.text.clone(),
                            output.model.as_deref(),
                            terminal.as_ref(),
                        )? {
                            stop_job_chain(tx, &job, &error)?;
                        }
                    }
                    Err(error) => {
                        stop_job_chain(tx, &job, error)?;
                    }
                }
                Ok(())
            });
            match saved {
                Ok(()) => break,
                Err(error) => {
                    eprintln!("保存协作执行结果失败：{error}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
        let _ = app.emit("workspace-changed", ());
        return;
    }

    let result = execute(&app, &job)
        .await
        .map_err(|error| error.to_string())
        .and_then(|output| Reply::parse(output.text, &job.agent_id, &job.members).map(|reply| (reply, output.model)));
    let terminal = if result.is_ok() {
        app.state::<Terminals>().finished_snapshot(job.id).await
    } else {
        None
    };
    loop {
        let saved = db.transaction(|tx| {
            if !running(tx, job.id)? {
                return Ok(());
            }
            match &result {
                Ok((reply, model)) => reply.save(tx, &job, model.as_deref(), terminal.as_ref())?,
                Err(error) => {
                    stop_job_chain(tx, &job, error)?;
                }
            }
            Ok(())
        });
        match saved {
            Ok(()) => break,
            Err(error) => {
                eprintln!("保存 CLI 执行结果失败：{error}");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
    let _ = app.emit("workspace-changed", ());
}

pub(crate) async fn run(app: AppHandle) {
    let mut changes = app.state::<ReplyQueue>().0.subscribe();
    let db = app.state::<Database>();
    let mut tasks = JoinSet::new();
    let mut active = HashMap::new();
    loop {
        if let Ok(jobs) = db.transaction(|tx| {
            let mut query = tx.prepare("SELECT id FROM reply_jobs")?;
            Ok(query.query_map([], |row| row.get(0))?.collect::<Result<HashSet<i64>, _>>()?)
        }) {
            app.state::<Terminals>().prune(&jobs);
        }
        match db.transaction(|tx| claim(tx, &active)) {
            Ok(Some(job)) => {
                app.state::<Terminals>().remove(job.id);
                let job = Arc::new(job);
                let task = tasks.spawn(handle_job(app.clone(), job.clone()));
                active.insert(task.id(), job);
                let _ = app.emit("workspace-changed", ());
            }
            Ok(None) => tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() { break; }
                }
                Some(finished) = tasks.join_next_with_id(), if !tasks.is_empty() => {
                    match finished {
                        Ok((id, ())) => { active.remove(&id); }
                        Err(error) => {
                            if let Some(job) = active.remove(&error.id()) {
                                if let Err(error) = db.transaction(|tx| {
                                    stop_job_chain(tx, &job, "执行已中断")?;
                                    Ok(())
                                }) {
                                    eprintln!("保存中断状态失败：{error}");
                                }
                                let _ = app.emit("workspace-changed", ());
                            }
                        }
                    }
                }
            },
            Err(error) => {
                eprintln!("读取回复队列失败：{error}");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn completed_reply_keeps_terminal_history_after_pruning_and_restart() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        let job = database.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','Project',?)", [directory.path().to_str().unwrap()])?;
            tx.execute("INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')", [])?;
            tx.execute("INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','programmer',0)", [])?;
            tx.execute("INSERT INTO messages(id,group_id,text) VALUES ('request','group','修改项目')", [])?;
            tx.execute("INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','programmer','request')", [])?;
            Ok(claim(tx, &HashMap::new())?.unwrap())
        }).unwrap();
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", "printf '\\033[32m第一条记录\\033[0m\\n'; printf '最后一条记录\\n'"]);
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
        let reply = Reply::parse("已完成\n@程序 再次执行".into(), "programmer", &job.members).unwrap();
        assert!(job.agent.avatar.is_some());
        let reply_id = database.transaction(|tx| {
            reply.save(tx, &job, Some("gpt-5.4"), Some(&terminal))?;
            assert_eq!(tx.query_row("SELECT count(*) FROM reply_jobs", [], |row| row.get::<_, i64>(0))?, 0);
            Ok(tx.query_row("SELECT message_id FROM reply_terminals WHERE id=?", [job.id], |row| row.get::<_, String>(0))?)
        }).unwrap();
        assert_ne!(reply_id, job.request_id);
        terminals.prune(&HashSet::new());
        assert!(terminals.finished_snapshot(job.id).await.is_none());
        drop(database);

        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            let saved = crate::terminal::saved_snapshot(tx, job.id)?.unwrap();
            let original = serde_json::to_value(&terminal)?;
            assert_eq!(serde_json::to_value(&saved)?, original);
            let bytes = original["frames"].as_array().unwrap().iter()
                .flat_map(|frame| frame["data"].as_array().unwrap().iter().map(|byte| byte.as_u64().unwrap() as u8))
                .collect();
            let text = String::from_utf8(bytes).unwrap();
            assert!(text.contains("\x1b[32m第一条记录\x1b[0m"));
            assert!(text.contains("最后一条记录"));
            assert_eq!(tx.query_row("SELECT text FROM messages WHERE id=?", [&reply_id], |row| row.get::<_, String>(0))?, "已完成\n任务未派发（无派发权限）：程序");
            assert_eq!(
                tx.query_row("SELECT author_model FROM messages WHERE id=?", [&reply_id], |row| row.get::<_, Option<String>>(0))?,
                Some("gpt-5.4".to_owned()),
            );
            assert_eq!(
                tx.query_row("SELECT author_avatar FROM messages WHERE id=?", [&reply_id], |row| row.get::<_, Option<u16>>(0))?,
                job.agent.avatar,
            );
            tx.execute("DELETE FROM chat_groups WHERE id='group'", [])?;
            assert!(crate::terminal::saved_snapshot(tx, job.id)?.is_none());
            Ok(())
        }).unwrap();
    }

    #[test]
    fn codex_command_supports_fresh_and_resume_invocations() {
        let mut fresh = tokio::process::Command::new("codex");
        configure_codex_command(&mut fresh, true, Some("gpt-5.4"), "实现功能", None, |cmd| {
            cmd.args(["-c", "trust=true", "--dangerously-bypass-approvals-and-sandbox"]);
            Ok(())
        })
        .unwrap();
        let fresh_args: Vec<String> = fresh
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            fresh_args,
            vec![
                "--no-daemon",
                "-c",
                "trust=true",
                "--dangerously-bypass-approvals-and-sandbox",
                "--model",
                "gpt-5.4",
                "--no-alt-screen",
                "实现功能",
            ],
        );

        let mut resumed = tokio::process::Command::new("codex");
        configure_codex_command(
            &mut resumed,
            true,
            Some("gpt-5.4"),
            "实现功能",
            Some("sess-123"),
            |cmd| {
                cmd.args(["-c", "trust=true", "--dangerously-bypass-approvals-and-sandbox"]);
                Ok(())
            },
        )
        .unwrap();
        let resumed_args: Vec<String> = resumed
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            resumed_args,
            vec![
                "resume",
                "--no-daemon",
                "-c",
                "trust=true",
                "--dangerously-bypass-approvals-and-sandbox",
                "--model",
                "gpt-5.4",
                "--no-alt-screen",
                "sess-123",
                "继续",
            ],
        );
    }

    #[test]
    fn each_member_receives_the_project_and_native_tool_instructions() {
        let root = tempfile::tempdir().unwrap();
        let mut connection = rusqlite::Connection::open_in_memory().unwrap();
        connection.execute_batch(include_str!("schema.sql")).unwrap();
        let tx = connection.transaction().unwrap();
        roles::seed_members(&tx).unwrap();
        tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','Project',?)", [root.path().to_str().unwrap()]).unwrap();
        tx.execute("INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')", []).unwrap();
        tx.execute("INSERT INTO messages(id,group_id,text) VALUES ('request','group','修改项目')", []).unwrap();
        for (position, role) in roles::ROLES.iter().filter(|role| role.id != "assistant").enumerate() {
            tx.execute("INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)", params![role.id, i64::try_from(position).unwrap()]).unwrap();
            tx.execute("INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group',?,'request')", [role.id]).unwrap();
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
        let reply = Reply::parse("已完成\n```agentgroup-tasks\n[{\"recipient\":\"tester\",\"task\":\"测试变更\"}]\n```".into(), "programmer", &[]).unwrap();
        assert_eq!(reply.text, "已完成");
        assert_eq!(reply.assignments.len(), 1);
        assert!(Reply::parse("```agentgroup-tasks\n[{\"recipient\":\"programmer\",\"task\":\"修改代码\"}]\n```".into(), "tester", &[]).is_err());
        assert!(Reply::parse("```agentgroup-tasks\n[".into(), "planner", &[]).is_err());
        let reply = Reply::parse("```agentgroup-tasks\n[{\"recipient\":\"tester\",\"task\":\"A\"},{\"recipient\":\"tester\",\"task\":\"B\"}]\n```".into(), "planner", &[]).unwrap();
        assert_eq!(reply.assignments.len(), 1);
        assert_eq!(reply.assignments[0].task, "A");
        assert!(reply.text.contains("重复派发"));
    }

    #[test]
    fn invalid_dispatch_blocks_keep_completed_work() {
        for block in ["[", "bad json\n```", "[{\"recipient\":\"tester\",\"task\":\" \"}]\n```"] {
            let reply = Reply::parse(format!("已完成\n```agentgroup-tasks\n{block}"), "planner", &dispatch_members()).unwrap();
            assert!(reply.text.starts_with("已完成\n任务未派发"));
            assert!(reply.assignments.is_empty());
        }
        let reply = Reply::parse(
            "已完成\n```agentgroup-tasks\n[{\"recipient\":\"artist\"},{\"recipient\":\"tester\",\"task\":\"验收\"}]\n```".into(),
            "planner", &dispatch_members(),
        ).unwrap();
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
        ].into_iter().map(|(id, name)| (id.to_owned(), name.to_owned())).collect()
    }

    #[test]
    fn mention_dispatch_uses_complete_names_and_dependency_order() {
        let reply = Reply::parse(
            "已整理需求。\n\n@美术：制作图标\n@程序 设计，调整布局\n@程序, 实现网页\n@测试 执行验收\n".into(),
            "planner",
            &dispatch_members(),
        ).unwrap();
        assert_eq!(reply.text, "已整理需求。");
        assert_eq!(reply.assignments.iter().map(|task| task.recipient.as_str()).collect::<Vec<_>>(), ["artist", "designer", "programmer", "tester"]);
        assert_eq!(reply.assignments[0].task, "制作图标");
        assert_eq!(reply.assignments[1].task, "调整布局");
        assert_eq!(reply.assignments[2].task, "实现网页");
    }

    #[test]
    fn ordinary_mentions_and_code_examples_do_not_dispatch() {
        for text in [
            "请 @程序 处理网页。",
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
            assert!(reply.assignments.is_empty(), "unexpected dispatch for {text:?}");
            assert_eq!(reply.text, text);
        }
        let reply = Reply::parse("示例：\n```text\n@程序 示例任务\n```\n\n@测试 验收网页".into(), "programmer", &dispatch_members()).unwrap();
        assert_eq!(reply.assignments.len(), 1);
        assert_eq!(reply.assignments[0].recipient, "tester");
        assert!(reply.text.ends_with("```"));
    }

    #[test]
    fn mention_dispatch_keeps_first_task_and_rejects_role_violations() {
        let reply = Reply::parse("@测试 执行测试\n@测试 再次测试".into(), "planner", &dispatch_members()).unwrap();
        assert_eq!(reply.assignments.len(), 1);
        assert_eq!(reply.assignments[0].task, "执行测试");
        assert!(reply.text.contains("重复派发"));
        assert!(Reply::parse("@程序 修改实现".into(), "tester", &dispatch_members()).is_err());
        assert!(Reply::parse("@程序 修改实现".into(), "programmer", &dispatch_members()).is_err());
        assert!(Reply::parse(" \n ".into(), "planner", &dispatch_members()).is_err());
        assert!(Reply::parse("@群助手AI 生成群名".into(), "planner", &dispatch_members()).is_err());
        assert!(Reply::parse("@程序 修改实现".into(), "assistant", &dispatch_members()).is_err());
        assert!(Reply::parse("```agentgroup-tasks\n[{\"recipient\":\"assistant\",\"task\":\"生成群名\"}]\n```".into(), "planner", &dispatch_members()).is_err());
    }

    #[test]
    fn custom_bots_dispatch_once_per_request_within_their_group() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','Project',?)", [directory.path().to_str().unwrap()])?;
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
            for name in ["Git助手", "测试", "群助手AI", "群外成员"] {
                assert!(!git.prompt.contains(&format!("@{name}：")));
            }
            let reply = Reply::parse(
                "标签已推送\n@Git助手 重新推送\n@测试 验收\n@群助手AI 重命名\n@构建与发布（DevOps） 跟进发布\n@构建与发布（DevOps） 再次发布".into(),
                &git.agent_id, &git.members,
            )?;
            reply.save(tx, &git, None, None)?;
            let saved: String = tx.query_row("SELECT text FROM messages WHERE author_id='git'", [], |row| row.get(0))?;
            assert!(saved.starts_with("标签已推送"));
            assert!(saved.contains("无派发权限"));
            assert!(saved.contains("重复派发"));
            let devops = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops.agent_id, "devops");
            assert!(devops.prompt.contains("Git助手交办给你的任务：跟进发布"));
            let reply = Reply::parse("已发布\n@Git助手 重新推送".into(), &devops.agent_id, &devops.members)?;
            assert_eq!(reply.assignments.len(), 1);
            reply.save(tx, &devops, None, None)?;
            assert_eq!(tx.query_row("SELECT count(*) FROM reply_jobs", [], |row| row.get::<_, i64>(0))?, 0);

            tx.execute_batch(
                "INSERT INTO messages(id,group_id,text) VALUES ('next','group','检查发布');
                 INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','devops','next');",
            )?;
            let devops = claim(tx, &HashMap::new())?.unwrap();
            let reply = Reply::parse(
                "已检查\n```agentgroup-tasks\n[{\"recipient\":\"git\",\"task\":\"核对标签\"},{\"recipient\":\"outside\",\"task\":\"检查环境\"}]\n```".into(),
                &devops.agent_id, &devops.members,
            )?;
            reply.save(tx, &devops, None, None)?;
            let saved: String = tx.query_row("SELECT text FROM messages WHERE reply_to='next'", [], |row| row.get(0))?;
            assert!(saved.contains("任务未派发（Bot 不在群内）"));
            let git = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(git.agent_id, "git");
            assert_eq!(git.request_id, "next");
            Ok(())
        }).unwrap();
    }

    #[test]
    fn planner_queues_only_the_member_assigned_for_text_changes() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','Project',?)", [directory.path().to_str().unwrap()])?;
            tx.execute("INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')", [])?;
            for (position, role) in roles::ROLES.iter().enumerate() {
                tx.execute("INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)", params![role.id, position as i64])?;
            }
            tx.execute_batch(
                "INSERT INTO messages(id,group_id,text) VALUES ('request','group','把首页标题改成产品中心');
                 INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','planner','request');",
            )?;
            let job = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(job.agent_id, "planner");
            assert!(job.prompt.contains("仅在当前需求确实需要对应职责时派发具体任务"));
            assert!(job.prompt.contains("不派发美术"));
            assert!(!job.prompt.contains("@群助手AI："));
            let reply = Reply::parse(
                "修改首页标题即可。\n@程序 将首页标题改成产品中心".into(),
                &job.agent_id,
                &job.members,
            )?;
            reply.save(tx, &job, None, None)?;
            let queued: Vec<(String, String)> = tx.prepare("SELECT agent_id,task FROM reply_jobs ORDER BY id")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_, _>>()?;
            assert_eq!(queued, [("programmer".to_owned(), "将首页标题改成产品中心".to_owned())]);
            Ok(())
        }).unwrap();
    }

    #[test]
    fn planner_can_reply_without_dispatching_members() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','Project',?)", [directory.path().to_str().unwrap()])?;
            tx.execute("INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')", [])?;
            for (position, role) in roles::ROLES.iter().enumerate() {
                tx.execute("INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)", params![role.id, position as i64])?;
            }
            tx.execute_batch(
                "INSERT INTO messages(id,group_id,text) VALUES ('request','group','介绍现有功能');
                 INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','planner','request');",
            )?;
            let job = claim(tx, &HashMap::new())?.unwrap();
            let reply = Reply::parse("支持项目、群聊与任务派发。".into(), &job.agent_id, &job.members)?;
            reply.save(tx, &job, None, None)?;
            assert_eq!(tx.query_row("SELECT count(*) FROM reply_jobs", [], |row| row.get::<_, i64>(0))?, 0);
            assert_eq!(tx.query_row("SELECT text FROM messages WHERE author_id='planner'", [], |row| row.get::<_, String>(0))?, "支持项目、群聊与任务派发。");
            Ok(())
        }).unwrap();
    }

    #[test]
    fn saved_mentions_do_not_repeat_queued_or_completed_members_for_the_same_request() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','Project',?)", [directory.path().to_str().unwrap()])?;
            tx.execute("INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')", [])?;
            for (position, role) in roles::ROLES.iter().enumerate() {
                tx.execute("INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)", params![role.id, position as i64])?;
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
            assert!(job.prompt.contains("直接使用 @Bot名称"));
            assert!(job.prompt.contains("本轮已安排："));
            assert!(!job.prompt.contains("已有任务："));
            assert!(!job.prompt.contains("```agentgroup-tasks"));
            let reply = Reply::parse("已整理需求\n@美术 制作图标\n@程序 实现网页\n@测试 验收网页".into(), &job.agent_id, &job.members)?;
            reply.save(tx, &job, None, None)?;
            let queued: Vec<(String, String)> = tx.prepare("SELECT agent_id,coalesce(task,'') FROM reply_jobs ORDER BY id")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_, _>>()?;
            assert_eq!(queued, [("programmer".to_owned(), String::new()), ("artist".to_owned(), "制作图标".to_owned())]);
            let text: String = tx.query_row("SELECT text FROM messages WHERE author_id='planner'", [], |row| row.get(0))?;
            assert_eq!(text, "已整理需求\n@美术 制作图标\n@程序 实现网页\n@测试 验收网页");
            assert_eq!(tx.query_row("SELECT reply_to FROM messages WHERE author_id='planner'", [], |row| row.get::<_, String>(0))?, "request");
            Ok(())
        }).unwrap();
    }

    #[test]
    fn relayed_member_receives_scoped_handoff_without_prior_history_or_other_assignments() {
        let root = tempfile::tempdir().unwrap();
        let mut connection = rusqlite::Connection::open_in_memory().unwrap();
        connection.execute_batch(include_str!("schema.sql")).unwrap();
        let tx = connection.transaction().unwrap();
        roles::seed_members(&tx).unwrap();
        tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','Project',?)", [root.path().to_str().unwrap()]).unwrap();
        tx.execute("INSERT INTO chat_groups(id,project_id,name,topic) VALUES ('group','project','记账网页','')", []).unwrap();
        for (position, role) in roles::ROLES.iter().enumerate() {
            tx.execute("INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)", params![role.id, i64::try_from(position).unwrap()]).unwrap();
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
        ).unwrap();

        let job = claim(&tx, &HashMap::new()).unwrap().unwrap();
        assert_eq!(job.agent_id, "programmer");
        assert!(!job.prompt.contains("项目目录："));
        assert!(!job.prompt.contains("群组背景："));
        assert!(!job.prompt.contains("旧轮次：搭建项目脚手架"));
        assert!(!job.prompt.contains("旧轮次已完成脚手架"));
        assert!(job.prompt.contains("用户原始需求：做一个记账网页，支持快速记一笔、月度统计和导出 CSV"));
        assert!(job.prompt.contains("策划交办给你的任务：实现记账录入、月度统计和 CSV 导出"));
        assert!(job.prompt.contains("本轮 Bot 交接："));
        assert!(job.prompt.contains("- 策划：先跑通记账核心闭环，数据放 localStorage。"));
        assert!(job.prompt.contains("- 美术：已完成配色和 SVG 图标，路径在 src/assets/icons/"));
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
        connection.execute_batch(include_str!("schema.sql")).unwrap();
        let tx = connection.transaction().unwrap();
        roles::seed_members(&tx).unwrap();
        tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','Project',?)", [root.path().to_str().unwrap()]).unwrap();
        tx.execute("INSERT INTO chat_groups(id,project_id,name,topic) VALUES ('group','project','记账网页','纯前端本地记账')", []).unwrap();
        for (position, role) in roles::ROLES.iter().enumerate() {
            tx.execute("INSERT INTO group_members(group_id,agent_id,position) VALUES ('group',?,?)", params![role.id, i64::try_from(position).unwrap()]).unwrap();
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
        ).unwrap();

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

    fn finish_collab_job(tx: &Transaction<'_>, job: &Job, output: &str) -> DbResult<Result<(), String>> {
        let ctx = collaboration::JobContext {
            job_id: job.id,
            group_id: &job.group_id,
            agent_id: &job.agent_id,
            agent: &job.agent,
            collaboration_id: job.collaboration_id.expect("collaboration job"),
            collaboration_task_id: job.collaboration_task_id,
        };
        collaboration::handle_output(tx, &ctx, output.to_owned(), None, None)
    }

    fn group_messages(tx: &Transaction<'_>) -> DbResult<Vec<(Option<String>, String)>> {
        Ok(tx
            .prepare("SELECT author_name, text FROM messages WHERE group_id='group' ORDER BY rowid")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?)
    }

    #[test]
    fn scenario1_out_of_order_devops_first_plans_silently_then_resumes_with_git_result() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@DevOps @Git助手 进行提交git与发版")?;

            // 1) DevOps wakes first as temporary coordinator.
            let devops_plan = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops_plan.agent_id, "devops");
            assert!(devops_plan.collaboration_id.is_some());
            assert!(devops_plan.collaboration_task_id.is_none());
            assert!(devops_plan.prompt.contains("DevOps（你）：构建、部署、版本发布"));
            assert!(devops_plan.prompt.contains("Git助手：版本控制、代码提交、分支管理"));
            assert!(devops_plan.prompt.contains("临时协调者"));

            // DevOps submits shorthand claim+delegate+wait_for decision (from spec).
            finish_collab_job(
                tx,
                &devops_plan,
                "```agentgroup-collab\n{\"claim\":\"构建并发布新版本\",\"delegate\":[{\"bot\":\"Git助手\",\"task\":\"检查变更并提交代码\"}],\"wait_for\":[\"Git助手\"]}\n```",
            )?
            .unwrap();

            // Coordinator planning turn must stay silent in chat.
            assert_eq!(group_messages(tx)?.len(), 1);

            // 2) Git助手 wakes next for T1.
            let git_job = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(git_job.agent_id, "git");
            assert!(git_job.collaboration_task_id.is_some());
            assert!(git_job.prompt.contains("你当前负责的任务：[T1] 检查变更并提交代码"));
            assert!(git_job.prompt.contains("DevOps"));
            finish_collab_job(tx, &git_job, "代码已提交并推送至 main 分支，提交版本为 a3f82cd。")?
                .unwrap();

            // 3) DevOps automatically wakes for T2 with Git助手's result injected.
            let devops_exec = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops_exec.agent_id, "devops");
            assert!(devops_exec.prompt.contains("a3f82cd"));
            assert!(devops_exec.prompt.contains("你当前负责的任务：[T2] 构建并发布新版本"));
            finish_collab_job(tx, &devops_exec, "v0.2.5 已构建并发布，发布版本对应提交 a3f82cd。")?
                .unwrap();

            // No further jobs; collaboration completed; chat has only User + Git助手 + DevOps.
            assert!(claim(tx, &HashMap::new())?.is_none());
            assert_eq!(
                tx.query_row("SELECT status FROM collaborations", [], |r| r.get::<_, String>(0))?,
                "completed"
            );
            assert_eq!(
                group_messages(tx)?,
                vec![
                    (None, "@DevOps @Git助手 进行提交git与发版".into()),
                    (Some("Git助手".into()), "代码已提交并推送至 main 分支，提交版本为 a3f82cd。".into()),
                    (Some("DevOps".into()), "v0.2.5 已构建并发布，发布版本对应提交 a3f82cd。".into()),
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

            // Call 1: Git助手 plans AND completes T1 in the same turn.
            let git_job = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(git_job.agent_id, "git");
            finish_collab_job(
                tx,
                &git_job,
                "代码已提交并推送至 main 分支，提交版本为 a3f82cd。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"检查变更并提交代码\",\"depends_on\":[],\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"构建并发布新版本\",\"depends_on\":[\"T1\"]}]}\n```",
            )?
            .unwrap();

            // Call 2: DevOps immediately wakes for T2 with Git助手's result.
            let devops_job = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops_job.agent_id, "devops");
            assert!(devops_job.prompt.contains("a3f82cd"));
            finish_collab_job(tx, &devops_job, "v0.2.5 已构建并发布。")?.unwrap();

            assert!(claim(tx, &HashMap::new())?.is_none());
            assert_eq!(
                group_messages(tx)?,
                vec![
                    (None, "@Git助手 @DevOps 进行提交git与发版".into()),
                    (Some("Git助手".into()), "代码已提交并推送至 main 分支，提交版本为 a3f82cd。".into()),
                    (Some("DevOps".into()), "v0.2.5 已构建并发布。".into()),
                ]
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn scenario3_four_bots_out_of_order_with_rework_loop_and_retry_limit() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(
                tx,
                "group",
                "@DevOps @测试 @Git助手 @程序 修复登录失败的问题，测试通过后提交并发版。",
            )?;

            // Coordinator (DevOps) silently plans the 4-stage DAG across built-in & custom bots.
            let coord = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(coord.agent_id, "devops");
            finish_collab_job(
                tx,
                &coord,
                "好的，已规划分工。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"程序\",\"task\":\"修复登录失败问题\",\"depends_on\":[]},{\"id\":\"T2\",\"bot\":\"测试\",\"task\":\"验证登录功能\",\"depends_on\":[\"T1\"]},{\"id\":\"T3\",\"bot\":\"Git助手\",\"task\":\"提交代码\",\"depends_on\":[\"T2\"]},{\"id\":\"T4\",\"bot\":\"DevOps\",\"task\":\"构建发布\",\"depends_on\":[\"T3\"]}]}\n```",
            )?
            .unwrap();
            // Even though DevOps wrote prose, it has a pending self-task so planning remains silent.
            assert_eq!(group_messages(tx)?.len(), 1);

            // T1: 程序 fixes login.
            let prog = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(prog.agent_id, "programmer");
            finish_collab_job(tx, &prog, "已修复登录凭证过期后无法重新登录的问题。")?.unwrap();

            // T2 (attempt 1): 测试 fails and triggers rework back to 程序 while T3/T4 stay waiting.
            let test1 = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(test1.agent_id, "tester");
            finish_collab_job(
                tx,
                &test1,
                "凭证过期场景仍失败：401 未触发重新认证。\n```agentgroup-collab\n{\"action\":\"rework\",\"target\":\"程序\",\"task\":\"补充 401 重新认证处理\",\"resume_self\":true}\n```",
            )?
            .unwrap();

            // R1: 程序 receives failure feedback and fixes again.
            let prog_fix = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(prog_fix.agent_id, "programmer");
            assert!(prog_fix.prompt.contains("401 未触发重新认证"));
            assert!(prog_fix.prompt.contains("补充 401 重新认证处理"));
            finish_collab_job(tx, &prog_fix, "已补充 401 异常处理并触发重新认证。")?.unwrap();

            // T2 (attempt 2): 测试 automatically resumes and now passes.
            let test2 = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(test2.agent_id, "tester");
            assert!(test2.prompt.contains("已补充 401 异常处理并触发重新认证"));
            finish_collab_job(tx, &test2, "登录、退出及凭证过期场景测试通过。")?.unwrap();

            // T3: Git助手 unlocks after T2 passes.
            let git = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(git.agent_id, "git");
            finish_collab_job(tx, &git, "已提交修复，提交版本为 b72c891。")?.unwrap();

            // T4: DevOps unlocks after T3 completes.
            let devops = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops.agent_id, "devops");
            assert!(devops.prompt.contains("b72c891"));
            finish_collab_job(tx, &devops, "v0.2.5 已发布。")?.unwrap();

            assert!(claim(tx, &HashMap::new())?.is_none());
            assert_eq!(
                tx.query_row("SELECT status FROM collaborations", [], |r| r.get::<_, String>(0))?,
                "completed"
            );

            // Rework limit protection: exceeding MAX_REWORK_ROUNDS stops the loop.
            crate::database::send_message(tx, "group", "@程序 @测试 修复并验证支付")?;
            let coord2 = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &coord2,
                "已修改。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"程序\",\"task\":\"修复支付\",\"depends_on\":[],\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"测试\",\"task\":\"验证支付\",\"depends_on\":[\"T1\"]}]}\n```",
            )?
            .unwrap();
            for round in 0..=collaboration::MAX_REWORK_ROUNDS {
                let t = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(t.agent_id, "tester");
                finish_collab_job(
                    tx,
                    &t,
                    &format!("第 {round} 轮失败\n```agentgroup-collab\n{{\"action\":\"rework\",\"target\":\"程序\",\"task\":\"继续修\",\"resume_self\":true}}\n```"),
                )?
                .unwrap();
                if round < collaboration::MAX_REWORK_ROUNDS {
                    let fix = claim(tx, &HashMap::new())?.unwrap();
                    assert_eq!(fix.agent_id, "programmer");
                    finish_collab_job(tx, &fix, "已尝试修复")?.unwrap();
                }
            }
            assert!(claim(tx, &HashMap::new())?.is_none());
            let (status, count): (String, i64) = tx.query_row(
                "SELECT status, rework_count FROM collaborations ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(status, "failed");
            assert_eq!(count, collaboration::MAX_REWORK_ROUNDS);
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

            // 4a: Coordinator completes analysis alone and omits the other 3 bots.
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

            // 4b: Worker woken on fallback or explicit task can skip silently without posting.
            crate::database::send_message(tx, "group", "@程序 @Git助手 只排查日志不提交")?;
            let prog2 = claim(tx, &HashMap::new())?.unwrap();
            // Coordinator forgets collab block -> fallback check queues Git助手.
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
            // Git助手 produced zero visible chat messages.
            assert!(!group_messages(tx)?.iter().any(|(author, _)| author.as_deref() == Some("Git助手")));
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

            // Cyclic plan must be rejected.
            let cyclic = finish_collab_job(
                tx,
                &coord,
                "```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"提交\",\"depends_on\":[\"T2\"]},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"发布\",\"depends_on\":[\"T1\"]}]}\n```",
            )?;
            assert!(cyclic.is_err());

            // Valid plan succeeds; simulate DevOps attempting to steal T1 while T1 belongs to Git助手.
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

            // Git助手 trying to duplicate-delegate to DevOps (who already owns T2) does not create T3.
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

            // T1 (Git提交) succeeds in turn 1; plan has T2 (版本构建) -> T3 (版本发布).
            let git = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &git,
                "代码已提交并推送至 main 分支。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"Git 提交并推送\",\"depends_on\":[],\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"版本构建\",\"depends_on\":[\"T1\"]},{\"id\":\"T3\",\"bot\":\"DevOps\",\"task\":\"版本发布\",\"depends_on\":[\"T2\"]}]}\n```",
            )?
            .unwrap();

            // T2 (版本构建) fails due to missing certificate.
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
                tx.query_row("SELECT status FROM collaborations", [], |r| r.get::<_, String>(0))?,
                "failed"
            );

            // User configures certificate and replies "证书已经配置好了，继续。".
            crate::database::send_message(tx, "group", "证书已经配置好了，继续。")?;
            let resumed_build = claim(tx, &HashMap::new())?.unwrap();
            // Git助手 is NOT re-run; only DevOps's failed T2 resumes!
            assert_eq!(resumed_build.agent_id, "devops");
            assert!(resumed_build.prompt.contains("代码已提交并推送至 main 分支"));
            assert!(resumed_build.prompt.contains("缺少签名证书"));
            assert!(resumed_build.prompt.contains("证书已经配置好了，继续。"));
            assert!(resumed_build.prompt.contains("请先验证前序已完成结果当前是否仍然有效"));
            finish_collab_job(tx, &resumed_build, "签名构建完成。")?.unwrap();

            // T3 (版本发布) automatically unlocks after T2 completes.
            let release = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(release.agent_id, "devops");
            assert!(release.prompt.contains("你当前负责的任务：[T3] 版本发布"));
            finish_collab_job(tx, &release, "v0.2.5 已发布。")?.unwrap();

            assert!(claim(tx, &HashMap::new())?.is_none());
            assert_eq!(
                tx.query_row("SELECT status FROM collaborations", [], |r| r.get::<_, String>(0))?,
                "completed"
            );
            // Git助手 only ran once!
            let git_replies: i64 = tx.query_row(
                "SELECT count(*) FROM messages WHERE author_id='git'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(git_replies, 1);

            // Also verify CLI crash + RetryJob / DismissJob + unrelated new message behavior.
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

            // RetryJob resumes T2 directly without re-running T1.
            crate::database::apply_change(tx, crate::database::Change::RetryJob { id: devops_crash.id })?;
            let retried = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(retried.agent_id, "devops");
            stop_job_chain(tx, &retried, "仍然失败")?;

            // DismissJob cancels T2 and downstream T3 cleanly.
            crate::database::apply_change(tx, crate::database::Change::DismissJob { id: retried.id })?;
            let collab2_id = retried.collaboration_id.unwrap();
            let tasks = collaboration::load_tasks(tx, collab2_id)?;
            assert_eq!(tasks[0].status, "completed");
            assert_eq!(tasks[1].status, "cancelled");
            assert_eq!(tasks[2].status, "cancelled");

            // Unrelated new user message after a failed collaboration does not hijack into it.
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
    fn interrupted_collaboration_recovers_on_reopen_and_resumes_from_failed_task() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let collab_id = db.transaction(|tx| {
            setup_collab_group(tx, dir.path())?;
            crate::database::send_message(tx, "group", "@Git助手 @DevOps 提交并发布")?;
            let git = claim(tx, &HashMap::new())?.unwrap();
            finish_collab_job(
                tx,
                &git,
                "已提交至 main。\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[{\"id\":\"T1\",\"bot\":\"Git助手\",\"task\":\"提交\",\"depends_on\":[],\"status\":\"done\"},{\"id\":\"T2\",\"bot\":\"DevOps\",\"task\":\"发布\",\"depends_on\":[\"T1\"]}]}\n```",
            )?
            .unwrap();
            // Claim DevOps so both reply_job and collaboration_task are 'running' when app shuts down.
            let devops = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(devops.agent_id, "devops");
            Ok(devops.collaboration_id.unwrap())
        }).unwrap();
        drop(db);

        // Reopen database -> running collaboration task and job recover as failed while T1 stays completed.
        let reopened = Database::open(dir.path()).unwrap();
        reopened.transaction(|tx| {
            let tasks = collaboration::load_tasks(tx, collab_id)?;
            assert_eq!(tasks[0].status, "completed");
            assert_eq!(tasks[1].status, "failed");
            assert_eq!(tasks[1].error.as_deref(), Some("上次执行已中断"));
            assert_eq!(
                tx.query_row("SELECT status FROM collaborations WHERE id=?", [collab_id], |r| r.get::<_, String>(0))?,
                "failed"
            );

            // User replies "继续" -> resumes only DevOps T2 without re-running Git助手 T1.
            crate::database::send_message(tx, "group", "继续")?;
            let resumed = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(resumed.agent_id, "devops");
            assert!(resumed.prompt.contains("已提交至 main"));
            assert!(resumed.prompt.contains("上次执行已中断"));
            finish_collab_job(tx, &resumed, "发布完成。")?.unwrap();
            assert_eq!(
                tx.query_row("SELECT status FROM collaborations WHERE id=?", [collab_id], |r| r.get::<_, String>(0))?,
                "completed"
            );
            Ok(())
        }).unwrap();
    }
}
