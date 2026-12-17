use std::collections::{HashMap, HashSet};

use rusqlite::{Transaction, params};

use super::store::{load_collaboration, load_tasks, touch_collaboration};
use crate::database::{DbResult, classify_agent_access_mode, group_members};

pub(crate) fn schedule_next_task(
    tx: &Transaction<'_>,
    collaboration_id: i64,
) -> DbResult<Option<i64>> {
    let collab = load_collaboration(tx, collaboration_id)?;
    if matches!(collab.status.as_str(), "cancelled" | "completed") {
        return Ok(None);
    }

    let tasks = load_tasks(tx, collaboration_id)?;
    if tasks.is_empty() {
        touch_collaboration(tx, collaboration_id, "completed")?;
        return Ok(None);
    }

    if tasks
        .iter()
        .any(|task| matches!(task.status.as_str(), "queued" | "running"))
    {
        return Ok(None);
    }
    if tasks.iter().any(|task| task.status == "failed") {
        touch_collaboration(tx, collaboration_id, "failed")?;
        return Ok(None);
    }

    let status_by_key: HashMap<&str, &str> = tasks
        .iter()
        .map(|task| (task.task_key.as_str(), task.status.as_str()))
        .collect();
    let current_members: HashSet<String> = group_members(tx, &collab.group_id)?
        .into_iter()
        .filter(|(id, _)| id != "assistant")
        .map(|(id, _)| id)
        .collect();

    for task in &tasks {
        if task.status != "waiting" {
            continue;
        }
        let deps_ready = task.depends_on.iter().all(|dep| {
            status_by_key
                .get(dep.as_str())
                .is_none_or(|status| matches!(*status, "completed" | "skipped"))
        });
        if !deps_ready {
            continue;
        }
        let Some(agent_id) = task
            .agent_id
            .as_deref()
            .filter(|id| current_members.contains(*id))
        else {
            tx.execute(
                "UPDATE collaboration_tasks SET status='failed', error='Bot 已不在群组中', last_error='Bot 已不在群组中' WHERE id=?",
                [task.id],
            )?;
            touch_collaboration(tx, collaboration_id, "failed")?;
            return Ok(None);
        };

        let access_mode = classify_agent_access_mode(tx, agent_id, &task.description, None)?;
        tx.execute(
            "UPDATE collaboration_tasks SET status='queued', error=NULL WHERE id=?",
            [task.id],
        )?;
        tx.execute(
            "INSERT INTO reply_jobs(group_id,agent_id,message_id,task,collaboration_id,collaboration_task_id,access_mode)
             VALUES (?,?,?,?,?,?,?)",
            params![
                collab.group_id,
                agent_id,
                collab.anchor_message_id,
                task.description,
                collaboration_id,
                task.id,
                access_mode.as_str(),
            ],
        )?;
        touch_collaboration(tx, collaboration_id, "active")?;
        return Ok(Some(task.id));
    }

    let has_waiting = tasks.iter().any(|task| task.status == "waiting");
    if has_waiting {
        tx.execute(
            "UPDATE collaboration_tasks SET status='cancelled' WHERE collaboration_id=? AND status='waiting'",
            [collaboration_id],
        )?;
        touch_collaboration(tx, collaboration_id, "cancelled")?;
    } else {
        touch_collaboration(tx, collaboration_id, "completed")?;
    }
    Ok(None)
}
