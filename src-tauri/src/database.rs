use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use rusqlite::{Connection, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::{
    collaboration,
    environment,
    group_naming,
    replies::{self, ReplyQueue},
    roles::{self, ROLES, Role},
};

pub(crate) type DbResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub(crate) struct Database {
    conn: Mutex<Connection>,
    data_dir: PathBuf,
}

impl Database {
    pub(crate) fn open(directory: &Path) -> DbResult<Self> {
        std::fs::create_dir_all(directory)?;
        let mut conn = Connection::open(directory.join("workspace.sqlite3"))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
        let tx = conn.transaction()?;
        let version: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > 8 {
            return Err("数据库版本高于应用版本".into());
        }
        if version == 0 {
            tx.execute_batch(include_str!("schema.sql"))?;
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
            rename_default_roles(&tx)?;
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
            roles::seed_members(&tx)?;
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
            roles::seed_assistant(&tx)?;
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
        recover_interrupted_jobs(&tx)?;
        group_naming::recover(&tx)?;
        tx.commit()?;
        Ok(Self {
            conn: Mutex::new(conn),
            data_dir: directory.to_path_buf(),
        })
    }

    pub(crate) fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub(crate) fn transaction<T>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> DbResult<T>,
    ) -> Result<T, String> {
        let mut conn = self.conn.lock().map_err(|_| "数据库不可用".to_owned())?;
        let run = || -> DbResult<T> {
            let tx = conn.transaction()?;
            let value = operation(&tx)?;
            tx.commit()?;
            Ok(value)
        };
        run().map_err(|error| error.to_string())
    }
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

fn recover_interrupted_jobs(tx: &Transaction<'_>) -> DbResult<()> {
    tx.execute(
        "UPDATE reply_jobs SET status='failed', error='上次执行已中断' WHERE status='running'",
        [],
    )?;
    replies::stop_blocked_jobs(tx)?;
    collaboration::recover_interrupted(tx)?;
    Ok(())
}

#[derive(Serialize)]
struct Project {
    id: String,
    name: String,
    path: String,
    collapsed: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Agent {
    pub name: String,
    #[serde(default)]
    pub avatar: Option<u16>,
    pub role: String,
    pub cli: String,
    pub model: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReplyJob {
    id: i64,
    agent_id: String,
    message_id: String,
    status: String,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Group {
    id: String,
    project_id: String,
    name: String,
    topic: String,
    draft: String,
    pinned_at: Option<i64>,
    members: Vec<String>,
    jobs: Vec<ReplyJob>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    id: String,
    reply_to: Option<String>,
    author_id: Option<String>,
    author_name: Option<String>,
    author_role: Option<String>,
    author_cli: Option<String>,
    author_model: Option<String>,
    author_avatar: Option<u16>,
    text: String,
    at: i64,
    terminal_id: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct Workspace {
    projects: Vec<Project>,
    agents: HashMap<String, Agent>,
    roles: &'static [Role],
    groups: Vec<Group>,
    selected: Option<String>,
    messages: Vec<Message>,
    dark: bool,
    imported: bool,
}

fn collect_rows<T>(
    tx: &Transaction,
    sql: &str,
    args: impl rusqlite::Params,
    read: impl FnMut(&Row) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    tx.prepare(sql)?.query_map(args, read)?.collect()
}

#[tauri::command]
pub(crate) async fn get_workspace(db: State<'_, Database>) -> Result<Workspace, String> {
    db.transaction(|tx| snapshot(tx, db.data_dir()))
}

fn snapshot(tx: &Transaction, data_dir: &Path) -> DbResult<Workspace> {
    let (selected, dark, imported) = tx.query_row(
        "SELECT selected, dark, imported FROM preferences WHERE id=1",
        [],
        |r| Ok((r.get::<_, Option<String>>(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let projects = collect_rows(
        tx,
        "SELECT id,name,path,collapsed FROM projects ORDER BY rowid",
        [],
        |r| {
            Ok(Project {
                id: r.get(0)?,
                name: r.get(1)?,
                path: r.get(2)?,
                collapsed: r.get(3)?,
            })
        },
    )?;
    let agents = collect_rows(
        tx,
        "SELECT id,name,role,cli,model,avatar FROM agents ORDER BY rowid",
        [],
        |r| {
            let id: String = r.get(0)?;
            let cli: String = r.get(3)?;
            let model: Option<String> = r.get(4)?;
            let default_model = if model.is_none() {
                environment::default_model(data_dir, &id, &cli)
            } else {
                None
            };
            Ok((
                id,
                Agent {
                    name: r.get(1)?,
                    avatar: r.get(5)?,
                    role: r.get(2)?,
                    cli,
                    model,
                    default_model,
                },
            ))
        },
    )?
    .into_iter()
    .collect();
    let mut groups = collect_rows(
        tx,
        "SELECT id,project_id,name,topic,draft,pinned_at FROM chat_groups ORDER BY pinned_at DESC,rowid DESC",
        [],
        |r| {
            Ok(Group {
                id: r.get(0)?,
                project_id: r.get(1)?,
                name: r.get(2)?,
                topic: r.get(3)?,
                draft: r.get(4)?,
                pinned_at: r.get(5)?,
                members: vec![],
                jobs: vec![],
            })
        },
    )?;
    let mut by_id: HashMap<_, _> = groups.iter_mut().map(|g| (g.id.clone(), g)).collect();
    let members = collect_rows(
        tx,
        "SELECT group_id,agent_id FROM group_members ORDER BY group_id,position",
        [],
        |r| Ok((r.get::<_, String>(0)?, r.get(1)?)),
    )?;
    for (id, agent) in members {
        if let Some(group) = by_id.get_mut(&id) {
            group.members.push(agent);
        }
    }
    let jobs = collect_rows(
        tx,
        "SELECT group_id,id,agent_id,message_id,status,error FROM reply_jobs ORDER BY id",
        [],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                ReplyJob {
                    id: r.get(1)?,
                    agent_id: r.get(2)?,
                    message_id: r.get(3)?,
                    status: r.get(4)?,
                    error: r.get(5)?,
                },
            ))
        },
    )?;
    for (id, job) in jobs {
        if let Some(group) = by_id.get_mut(&id) {
            group.jobs.push(job);
        }
    }
    let messages = collect_rows(
        tx,
        "SELECT m.id,m.reply_to,m.author_id,m.author_name,m.author_role,m.author_cli,m.author_model,m.text,m.at,t.id,m.author_avatar
         FROM messages m LEFT JOIN reply_terminals t ON t.message_id=m.id
         WHERE m.group_id=? ORDER BY m.rowid",
        [&selected],
        |r| {
            Ok(Message {
                id: r.get(0)?,
                reply_to: r.get(1)?,
                author_id: r.get(2)?,
                author_name: r.get(3)?,
                author_role: r.get(4)?,
                author_cli: r.get(5)?,
                author_model: r.get(6)?,
                text: r.get(7)?,
                at: r.get(8)?,
                terminal_id: r.get(9)?,
                author_avatar: r.get(10)?,
            })
        },
    )?;
    Ok(Workspace {
        projects,
        agents,
        roles: ROLES,
        groups,
        selected,
        messages,
        dark,
        imported,
    })
}

fn changed(count: usize) -> DbResult<()> {
    if count == 0 {
        return Err("记录已不存在".into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn save_draft(
    db: State<'_, Database>,
    group_id: String,
    text: String,
) -> Result<(), String> {
    db.transaction(|tx| {
        changed(tx.execute(
            "UPDATE chat_groups SET draft=? WHERE id=?",
            params![text, group_id],
        )?)
    })
}

pub(crate) fn group_members(tx: &Transaction, group_id: &str) -> DbResult<Vec<(String, String)>> {
    Ok(collect_rows(
        tx,
        "SELECT a.id, a.name FROM group_members m JOIN agents a ON a.id=m.agent_id WHERE group_id=? ORDER BY position",
        [group_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

// Match a whole @name, preferring the longest name just as the composer does.
pub(crate) fn mentions<'a>(
    text: &str,
    members: &'a [(String, String)],
) -> Vec<(std::ops::Range<usize>, &'a str)> {
    let mut matches = Vec::new();
    let mut end = 0;
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    for (at, _) in text.match_indices('@') {
        if at < end
            || text[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c == '@' || is_word(c))
        {
            continue;
        }
        let start = at + 1;
        let rest = &text[start..];
        let found = members
            .iter()
            .filter_map(|(id, name)| {
                // Different case forms can occupy different numbers of UTF-8 bytes.
                let length = rest
                    .char_indices()
                    .nth(name.chars().count())
                    .map_or(rest.len(), |(offset, _)| offset);
                let (candidate, after) = rest.split_at(length);
                (candidate.to_lowercase() == name.to_lowercase()
                    && !after.chars().next().is_some_and(is_word))
                .then_some((length, id.as_str()))
            })
            .max_by_key(|(length, _)| *length);
        if let Some((length, id)) = found {
            end = start + length;
            matches.push((start..end, id));
        }
    }
    matches
}

pub(crate) fn send_message(tx: &Transaction, group_id: &str, text: &str) -> DbResult<()> {
    let text = text.trim();
    let message_id: String = tx.query_row(
        "INSERT INTO messages(group_id,text) VALUES (?,?) RETURNING id",
        (group_id, text),
        |r| r.get(0),
    )?;
    let members: Vec<_> = group_members(tx, group_id)?
        .into_iter()
        .filter(|(id, _)| id != "assistant")
        .collect();
    let targets = mentions(text, &members);
    let mut mentioned_ids = Vec::new();
    for (_, target) in &targets {
        if !mentioned_ids.iter().any(|id| id == target) {
            mentioned_ids.push((*target).to_owned());
        }
    }
    if mentioned_ids.len() >= 2 {
        collaboration::create_collaboration(tx, group_id, &message_id, &mentioned_ids)?;
    } else if !collaboration::try_resume_on_user_message(
        tx,
        group_id,
        &message_id,
        text,
        &mentioned_ids,
    )? {
        let default_recipient = members
            .iter()
            .find(|(id, _)| id == "planner")
            .or_else(|| members.first())
            .map(|(id, _)| id);
        for (id, _) in &members {
            let addressed = if mentioned_ids.is_empty() {
                default_recipient == Some(id)
            } else {
                mentioned_ids.iter().any(|target| target == id)
            };
            if addressed {
                tx.execute(
                    "INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES (?,?,?)",
                    params![group_id, id, message_id],
                )?;
            }
        }
    }
    tx.execute("UPDATE chat_groups SET draft='' WHERE id=?", [group_id])?;
    Ok(())
}

fn set_members(tx: &Transaction, group_id: &str, members: &[String]) -> DbResult<()> {
    for (id, _) in group_members(tx, group_id)? {
        if id == "assistant" || !members.contains(&id) {
            tx.execute(
                "DELETE FROM group_members WHERE group_id=? AND agent_id=?",
                (group_id, id),
            )?;
        }
    }
    for (position, id) in members.iter().filter(|id| id.as_str() != "assistant").enumerate() {
        tx.execute(
            "INSERT INTO group_members(group_id,agent_id,position) VALUES (?,?,?)
             ON CONFLICT(group_id,agent_id) DO UPDATE SET position=excluded.position",
            params![group_id, id, i64::try_from(position)?],
        )?;
    }
    Ok(())
}

fn rewrite_draft_mentions(tx: &Transaction, id: &str, new_name: &str) -> DbResult<()> {
    let drafts = collect_rows(
        tx,
        "SELECT g.id,draft FROM chat_groups g JOIN group_members m ON g.id=m.group_id WHERE m.agent_id=? AND draft LIKE '%@%'",
        [id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )?;
    for (group, mut draft) in drafts {
        let members = group_members(tx, &group)?;
        for (range, target) in mentions(&draft, &members).into_iter().rev() {
            if target == id {
                draft.replace_range(range, new_name);
            }
        }
        tx.execute("UPDATE chat_groups SET draft=? WHERE id=?", (draft, group))?;
    }
    Ok(())
}

fn save_agent(tx: &Transaction, id: Option<String>, agent: Agent) -> DbResult<()> {
    if agent.avatar.is_some_and(|avatar| !(1..=100).contains(&avatar)) {
        return Err("头像无效".into());
    }
    let name = agent.name.trim();
    let role = agent.role.trim();
    if let Some(id) = id {
        let old_name: String =
            tx.query_row("SELECT name FROM agents WHERE id=?", [&id], |r| r.get(0))?;
        if old_name != name {
            rewrite_draft_mentions(tx, &id, name)?;
        }
        changed(tx.execute(
            "UPDATE agents SET name=?,role=?,cli=?,model=?,avatar=coalesce(?,avatar,abs(random() % 100)+1) WHERE id=?",
            params![name, role, agent.cli, agent.model, agent.avatar, id],
        )?)?;
    } else {
        tx.execute(
            "INSERT INTO agents(name,role,cli,model,avatar) VALUES (?,?,?,?,coalesce(?,abs(random() % 100)+1))",
            params![name, role, agent.cli, agent.model, agent.avatar],
        )?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Change {
    SaveProject {
        id: Option<String>,
        name: String,
        path: String,
    },
    DeleteProject {
        id: String,
    },
    CollapseProject {
        id: String,
        collapsed: bool,
    },
    SaveGroup {
        id: Option<String>,
        project_id: String,
        #[serde(default)]
        name: String,
        topic: String,
        members: Option<Vec<String>>,
    },
    AddGroupMembers {
        id: String,
        members: Vec<String>,
    },
    DeleteGroup {
        id: String,
    },
    PinGroup {
        id: String,
    },
    SelectGroup {
        id: String,
    },
    SaveAgent {
        id: Option<String>,
        profile: Agent,
    },
    DeleteAgent {
        id: String,
    },
    SendMessage {
        group_id: String,
        text: String,
    },
    RetryJob {
        id: i64,
    },
    DismissJob {
        id: i64,
    },
    SetTheme {
        dark: bool,
    },
}

pub(crate) fn apply_change(tx: &Transaction, change: Change) -> DbResult<()> {
    match change {
        Change::SaveProject { id, name, path } => {
            let directory = Path::new(&path);
            if !directory.is_absolute() || !directory.is_dir() {
                return Err("请选择有效的项目目录".into());
            }
            if let Some(id) = id {
                changed(tx.execute("UPDATE projects SET name=?,path=? WHERE id=?", (name.trim(), path, id))?)?;
            } else {
                tx.execute("INSERT INTO projects(name,path) VALUES (?,?)", (name.trim(), path))?;
            }
        }
        Change::DeleteProject { id } => changed(tx.execute("DELETE FROM projects WHERE id=?", [id])?)?,
        Change::CollapseProject { id, collapsed } => changed(tx.execute(
            "UPDATE projects SET collapsed=? WHERE id=?", (collapsed, id),
        )?)?,
        Change::SaveGroup { id, project_id, name, topic, members } => {
            let new = id.is_none();
            let topic = topic.trim();
            if new && topic.is_empty() {
                return Err("请输入群组需求".into());
            }
            let id = match id {
                Some(id) => {
                    tx.execute(
                        "DELETE FROM group_naming_jobs WHERE group_id=? AND EXISTS (
                            SELECT 1 FROM chat_groups WHERE id=? AND (name<>? OR topic<>?)
                         )",
                        params![id, id, name.trim(), topic],
                    )?;
                    changed(tx.execute(
                        "UPDATE chat_groups SET name=?,topic=? WHERE id=?", (name.trim(), topic, &id),
                    )?)?;
                    id
                }
                None => tx.query_row(
                    "INSERT INTO chat_groups(project_id,name,topic) VALUES (?,?,?) RETURNING id",
                    (project_id.as_str(), topic, topic), |r| r.get(0),
                )?,
            };
            if let Some(members) = members {
                set_members(tx, &id, &members)?;
            } else if new {
                for (position, role) in ROLES.iter().filter(|role| role.id != "assistant").enumerate() {
                    tx.execute(
                        "INSERT INTO group_members(group_id,agent_id,position) SELECT ?,id,? FROM agents WHERE id=?",
                        params![id, position as i64, role.id],
                    )?;
                }
                if group_members(tx, &id)?.is_empty() {
                    let members = collect_rows(tx, "SELECT id FROM agents WHERE id<>'assistant' ORDER BY name,id", [], |row| row.get::<_, String>(0))?;
                    set_members(tx, &id, &members)?;
                }
            }
            if new {
                tx.execute("UPDATE projects SET collapsed=0 WHERE id=?", [&project_id])?;
                tx.execute("UPDATE preferences SET selected=? WHERE id=1", [&id])?;
                send_message(tx, &id, topic)?;
                group_naming::enqueue(tx, &id, topic)?;
            }
        }
        Change::AddGroupMembers { id, members } => {
            let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM chat_groups WHERE id=?)", [&id], |row| row.get(0))?;
            if !exists { return Err("群组已不存在".into()); }
            let mut position: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position),-1)+1 FROM group_members WHERE group_id=?", [&id], |row| row.get(0),
            )?;
            for member in members.iter().filter(|member| member.as_str() != "assistant") {
                position += i64::try_from(tx.execute(
                    "INSERT INTO group_members(group_id,agent_id,position) VALUES (?,?,?)
                     ON CONFLICT(group_id,agent_id) DO NOTHING",
                    params![id, member, position],
                )?)?;
            }
        }
        Change::DeleteGroup { id } => changed(tx.execute("DELETE FROM chat_groups WHERE id=?", [id])?)?,
        Change::PinGroup { id } => changed(tx.execute(
            "UPDATE chat_groups SET pinned_at=CASE WHEN pinned_at IS NULL THEN CAST(unixepoch('subsec')*1000 AS INTEGER) END WHERE id=?", [id],
        )?)?,
        Change::SelectGroup { id } => {
            tx.execute("UPDATE preferences SET selected=? WHERE id=1", [id])?;
        }
        Change::SaveAgent { id, profile } => save_agent(tx, id, profile)?,
        Change::DeleteAgent { id } => {
            if id == "assistant" {
                tx.execute("DELETE FROM group_naming_jobs", [])?;
            }
            changed(tx.execute("DELETE FROM agents WHERE id=?", [id])?)?;
        }
        Change::SendMessage { group_id, text } => send_message(tx, &group_id, &text)?,
        Change::RetryJob { id } => {
            changed(tx.execute(
                "UPDATE reply_jobs SET status='queued',error=NULL WHERE id=? AND status='failed'",
                [id],
            )?)?;
            collaboration::on_retry_job(tx, id)?;
        }
        Change::DismissJob { id } => {
            let links = collaboration::job_collaboration_links(tx, id)?;
            changed(tx.execute(
                "DELETE FROM reply_jobs WHERE id=? AND status='failed'",
                [id],
            )?)?;
            if let Some((collab_id, task_id)) = links {
                collaboration::after_dismiss_job(tx, collab_id, task_id)?;
            }
        }
        Change::SetTheme { dark } => {
            tx.execute("UPDATE preferences SET dark=? WHERE id=1", [dark])?;
        }
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn change_workspace(
    db: State<'_, Database>,
    queue: State<'_, ReplyQueue>,
    change: Change,
) -> Result<Workspace, String> {
    let updated = db.transaction(|tx| {
        apply_change(tx, change)?;
        tx.execute(
            "UPDATE preferences SET selected=(SELECT id FROM chat_groups ORDER BY pinned_at DESC,rowid DESC LIMIT 1)
             WHERE id=1 AND selected IS NULL", [],
        )?;
        snapshot(tx, db.data_dir())
    })?;
    queue.wake();
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn downgrade_from_v8(connection: &Connection) {
        connection
            .execute_batch(
                "ALTER TABLE reply_jobs DROP COLUMN collaboration_id;
                 ALTER TABLE reply_jobs DROP COLUMN collaboration_task_id;
                 DROP TABLE collaboration_tasks;
                 DROP TABLE collaborations;",
            )
            .unwrap();
    }

    #[test]
    fn terminal_history_migration_preserves_existing_messages_and_jobs() {
        for version in [1, 2] {
            let directory = tempfile::tempdir().unwrap();
            let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
            connection.execute_batch(include_str!("schema.sql")).unwrap();
            downgrade_from_v8(&connection);
            connection.execute_batch("ALTER TABLE agents DROP COLUMN avatar; ALTER TABLE messages DROP COLUMN author_avatar;").unwrap();
            connection.execute_batch(
                "ALTER TABLE chat_groups ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;
                 DROP TABLE group_naming_jobs;
                 DROP TABLE reply_terminals;
                 INSERT INTO projects(id,name,path) VALUES ('project','Project','/project');
                 INSERT INTO agents(id,name,role,cli) VALUES ('member','Member','Developer','codex');
                 INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group');
                 INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','member',0);
                 INSERT INTO messages(id,group_id,text) VALUES ('request','group','existing message');
                 INSERT INTO reply_jobs(group_id,agent_id,message_id) VALUES ('group','member','request');
                 UPDATE preferences SET selected='group';",
            ).unwrap();
            if version == 1 {
                connection.execute_batch("ALTER TABLE reply_jobs DROP COLUMN task;").unwrap();
            }
            connection.execute_batch(
                "ALTER TABLE messages DROP COLUMN author_model;
                 ALTER TABLE reply_jobs DROP COLUMN session_id;",
            ).unwrap();
            connection.pragma_update(None, "user_version", version).unwrap();
            drop(connection);

            let database = Database::open(directory.path()).unwrap();
            database.transaction(|tx| {
                assert_eq!(tx.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?, 8);
                let workspace = snapshot(tx, database.data_dir())?;
                assert_eq!(workspace.messages[0].text, "existing message");
                assert!(workspace.messages[0].terminal_id.is_none());
                assert_eq!(workspace.groups[0].jobs[0].status, "queued");
                tx.execute("INSERT INTO reply_terminals(id,message_id,snapshot) VALUES (42,'request','{}')", [])?;
                assert_eq!(snapshot(tx, database.data_dir())?.messages[0].terminal_id, Some(42));
                tx.execute("DELETE FROM messages WHERE id='request'", [])?;
                assert_eq!(tx.query_row("SELECT count(*) FROM reply_terminals", [], |row| row.get::<_, i64>(0))?, 0);
                Ok(())
            }).unwrap();
        }
    }

    #[test]
    fn v4_migration_renames_default_roles_and_preserves_session_id_across_interrupt_and_retry() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection.execute_batch(include_str!("schema.sql")).unwrap();
        downgrade_from_v8(&connection);
        connection.execute_batch("ALTER TABLE agents DROP COLUMN avatar; ALTER TABLE messages DROP COLUMN author_avatar;").unwrap();
        connection.execute_batch(
            "ALTER TABLE chat_groups ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;
             DROP TABLE group_naming_jobs;
             ALTER TABLE messages DROP COLUMN author_model;
             ALTER TABLE reply_jobs DROP COLUMN session_id;
             INSERT INTO projects(id,name,path) VALUES ('project','Project','/project');
             INSERT INTO agents(id,name,role,cli) VALUES
                 ('programmer','程序员','代码实现与修复','codex'),
                 ('tester','测试工程师','测试与验收','codex');
             INSERT INTO chat_groups(id,project_id,name,draft) VALUES
                 ('group','project','Group','请 @程序员 和 @测试工程师 处理');
             INSERT INTO group_members(group_id,agent_id,position) VALUES
                 ('group','programmer',0),
                 ('group','tester',1);
             INSERT INTO messages(id,group_id,author_id,author_name,author_role,author_cli,text) VALUES
                 ('request','group',NULL,NULL,NULL,NULL,'修复问题'),
                 ('reply1','group','programmer','程序员','代码实现与修复','codex','已修复'),
                 ('reply2','group','tester','测试工程师','测试与验收','codex','已验证');
             INSERT INTO reply_jobs(id,group_id,agent_id,message_id,status) VALUES
                 (7,'group','programmer','request','running');
             UPDATE preferences SET selected='group';",
        ).unwrap();
        connection.pragma_update(None, "user_version", 3).unwrap();
        drop(connection);

        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            assert_eq!(tx.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?, 8);
            let workspace = snapshot(tx, database.data_dir())?;
            assert_eq!(workspace.agents["programmer"].name, "程序");
            assert_eq!(workspace.agents["tester"].name, "测试");
            assert_eq!(workspace.groups[0].draft, "请 @程序 和 @测试 处理");
            assert_eq!(workspace.messages[1].author_name.as_deref(), Some("程序"));
            assert_eq!(workspace.messages[2].author_name.as_deref(), Some("测试"));
            assert!(workspace.messages[1].author_model.is_none());

            tx.execute("UPDATE reply_jobs SET status='running', error=NULL, session_id='sess-123' WHERE id=7", [])?;
            recover_interrupted_jobs(tx)?;
            let (status, session_id): (String, Option<String>) = tx.query_row(
                "SELECT status, session_id FROM reply_jobs WHERE id=7",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(status, "failed");
            assert_eq!(session_id.as_deref(), Some("sess-123"));

            apply_change(tx, Change::RetryJob { id: 7 })?;
            let (status, session_id): (String, Option<String>) = tx.query_row(
                "SELECT status, session_id FROM reply_jobs WHERE id=7",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(status, "queued");
            assert_eq!(session_id.as_deref(), Some("sess-123"));
            Ok(())
        }).unwrap();
    }

    #[test]
    fn removing_pause_preserves_queued_jobs_and_terminal_history() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection.execute_batch(include_str!("schema.sql")).unwrap();
        downgrade_from_v8(&connection);
        connection.execute_batch("ALTER TABLE agents DROP COLUMN avatar; ALTER TABLE messages DROP COLUMN author_avatar;").unwrap();
        connection.execute_batch(
            "ALTER TABLE chat_groups ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;
             DROP TABLE group_naming_jobs;
             INSERT INTO projects(id,name,path) VALUES ('project','Project','/project');
             INSERT INTO agents(id,name,role,cli) VALUES ('member','Member','Developer','codex');
             INSERT INTO chat_groups(id,project_id,name,paused,draft) VALUES ('group','project','Group',1,'草稿');
             INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','member',0);
             INSERT INTO messages(id,group_id,text) VALUES ('request','group','原始请求');
             INSERT INTO messages(id,group_id,reply_to,author_id,author_name,text) VALUES ('reply','group','request','member','Member','已完成');
             INSERT INTO reply_terminals(id,message_id,snapshot) VALUES (8,'reply','{}');
             INSERT INTO reply_jobs(id,group_id,agent_id,message_id,status) VALUES (9,'group','member','reply','queued');
             UPDATE preferences SET selected='group';
             PRAGMA user_version = 4;",
        ).unwrap();
        drop(connection);

        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            assert_eq!(tx.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?, 8);
            assert!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('chat_groups') WHERE name='paused')", [], |row| row.get::<_, bool>(0))?);
            let workspace = snapshot(tx, database.data_dir())?;
            assert_eq!(workspace.groups[0].draft, "草稿");
            assert_eq!(workspace.groups[0].members, ["member"]);
            assert_eq!(workspace.groups[0].jobs[0].id, 9);
            assert_eq!(workspace.groups[0].jobs[0].status, "queued");
            assert_eq!(workspace.messages.iter().map(|message| message.id.as_str()).collect::<Vec<_>>(), ["request", "reply"]);
            assert_eq!(workspace.messages[1].reply_to.as_deref(), Some("request"));
            assert_eq!(workspace.messages[1].terminal_id, Some(8));
            Ok(())
        }).unwrap();
    }

    #[test]
    fn snapshots_keep_reply_order_and_request_links_when_timestamps_differ() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','Project','/project')", [])?;
            tx.execute("INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')", [])?;
            tx.execute_batch(
                "INSERT INTO messages(id,group_id,reply_to,author_id,author_name,text,at) VALUES
                     ('request','group',NULL,NULL,NULL,'需求',400),
                     ('plan','group','request','planner','策划','计划',300),
                     ('art','group','request','artist','美术','素材',200),
                     ('code','group','request','programmer','程序','实现',100);
                 UPDATE preferences SET selected='group';",
            )?;
            let workspace = snapshot(tx, database.data_dir())?;
            assert_eq!(workspace.messages.iter().map(|message| message.id.as_str()).collect::<Vec<_>>(), ["request", "plan", "art", "code"]);
            assert!(workspace.messages[0].reply_to.is_none());
            assert!(workspace.messages[1..].iter().all(|message| message.reply_to.as_deref() == Some("request")));
            Ok(())
        }).unwrap();
    }

    #[test]
    fn new_groups_use_requirement_until_named_and_only_queue_planner() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','Project',?)", [directory.path().to_str().unwrap()])?;
            apply_change(tx, Change::SaveGroup {
                id: None,
                project_id: "project".into(),
                name: "Group".into(),
                topic: "  修改首页文字  ".into(),
                members: None,
            })?;
            let workspace = snapshot(tx, database.data_dir())?;
            assert_eq!(workspace.groups[0].members, ["planner", "artist", "programmer", "tester"]);
            assert_eq!(workspace.groups[0].name, "修改首页文字");
            assert_eq!(workspace.groups[0].topic, "修改首页文字");
            assert_eq!(workspace.messages[0].text, "修改首页文字");
            assert_eq!(workspace.groups[0].jobs.len(), 1);
            assert_eq!(workspace.groups[0].jobs[0].agent_id, "planner");
            assert_eq!(tx.query_row("SELECT requirement FROM group_naming_jobs", [], |row| row.get::<_, String>(0))?, "修改首页文字");
            Ok(())
        }).unwrap();
    }

    #[test]
    fn v5_migration_adds_assistant_without_restoring_deleted_work_members() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection.execute_batch(include_str!("schema.sql")).unwrap();
        downgrade_from_v8(&connection);
        connection.execute_batch("ALTER TABLE agents DROP COLUMN avatar; ALTER TABLE messages DROP COLUMN author_avatar;").unwrap();
        connection.execute_batch(
            "DROP TABLE group_naming_jobs;
             INSERT INTO agents(id,name,role,cli) VALUES ('custom','群助手AI','内容编辑','codex');
             INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
             INSERT INTO chat_groups(id,project_id,name,topic) VALUES ('group','project','已有群名','已有需求');
             PRAGMA user_version=5;",
        ).unwrap();
        drop(connection);
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            let workspace = snapshot(tx, database.data_dir())?;
            assert_eq!(workspace.agents.len(), 2);
            assert_eq!(workspace.agents["assistant"].name, "群助手AI（默认）");
            assert_eq!(workspace.agents["custom"].name, "群助手AI");
            assert!(!workspace.agents.contains_key("planner"));
            assert_eq!(workspace.groups[0].name, "已有群名");
            assert_eq!(tx.query_row("SELECT count(*) FROM group_naming_jobs", [], |row| row.get::<_, i64>(0))?, 0);
            Ok(())
        }).unwrap();
    }

    #[test]
    fn default_and_selected_avatars_survive_reopening() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        let defaults = database.transaction(|tx| {
            let workspace = snapshot(tx, database.data_dir())?;
            assert_eq!(workspace.agents.len(), ROLES.len());
            assert!(workspace.agents.values().all(|agent| agent.avatar.is_some_and(|avatar| (1..=100).contains(&avatar))));
            let avatars: HashMap<_, _> = workspace.agents.into_iter().map(|(id, agent)| (id, agent.avatar)).collect();
            let profile = |avatar| Agent {
                name: "新 Bot".into(), role: "代码实现".into(), cli: "codex".into(),
                model: None, default_model: None, avatar,
            };
            save_agent(tx, None, profile(Some(100)))?;
            let id: String = tx.query_row("SELECT id FROM agents WHERE name='新 Bot'", [], |row| row.get(0))?;
            save_agent(tx, Some(id.clone()), profile(Some(1)))?;
            save_agent(tx, Some(id.clone()), profile(None))?;
            assert_eq!(snapshot(tx, database.data_dir())?.agents[&id].avatar, Some(1));
            assert!(save_agent(tx, Some(id.clone()), profile(Some(0))).is_err());
            assert!(save_agent(tx, Some(id.clone()), profile(Some(101))).is_err());
            assert_eq!(snapshot(tx, database.data_dir())?.agents[&id].avatar, Some(1));
            Ok((avatars, id))
        }).unwrap();
        drop(database);
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            let workspace = snapshot(tx, database.data_dir())?;
            for (id, avatar) in defaults.0 {
                assert_eq!(workspace.agents[&id].avatar, avatar);
            }
            assert_eq!(workspace.agents[&defaults.1].avatar, Some(1));
            Ok(())
        }).unwrap();
    }

    #[test]
    fn v6_avatar_migration_preserves_workspace_and_deleted_author_history() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection.execute_batch(include_str!("schema.sql")).unwrap();
        downgrade_from_v8(&connection);
        connection.execute_batch(
            "ALTER TABLE agents DROP COLUMN avatar;
             ALTER TABLE messages DROP COLUMN author_avatar;
             INSERT INTO agents(id,name,role,cli,model) VALUES ('custom','自定义 Bot','代码实现','codex','custom-model');
             INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
             INSERT INTO chat_groups(id,project_id,name,draft) VALUES ('group','project','群组','已有草稿');
             INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','custom',0);
             INSERT INTO messages(id,group_id,author_id,author_name,text) VALUES ('reply','group','custom','自定义 Bot','已有回复');
             UPDATE preferences SET selected='group',imported=1;
             PRAGMA user_version=6;",
        ).unwrap();
        drop(connection);
        let database = Database::open(directory.path()).unwrap();
        let avatar = database.transaction(|tx| {
            let workspace = snapshot(tx, database.data_dir())?;
            assert_eq!(workspace.agents.len(), 1);
            let agent = &workspace.agents["custom"];
            assert_eq!(agent.name, "自定义 Bot");
            assert_eq!(agent.model.as_deref(), Some("custom-model"));
            assert_eq!(workspace.groups[0].draft, "已有草稿");
            assert_eq!(workspace.groups[0].members, ["custom"]);
            assert!(agent.avatar.is_some_and(|avatar| (1..=100).contains(&avatar)));
            assert_eq!(workspace.messages[0].author_avatar, agent.avatar);
            let avatar = agent.avatar;
            tx.execute("DELETE FROM agents WHERE id='custom'", [])?;
            let message = &snapshot(tx, database.data_dir())?.messages[0];
            assert!(message.author_id.is_none());
            assert_eq!(message.author_avatar, avatar);
            Ok(avatar)
        }).unwrap();
        drop(database);
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            assert_eq!(snapshot(tx, database.data_dir())?.messages[0].author_avatar, avatar);
            Ok(())
        }).unwrap();
    }

    #[test]
    fn user_requests_queue_only_addressed_members_or_one_default_recipient() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','项目',?)", [directory.path().to_str().unwrap()])?;
            tx.execute("INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','群组')", [])?;
            set_members(tx, "group", &["artist".into(), "programmer".into(), "planner".into(), "tester".into(), "assistant".into()])?;
            send_message(tx, "group", "修改首页文字")?;
            let recipients = |tx: &Transaction<'_>| -> rusqlite::Result<Vec<String>> {
                tx.prepare("SELECT agent_id FROM reply_jobs ORDER BY id")?.query_map([], |row| row.get(0))?.collect()
            };
            assert_eq!(recipients(tx)?, ["planner"]);
            tx.execute("DELETE FROM reply_jobs", [])?;
            send_message(tx, "group", "@程序 修改首页文字")?;
            assert_eq!(recipients(tx)?, ["programmer"]);
            tx.execute("DELETE FROM reply_jobs", [])?;
            set_members(tx, "group", &["programmer".into(), "artist".into(), "tester".into()])?;
            send_message(tx, "group", "修改文字")?;
            assert_eq!(recipients(tx)?, ["programmer"]);
            tx.execute("DELETE FROM reply_jobs", [])?;
            set_members(tx, "group", &["assistant".into()])?;
            send_message(tx, "group", "修改文字")?;
            assert!(recipients(tx)?.is_empty());
            Ok(())
        }).unwrap();
    }

    #[test]
    fn editing_group_cancels_naming_only_when_name_or_requirement_changes() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('project','项目',?)", [directory.path().to_str().unwrap()])?;
            apply_change(tx, Change::SaveGroup { id: None, project_id: "project".into(), name: String::new(), topic: "修改首页文字".into(), members: None })?;
            let id = snapshot(tx, database.data_dir())?.groups[0].id.clone();
            apply_change(tx, Change::SaveGroup { id: Some(id.clone()), project_id: "project".into(), name: "修改首页文字".into(), topic: "修改首页文字".into(), members: Some(vec!["planner".into(), "programmer".into()]) })?;
            assert_eq!(tx.query_row("SELECT count(*) FROM group_naming_jobs", [], |row| row.get::<_, i64>(0))?, 1);
            apply_change(tx, Change::SaveGroup { id: Some(id), project_id: "project".into(), name: "自定义群名".into(), topic: "修改首页文字".into(), members: None })?;
            assert_eq!(tx.query_row("SELECT count(*) FROM group_naming_jobs", [], |row| row.get::<_, i64>(0))?, 0);
            Ok(())
        }).unwrap();
    }

    #[test]
    fn adding_members_preserves_group_state_and_tasks_and_enables_mentions() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
                 INSERT INTO chat_groups(id,project_id,name,topic,draft,pinned_at) VALUES
                     ('group','project','已有群名','修改首页文字','请 @策划 继续',123);
                 INSERT INTO group_members(group_id,agent_id,position) VALUES
                     ('group','artist',2),('group','planner',5);
                 INSERT INTO messages(id,group_id,text) VALUES ('request','group','已有请求');
                 INSERT INTO reply_jobs(id,group_id,agent_id,message_id,task,status,session_id) VALUES
                     (7,'group','planner','request','已有任务','running','session-123');
                 INSERT INTO group_naming_jobs(id,group_id,requirement,status) VALUES
                     (8,'group','修改首页文字','running');
                 UPDATE preferences SET selected='group';",
            )?;
            let mut expected = serde_json::to_value(snapshot(tx, database.data_dir())?)?;
            expected["groups"][0]["members"] = serde_json::json!(["artist", "planner", "programmer", "tester"]);
            for _ in 0..2 {
                apply_change(tx, Change::AddGroupMembers {
                    id: "group".into(),
                    members: vec!["planner".into(), "programmer".into(), "programmer".into(), "assistant".into(), "tester".into()],
                })?;
                assert_eq!(serde_json::to_value(snapshot(tx, database.data_dir())?)?, expected);
                assert_eq!(collect_rows(tx, "SELECT position FROM group_members WHERE group_id='group' ORDER BY position", [], |row| row.get::<_, i64>(0))?, [2, 5, 6, 7]);
                assert_eq!(tx.query_row("SELECT status FROM group_naming_jobs WHERE id=8", [], |row| row.get::<_, String>(0))?, "running");
            }
            send_message(tx, "group", "@程序 修改首页")?;
            let workspace = snapshot(tx, database.data_dir())?;
            assert_eq!(workspace.groups[0].jobs.len(), 2);
            assert_eq!(workspace.groups[0].jobs[0].id, 7);
            assert_eq!(workspace.groups[0].jobs[0].status, "running");
            assert_eq!(workspace.groups[0].jobs[1].agent_id, "programmer");
            assert_eq!(workspace.groups[0].jobs[1].status, "queued");
            assert_eq!(workspace.groups[0].jobs[1].message_id, workspace.messages[1].id);
            Ok(())
        }).unwrap();
    }

    #[test]
    fn adding_a_missing_member_rolls_back_and_can_be_retried() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
                 INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','群组');
                 INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','planner',0);",
            )?;
            Ok(())
        }).unwrap();
        assert!(database.transaction(|tx| apply_change(tx, Change::AddGroupMembers {
            id: "group".into(), members: vec!["programmer".into(), "deleted-member".into()],
        })).is_err());
        database.transaction(|tx| {
            assert_eq!(group_members(tx, "group")?.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["planner"]);
            apply_change(tx, Change::AddGroupMembers { id: "group".into(), members: vec!["programmer".into()] })?;
            assert_eq!(group_members(tx, "group")?.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["planner", "programmer"]);
            Ok(())
        }).unwrap();
    }

    #[test]
    fn adding_members_supports_empty_groups_and_rejects_deleted_groups() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
                 INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','群组');",
            )?;
            let change: Change = serde_json::from_value(serde_json::json!({
                "type": "addGroupMembers", "id": "group", "members": ["assistant", "tester"],
            }))?;
            apply_change(tx, change)?;
            assert_eq!(group_members(tx, "group")?, [("tester".into(), "测试".into())]);
            tx.execute("DELETE FROM chat_groups WHERE id='group'", [])?;
            Ok(())
        }).unwrap();
        let error = database.transaction(|tx| apply_change(tx, Change::AddGroupMembers {
            id: "group".into(), members: vec![],
        })).unwrap_err();
        assert_eq!(error, "群组已不存在");
    }

    #[test]
    fn interrupted_job_stops_queued_jobs_for_the_same_request() {
        let mut connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(
            "CREATE TABLE messages(id TEXT PRIMARY KEY, reply_to TEXT);
             CREATE TABLE reply_jobs(id INTEGER PRIMARY KEY, message_id TEXT, status TEXT, error TEXT);
             INSERT INTO messages VALUES ('request',NULL),('reply','request'),('other',NULL);
             INSERT INTO reply_jobs VALUES
                 (1,'reply','running',NULL),
                 (2,'reply','queued',NULL),
                 (3,'other','queued',NULL);",
        ).unwrap();
        let tx = connection.transaction().unwrap();

        recover_interrupted_jobs(&tx).unwrap();

        let status = |id| tx.query_row(
            "SELECT status FROM reply_jobs WHERE id=?",
            [id],
            |row| row.get::<_, String>(0),
        ).unwrap();
        assert_eq!(status(1), "failed");
        assert_eq!(status(2), "failed");
        assert_eq!(status(3), "queued");

        tx.execute("UPDATE reply_jobs SET status='queued',error=NULL WHERE id=1", []).unwrap();
        tx.execute("INSERT INTO reply_jobs VALUES (4,'reply','queued',NULL)", []).unwrap();
        replies::stop_blocked_jobs(&tx).unwrap();
        assert_eq!(status(4), "queued");
    }

    #[test]
    fn v7_collaboration_migration_preserves_existing_workspace_and_enables_multi_bot_mode() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection.execute_batch(include_str!("schema.sql")).unwrap();
        downgrade_from_v8(&connection);
        connection.execute_batch(
            "INSERT INTO agents(id,name,role,cli,avatar) VALUES
                 ('git','Git助手','版本控制、代码提交、分支管理','codex',10),
                 ('devops','DevOps','构建、部署、版本发布','codex',20);
             INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
             INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','发布群');
             INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','git',0),('group','devops',1);
             INSERT INTO messages(id,group_id,text) VALUES ('old','group','历史消息');
             UPDATE preferences SET selected='group',imported=1;
             PRAGMA user_version=7;",
        ).unwrap();
        drop(connection);

        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            assert_eq!(tx.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?, 8);
            let workspace = snapshot(tx, database.data_dir())?;
            assert_eq!(workspace.messages.len(), 1);
            assert_eq!(workspace.messages[0].text, "历史消息");

            send_message(tx, "group", "@DevOps @Git助手 进行提交git与发版")?;
            let jobs: Vec<(String, Option<i64>, Option<i64>)> = tx
                .prepare("SELECT agent_id, collaboration_id, collaboration_task_id FROM reply_jobs ORDER BY id")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<Result<_, _>>()?;
            // Only the first mentioned bot wakes up initially as the temporary coordinator.
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].0, "devops");
            assert!(jobs[0].1.is_some());
            assert!(jobs[0].2.is_none());
            Ok(())
        }).unwrap();
    }
}
