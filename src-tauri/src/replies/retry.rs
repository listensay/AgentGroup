use std::{path::Path, time::Duration};

use rusqlite::{Transaction, params};

use super::{Job, queue::stop_job_chain};
use crate::{
    cli::{Failure, NativeFailure, adapter},
    collaboration,
    database::DbResult,
};

const DELAYS: [i64; 3] = [5, 15, 45];
const RATE_DELAYS: [i64; 3] = [30, 60, 120];

pub(crate) fn session_matches(
    cli: &str,
    session: Option<&str>,
    directory: Option<&str>,
    project: &Path,
) -> bool {
    let Some(id) = session else {
        return false;
    };
    adapter(cli).is_ok_and(|adapter| adapter.session_id(id).is_some())
        && directory.is_none_or(|dir| {
            Path::new(dir) == project
                || matches!((Path::new(dir).canonicalize(), project.canonicalize()), (Ok(left), Ok(right)) if left == right)
        })
}

pub(super) fn handle_execution_error(
    tx: &Transaction<'_>,
    job: &Job,
    error: &(dyn std::error::Error + Send + Sync + 'static),
) -> DbResult<()> {
    if let Some(native) = error.downcast_ref::<NativeFailure>() {
        retry_or_stop(tx, job, &native.0)
    } else {
        stop_job_chain(tx, job, &error.to_string())
    }
}

pub(super) fn retry_or_stop(tx: &Transaction<'_>, job: &Job, error: &str) -> DbResult<()> {
    let delays = match Failure::classify(error) {
        Failure::Transient => DELAYS,
        Failure::RateLimited => RATE_DELAYS,
        _ => return stop_job_chain(tx, job, error),
    };
    let (count, session, directory, cli, path): (
        u32,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
    ) = tx.query_row(
        "SELECT j.retry_count,j.session_id,j.session_dir,a.cli,coalesce(g.worktree_path,p.path)
             FROM reply_jobs j JOIN agents a ON a.id=j.agent_id
             JOIN chat_groups g ON g.id=j.group_id LEFT JOIN projects p ON p.id=g.project_id
             WHERE j.id=? AND j.status='running'",
        [job.id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    let Some(delay) = delays.get(count as usize) else {
        return stop_job_chain(tx, job, error);
    };
    let effective_path = path
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| job.path.clone());
    if cli != job.agent.cli
        || directory.is_none()
        || !session_matches(
            &cli,
            session.as_deref(),
            directory.as_deref(),
            &effective_path,
        )
    {
        return stop_job_chain(tx, job, error);
    }
    tx.execute(
        "UPDATE reply_jobs SET status='queued', error=?, retry_count=retry_count+1,
         retry_at=CAST(unixepoch('subsec')*1000 AS INTEGER)+? WHERE id=?",
        params![error, delay * 1000, job.id],
    )?;
    if let Some(task) = job.collaboration_task_id {
        tx.execute(
            "UPDATE collaboration_tasks SET status='queued',last_error=? WHERE id=?",
            (error, task),
        )?;
    }
    block_dependents(tx, job.id)?;
    Ok(())
}

pub(super) fn next_delay(tx: &Transaction<'_>) -> DbResult<Option<Duration>> {
    let millis: Option<i64> = tx.query_row(
        "SELECT min(retry_at)-CAST(unixepoch('subsec')*1000 AS INTEGER)
         FROM reply_jobs WHERE retry_at>CAST(unixepoch('subsec')*1000 AS INTEGER) AND status='queued'",
        [],
        |row| row.get(0),
    )?;
    Ok(millis.map(|value| Duration::from_millis(value.clamp(100, 30_000) as u64)))
}

pub(super) fn block_dependents(tx: &Transaction<'_>, id: i64) -> DbResult<()> {
    tx.execute(
        "UPDATE reply_jobs SET status='failed', pause_reason='blocked', retry_at=NULL,
         error='前序任务执行失败，后续任务已停止'
         WHERE status='queued' AND id<>?1 AND message_id IN (
             SELECT m.id FROM messages m JOIN messages anchor
             ON coalesce(m.reply_to,m.id)=coalesce(anchor.reply_to,anchor.id)
             JOIN reply_jobs j ON j.message_id=anchor.id WHERE j.id=?1
         )",
        [id],
    )?;
    Ok(())
}

pub(super) fn release_dependents(tx: &Transaction<'_>, id: i64) -> DbResult<()> {
    tx.execute(
        "UPDATE reply_jobs SET status='queued', pause_reason=NULL, error=NULL
         WHERE pause_reason='blocked' AND message_id IN (
             SELECT m.id FROM messages m JOIN messages anchor
             ON coalesce(m.reply_to,m.id)=coalesce(anchor.reply_to,anchor.id)
             JOIN reply_jobs j ON j.message_id=anchor.id WHERE j.id=?1
         )",
        [id],
    )?;
    Ok(())
}

pub(crate) fn stop_orphaned_dependents(tx: &Transaction<'_>) -> DbResult<()> {
    tx.execute(
        "UPDATE reply_jobs SET pause_reason=NULL, error='前序任务已移除'
         WHERE pause_reason='blocked' AND NOT EXISTS (
             SELECT 1 FROM messages m JOIN messages anchor
             ON coalesce(m.reply_to,m.id)=coalesce(anchor.reply_to,anchor.id)
             JOIN reply_jobs j ON j.message_id=anchor.id
             WHERE m.id=reply_jobs.message_id AND j.pause_reason IS NOT 'blocked'
         )",
        [],
    )?;
    Ok(())
}

pub(crate) fn requeue(tx: &Transaction<'_>, id: i64, restart: bool) -> DbResult<()> {
    let changed = tx.execute(
        "UPDATE reply_jobs SET status='queued',error=NULL,pause_reason=NULL,retry_at=NULL,
         retry_count=CASE WHEN retry_at IS NOT NULL AND NOT ?2 THEN retry_count ELSE 0 END,
         session_id=CASE WHEN ?2 THEN NULL ELSE session_id END,
         session_dir=CASE WHEN ?2 THEN NULL ELSE session_dir END,
         session_message_id=CASE WHEN ?2 THEN NULL ELSE session_message_id END
         WHERE id=?1 AND ((status='failed' AND pause_reason IS NOT 'blocked')
                        OR (status='queued' AND retry_at IS NOT NULL))",
        (id, restart),
    )?;
    if changed == 0 {
        return Err("任务状态已更新".into());
    }
    if restart {
        tx.execute(
            "DELETE FROM group_cli_sessions
             WHERE (group_id, agent_id, cli) IN (
                 SELECT j.group_id, j.agent_id, a.cli
                 FROM reply_jobs j
                 JOIN agents a ON a.id = j.agent_id
                 WHERE j.id = ?
             )",
            [id],
        )?;
    }
    collaboration::on_retry_job(tx, id)?;
    Ok(())
}

pub(crate) fn cancel_retry(tx: &Transaction<'_>, id: i64) -> DbResult<()> {
    let changed = tx.execute(
        "UPDATE reply_jobs SET status='failed', pause_reason='interrupted', retry_at=NULL,
         error='已停止自动重试' WHERE id=? AND status='queued' AND retry_at IS NOT NULL",
        [id],
    )?;
    if changed == 0 {
        return Err("任务状态已更新".into());
    }
    if let Some((collaboration_id, task_id)) = collaboration::job_collaboration_links(tx, id)? {
        collaboration::fail_job(tx, collaboration_id, task_id, "已停止自动重试")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::{
        database::{self, Change, Database},
        replies::{parser::Reply, queue::claim, submit::save_reply},
    };

    fn setup(root: &Path) -> DbResult<(Database, Job)> {
        let db = Database::open(root)?;
        let job = db.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','项目',?)", [root.to_string_lossy()])?;
            tx.execute_batch(
                "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','群组');
                 INSERT INTO group_members(group_id,agent_id,position) VALUES
                 ('group','programmer',0),('group','tester',1);
                 UPDATE agents SET cli='claude' WHERE id='programmer';",
            )?;
            database::send_message(tx, "group", "@程序 修改标题")?;
            let job = claim(tx, &HashMap::new())?.unwrap();
            tx.execute(
                "UPDATE reply_jobs SET session_id='claude:thread-1',session_dir=?,session_message_id=? WHERE id=?",
                params![job.path.to_string_lossy(), job.request_id, job.id],
            )?;
            Ok(job)
        })?;
        Ok((db, job))
    }

    #[test]
    fn delayed_retry_survives_restart_unblocks_only_its_request_and_stops_at_the_limit()
    -> DbResult<()> {
        let root = tempfile::tempdir()?;
        let (db, job) = setup(root.path())?;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','tester',?)",
                [&job.request_id],
            )?;
            retry_or_stop(tx, &job, "HTTP 502 Bad Gateway")?;
            assert!(claim(tx, &HashMap::new())?.is_none());
            assert!(next_delay(tx)?.is_some());
            database::send_message(tx, "group", "@测试 独立消息")?;
            let independent = claim(tx, &HashMap::new())?.unwrap();
            assert_ne!(independent.request_id, job.request_id);
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [independent.id])?;
            Ok(())
        })?;
        drop(db);
        let db = Database::open(root.path())?;
        db.transaction(|tx| {
            for (index, delay) in DELAYS.into_iter().enumerate() {
                let (count, left): (i64, i64) = tx.query_row(
                    "SELECT retry_count,retry_at-CAST(unixepoch('subsec')*1000 AS INTEGER)
                     FROM reply_jobs WHERE id=? AND status='queued'",
                    [job.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(count, index as i64 + 1);
                assert!(left > 0 && left <= delay * 1000);
                assert!(claim(tx, &HashMap::new())?.is_none());
                tx.execute("UPDATE reply_jobs SET retry_at=0 WHERE id=?", [job.id])?;
                let retry = claim(tx, &HashMap::new())?.unwrap();
                assert_eq!(retry.id, job.id);
                assert_eq!(retry.session_id.as_deref(), Some("claude:thread-1"));
                assert!(retry.resume_required);
                retry_or_stop(tx, &retry, "HTTP 502 Bad Gateway")?;
            }
            assert!(next_delay(tx)?.is_none());
            assert!(claim(tx, &HashMap::new())?.is_none());
            let blocked: i64 = tx.query_row(
                "SELECT id FROM reply_jobs WHERE pause_reason='blocked'",
                [],
                |row| row.get(0),
            )?;
            assert!(requeue(tx, blocked, false).is_err());
            database::apply_change(tx, Change::RetryJob { id: job.id })?;
            assert!(requeue(tx, job.id, false).is_err());
            let resumed = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(resumed.id, job.id);
            assert!(resumed.resume_required);
            assert!(claim(tx, &HashMap::new())?.is_none());
            let reply = Reply::parse("已完成".into(), &resumed.agent_id, &resumed.members)?;
            save_reply(&reply, tx, &resumed, None, None)?;
            assert_eq!(claim(tx, &HashMap::new())?.unwrap().id, blocked);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn dismissing_a_failed_parent_keeps_dependents_stopped_and_actionable() -> DbResult<()> {
        let root = tempfile::tempdir()?;
        let (db, job) = setup(root.path())?;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','tester',?)",
                [&job.request_id],
            )?;
            let child = tx.last_insert_rowid();
            stop_job_chain(tx, &job, "执行已中断")?;
            assert!(requeue(tx, child, false).is_err());
            database::apply_change(tx, Change::DismissJob { id: job.id })?;
            assert!(claim(tx, &HashMap::new())?.is_none());
            requeue(tx, child, false)?;
            assert_eq!(claim(tx, &HashMap::new())?.unwrap().id, child);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn immediate_retry_retains_the_retry_budget_and_rechecks_the_cli() -> DbResult<()> {
        let root = tempfile::tempdir()?;
        let (db, job) = setup(root.path())?;
        db.transaction(|tx| {
            retry_or_stop(tx, &job, "HTTP 503")?;
            for count in 1..=DELAYS.len() {
                requeue(tx, job.id, false)?;
                assert!(requeue(tx, job.id, false).is_err());
                assert!(cancel_retry(tx, job.id).is_err());
                assert!(next_delay(tx)?.is_none());
                let retry = claim(tx, &HashMap::new())?.unwrap();
                assert!(retry.resume_required);
                assert_eq!(
                    tx.query_row(
                        "SELECT retry_count FROM reply_jobs WHERE id=?",
                        [job.id],
                        |row| row.get::<_, u32>(0)
                    )?,
                    count as u32
                );
                retry_or_stop(tx, &retry, "HTTP 503")?;
            }
            assert!(next_delay(tx)?.is_none());
            requeue(tx, job.id, false)?;
            let manual = claim(tx, &HashMap::new())?.unwrap();
            retry_or_stop(tx, &manual, "HTTP 503")?;
            tx.execute("UPDATE agents SET cli='agy' WHERE id='programmer'", [])?;
            tx.execute("UPDATE reply_jobs SET retry_at=0 WHERE id=?", [job.id])?;
            assert!(next_delay(tx)?.is_none());
            let retry = claim(tx, &HashMap::new())?.unwrap();
            assert!(retry.resume_required);
            assert!(retry.session_id.is_none());
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn cancel_and_restart_have_distinct_session_semantics() -> DbResult<()> {
        let root = tempfile::tempdir()?;
        let (db, job) = setup(root.path())?;
        db.transaction(|tx| {
            retry_or_stop(tx, &job, "HTTP 429 Too Many Requests")?;
            assert!(next_delay(tx)?.unwrap() > Duration::from_secs(20));
            database::apply_change(tx, Change::CancelRetry { id: job.id })?;
            assert!(next_delay(tx)?.is_none());
            assert!(claim(tx, &HashMap::new())?.is_none());
            assert!(cancel_retry(tx, job.id).is_err());
            database::apply_change(tx, Change::RetryJob { id: job.id })?;
            let retry = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(retry.session_id.as_deref(), Some("claude:thread-1"));
            retry_or_stop(tx, &retry, "执行已中断")?;
            assert!(next_delay(tx)?.is_none());
            database::apply_change(tx, Change::RestartJob { id: job.id })?;
            let fresh = claim(tx, &HashMap::new())?.unwrap();
            assert_eq!(fresh.id, job.id);
            assert!(fresh.session_id.is_none());
            assert!(fresh.prompt.contains("修改标题"));
            retry_or_stop(tx, &fresh, "HTTP 502")?;
            assert!(next_delay(tx)?.is_none());
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn retries_require_matching_sessions_and_a_temporary_failure() -> DbResult<()> {
        let root = tempfile::tempdir()?;
        let (db, job) = setup(root.path())?;
        db.transaction(|tx| {
            for error in [
                "执行已中断",
                "HTTP 401",
                "429 insufficient_quota",
                "权限不足",
                "未知错误",
            ] {
                retry_or_stop(tx, &job, error)?;
                assert!(next_delay(tx)?.is_none(), "{error}");
                requeue(tx, job.id, false)?;
                claim(tx, &HashMap::new())?.unwrap();
            }
            tx.execute("UPDATE agents SET cli='agy' WHERE id='programmer'", [])?;
            retry_or_stop(tx, &job, "HTTP 503")?;
            assert!(next_delay(tx)?.is_none());
            Ok(())
        })?;
        Ok(())
    }
}
