use rusqlite::{Transaction, params};

use super::{DbResult, mentions::rewrite_draft_mentions};
use crate::{collaboration, replies, roles, terminal_storage};

pub(crate) const CURRENT_SCHEMA_VERSION: u32 = 18;

pub(super) fn migrate(tx: &Transaction<'_>, version: u32) -> DbResult<()> {
    if version > CURRENT_SCHEMA_VERSION {
        return Err("数据库版本高于应用版本".into());
    }
    if version == 0 {
        tx.execute_batch(include_str!("../schema.sql"))?;
    } else if version == 1 {
        tx.execute_batch("ALTER TABLE reply_jobs ADD COLUMN task TEXT; PRAGMA user_version=2;")?;
    }
    if version == 1 || version == 2 {
        tx.execute_batch(
            "CREATE TABLE reply_terminals (
                id INTEGER PRIMARY KEY,
                message_id TEXT NOT NULL UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
                snapshot TEXT NOT NULL
             ); PRAGMA user_version=3;",
        )?;
    }
    if version > 0 && version < 4 {
        tx.execute_batch(
            "ALTER TABLE messages ADD COLUMN author_model TEXT;
             ALTER TABLE reply_jobs ADD COLUMN session_id TEXT;",
        )?;
        rename_default_roles(tx)?;
        tx.execute_batch("PRAGMA user_version = 4;")?;
    }
    if version > 0 && version < 5 {
        tx.execute_batch("ALTER TABLE chat_groups DROP COLUMN paused; PRAGMA user_version = 5;")?;
    }
    if version > 0 && version < 7 {
        tx.execute_batch(
            "ALTER TABLE agents ADD COLUMN avatar INTEGER CHECK (avatar BETWEEN 1 AND 100);
             ALTER TABLE messages ADD COLUMN author_avatar INTEGER CHECK (author_avatar BETWEEN 1 AND 100);",
        )?;
    }
    if version < 2 {
        roles::seed_members(tx)?;
    }
    if version == 0 {
        init_agent_positions(tx)?;
    }
    if version > 0 && version < 6 {
        tx.execute_batch(
            "CREATE TABLE group_naming_jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                group_id TEXT NOT NULL UNIQUE REFERENCES chat_groups(id) ON DELETE CASCADE,
                requirement TEXT NOT NULL CHECK (length(trim(requirement)) > 0),
                status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'running', 'failed')),
                error TEXT
             ); PRAGMA user_version = 6;",
        )?;
        roles::seed_assistant(tx)?;
    }
    if version > 0 && version < 7 {
        tx.execute_batch(
            "UPDATE agents SET avatar=abs(random() % 100)+1 WHERE avatar IS NULL;
             UPDATE messages SET author_avatar=(SELECT avatar FROM agents WHERE id=messages.author_id)
             WHERE author_id IS NOT NULL AND author_avatar IS NULL;
             PRAGMA user_version = 7;",
        )?;
    }
    if version > 0 && version < 8 {
        tx.execute_batch(
            "CREATE TABLE collaborations (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 group_id TEXT NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
                 request_id TEXT NOT NULL UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
                 anchor_message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                 coordinator_id TEXT REFERENCES agents(id) ON DELETE SET NULL,
                 participants TEXT NOT NULL,
                 status TEXT NOT NULL DEFAULT 'planning' CHECK (status IN ('planning', 'active', 'completed', 'failed', 'cancelled')),
                 rework_count INTEGER NOT NULL DEFAULT 0,
                 continuation_note TEXT,
                 updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
             );
             CREATE INDEX collaborations_in_group ON collaborations(group_id, status);
             CREATE TABLE collaboration_tasks (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 collaboration_id INTEGER NOT NULL REFERENCES collaborations(id) ON DELETE CASCADE,
                 task_key TEXT NOT NULL,
                 agent_id TEXT REFERENCES agents(id) ON DELETE SET NULL,
                 agent_name TEXT NOT NULL,
                 title TEXT NOT NULL,
                 description TEXT NOT NULL,
                 depends_on TEXT NOT NULL DEFAULT '[]',
                 status TEXT NOT NULL DEFAULT 'waiting' CHECK (status IN ('waiting', 'queued', 'running', 'completed', 'failed', 'skipped', 'cancelled')),
                 result_message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
                 result_summary TEXT,
                 error TEXT,
                 last_error TEXT,
                 attempt INTEGER NOT NULL DEFAULT 0,
                 created_by TEXT REFERENCES agents(id) ON DELETE SET NULL,
                 position INTEGER NOT NULL DEFAULT 0,
                 UNIQUE (collaboration_id, task_key)
             );
             CREATE INDEX tasks_in_collaboration ON collaboration_tasks(collaboration_id, status, position);
             ALTER TABLE reply_jobs ADD COLUMN collaboration_id INTEGER REFERENCES collaborations(id) ON DELETE CASCADE;
             ALTER TABLE reply_jobs ADD COLUMN collaboration_task_id INTEGER REFERENCES collaboration_tasks(id) ON DELETE CASCADE;
             PRAGMA user_version = 8;",
        )?;
    }
    if version > 0 && version < 9 {
        tx.execute_batch(
            "ALTER TABLE reply_terminals ADD COLUMN byte_size INTEGER NOT NULL DEFAULT 0;
             UPDATE reply_terminals SET byte_size = length(CAST(snapshot AS BLOB));",
        )?;
        terminal_storage::enforce_retention(
            tx,
            terminal_storage::DEFAULT_MAX_SNAPSHOT_BYTES,
            terminal_storage::DEFAULT_MAX_SNAPSHOT_COUNT,
        )?;
        tx.execute_batch("PRAGMA user_version = 9;")?;
    }
    if version > 0 && version < 10 {
        tx.execute_batch(
            "ALTER TABLE messages ADD COLUMN quote_id TEXT REFERENCES messages(id) ON DELETE SET NULL;
             CREATE TABLE message_attachments (
                 id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
                 message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                 name TEXT NOT NULL CHECK (length(trim(name)) > 0),
                 mime_type TEXT NOT NULL CHECK (length(trim(mime_type)) > 0),
                 storage_name TEXT NOT NULL UNIQUE CHECK (length(trim(storage_name)) > 0),
                 byte_size INTEGER NOT NULL DEFAULT 0,
                 position INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX attachments_in_message ON message_attachments(message_id, position);
             PRAGMA user_version = 10;",
        )?;
    }
    if version > 0 && version < 11 {
        tx.execute_batch(
            "UPDATE group_naming_jobs SET status='queued',error=NULL
             WHERE status='failed' AND error='群组命名超时' AND EXISTS (
                 SELECT 1 FROM chat_groups g WHERE g.id=group_naming_jobs.group_id
                 AND g.name=group_naming_jobs.requirement AND g.topic=group_naming_jobs.requirement
             );
             PRAGMA user_version = 11;",
        )?;
    }
    if version > 0 && version < 12 {
        if !has_column(tx, "chat_groups", "worktree_path")? {
            tx.execute_batch("ALTER TABLE chat_groups ADD COLUMN worktree_path TEXT;")?;
        }
        if !has_column(tx, "chat_groups", "worktree_branch")? {
            tx.execute_batch("ALTER TABLE chat_groups ADD COLUMN worktree_branch TEXT;")?;
        }
        if !has_column(tx, "chat_groups", "worktree_managed")? {
            tx.execute_batch(
                "ALTER TABLE chat_groups ADD COLUMN worktree_managed INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS group_context_summaries (
                 group_id TEXT PRIMARY KEY NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
                 summary TEXT NOT NULL DEFAULT '',
                 covered_until_rowid INTEGER NOT NULL DEFAULT 0,
                 covered_message_count INTEGER NOT NULL DEFAULT 0,
                 last_attempted_rowid INTEGER NOT NULL DEFAULT 0,
                 status TEXT NOT NULL DEFAULT 'idle' CHECK (status IN ('idle', 'queued', 'running', 'failed')),
                 error TEXT,
                 updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
             );
             CREATE TABLE IF NOT EXISTS group_cli_sessions (
                 group_id TEXT NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
                 agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
                 cli TEXT NOT NULL CHECK (length(trim(cli)) > 0),
                 session_id TEXT NOT NULL CHECK (length(trim(session_id)) > 0),
                 working_dir TEXT NOT NULL CHECK (length(trim(working_dir)) > 0),
                 updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
                 PRIMARY KEY (group_id, agent_id, cli)
             );
             CREATE INDEX IF NOT EXISTS group_cli_sessions_in_group ON group_cli_sessions(group_id);
             PRAGMA user_version = 12;",
        )?;
    }
    if version > 0 && version < 13 {
        if !has_column(tx, "reply_jobs", "session_dir")? {
            tx.execute_batch("ALTER TABLE reply_jobs ADD COLUMN session_dir TEXT;")?;
        }
        if !has_column(tx, "reply_jobs", "session_message_id")? {
            tx.execute_batch("ALTER TABLE reply_jobs ADD COLUMN session_message_id TEXT;")?;
        }
        tx.execute_batch(
            "UPDATE reply_jobs AS job
             SET session_dir=coalesce(grp.worktree_path,project.path), session_message_id=coalesce(message.reply_to,message.id)
             FROM chat_groups AS grp JOIN projects AS project ON project.id=grp.project_id
             JOIN messages AS message ON message.group_id=grp.id
             WHERE job.session_id IS NOT NULL AND job.group_id=grp.id AND job.message_id=message.id;
             PRAGMA user_version = 13;",
        )?;
    }
    if version > 0 && version < 14 {
        // Keep the agents table and its foreign keys intact while removing the old CLI whitelist.
        tx.execute_batch(
            "ALTER TABLE agents ADD COLUMN next_cli TEXT NOT NULL DEFAULT 'codex' CHECK (length(trim(next_cli)) > 0);
             UPDATE agents SET next_cli=cli;
             ALTER TABLE agents DROP COLUMN cli;
             ALTER TABLE agents RENAME COLUMN next_cli TO cli;",
        )?;
        if !has_column(tx, "reply_jobs", "retry_count")? {
            tx.execute_batch("ALTER TABLE reply_jobs ADD COLUMN retry_count INTEGER NOT NULL DEFAULT 0;")?;
        }
        if !has_column(tx, "reply_jobs", "retry_at")? {
            tx.execute_batch("ALTER TABLE reply_jobs ADD COLUMN retry_at INTEGER;")?;
        }
        if !has_column(tx, "reply_jobs", "pause_reason")? {
            tx.execute_batch(
                "ALTER TABLE reply_jobs ADD COLUMN pause_reason TEXT
                 CHECK (pause_reason IN ('interrupted','blocked'));",
            )?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS jobs_retry_due ON reply_jobs(retry_at) WHERE retry_at IS NOT NULL;
             UPDATE collaboration_tasks SET attempt=attempt-1 WHERE status='queued' AND attempt>0;
             UPDATE reply_jobs SET pause_reason='blocked'
             WHERE status='failed' AND error='前序任务执行失败，后续任务已停止';
             UPDATE reply_jobs SET pause_reason='interrupted'
             WHERE status='failed' AND error IN ('上次执行已中断','执行已中断');
             PRAGMA user_version = 14;",
        )?;
    }
    if version > 0 && version < 15 {
        if !has_column(tx, "agents", "collapsed")? {
            tx.execute_batch("ALTER TABLE agents ADD COLUMN collapsed INTEGER NOT NULL DEFAULT 1;")?;
        }
        if !has_column(tx, "chat_groups", "bot_id")? {
            tx.execute_batch(
                "CREATE TABLE chat_groups_new (
                     id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
                     project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
                     bot_id TEXT REFERENCES agents(id) ON DELETE CASCADE,
                     name TEXT NOT NULL CHECK (length(trim(name)) > 0),
                     topic TEXT NOT NULL DEFAULT '',
                     draft TEXT NOT NULL DEFAULT '',
                     pinned_at INTEGER,
                     worktree_path TEXT,
                     worktree_branch TEXT,
                     worktree_managed INTEGER NOT NULL DEFAULT 0,
                     CHECK ((project_id IS NULL) <> (bot_id IS NULL))
                 );
                 INSERT INTO chat_groups_new(
                     id, project_id, bot_id, name, topic, draft, pinned_at,
                     worktree_path, worktree_branch, worktree_managed
                 )
                 SELECT
                     id, project_id, NULL, name, topic, draft, pinned_at,
                     worktree_path, worktree_branch, worktree_managed
                 FROM chat_groups;
                 DROP TABLE chat_groups;
                 ALTER TABLE chat_groups_new RENAME TO chat_groups;
                 CREATE INDEX groups_in_project ON chat_groups(project_id);
                 CREATE INDEX groups_for_bot ON chat_groups(bot_id);",
            )?;
        }
        tx.execute_batch("PRAGMA user_version = 15;")?;
    }
    if version > 0 && version < 16 {
        if !has_column(tx, "agents", "enabled")? {
            tx.execute_batch("ALTER TABLE agents ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1;")?;
        }
        tx.execute_batch("PRAGMA user_version = 16;")?;
    }
    if version > 0 && version < 17 {
        tx.execute_batch(
            "UPDATE agents SET collapsed=1;
             PRAGMA user_version = 17;",
        )?;
    }
    if version > 0 && version < 18 {
        if !has_column(tx, "agents", "position")? {
            tx.execute_batch("ALTER TABLE agents ADD COLUMN position INTEGER NOT NULL DEFAULT 0;")?;
        }
        if !has_column(tx, "agents", "strengths")? {
            tx.execute_batch("ALTER TABLE agents ADD COLUMN strengths TEXT NOT NULL DEFAULT '[]';")?;
        }
        if !has_column(tx, "agents", "taboos")? {
            tx.execute_batch("ALTER TABLE agents ADD COLUMN taboos TEXT NOT NULL DEFAULT '[]';")?;
        }
        init_agent_positions(tx)?;
        tx.execute_batch("PRAGMA user_version = 18;")?;
    }
    Ok(())
}

fn init_agent_positions(tx: &Transaction<'_>) -> DbResult<()> {
    let mut stmt = tx.prepare("SELECT id FROM agents ORDER BY rowid")?;
    let ids: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for (index, id) in ids.iter().enumerate() {
        tx.execute(
            "UPDATE agents SET position=? WHERE id=?",
            params![i64::try_from(index)?, id],
        )?;
    }
    Ok(())
}

fn has_column(tx: &Transaction<'_>, table: &str, column: &str) -> DbResult<bool> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?)");
    Ok(tx.query_row(&sql, [column], |row| row.get(0))?)
}

fn rename_default_roles(tx: &Transaction<'_>) -> DbResult<()> {
    for (id, old_name, new_name) in [
        ("programmer", "程序员", "程序"),
        ("tester", "测试工程师", "测试"),
    ] {
        let matches_old: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE id=? AND name=?)",
            params![id, old_name],
            |r| r.get(0),
        )?;
        if !matches_old {
            continue;
        }
        let name_taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE name=? AND id<>?)",
            params![new_name, id],
            |r| r.get(0),
        )?;
        if name_taken {
            continue;
        }
        rewrite_draft_mentions(tx, id, new_name)?;
        tx.execute("UPDATE agents SET name=? WHERE id=?", params![new_name, id])?;
        tx.execute(
            "UPDATE messages SET author_name=? WHERE author_id=? AND author_name=?",
            params![new_name, id, old_name],
        )?;
    }
    Ok(())
}

pub(super) fn recover_interrupted_jobs(tx: &Transaction<'_>) -> DbResult<()> {
    tx.execute(
        "UPDATE reply_jobs SET status='failed', pause_reason='interrupted', retry_at=NULL,
         error='上次执行已中断' WHERE status='running'",
        [],
    )?;
    replies::stop_blocked_jobs(tx)?;
    replies::stop_orphaned_dependents(tx)?;
    collaboration::recover_interrupted(tx)?;
    Ok(())
}
