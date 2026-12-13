use rusqlite::{Transaction, params};

use super::{DbResult, mentions::rewrite_draft_mentions};
use crate::{collaboration, replies, roles, terminal_storage};

pub(crate) const CURRENT_SCHEMA_VERSION: u32 = 10;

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
    Ok(())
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
        "UPDATE reply_jobs SET status='failed', error='上次执行已中断' WHERE status='running'",
        [],
    )?;
    replies::stop_blocked_jobs(tx)?;
    collaboration::recover_interrupted(tx)?;
    Ok(())
}
