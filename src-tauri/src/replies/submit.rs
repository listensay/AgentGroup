use std::{fmt::Write, sync::Arc, time::Duration};

use rusqlite::{Transaction, params};
use tauri::{AppHandle, Emitter, Manager};

use super::{
    Job,
    executor::execute,
    parser::Reply,
    progress::emit_progress,
    queue::{running, stop_job_chain},
};
use crate::{
    collaboration,
    database::{Database, DbResult, group_members},
    git_changes::GitChangeTracker,
    terminal::Terminals,
    terminal_storage::{self, EncodedTerminalSnapshot},
};

pub(super) fn save_reply(
    reply: &Reply,
    tx: &Transaction<'_>,
    job: &Job,
    model: Option<&str>,
    terminal: Option<&EncodedTerminalSnapshot>,
) -> DbResult<usize> {
    let members = group_members(tx, &job.group_id)?;
    let mut text = reply.text.clone();
    let mut tasks = Vec::new();
    for assignment in &reply.assignments {
        if !assignment.inline && !text.is_empty() {
            text.push('\n');
        }
        if let Some((id, name)) = members.iter().find(|(id, _)| id == &assignment.recipient) {
            if !assignment.inline {
                write!(text, "@{name} {}", assignment.task.trim())?;
            }
            let (pending, completed): (bool, bool) = tx.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM reply_jobs j JOIN messages m ON m.id=j.message_id
                     WHERE j.group_id=?1 AND j.agent_id=?2 AND coalesce(m.reply_to,m.id)=?3
                 ), EXISTS(
                     SELECT 1 FROM messages WHERE group_id=?1 AND reply_to=?3 AND author_id=?2
                 )",
                params![job.group_id, id, job.request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let follow_up = assignment.follow_up || job.dispatcher_id.as_ref() == Some(id);
            if pending || (completed && !follow_up) {
                continue;
            }
            tasks.push((id, assignment.task.trim()));
        } else {
            if assignment.inline {
                text.push('\n');
            }
            write!(
                text,
                "任务未派发（Bot 不在群内）：{}",
                assignment.task.trim()
            )?;
        }
    }
    let message_id: String = tx.query_row(
        "INSERT INTO messages(group_id,reply_to,author_id,author_name,author_role,author_cli,author_model,text,author_avatar)
         VALUES (?,?,?,?,?,?,?,?,?) RETURNING id",
        params![
            job.group_id,
            job.request_id,
            job.agent_id,
            job.agent.name,
            job.agent.role,
            job.agent.cli,
            model,
            text,
            job.agent.avatar
        ],
        |row| row.get(0),
    )?;
    let evicted = if let Some(encoded) = terminal {
        terminal_storage::save_encoded_snapshot(tx, job.id, &message_id, encoded)?
    } else {
        0
    };
    for (id, task) in tasks {
        tx.execute(
            "INSERT INTO reply_jobs(group_id,agent_id,message_id,task) VALUES (?,?,?,?)",
            params![job.group_id, id, message_id, task],
        )?;
    }
    tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.id])?;
    Ok(evicted)
}

async fn encode_finished_snapshot(app: &AppHandle, job_id: i64) -> Option<EncodedTerminalSnapshot> {
    let snapshot = app.state::<Terminals>().finished_snapshot(job_id).await?;
    match tauri::async_runtime::spawn_blocking(move || terminal_storage::encode_snapshot(&snapshot))
        .await
    {
        Ok(Ok(encoded)) => Some(encoded),
        Ok(Err(error)) => {
            eprintln!("压缩终端快照失败：{error}");
            None
        }
        Err(error) => {
            eprintln!("终端快照压缩任务失败：{error}");
            None
        }
    }
}

pub(super) async fn handle_job(app: AppHandle, job: Arc<Job>) {
    let db = app.state::<Database>();
    emit_progress(&app, &job, "已开始执行");
    {
        let tracker_app = app.clone();
        let group_id = job.group_id.clone();
        let request_id = job.request_id.clone();
        let path = job.path.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            tracker_app
                .state::<GitChangeTracker>()
                .begin_round(&group_id, &request_id, &path);
        })
        .await;
    }
    let record_git_progress = |app: AppHandle, job: Arc<Job>| async move {
        let _ = tauri::async_runtime::spawn_blocking(move || {
            app.state::<GitChangeTracker>().record_round_progress(
                &job.group_id,
                &job.request_id,
                &job.path,
            );
        })
        .await;
    };
    if let Some(collaboration_id) = job.collaboration_id {
        let result = execute(&app, &job).await.map_err(|error| error.to_string());
        record_git_progress(app.clone(), job.clone()).await;
        let encoded_terminal = if result.is_ok() {
            encode_finished_snapshot(&app, job.id).await
        } else {
            None
        };
        let evicted = loop {
            let saved = db.transaction(|tx| {
                if !running(tx, job.id)? {
                    return Ok(0usize);
                }
                let mut evicted = 0usize;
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
                        match collaboration::handle_output(
                            tx,
                            &ctx,
                            output.text.clone(),
                            output.model.as_deref(),
                            encoded_terminal.as_ref(),
                        )? {
                            Ok(count) => evicted = count,
                            Err(error) => stop_job_chain(tx, &job, &error)?,
                        }
                    }
                    Err(error) => {
                        stop_job_chain(tx, &job, error)?;
                    }
                }
                Ok(evicted)
            });
            match saved {
                Ok(evicted) => break evicted,
                Err(error) => {
                    eprintln!("保存协作执行结果失败：{error}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        };
        if evicted > 0 {
            db.reclaim_space();
        }
        let _ = app.emit("workspace-changed", ());
        return;
    }

    let result = execute(&app, &job)
        .await
        .map_err(|error| error.to_string())
        .and_then(|output| {
            Reply::parse(output.text, &job.agent_id, &job.members)
                .map(|reply| (reply, output.model))
        });
    record_git_progress(app.clone(), job.clone()).await;
    let encoded_terminal = if result.is_ok() {
        encode_finished_snapshot(&app, job.id).await
    } else {
        None
    };
    let evicted = loop {
        let saved = db.transaction(|tx| {
            if !running(tx, job.id)? {
                return Ok(0usize);
            }
            let evicted = match &result {
                Ok((reply, model)) => save_reply(
                    reply,
                    tx,
                    &job,
                    model.as_deref(),
                    encoded_terminal.as_ref(),
                )?,
                Err(error) => {
                    stop_job_chain(tx, &job, error)?;
                    0
                }
            };
            Ok(evicted)
        });
        match saved {
            Ok(evicted) => break evicted,
            Err(error) => {
                eprintln!("保存 CLI 执行结果失败：{error}");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    };
    if evicted > 0 {
        db.reclaim_space();
    }
    let _ = app.emit("workspace-changed", ());
}
