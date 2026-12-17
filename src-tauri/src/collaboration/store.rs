use std::collections::{HashMap, HashSet};

use rusqlite::{OptionalExtension, Transaction, params};

use super::{
    ClaimResult, Collaboration, CollaborationContext, CollaborationTask, JobContext,
    ParticipantInfo, truncate_chars,
};
use crate::{
    cli::AccessMode,
    database::{DbResult, classify_agent_access_mode},
    roles,
    terminal_storage::{self, EncodedTerminalSnapshot},
};

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn create_collaboration(
    tx: &Transaction<'_>,
    group_id: &str,
    request_id: &str,
    participants: &[String],
) -> DbResult<i64> {
    create_collaboration_with_access_mode(tx, group_id, request_id, participants, None)
}

pub(crate) fn create_collaboration_with_access_mode(
    tx: &Transaction<'_>,
    group_id: &str,
    request_id: &str,
    participants: &[String],
    requested_access_mode: Option<AccessMode>,
) -> DbResult<i64> {
    let coordinator_id = participants.first().ok_or("协作至少需要两个参与 Bot")?;
    let participants_json = serde_json::to_string(participants)?;
    let collab_id: i64 = tx.query_row(
        "INSERT INTO collaborations(group_id,request_id,anchor_message_id,coordinator_id,participants,status)
         VALUES (?,?,?,?,?,'planning') RETURNING id",
        params![
            group_id,
            request_id,
            request_id,
            coordinator_id,
            participants_json
        ],
        |row| row.get(0),
    )?;
    let request_text: String = tx
        .query_row("SELECT text FROM messages WHERE id=?", [request_id], |row| {
            row.get(0)
        })
        .optional()?
        .unwrap_or_default();
    let access_mode =
        classify_agent_access_mode(tx, coordinator_id, &request_text, requested_access_mode)?;
    tx.execute(
        "INSERT INTO reply_jobs(group_id,agent_id,message_id,collaboration_id,access_mode) VALUES (?,?,?,?,?)",
        params![
            group_id,
            coordinator_id,
            request_id,
            collab_id,
            access_mode.as_str()
        ],
    )?;
    Ok(collab_id)
}

pub(super) fn load_collaboration(
    tx: &Transaction<'_>,
    collaboration_id: i64,
) -> DbResult<Collaboration> {
    let (
        id,
        group_id,
        request_id,
        anchor_message_id,
        coordinator_id,
        participants_json,
        status,
        rework_count,
        continuation_note,
    ): (
        i64,
        String,
        String,
        String,
        Option<String>,
        String,
        String,
        i64,
        Option<String>,
    ) = tx.query_row(
        "SELECT id,group_id,request_id,anchor_message_id,coordinator_id,participants,status,rework_count,continuation_note
         FROM collaborations WHERE id=?",
        [collaboration_id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
            ))
        },
    )?;
    let participants: Vec<String> = serde_json::from_str(&participants_json).unwrap_or_default();
    Ok(Collaboration {
        id,
        group_id,
        request_id,
        anchor_message_id,
        coordinator_id,
        participants,
        status,
        rework_count,
        continuation_note,
    })
}

pub(crate) fn load_tasks(
    tx: &Transaction<'_>,
    collaboration_id: i64,
) -> DbResult<Vec<CollaborationTask>> {
    let mut stmt = tx.prepare(
        "SELECT id,collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,
                result_message_id,result_summary,error,last_error,attempt,created_by,position
         FROM collaboration_tasks
         WHERE collaboration_id=?
         ORDER BY position, id",
    )?;
    let rows = stmt
        .query_map([collaboration_id], |row| {
            let deps_json: String = row.get(7)?;
            let depends_on: Vec<String> = serde_json::from_str(&deps_json).unwrap_or_default();
            Ok(CollaborationTask {
                id: row.get(0)?,
                collaboration_id: row.get(1)?,
                task_key: row.get(2)?,
                agent_id: row.get(3)?,
                agent_name: row.get(4)?,
                title: row.get(5)?,
                description: row.get(6)?,
                depends_on,
                status: row.get(8)?,
                result_message_id: row.get(9)?,
                result_summary: row.get(10)?,
                error: row.get(11)?,
                last_error: row.get(12)?,
                attempt: row.get(13)?,
                created_by: row.get(14)?,
                position: row.get(15)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn load_participants(
    tx: &Transaction<'_>,
    group_id: &str,
    participant_ids: &[String],
) -> DbResult<Vec<ParticipantInfo>> {
    let mut stmt = tx.prepare(
        "SELECT a.id, a.name, a.role
         FROM group_members m JOIN agents a ON a.id=m.agent_id
         WHERE m.group_id=? AND a.id<>'assistant'
         ORDER BY m.position",
    )?;
    let by_id: HashMap<String, (String, String)> = stmt
        .query_map([group_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
            ))
        })?
        .collect::<Result<HashMap<_, _>, _>>()?;

    let mut result = Vec::new();
    for id in participant_ids {
        let Some((name, role)) = by_id.get(id) else {
            continue;
        };
        let description = match roles::role(id) {
            Some(preset) if role.trim() != preset.specialty && !role.trim().is_empty() => {
                format!("{}（{}）", role.trim(), preset.boundary)
            }
            Some(preset) => preset.boundary.to_owned(),
            None => role.trim().to_owned(),
        };
        result.push(ParticipantInfo {
            id: id.clone(),
            name: name.clone(),
            role: role.clone(),
            description,
        });
    }
    Ok(result)
}

pub(crate) fn load_context(
    tx: &Transaction<'_>,
    collaboration_id: i64,
    collaboration_task_id: Option<i64>,
    agent_id: &str,
) -> DbResult<CollaborationContext> {
    let collaboration = load_collaboration(tx, collaboration_id)?;
    let request_text: String = tx.query_row(
        "SELECT text FROM messages WHERE id=?",
        [&collaboration.request_id],
        |row| row.get(0),
    )?;
    let participants = load_participants(tx, &collaboration.group_id, &collaboration.participants)?;
    let tasks = load_tasks(tx, collaboration_id)?;
    let current_task = collaboration_task_id
        .and_then(|task_id| tasks.iter().find(|task| task.id == task_id).cloned());
    Ok(CollaborationContext {
        collaboration,
        request_text,
        participants,
        tasks,
        current_task,
        agent_id: agent_id.to_owned(),
    })
}

pub(crate) fn claim_task(
    tx: &Transaction<'_>,
    collaboration_id: i64,
    task_key: &str,
    agent_id: &str,
) -> DbResult<ClaimResult> {
    let row: Option<(i64, Option<String>, String, String)> = tx
        .query_row(
            "SELECT id, agent_id, agent_name, status FROM collaboration_tasks
             WHERE collaboration_id=? AND lower(task_key)=lower(?)",
            params![collaboration_id, task_key.trim()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;

    let Some((id, owner_id, owner_name, status)) = row else {
        return Ok(ClaimResult::NotFound);
    };
    if matches!(status.as_str(), "completed" | "skipped") {
        return Ok(ClaimResult::RejectedCompleted);
    }
    if let Some(existing) = owner_id
        && existing != agent_id
        && status != "cancelled"
    {
        return Ok(ClaimResult::RejectedAlreadyOwned {
            owner_id: existing,
            owner_name,
        });
    }
    let name: String = tx.query_row("SELECT name FROM agents WHERE id=?", [agent_id], |row| {
        row.get(0)
    })?;
    tx.execute(
        "UPDATE collaboration_tasks SET agent_id=?, agent_name=? WHERE id=?",
        params![agent_id, name, id],
    )?;
    Ok(ClaimResult::Claimed)
}

pub(super) fn save_chat_message(
    tx: &Transaction<'_>,
    job: &JobContext<'_>,
    reply_to: &str,
    text: &str,
    model: Option<&str>,
    terminal: Option<&EncodedTerminalSnapshot>,
) -> DbResult<(String, usize)> {
    let message_id: String = tx.query_row(
        "INSERT INTO messages(group_id,reply_to,author_id,author_name,author_role,author_cli,author_model,text,author_avatar)
         VALUES (?,?,?,?,?,?,?,?,?) RETURNING id",
        params![
            job.group_id,
            reply_to,
            job.agent_id,
            job.agent.name,
            job.agent.role,
            job.agent.cli,
            model,
            text,
            job.agent.avatar,
        ],
        |row| row.get(0),
    )?;
    let evicted = if let Some(terminal) = terminal {
        terminal_storage::save_encoded_snapshot(tx, job.job_id, &message_id, terminal)?
    } else {
        0
    };
    Ok((message_id, evicted))
}

pub(super) fn touch_collaboration(
    tx: &Transaction<'_>,
    collaboration_id: i64,
    status: &str,
) -> DbResult<()> {
    tx.execute(
        "UPDATE collaborations SET status=?, updated_at=CAST(unixepoch('subsec') * 1000 AS INTEGER) WHERE id=?",
        params![status, collaboration_id],
    )?;
    Ok(())
}

pub(crate) fn fail_job(
    tx: &Transaction<'_>,
    collaboration_id: i64,
    collaboration_task_id: Option<i64>,
    error: &str,
) -> DbResult<()> {
    if let Some(task_id) = collaboration_task_id {
        tx.execute(
            "UPDATE collaboration_tasks SET status='failed', error=?, last_error=? WHERE id=?",
            params![error, error, task_id],
        )?;
    }
    touch_collaboration(tx, collaboration_id, "failed")?;
    Ok(())
}

pub(crate) fn mark_task_running(tx: &Transaction<'_>, task_id: i64) -> DbResult<()> {
    tx.execute(
        "UPDATE collaboration_tasks SET status='running', attempt=attempt+1, error=NULL WHERE id=? AND status='queued'",
        [task_id],
    )?;
    Ok(())
}

pub(crate) fn collect_handoff_lines(
    tx: &Transaction<'_>,
    ctx: &CollaborationContext,
    members: &[(String, String)],
    strip_fn: impl Fn(&str, &[(String, String)]) -> String,
    max_chars: usize,
) -> DbResult<Vec<String>> {
    let mut stmt = tx.prepare(
        "SELECT m.id, coalesce(m.author_name,'Bot'), m.text FROM messages m
         WHERE m.group_id=? AND (
             m.reply_to=?
             OR m.reply_to=?
             OR m.id IN (
                 SELECT result_message_id FROM collaboration_tasks
                 WHERE collaboration_id=? AND result_message_id IS NOT NULL
             )
         )
         ORDER BY m.rowid",
    )?;
    let rows: Vec<(String, String, String)> = stmt
        .query_map(
            params![
                ctx.collaboration.group_id,
                ctx.collaboration.request_id,
                ctx.collaboration.anchor_message_id,
                ctx.collaboration.id,
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?
        .collect::<Result<_, _>>()?;

    let mut seen = HashSet::new();
    let mut lines = Vec::new();
    for (id, author, text) in rows {
        if !seen.insert(id) {
            continue;
        }
        let cleaned = strip_fn(&text, members);
        if cleaned.is_empty() {
            continue;
        }
        lines.push(format!(
            "- {author}：{}",
            truncate_chars(&cleaned, max_chars)
        ));
    }
    Ok(lines)
}
