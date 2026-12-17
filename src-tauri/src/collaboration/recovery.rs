use std::collections::HashSet;

use rusqlite::{OptionalExtension, Transaction, params};

use super::{
    CollaborationContext, CollaborationTask, JobContext, RESULT_SUMMARY_MAX_CHARS,
    decision::{allocate_key, validate_acyclic},
    protocol::has_continuation_intent,
    scheduler::schedule_next_task,
    short_title,
    store::{load_collaboration, load_tasks, save_chat_message, touch_collaboration},
    truncate_chars,
};
use crate::{
    database::{DbResult, classify_agent_access_mode},
    terminal_storage::EncodedTerminalSnapshot,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_rework(
    tx: &Transaction<'_>,
    job: &JobContext<'_>,
    ctx: &CollaborationContext,
    current: &CollaborationTask,
    body: String,
    model: Option<&str>,
    terminal: Option<&EncodedTerminalSnapshot>,
    target_agent_id: &str,
    target_agent_name: &str,
    rework_task: &str,
    resume_self: bool,
) -> DbResult<Result<usize, String>> {
    let (msg_id, evicted) = if !body.trim().is_empty() {
        let (saved_id, count) = save_chat_message(
            tx,
            job,
            &ctx.collaboration.anchor_message_id,
            &body,
            model,
            terminal,
        )?;
        (Some(saved_id), count)
    } else {
        (None, 0)
    };

    let mut used_keys: HashSet<String> = ctx
        .tasks
        .iter()
        .map(|task| task.task_key.to_lowercase())
        .collect();
    let next_round = ctx.collaboration.rework_count + 1;
    let rework_key = allocate_key(Some(&format!("R{next_round}")), &mut used_keys, "R");

    if resume_self {
        let mut next_deps = current.depends_on.clone();
        next_deps.push(rework_key.clone());
        let mut graph: Vec<(String, Vec<String>)> = ctx
            .tasks
            .iter()
            .map(|task| {
                if task.id == current.id {
                    (task.task_key.clone(), next_deps.clone())
                } else {
                    (task.task_key.clone(), task.depends_on.clone())
                }
            })
            .collect();
        graph.push((rework_key.clone(), Vec::new()));
        if let Err(err) = validate_acyclic(&graph) {
            return Ok(Err(err));
        }

        tx.execute(
            "UPDATE collaborations SET rework_count=? WHERE id=?",
            params![next_round, job.collaboration_id],
        )?;
        tx.execute(
            "INSERT INTO collaboration_tasks(collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,created_by,position)
             VALUES (?,?,?,?,?,?,'[]','waiting',?,?)",
            params![
                job.collaboration_id,
                rework_key,
                target_agent_id,
                target_agent_name,
                short_title(rework_task),
                rework_task,
                job.agent_id,
                current.position,
            ],
        )?;
        tx.execute(
            "UPDATE collaboration_tasks
             SET status='waiting', depends_on=?, result_message_id=coalesce(?,result_message_id), result_summary=coalesce(?,result_summary), error=NULL, last_error=NULL
             WHERE id=?",
            params![
                serde_json::to_string(&next_deps)?,
                msg_id.as_deref(),
                (!body.trim().is_empty()).then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS)),
                current.id,
            ],
        )?;
    } else {
        tx.execute(
            "UPDATE collaborations SET rework_count=? WHERE id=?",
            params![next_round, job.collaboration_id],
        )?;
        tx.execute(
            "INSERT INTO collaboration_tasks(collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,created_by,position)
             VALUES (?,?,?,?,?,?,?,'waiting',?,?)",
            params![
                job.collaboration_id,
                rework_key,
                target_agent_id,
                target_agent_name,
                short_title(rework_task),
                rework_task,
                serde_json::to_string(&[&current.task_key])?,
                job.agent_id,
                current.position,
            ],
        )?;
        for task in &ctx.tasks {
            if task.status == "waiting" && task.depends_on.contains(&current.task_key) {
                let mut deps = task.depends_on.clone();
                if !deps.contains(&rework_key) {
                    deps.push(rework_key.clone());
                }
                tx.execute(
                    "UPDATE collaboration_tasks SET depends_on=? WHERE id=?",
                    params![serde_json::to_string(&deps)?, task.id],
                )?;
            }
        }
        tx.execute(
            "UPDATE collaboration_tasks
             SET status='completed', result_message_id=coalesce(?,result_message_id), result_summary=coalesce(?,result_summary), error=NULL, last_error=NULL
             WHERE id=?",
            params![
                msg_id.as_deref(),
                (!body.trim().is_empty()).then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS)),
                current.id,
            ],
        )?;
    }

    tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
    schedule_next_task(tx, job.collaboration_id)?;
    Ok(Ok(evicted))
}

pub(crate) fn recover_interrupted(tx: &Transaction<'_>) -> DbResult<()> {
    let has_table: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='collaboration_tasks')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(());
    }
    tx.execute(
        "UPDATE collaboration_tasks SET status='failed', error='上次执行已中断', last_error='上次执行已中断'
         WHERE status='running'",
        [],
    )?;
    tx.execute(
        "UPDATE collaborations SET status='failed', updated_at=CAST(unixepoch('subsec') * 1000 AS INTEGER)
         WHERE status IN ('planning', 'active') AND (
             EXISTS (SELECT 1 FROM collaboration_tasks t WHERE t.collaboration_id=collaborations.id AND t.status='failed')
             OR EXISTS (SELECT 1 FROM reply_jobs j WHERE j.collaboration_id=collaborations.id AND j.status='failed')
         )",
        [],
    )?;
    Ok(())
}

pub(crate) fn on_retry_job(tx: &Transaction<'_>, job_id: i64) -> DbResult<()> {
    let links: Option<(Option<i64>, Option<i64>)> = tx
        .query_row(
            "SELECT collaboration_id, collaboration_task_id FROM reply_jobs WHERE id=?",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((Some(collab_id), task_id)) = links else {
        return Ok(());
    };
    if let Some(task_id) = task_id {
        tx.execute(
            "UPDATE collaboration_tasks SET status='queued', error=NULL WHERE id=? AND status='failed'",
            [task_id],
        )?;
        touch_collaboration(tx, collab_id, "active")?;
    } else {
        touch_collaboration(tx, collab_id, "planning")?;
    }
    Ok(())
}

pub(crate) fn job_collaboration_links(
    tx: &Transaction<'_>,
    job_id: i64,
) -> DbResult<Option<(i64, Option<i64>)>> {
    let links: Option<(Option<i64>, Option<i64>)> = tx
        .query_row(
            "SELECT collaboration_id, collaboration_task_id FROM reply_jobs WHERE id=? AND status='failed'",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(match links {
        Some((Some(collab_id), task_id)) => Some((collab_id, task_id)),
        _ => None,
    })
}

pub(crate) fn after_dismiss_job(
    tx: &Transaction<'_>,
    collab_id: i64,
    task_id: Option<i64>,
) -> DbResult<()> {
    let Some(task_id) = task_id else {
        touch_collaboration(tx, collab_id, "cancelled")?;
        return Ok(());
    };

    tx.execute(
        "UPDATE collaboration_tasks SET status='cancelled' WHERE id=?",
        [task_id],
    )?;

    let tasks = load_tasks(tx, collab_id)?;
    let mut cancelled_keys: HashSet<String> = tasks
        .iter()
        .filter(|task| task.status == "cancelled")
        .map(|task| task.task_key.clone())
        .collect();
    loop {
        let mut changed = false;
        for task in &tasks {
            if task.status == "waiting"
                && !cancelled_keys.contains(&task.task_key)
                && task
                    .depends_on
                    .iter()
                    .any(|dep| cancelled_keys.contains(dep))
            {
                tx.execute(
                    "UPDATE collaboration_tasks SET status='cancelled' WHERE id=?",
                    [task.id],
                )?;
                cancelled_keys.insert(task.task_key.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    schedule_next_task(tx, collab_id)?;
    Ok(())
}

pub(crate) fn try_resume_on_user_message(
    tx: &Transaction<'_>,
    group_id: &str,
    new_message_id: &str,
    text: &str,
    mentioned_ids: &[String],
) -> DbResult<bool> {
    if mentioned_ids.len() >= 2 {
        return Ok(false);
    }

    let previous_user_message: Option<String> = tx
        .query_row(
            "SELECT id FROM messages
             WHERE group_id=? AND author_id IS NULL AND id<>?
             ORDER BY rowid DESC LIMIT 1",
            params![group_id, new_message_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(prev_msg_id) = previous_user_message else {
        return Ok(false);
    };

    let failed_collab_id: Option<i64> = tx
        .query_row(
            "SELECT id FROM collaborations
             WHERE group_id=? AND status='failed' AND anchor_message_id=?
             ORDER BY id DESC LIMIT 1",
            params![group_id, prev_msg_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(collab_id) = failed_collab_id else {
        return Ok(false);
    };

    let collab = load_collaboration(tx, collab_id)?;
    let tasks = load_tasks(tx, collab_id)?;
    let continuation = has_continuation_intent(text);

    let should_resume = if mentioned_ids.is_empty() {
        continuation
    } else {
        let target = &mentioned_ids[0];
        let addresses_failed_owner = tasks
            .iter()
            .any(|task| task.status == "failed" && task.agent_id.as_deref() == Some(target.as_str()))
            || (tasks.is_empty() && collab.coordinator_id.as_deref() == Some(target.as_str()));
        addresses_failed_owner
            || (continuation && collab.participants.iter().any(|participant| participant == target))
    };

    if !should_resume || (tasks.is_empty() && collab.coordinator_id.is_none()) {
        return Ok(false);
    }

    tx.execute(
        "UPDATE collaborations
         SET anchor_message_id=?, continuation_note=?, updated_at=CAST(unixepoch('subsec') * 1000 AS INTEGER)
         WHERE id=?",
        params![new_message_id, text.trim(), collab_id],
    )?;

    if tasks.is_empty() {
        touch_collaboration(tx, collab_id, "planning")?;
        let coordinator_id = collab.coordinator_id.as_deref().ok_or("缺少协作协调者")?;
        let access_mode = classify_agent_access_mode(tx, coordinator_id, text, None)?;
        tx.execute(
            "INSERT INTO reply_jobs(group_id,agent_id,message_id,collaboration_id,access_mode) VALUES (?,?,?,?,?)",
            params![
                group_id,
                coordinator_id,
                new_message_id,
                collab_id,
                access_mode.as_str()
            ],
        )?;
    } else {
        tx.execute(
            "UPDATE collaboration_tasks SET status='waiting', error=NULL WHERE collaboration_id=? AND status='failed'",
            [collab_id],
        )?;
        touch_collaboration(tx, collab_id, "active")?;
        schedule_next_task(tx, collab_id)?;
    }

    tx.execute(
        "UPDATE reply_jobs AS next
         SET session_id=prev.session_id, session_dir=prev.session_dir,
             session_message_id=coalesce(prev.session_message_id,prev.message_id)
         FROM reply_jobs AS prev
         WHERE next.collaboration_id=? AND next.message_id=? AND next.status='queued'
           AND prev.collaboration_id=next.collaboration_id AND prev.message_id=?
           AND prev.status='failed' AND prev.session_id IS NOT NULL
           AND prev.agent_id=next.agent_id AND prev.collaboration_task_id IS next.collaboration_task_id",
        params![collab_id, new_message_id, collab.anchor_message_id],
    )?;
    tx.execute(
        "DELETE FROM reply_jobs WHERE collaboration_id=? AND status='failed'",
        [collab_id],
    )?;
    Ok(true)
}

pub(crate) fn cancel_collaboration(tx: &Transaction<'_>, collaboration_id: i64) -> DbResult<()> {
    let status: Option<String> = tx
        .query_row(
            "SELECT status FROM collaborations WHERE id=?",
            [collaboration_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(status) = status else {
        return Err("协作记录已不存在".into());
    };
    if matches!(status.as_str(), "completed" | "cancelled") {
        return Ok(());
    }
    tx.execute(
        "DELETE FROM reply_jobs WHERE collaboration_id=?",
        [collaboration_id],
    )?;
    tx.execute(
        "UPDATE collaboration_tasks
         SET status='cancelled', error=NULL
         WHERE collaboration_id=? AND status IN ('waiting','queued','running','failed')",
        [collaboration_id],
    )?;
    touch_collaboration(tx, collaboration_id, "cancelled")?;
    Ok(())
}
