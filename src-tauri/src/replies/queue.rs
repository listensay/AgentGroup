use std::{
    collections::HashMap,
    path::Path,
    sync::Arc,
};

use rusqlite::{OptionalExtension, Transaction};
use tauri::{AppHandle, Manager};
use tokio::{sync::watch, task::Id};

use super::{
    Job, context, retry,
    prompt::{
        StandardPromptInput, append_collaboration_prompt, append_standard_prompt,
        build_base_prompt, load_members_and_targets, load_quote_and_attachments,
    },
};
use crate::{
    cli,
    collaboration,
    database::{Agent, Database, DbResult, parse_agent_tags},
    worktrees,
};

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

pub(super) fn stop_job_chain(tx: &Transaction<'_>, job: &Job, error: &str) -> DbResult<()> {
    tx.execute(
        "UPDATE reply_jobs SET status='failed',error=?,pause_reason=?,retry_at=NULL WHERE id=?",
        (error, (crate::cli::Failure::classify(error) == crate::cli::Failure::Interrupted).then_some("interrupted"), job.id),
    )?;
    if let Some(collaboration_id) = job.collaboration_id {
        collaboration::fail_job(tx, collaboration_id, job.collaboration_task_id, error)?;
    }
    retry::block_dependents(tx, job.id)
}

pub(crate) fn stop_blocked_jobs(tx: &Transaction<'_>) -> DbResult<()> {
    tx.execute(
        "UPDATE reply_jobs SET status='failed',pause_reason='blocked',retry_at=NULL,error='前序任务执行失败，后续任务已停止'
         WHERE status='queued' AND EXISTS (
             SELECT 1 FROM reply_jobs failed
             JOIN messages failed_message ON failed_message.id=failed.message_id
             JOIN messages failed_request ON failed_request.id=coalesce(failed_message.reply_to,failed_message.id)
             JOIN messages queued_message ON queued_message.id=reply_jobs.message_id
             WHERE failed.status='failed'
               AND failed.pause_reason IS NOT 'blocked'
               AND failed_request.id=coalesce(queued_message.reply_to,queued_message.id)
         )",
        [],
    )?;
    Ok(())
}

pub(super) fn running(tx: &Transaction<'_>, id: i64) -> DbResult<bool> {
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
        |row| row.get(0),
    )?)
}

pub(super) fn running_job(tx: &Transaction<'_>, job: &Job) -> DbResult<bool> {
    if job.is_context_summary {
        return context::is_running(tx, &job.group_id);
    }
    running(tx, job.id)
}

pub(super) async fn cancelled(app: &AppHandle, job: &Job) {
    let db = app.state::<Database>();
    let mut changes = app.state::<ReplyQueue>().subscribe();
    loop {
        if matches!(db.transaction(|tx| running_job(tx, job)), Ok(false))
            || changes.changed().await.is_err()
        {
            return;
        }
    }
}

fn fail_queued_job(tx: &Transaction<'_>, id: i64, error: &str) -> DbResult<()> {
    tx.execute(
        "UPDATE reply_jobs SET status='failed', error=?, pause_reason=NULL, retry_at=NULL WHERE id=?",
        (error, id),
    )?;
    if let Some((collaboration_id, task_id)) = collaboration::job_collaboration_links(tx, id)? {
        collaboration::fail_job(tx, collaboration_id, task_id, error)?;
    }
    retry::block_dependents(tx, id)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn claim(
    tx: &Transaction<'_>,
    active: &HashMap<Id, Arc<Job>>,
) -> DbResult<Option<Job>> {
    claim_with_pending(tx, None, active, &[])
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn claim_with_data_dir(
    tx: &Transaction<'_>,
    data_dir: Option<&Path>,
    active: &HashMap<Id, Arc<Job>>,
) -> DbResult<Option<Job>> {
    claim_with_pending(tx, data_dir, active, &[])
}

pub(super) fn claim_with_pending(
    tx: &Transaction<'_>,
    data_dir: Option<&Path>,
    active: &HashMap<Id, Arc<Job>>,
    pending_release: &[Arc<Job>],
) -> DbResult<Option<Job>> {
    stop_blocked_jobs(tx)?;
    let candidates: Vec<(i64, String, Option<String>, Option<String>)> = {
        let mut query = tx.prepare(
            "SELECT j.id, j.group_id, p.path, g.worktree_path
             FROM reply_jobs j
             JOIN agents a ON a.id=j.agent_id
             JOIN chat_groups g ON g.id=j.group_id
             LEFT JOIN projects p ON p.id=g.project_id
             JOIN messages m ON m.id=j.message_id
             JOIN messages request ON request.id=coalesce(m.reply_to,m.id)
             WHERE j.status='queued'
               AND (j.retry_at IS NULL OR j.retry_at<=CAST(unixepoch('subsec')*1000 AS INTEGER))
             ORDER BY request.rowid, j.id",
        )?;
        let rows = query.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let mut invalidated_dependents = false;

    for (id, group_id, project_path, worktree_path) in candidates {
        if invalidated_dependents {
            let still_queued: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM reply_jobs WHERE id=? AND status='queued')",
                [id],
                |row| row.get(0),
            )?;
            if !still_queued {
                continue;
            }
        }
        let path = match project_path {
            Some(project_path) => {
                match worktrees::resolve_execution_dir(&project_path, worktree_path.as_deref()) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        fail_queued_job(tx, id, &error)?;
                        invalidated_dependents = true;
                        continue;
                    }
                }
            }
            None => {
                let dir = data_dir
                    .map(|dir| worktrees::bot_chat_dir(dir, &group_id))
                    .unwrap_or_else(|| std::env::temp_dir().join("agentgroup-bot-chats").join(&group_id));
                if let Err(error) = std::fs::create_dir_all(&dir) {
                    fail_queued_job(tx, id, &format!("创建会话目录失败：{error}"))?;
                    invalidated_dependents = true;
                    continue;
                }
                dir
            }
        };

        let (mut job, turn, request, request_quote_id, task, source_message_id, dispatcher_name, new_input) = tx.query_row(
            "SELECT j.agent_id, request.id, a.name, a.role, a.cli, a.model, g.name, g.topic,
                    request.rowid, request.text, j.task, j.session_id, m.id, coalesce(m.author_name, '用户'), a.avatar,
                    j.collaboration_id, j.collaboration_task_id, request.quote_id, m.author_id,
                    j.session_dir, j.session_message_id IS NOT NULL AND j.session_message_id<>request.id,
                    j.session_id IS NOT NULL OR j.retry_count>0, a.position, a.strengths, a.taboos
             FROM reply_jobs j JOIN agents a ON a.id=j.agent_id JOIN chat_groups g ON g.id=j.group_id
             JOIN messages m ON m.id=j.message_id JOIN messages request ON request.id=coalesce(m.reply_to,m.id) WHERE j.id=?",
            [id],
            |row| {
                let strengths_raw: String = row.get(23)?;
                let taboos_raw: String = row.get(24)?;
                let agent = Agent {
                    name: row.get(2)?,
                    avatar: row.get(14)?,
                    role: row.get(3)?,
                    cli: row.get(4)?,
                    model: row.get(5)?,
                    default_model: None,
                    collapsed: false,
                    enabled: true,
                    position: row.get(22)?,
                    strengths: parse_agent_tags(&strengths_raw),
                    taboos: parse_agent_tags(&taboos_raw),
                };
                let group_name: String = row.get(6)?;
                let topic: String = row.get(7)?;
                let agent_id: String = row.get(0)?;
                let session_dir = row.get::<_, Option<String>>(19)?;
                let session_id = row
                    .get::<_, Option<String>>(11)?
                    .filter(|id| retry::session_matches(&agent.cli, Some(id), session_dir.as_deref(), &path));
                let prompt = build_base_prompt(&agent_id, &agent, &group_name, &topic);
                let job = Job {
                    id,
                    group_id,
                    path,
                    agent_id,
                    request_id: row.get(1)?,
                    agent,
                    members: Vec::new(),
                    prompt,
                    attachments: Vec::new(),
                    session_id,
                    resume_input: None,
                    resume_required: row.get(21)?,
                    dispatcher_id: row.get(18)?,
                    collaboration_id: row.get(15)?,
                    collaboration_task_id: row.get(16)?,
                    group_session_resume: false,
                    is_context_summary: false,
                };
                Ok((
                    job,
                    row.get::<_, i64>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, Option<String>>(17)?,
                    row.get::<_, Option<String>>(10)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, bool>(20)?,
                ))
            },
        )?;

        let same_agent_busy = active
            .values()
            .chain(pending_release.iter())
            .any(|running| running.group_id == job.group_id && running.agent_id == job.agent_id);

        if job.session_id.is_none()
            && !same_agent_busy
            && !job.resume_required
            && job.collaboration_task_id.is_none()
            && cli::adapter(&job.agent.cli).is_ok_and(|adapter| adapter.supports_session_resume())
        {
            let stored: Option<(String, String)> = tx
                .query_row(
                    "SELECT session_id, working_dir
                     FROM group_cli_sessions
                     WHERE group_id=? AND agent_id=? AND cli=?",
                    (&job.group_id, &job.agent_id, &job.agent.cli),
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((session_id, working_dir)) = stored
                && retry::session_matches(
                    &job.agent.cli,
                    Some(&session_id),
                    Some(&working_dir),
                    &job.path,
                )
                && !active
                    .values()
                    .chain(pending_release.iter())
                    .any(|running| running.session_id.as_deref() == Some(session_id.as_str()))
            {
                job.session_id = Some(session_id);
                job.group_session_resume = true;
            }
        }

        let (extra_context, attachment_paths) = load_quote_and_attachments(
            tx,
            data_dir,
            &job.request_id,
            request_quote_id.as_deref(),
        )?;
        job.attachments = attachment_paths;

        let (members, targets) = load_members_and_targets(tx, &job.group_id, &job.agent_id)?;
        job.members = members;

        tx.execute("UPDATE reply_jobs SET status='running',retry_at=NULL,error=NULL,pause_reason=NULL WHERE id=?", [id])?;
        if let Some(collaboration_id) = job.collaboration_id {
            append_collaboration_prompt(tx, &mut job, collaboration_id, turn)?;
            if new_input && job.session_id.is_some() {
                job.resume_input = Some(format!("{request}{extra_context}"));
            } else if job.group_session_resume && !extra_context.is_empty() {
                if let Some(resume_input) = &mut job.resume_input {
                    resume_input.push_str(&extra_context);
                }
            }
            if !extra_context.is_empty() {
                job.prompt.push_str(&extra_context);
            }
            if let Some(task_id) = job.collaboration_task_id {
                collaboration::mark_task_running(tx, task_id)?;
            }
            return Ok(Some(job));
        }

        append_standard_prompt(
            tx,
            &mut job,
            StandardPromptInput {
                turn,
                request,
                extra_context,
                task,
                source_message_id,
                dispatcher_name,
                targets,
            },
        )?;
        return Ok(Some(job));
    }
    Ok(None)
}
