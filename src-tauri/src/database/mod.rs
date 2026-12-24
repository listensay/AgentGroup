mod changes;
mod maintenance;
mod mentions;
mod migrations;
mod workspace;

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use rusqlite::{Connection, Row, Transaction};
use tauri::State;

use crate::{attachments, group_naming, replies::ReplyQueue};

pub(crate) use changes::Change;
#[cfg(test)]
pub(crate) use changes::{
    apply_change, send_message, send_message_with_options,
};
pub(crate) use maintenance::WorkbenchLease;
pub(crate) use mentions::mentions;
pub(crate) use workspace::{
    Agent, Workspace, append_trait_summary, group_members, parse_agent_tags,
};

pub(crate) type DbResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(crate) struct Database {
    conn: Mutex<Connection>,
    data_dir: PathBuf,
    workbenches: maintenance::WorkbenchTracker,
    incremental_vacuum_enabled: bool,
}

impl Database {
    pub(crate) fn open(directory: &Path) -> DbResult<Self> {
        std::fs::create_dir_all(directory)?;
        let mut conn = Connection::open(directory.join("workspace.sqlite3"))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let initial_version: u32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if initial_version > migrations::CURRENT_SCHEMA_VERSION {
            return Err("数据库版本高于应用版本".into());
        }
        if initial_version == 0 {
            conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")?;
        }
        let rebuild_fk_tables = initial_version > 0 && initial_version < 15;
        if rebuild_fk_tables {
            conn.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA journal_mode = WAL;")?;
        } else {
            conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
        }

        let tx = conn.transaction()?;
        migrations::migrate(&tx, initial_version)?;
        migrations::recover_interrupted_jobs(&tx)?;
        crate::replies::recover_context_summaries(&tx)?;
        group_naming::recover(&tx)?;
        let active_agent_ids: HashSet<String> =
            collect_rows(&tx, "SELECT id FROM agents", [], |row| row.get(0))?
                .into_iter()
                .collect();
        let active_attachment_names: HashSet<String> = collect_rows(
            &tx,
            "SELECT storage_name FROM message_attachments",
            [],
            |row| row.get(0),
        )?
        .into_iter()
        .collect();
        tx.commit()?;
        if rebuild_fk_tables {
            conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        }

        let incremental_vacuum_enabled = maintenance::ensure_incremental_auto_vacuum(&conn);
        maintenance::startup_maintenance(&conn, incremental_vacuum_enabled);
        maintenance::cleanup_orphan_workbenches(directory, &active_agent_ids);
        attachments::cleanup_orphan_files(directory, &active_attachment_names);

        Ok(Self {
            conn: Mutex::new(conn),
            data_dir: directory.to_path_buf(),
            workbenches: maintenance::WorkbenchTracker::default(),
            incremental_vacuum_enabled,
        })
    }

    pub(crate) fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub(crate) fn acquire_workbench(&self, member_id: &str) -> WorkbenchLease {
        self.workbenches.acquire(&self.data_dir, member_id)
    }

    pub(crate) fn schedule_workbench_removal(&self, member_id: &str) {
        self.workbenches.schedule_removal(&self.data_dir, member_id);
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

    pub(crate) fn reclaim_space(&self) {
        if let Ok(conn) = self.conn.lock() {
            maintenance::reclaim_space(&conn, self.incremental_vacuum_enabled);
        }
    }
}

pub(super) fn collect_rows<T>(
    tx: &Transaction<'_>,
    sql: &str,
    args: impl rusqlite::Params,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    tx.prepare(sql)?.query_map(args, read)?.collect()
}

pub(super) fn changed(count: usize) -> DbResult<()> {
    if count == 0 {
        return Err("记录已不存在".into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn get_workspace(db: State<'_, Database>) -> Result<Workspace, String> {
    let mut updated = db.transaction(|tx| workspace::snapshot_raw(tx, db.data_dir()))?;
    workspace::populate_default_models(&mut updated, db.data_dir());
    Ok(updated)
}

#[tauri::command]
pub(crate) async fn save_draft(
    db: State<'_, Database>,
    group_id: String,
    text: String,
) -> Result<(), String> {
    changes::save_draft(&db, group_id, text)
}

#[tauri::command]
pub(crate) async fn change_workspace(
    db: State<'_, Database>,
    queue: State<'_, ReplyQueue>,
    change: Change,
) -> Result<Workspace, String> {
    changes::change_workspace(&db, &queue, change)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rusqlite::{Connection, Transaction, params};

    use super::{
        Agent, Change, Database, apply_change,
        changes::{save_agent, set_members},
        collect_rows, group_members,
        migrations::recover_interrupted_jobs,
        send_message,
        workspace::{snapshot, snapshot_raw},
    };
    use crate::{replies, roles::ROLES, terminal, terminal_storage};

    fn downgrade_from_v10(connection: &Connection) {
        connection
            .execute_batch(
                "DROP TABLE message_attachments;
                 ALTER TABLE messages DROP COLUMN quote_id;",
            )
            .unwrap();
    }

    fn downgrade_from_v9(connection: &Connection) {
        downgrade_from_v10(connection);
        connection
            .execute_batch("ALTER TABLE reply_terminals DROP COLUMN byte_size;")
            .unwrap();
    }

    fn downgrade_from_v8(connection: &Connection) {
        downgrade_from_v9(connection);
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
            connection
                .execute_batch(include_str!("../schema.sql"))
                .unwrap();
            downgrade_from_v8(&connection);
            connection
                .execute_batch(
                    "ALTER TABLE agents DROP COLUMN avatar; ALTER TABLE messages DROP COLUMN author_avatar;",
                )
                .unwrap();
            connection
                .execute_batch(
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
                )
                .unwrap();
            if version == 1 {
                connection
                    .execute_batch("ALTER TABLE reply_jobs DROP COLUMN task;")
                    .unwrap();
            }
            connection
                .execute_batch(
                    "ALTER TABLE messages DROP COLUMN author_model;
                     ALTER TABLE reply_jobs DROP COLUMN session_id;",
                )
                .unwrap();
            connection
                .pragma_update(None, "user_version", version)
                .unwrap();
            drop(connection);

            let database = Database::open(directory.path()).unwrap();
            database
                .transaction(|tx| {
                    assert_eq!(
                        tx.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?,
                        super::migrations::CURRENT_SCHEMA_VERSION
                    );
                    let workspace = snapshot(tx, database.data_dir())?;
                    assert_eq!(workspace.messages[0].text, "existing message");
                    assert!(workspace.messages[0].terminal_id.is_none());
                    assert_eq!(workspace.groups[0].jobs[0].status, "queued");
                    tx.execute(
                        "INSERT INTO reply_terminals(id,message_id,snapshot) VALUES (42,'request','{}')",
                        [],
                    )?;
                    assert_eq!(
                        snapshot(tx, database.data_dir())?.messages[0].terminal_id,
                        Some(42)
                    );
                    tx.execute("DELETE FROM messages WHERE id='request'", [])?;
                    assert_eq!(
                        tx.query_row("SELECT count(*) FROM reply_terminals", [], |row| {
                            row.get::<_, i64>(0)
                        })?,
                        0
                    );
                    Ok(())
                })
                .unwrap();
        }
    }

    #[test]
    fn v4_migration_renames_default_roles_and_preserves_session_id_across_interrupt_and_retry() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection
            .execute_batch(include_str!("../schema.sql"))
            .unwrap();
        downgrade_from_v8(&connection);
        connection
            .execute_batch(
                "ALTER TABLE agents DROP COLUMN avatar; ALTER TABLE messages DROP COLUMN author_avatar;",
            )
            .unwrap();
        connection
            .execute_batch(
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
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 3).unwrap();
        drop(connection);

        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                assert_eq!(
                    tx.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?,
                    super::migrations::CURRENT_SCHEMA_VERSION
                );
                let workspace = snapshot(tx, database.data_dir())?;
                assert_eq!(workspace.agents["programmer"].name, "程序");
                assert_eq!(workspace.agents["tester"].name, "测试");
                assert_eq!(workspace.groups[0].draft, "请 @程序 和 @测试 处理");
                assert_eq!(workspace.messages[1].author_name.as_deref(), Some("程序"));
                assert_eq!(workspace.messages[2].author_name.as_deref(), Some("测试"));
                assert!(workspace.messages[1].author_model.is_none());

                tx.execute(
                    "UPDATE reply_jobs SET status='running', error=NULL, session_id='sess-123' WHERE id=7",
                    [],
                )?;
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
            })
            .unwrap();
    }

    #[test]
    fn removing_pause_preserves_queued_jobs_and_terminal_history() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection
            .execute_batch(include_str!("../schema.sql"))
            .unwrap();
        downgrade_from_v8(&connection);
        connection
            .execute_batch(
                "ALTER TABLE agents DROP COLUMN avatar; ALTER TABLE messages DROP COLUMN author_avatar;",
            )
            .unwrap();
        connection
            .execute_batch(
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
            )
            .unwrap();
        drop(connection);

        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                assert_eq!(
                    tx.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?,
                    super::migrations::CURRENT_SCHEMA_VERSION
                );
                assert!(!tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('chat_groups') WHERE name='paused')",
                    [],
                    |row| row.get::<_, bool>(0),
                )?);
                let workspace = snapshot(tx, database.data_dir())?;
                assert_eq!(workspace.groups[0].draft, "草稿");
                assert_eq!(workspace.groups[0].members, ["member"]);
                assert_eq!(workspace.groups[0].jobs[0].id, 9);
                assert_eq!(workspace.groups[0].jobs[0].status, "queued");
                assert_eq!(
                    workspace
                        .messages
                        .iter()
                        .map(|message| message.id.as_str())
                        .collect::<Vec<_>>(),
                    ["request", "reply"]
                );
                assert_eq!(workspace.messages[1].reply_to.as_deref(), Some("request"));
                assert_eq!(workspace.messages[1].terminal_id, Some(8));
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn snapshots_keep_reply_order_and_request_links_when_timestamps_differ() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('project','Project','/project')",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','Group')",
                    [],
                )?;
                tx.execute_batch(
                    "INSERT INTO messages(id,group_id,reply_to,author_id,author_name,text,at) VALUES
                         ('request','group',NULL,NULL,NULL,'需求',400),
                         ('plan','group','request','planner','策划','计划',300),
                         ('art','group','request','artist','美术','素材',200),
                         ('code','group','request','programmer','程序','实现',100);
                     UPDATE preferences SET selected='group';",
                )?;
                let workspace = snapshot(tx, database.data_dir())?;
                assert_eq!(
                    workspace
                        .messages
                        .iter()
                        .map(|message| message.id.as_str())
                        .collect::<Vec<_>>(),
                    ["request", "plan", "art", "code"]
                );
                assert!(workspace.messages[0].reply_to.is_none());
                assert!(
                    workspace.messages[1..]
                        .iter()
                        .all(|message| message.reply_to.as_deref() == Some("request"))
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn new_groups_include_custom_bots_and_only_queue_planner_by_default() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute(
                    "INSERT INTO agents(id,name,role,cli) VALUES ('custom','文案','文案撰写','codex')",
                    [],
                )?;
                apply_change(
                    tx,
                    Change::SaveGroup {
                        id: None,
                        project_id: Some("project".into()),
                        name: "Group".into(),
                        topic: "  修改首页文字  ".into(),
                        members: None,
                        worktree: None,
                    },
                )?;
                let workspace = snapshot(tx, database.data_dir())?;
                assert_eq!(
                    workspace.groups[0].members,
                    ["planner", "artist", "programmer", "tester", "custom"]
                );
                assert_eq!(workspace.groups[0].name, "修改首页文字");
                assert_eq!(workspace.groups[0].topic, "修改首页文字");
                assert_eq!(workspace.messages[0].text, "修改首页文字");
                assert_eq!(workspace.groups[0].jobs.len(), 1);
                assert_eq!(workspace.groups[0].jobs[0].agent_id, "planner");
                assert_eq!(
                    tx.query_row("SELECT requirement FROM group_naming_jobs", [], |row| {
                        row.get::<_, String>(0)
                    })?,
                    "修改首页文字"
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn first_message_only_addresses_selected_bots() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('project','Project',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                apply_change(
                    tx,
                    Change::SaveGroup {
                        id: None,
                        project_id: Some("project".into()),
                        name: String::new(),
                        topic: "@美术 @程序 调整首页布局".into(),
                        members: Some(vec!["planner".into(), "programmer".into()]),
                        worktree: None,
                    },
                )?;
                let workspace = snapshot(tx, database.data_dir())?;
                let group = &workspace.groups[0];
                assert_eq!(group.members, ["planner", "programmer"]);
                assert_eq!(group.jobs.len(), 1);
                assert_eq!(group.jobs[0].agent_id, "programmer");
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn v5_migration_adds_assistant_without_restoring_deleted_work_members() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection
            .execute_batch(include_str!("../schema.sql"))
            .unwrap();
        downgrade_from_v8(&connection);
        connection
            .execute_batch(
                "ALTER TABLE agents DROP COLUMN avatar; ALTER TABLE messages DROP COLUMN author_avatar;",
            )
            .unwrap();
        connection
            .execute_batch(
                "DROP TABLE group_naming_jobs;
                 INSERT INTO agents(id,name,role,cli) VALUES ('custom','群助手AI','内容编辑','codex');
                 INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
                 INSERT INTO chat_groups(id,project_id,name,topic) VALUES ('group','project','已有群名','已有需求');
                 PRAGMA user_version=5;",
            )
            .unwrap();
        drop(connection);
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                let workspace = snapshot(tx, database.data_dir())?;
                assert_eq!(workspace.agents.len(), 2);
                assert_eq!(workspace.agents["assistant"].name, "群助手AI（默认）");
                assert_eq!(workspace.agents["custom"].name, "群助手AI");
                assert!(!workspace.agents.contains_key("planner"));
                assert_eq!(workspace.groups[0].name, "已有群名");
                assert_eq!(
                    tx.query_row("SELECT count(*) FROM group_naming_jobs", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    0
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn default_and_selected_avatars_survive_reopening() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        let defaults = database
            .transaction(|tx| {
                let workspace = snapshot(tx, database.data_dir())?;
                assert_eq!(workspace.agents.len(), ROLES.len());
                assert!(workspace.agents.values().all(|agent| {
                    agent
                        .avatar
                        .is_some_and(|avatar| (1..=100).contains(&avatar))
                }));
                let avatars: HashMap<_, _> = workspace
                    .agents
                    .into_iter()
                    .map(|(id, agent)| (id, agent.avatar))
                    .collect();
                let profile = |avatar| Agent {
                    name: "新 Bot".into(),
                    role: "代码实现".into(),
                    cli: "codex".into(),
                    model: None,
                    default_model: None,
                    collapsed: false,
                    enabled: true,
                    position: 0,
                    strengths: Vec::new(),
                    taboos: Vec::new(),
                    avatar,
                };
                save_agent(tx, None, profile(Some(100)))?;
                let id: String =
                    tx.query_row("SELECT id FROM agents WHERE name='新 Bot'", [], |row| {
                        row.get(0)
                    })?;
                save_agent(tx, Some(id.clone()), profile(Some(1)))?;
                save_agent(tx, Some(id.clone()), profile(None))?;
                assert_eq!(snapshot(tx, database.data_dir())?.agents[&id].avatar, Some(1));
                assert!(save_agent(tx, Some(id.clone()), profile(Some(0))).is_err());
                assert!(save_agent(tx, Some(id.clone()), profile(Some(101))).is_err());
                assert_eq!(snapshot(tx, database.data_dir())?.agents[&id].avatar, Some(1));
                Ok((avatars, id))
            })
            .unwrap();
        drop(database);
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                let workspace = snapshot(tx, database.data_dir())?;
                for (id, avatar) in defaults.0 {
                    assert_eq!(workspace.agents[&id].avatar, avatar);
                }
                assert_eq!(workspace.agents[&defaults.1].avatar, Some(1));
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn v6_avatar_migration_preserves_workspace_and_deleted_author_history() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection
            .execute_batch(include_str!("../schema.sql"))
            .unwrap();
        downgrade_from_v8(&connection);
        connection
            .execute_batch(
                "ALTER TABLE agents DROP COLUMN avatar;
                 ALTER TABLE messages DROP COLUMN author_avatar;
                 INSERT INTO agents(id,name,role,cli,model) VALUES ('custom','自定义 Bot','代码实现','codex','custom-model');
                 INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
                 INSERT INTO chat_groups(id,project_id,name,draft) VALUES ('group','project','群组','已有草稿');
                 INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','custom',0);
                 INSERT INTO messages(id,group_id,author_id,author_name,text) VALUES ('reply','group','custom','自定义 Bot','已有回复');
                 UPDATE preferences SET selected='group',imported=1;
                 PRAGMA user_version=6;",
            )
            .unwrap();
        drop(connection);
        let database = Database::open(directory.path()).unwrap();
        let avatar = database
            .transaction(|tx| {
                let workspace = snapshot(tx, database.data_dir())?;
                assert_eq!(workspace.agents.len(), 1);
                let agent = &workspace.agents["custom"];
                assert_eq!(agent.name, "自定义 Bot");
                assert_eq!(agent.model.as_deref(), Some("custom-model"));
                assert_eq!(workspace.groups[0].draft, "已有草稿");
                assert_eq!(workspace.groups[0].members, ["custom"]);
                assert!(
                    agent
                        .avatar
                        .is_some_and(|avatar| (1..=100).contains(&avatar))
                );
                assert_eq!(workspace.messages[0].author_avatar, agent.avatar);
                let avatar = agent.avatar;
                tx.execute("DELETE FROM agents WHERE id='custom'", [])?;
                let message = &snapshot(tx, database.data_dir())?.messages[0];
                assert!(message.author_id.is_none());
                assert_eq!(message.author_avatar, avatar);
                Ok(avatar)
            })
            .unwrap();
        drop(database);
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                assert_eq!(
                    snapshot(tx, database.data_dir())?.messages[0].author_avatar,
                    avatar
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn user_requests_queue_only_addressed_members_or_one_default_recipient() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('project','项目',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute(
                    "INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','群组')",
                    [],
                )?;
                set_members(
                    tx,
                    "group",
                    &[
                        "artist".into(),
                        "programmer".into(),
                        "planner".into(),
                        "tester".into(),
                        "assistant".into(),
                    ],
                )?;
                send_message(tx, "group", "修改首页文字")?;
                let recipients = |tx: &Transaction<'_>| -> rusqlite::Result<Vec<String>> {
                    tx.prepare("SELECT agent_id FROM reply_jobs ORDER BY id")?
                        .query_map([], |row| row.get(0))?
                        .collect()
                };
                assert_eq!(recipients(tx)?, ["planner"]);
                tx.execute("DELETE FROM reply_jobs", [])?;
                send_message(tx, "group", "@程序 修改首页文字")?;
                assert_eq!(recipients(tx)?, ["programmer"]);
                tx.execute("DELETE FROM reply_jobs", [])?;
                set_members(
                    tx,
                    "group",
                    &["programmer".into(), "artist".into(), "tester".into()],
                )?;
                send_message(tx, "group", "修改文字")?;
                assert_eq!(recipients(tx)?, ["programmer"]);
                tx.execute("DELETE FROM reply_jobs", [])?;
                set_members(tx, "group", &["assistant".into()])?;
                send_message(tx, "group", "修改文字")?;
                assert!(recipients(tx)?.is_empty());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn editing_group_cancels_naming_only_when_name_or_requirement_changes() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('project','项目',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                apply_change(
                    tx,
                    Change::SaveGroup {
                        id: None,
                        project_id: Some("project".into()),
                        name: String::new(),
                        topic: "修改首页文字".into(),
                        members: None,
                        worktree: None,
                    },
                )?;
                let id = snapshot(tx, database.data_dir())?.groups[0].id.clone();
                apply_change(
                    tx,
                    Change::SaveGroup {
                        id: Some(id.clone()),
                        project_id: Some("project".into()),
                        name: "修改首页文字".into(),
                        topic: "修改首页文字".into(),
                        members: Some(vec!["planner".into(), "programmer".into()]),
                        worktree: None,
                    },
                )?;
                assert_eq!(
                    tx.query_row("SELECT count(*) FROM group_naming_jobs", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    1
                );
                apply_change(
                    tx,
                    Change::SaveGroup {
                        id: Some(id),
                        project_id: Some("project".into()),
                        name: "自定义群名".into(),
                        topic: "修改首页文字".into(),
                        members: None,
                        worktree: None,
                    },
                )?;
                assert_eq!(
                    tx.query_row("SELECT count(*) FROM group_naming_jobs", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    0
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn adding_members_preserves_group_state_and_tasks_and_enables_mentions() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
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
                expected["groups"][0]["members"] =
                    serde_json::json!(["artist", "planner", "programmer", "tester"]);
                for _ in 0..2 {
                    apply_change(
                        tx,
                        Change::AddGroupMembers {
                            id: "group".into(),
                            members: vec![
                                "planner".into(),
                                "programmer".into(),
                                "programmer".into(),
                                "assistant".into(),
                                "tester".into(),
                            ],
                        },
                    )?;
                    assert_eq!(
                        serde_json::to_value(snapshot(tx, database.data_dir())?)?,
                        expected
                    );
                    assert_eq!(
                        collect_rows(
                            tx,
                            "SELECT position FROM group_members WHERE group_id='group' ORDER BY position",
                            [],
                            |row| row.get::<_, i64>(0),
                        )?,
                        [2, 5, 6, 7]
                    );
                    assert_eq!(
                        tx.query_row(
                            "SELECT status FROM group_naming_jobs WHERE id=8",
                            [],
                            |row| row.get::<_, String>(0),
                        )?,
                        "running"
                    );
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
            })
            .unwrap();
    }

    #[test]
    fn adding_a_missing_member_rolls_back_and_can_be_retried() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
                     INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','群组');
                     INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','planner',0);",
                )?;
                Ok(())
            })
            .unwrap();
        assert!(
            database
                .transaction(|tx| apply_change(
                    tx,
                    Change::AddGroupMembers {
                        id: "group".into(),
                        members: vec!["programmer".into(), "deleted-member".into()],
                    },
                ))
                .is_err()
        );
        database
            .transaction(|tx| {
                assert_eq!(
                    group_members(tx, "group")?
                        .iter()
                        .map(|(id, _)| id.as_str())
                        .collect::<Vec<_>>(),
                    ["planner"]
                );
                apply_change(
                    tx,
                    Change::AddGroupMembers {
                        id: "group".into(),
                        members: vec!["programmer".into()],
                    },
                )?;
                assert_eq!(
                    group_members(tx, "group")?
                        .iter()
                        .map(|(id, _)| id.as_str())
                        .collect::<Vec<_>>(),
                    ["planner", "programmer"]
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn adding_members_supports_empty_groups_and_rejects_deleted_groups() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
                     INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','群组');",
                )?;
                let change: Change = serde_json::from_value(serde_json::json!({
                    "type": "addGroupMembers", "id": "group", "members": ["assistant", "tester"],
                }))?;
                apply_change(tx, change)?;
                assert_eq!(
                    group_members(tx, "group")?,
                    [("tester".into(), "测试".into())]
                );
                tx.execute("DELETE FROM chat_groups WHERE id='group'", [])?;
                Ok(())
            })
            .unwrap();
        let error = database
            .transaction(|tx| {
                apply_change(
                    tx,
                    Change::AddGroupMembers {
                        id: "group".into(),
                        members: vec![],
                    },
                )
            })
            .unwrap_err();
        assert_eq!(error, "群组已不存在");
    }

    #[test]
    fn v13_preserves_sessions_and_projects_recovery_actions_without_sending_ids() -> super::DbResult<()> {
        let dir = tempfile::tempdir()?;
        let connection = Connection::open(dir.path().join("workspace.sqlite3"))?;
        let schema = include_str!("../schema.sql").replace(
            "cli TEXT NOT NULL DEFAULT 'codex' CHECK (length(trim(cli)) > 0)",
            "cli TEXT NOT NULL CHECK (cli IN ('codex', 'claude', 'agy'))",
        );
        connection.execute_batch(&schema)?;
        connection.execute_batch(
            "DROP INDEX jobs_retry_due;
             ALTER TABLE reply_jobs DROP COLUMN retry_count;
             ALTER TABLE reply_jobs DROP COLUMN retry_at;
             ALTER TABLE reply_jobs DROP COLUMN pause_reason;
             INSERT INTO projects(id,name,path) VALUES ('p','项目','/repo');
             INSERT INTO chat_groups(id,project_id,name) VALUES ('g','p','协作');
             INSERT INTO agents(id,name,role,cli) VALUES ('a','美术','设计','agy'),('b','测试','验收','claude');
             INSERT INTO group_members VALUES ('g','a',0),('g','b',1);
             INSERT INTO messages(id,group_id,text) VALUES ('m1','g','设计'),('m2','g','排查');
             INSERT INTO reply_jobs(id,group_id,agent_id,message_id,status,error,session_id,session_dir) VALUES
             (1,'g','a','m1','running',NULL,'agy:private-123','/repo'),
             (2,'g','b','m1','queued',NULL,NULL,NULL),
             (3,'g','b','m2','failed','执行已中断','claude:private-456','/repo');
             PRAGMA user_version=13;",
        )?;
        drop(connection);
        let db = Database::open(dir.path())?;
        db.transaction(|tx| {
            assert_eq!(tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get::<_, i64>(0))?, 0);
            let read = || -> super::DbResult<serde_json::Value> {
                Ok(serde_json::to_value(snapshot_raw(tx, db.data_dir())?)?)
            };
            let workspace = read()?;
            assert_eq!(workspace["agents"]["b"]["cli"], "claude");
            assert_eq!(workspace["cliTools"].as_array().unwrap().len(), crate::cli::ADAPTERS.len());
            assert!(!workspace.to_string().contains("private-"));
            let jobs = &workspace["groups"][0]["jobs"];
            assert_eq!(jobs[0]["status"], "interrupted");
            assert_eq!(jobs[0]["canResume"], true);
            assert_eq!(jobs[1]["status"], "waiting");
            assert_eq!(jobs[2]["status"], "interrupted");
            tx.execute("UPDATE reply_jobs SET status='queued',pause_reason=NULL,retry_at=123456,retry_count=2 WHERE id=3", [])?;
            let retry = &read()?["groups"][0]["jobs"][2];
            assert_eq!(retry["status"], "retrying");
            assert_eq!(retry["retryCount"], 2);
            assert_eq!(retry["retryAt"], 123456);
            apply_change(tx, serde_json::from_str(r#"{"type":"cancelRetry","id":3}"#)?)?;
            assert_eq!(read()?["groups"][0]["jobs"][2]["status"], "interrupted");
            tx.execute("UPDATE agents SET cli='agy' WHERE id='b'", [])?;
            let stale = &read()?["groups"][0]["jobs"][2];
            assert_eq!(stale["hasSession"], true);
            assert_eq!(stale["canResume"], false);
            apply_change(tx, serde_json::from_str(r#"{"type":"restartJob","id":3}"#)?)?;
            let fresh = &read()?["groups"][0]["jobs"][2];
            assert_eq!(fresh["status"], "queued");
            assert_eq!(fresh["hasSession"], false);
            assert_eq!(fresh["retryCount"], 0);
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn interrupted_job_stops_queued_jobs_for_the_same_request() {
        let mut connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE messages(id TEXT PRIMARY KEY, reply_to TEXT);
                 CREATE TABLE reply_jobs(id INTEGER PRIMARY KEY, message_id TEXT, status TEXT, error TEXT,
                                         pause_reason TEXT, retry_at INTEGER);
                 INSERT INTO messages VALUES ('request',NULL),('reply','request'),('other',NULL);
                 INSERT INTO reply_jobs(id,message_id,status,error) VALUES
                     (1,'reply','running',NULL),
                     (2,'reply','queued',NULL),
                     (3,'other','queued',NULL);",
            )
            .unwrap();
        let tx = connection.transaction().unwrap();

        recover_interrupted_jobs(&tx).unwrap();

        let status = |id| {
            tx.query_row("SELECT status FROM reply_jobs WHERE id=?", [id], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
        };
        assert_eq!(status(1), "failed");
        assert_eq!(status(2), "failed");
        assert_eq!(status(3), "queued");

        tx.execute(
            "UPDATE reply_jobs SET status='queued',error=NULL WHERE id=1",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO reply_jobs(id,message_id,status,error) VALUES (4,'reply','queued',NULL)",
            [],
        )
        .unwrap();
        replies::stop_blocked_jobs(&tx).unwrap();
        assert_eq!(status(4), "queued");
    }

    #[test]
    fn v7_collaboration_migration_preserves_existing_workspace_and_enables_multi_bot_mode() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection
            .execute_batch(include_str!("../schema.sql"))
            .unwrap();
        downgrade_from_v8(&connection);
        connection
            .execute_batch(
                "INSERT INTO agents(id,name,role,cli,avatar) VALUES
                     ('git','Git助手','版本控制、代码提交、分支管理','codex',10),
                     ('devops','DevOps','构建、部署、版本发布','codex',20);
                 INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
                 INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','发布群');
                 INSERT INTO group_members(group_id,agent_id,position) VALUES ('group','git',0),('group','devops',1);
                 INSERT INTO messages(id,group_id,text) VALUES ('old','group','历史消息');
                 UPDATE preferences SET selected='group',imported=1;
                 PRAGMA user_version=7;",
            )
            .unwrap();
        drop(connection);

        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                assert_eq!(
                    tx.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?,
                    super::migrations::CURRENT_SCHEMA_VERSION
                );
                let workspace = snapshot(tx, database.data_dir())?;
                assert_eq!(workspace.messages.len(), 1);
                assert_eq!(workspace.messages[0].text, "历史消息");

                send_message(tx, "group", "@DevOps @Git助手 进行提交git与发版")?;
                let jobs: Vec<(String, Option<i64>, Option<i64>)> = tx
                    .prepare(
                        "SELECT agent_id, collaboration_id, collaboration_task_id FROM reply_jobs ORDER BY id",
                    )?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<Result<_, _>>()?;
                assert_eq!(jobs.len(), 1);
                assert_eq!(jobs[0].0, "devops");
                assert!(jobs[0].1.is_some());
                assert!(jobs[0].2.is_none());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn v8_to_v9_migration_backfills_byte_size_enables_incremental_vacuum_and_decodes_legacy_json() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection
            .execute_batch(include_str!("../schema.sql"))
            .unwrap();
        downgrade_from_v9(&connection);
        let legacy_json = serde_json::json!({
            "frames": [{ "sequence": 1, "data": [111, 107], "cols": 80, "rows": 24, "closed": true }],
            "sequence": 1,
            "closed": true
        })
        .to_string();
        connection
            .execute_batch(
                "INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
                 INSERT INTO agents(id,name,role,cli,avatar) VALUES ('member','成员','开发','codex',1);
                 INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','群组');
                 INSERT INTO messages(id,group_id,text) VALUES ('msg1','group','中文内容'), ('msg2','group','第二条');
                 PRAGMA user_version = 8;",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO reply_terminals(id,message_id,snapshot) VALUES (10,'msg1',?)",
                [&legacy_json],
            )
            .unwrap();
        drop(connection);

        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                assert_eq!(
                    tx.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?,
                    super::migrations::CURRENT_SCHEMA_VERSION
                );
                assert_eq!(
                    tx.query_row("PRAGMA auto_vacuum", [], |row| row.get::<_, i64>(0))?,
                    2
                );
                let byte_size: i64 = tx.query_row(
                    "SELECT byte_size FROM reply_terminals WHERE id=10",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(byte_size as usize, legacy_json.len());
                let decoded = terminal::saved_snapshot(tx, 10)?.unwrap();
                assert_eq!(decoded.frames[0].data, b"ok");
                assert!(decoded.closed);

                let evicted = terminal_storage::enforce_retention(tx, 1, 1)?;
                assert_eq!(evicted, 1);
                assert!(terminal::saved_snapshot(tx, 10)?.is_none());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn failed_vacuum_conversion_retries_without_a_schema_upgrade() {
        let directory = tempfile::tempdir().unwrap();
        let mut connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection
            .execute_batch("PRAGMA auto_vacuum = NONE;")
            .unwrap();
        connection
            .execute_batch(include_str!("../schema.sql"))
            .unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute(
            "INSERT INTO projects(id,name,path) VALUES ('p','项目','/project')",
            [],
        )
        .unwrap();
        assert!(!super::maintenance::ensure_incremental_auto_vacuum(&tx));
        tx.commit().unwrap();
        assert_eq!(
            connection
                .query_row("PRAGMA auto_vacuum", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        drop(connection);

        let database = Database::open(directory.path()).unwrap();
        assert!(database.incremental_vacuum_enabled);
        database
            .transaction(|tx| {
                assert_eq!(
                    tx.query_row("PRAGMA auto_vacuum", [], |row| row.get::<_, i64>(0))?,
                    2
                );
                let name: String =
                    tx.query_row("SELECT name FROM projects WHERE id='p'", [], |row| {
                        row.get(0)
                    })?;
                assert_eq!(name, "项目");
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn workbench_removal_waits_for_the_last_concurrent_lease() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        let path = directory.path().join("workbenches/planner");
        crate::workbench::Workbench::open(path.join("agy"), "agy").unwrap();
        let running = database.acquire_workbench("planner");
        std::thread::scope(|scope| {
            let probe = database.acquire_workbench("planner");
            database.schedule_workbench_removal("planner");
            let worker = scope.spawn(move || drop(probe));
            database.schedule_workbench_removal("planner");
            worker.join().unwrap();
            assert!(path.is_dir());
        });
        drop(running);
        assert!(!path.exists());
    }

    #[test]
    fn orphan_workbench_cleanup_only_removes_inactive_valid_directories() {
        let directory = tempfile::tempdir().unwrap();
        let workbenches = directory.path().join("workbenches");
        let orphan_id = "0123456789abcdef0123456789abcdef";
        let unconfirmed_hex_id = "fedcba9876543210fedcba9876543210";

        std::fs::create_dir_all(workbenches.join("planner/codex/.codex")).unwrap();
        std::fs::create_dir_all(workbenches.join("planner/codex/.agents/skills")).unwrap();
        std::fs::write(workbenches.join("planner/codex/.codex/config.toml"), "").unwrap();

        std::fs::create_dir_all(workbenches.join(orphan_id).join("codex/.codex")).unwrap();
        std::fs::create_dir_all(workbenches.join(orphan_id).join("codex/.agents/skills")).unwrap();
        std::fs::write(
            workbenches.join(orphan_id).join("codex/.codex/config.toml"),
            "",
        )
        .unwrap();

        std::fs::create_dir_all(workbenches.join("backup/codex/.codex")).unwrap();
        std::fs::create_dir_all(workbenches.join("backup/codex/.agents/skills")).unwrap();
        std::fs::write(workbenches.join("backup/codex/.codex/config.toml"), "").unwrap();

        std::fs::create_dir_all(workbenches.join(unconfirmed_hex_id).join("codex")).unwrap();
        std::fs::create_dir_all(workbenches.join("keep-invalid-name")).unwrap();
        std::fs::write(workbenches.join("plainfile"), b"data").unwrap();

        #[cfg(unix)]
        {
            let outside = directory.path().join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, workbenches.join("symlinked123")).unwrap();
        }

        let database = Database::open(directory.path()).unwrap();
        assert!(workbenches.join("planner").is_dir());
        assert!(!workbenches.join(orphan_id).exists());
        assert!(workbenches.join("backup").is_dir());
        assert!(workbenches.join(unconfirmed_hex_id).is_dir());
        assert!(workbenches.join("keep-invalid-name").is_dir());
        assert!(workbenches.join("plainfile").is_file());

        #[cfg(unix)]
        {
            assert!(workbenches.join("symlinked123").symlink_metadata().is_ok());
            assert!(directory.path().join("outside").is_dir());
        }

        let workspace = database
            .transaction(|tx| snapshot_raw(tx, database.data_dir()))
            .unwrap();
        assert!(workspace.selected.is_none());
        assert!(workspace.messages.is_empty());

        let lease = database.acquire_workbench("planner");
        database.schedule_workbench_removal("planner");
        assert!(workbenches.join("planner").is_dir());
        drop(lease);
        assert!(!workbenches.join("planner").exists());
    }

    #[test]
    fn v9_to_v10_migration_supports_quote_replies_and_image_attachments() {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open(directory.path().join("workspace.sqlite3")).unwrap();
        connection
            .execute_batch(include_str!("../schema.sql"))
            .unwrap();
        downgrade_from_v10(&connection);
        connection
            .execute_batch(
                "INSERT INTO projects(id,name,path) VALUES ('project','项目','/project');
                 INSERT INTO agents(id,name,role,cli,avatar) VALUES
                   ('planner','策划','需求规划','codex',1),
                   ('programmer','程序','代码实现','codex',2);
                 INSERT INTO chat_groups(id,project_id,name) VALUES ('group','project','群组');
                 INSERT INTO group_members(group_id,agent_id,position) VALUES
                   ('group','planner',0),
                   ('group','programmer',1);
                 INSERT INTO messages(id,group_id,author_id,author_name,text) VALUES
                   ('reply1','group','programmer','程序','旧方案说明');
                 UPDATE preferences SET selected='group',imported=1;
                 PRAGMA user_version = 9;",
            )
            .unwrap();
        drop(connection);

        let png = [
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        let staged = crate::attachments::save_bytes(directory.path(), "error.png", Some("image/png"), &png).unwrap();

        let database = Database::open(directory.path()).unwrap();
        // Re-save because startup orphan cleanup removes unreferenced files before message commit.
        let staged = crate::attachments::save_bytes(directory.path(), &staged.name, Some("image/png"), &png).unwrap();
        database
            .transaction(|tx| {
                assert_eq!(
                    tx.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))?,
                    super::migrations::CURRENT_SCHEMA_VERSION
                );
                super::changes::send_message_with_options(
                    tx,
                    Some(database.data_dir()),
                    "group",
                    "",
                    &[staged.clone()],
                    Some("reply1"),
                )?;
                let workspace = snapshot(tx, database.data_dir())?;
                assert_eq!(workspace.messages.len(), 2);
                let sent = &workspace.messages[1];
                assert_eq!(sent.text, "[图片]");
                assert_eq!(sent.quote_id.as_deref(), Some("reply1"));
                assert_eq!(sent.attachments.len(), 1);
                assert_eq!(sent.attachments[0].name, "error.png");
                // Quoting programmer without @mention routes to programmer instead of planner.
                assert_eq!(workspace.groups[0].jobs.len(), 1);
                assert_eq!(workspace.groups[0].jobs[0].agent_id, "programmer");
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn snapshot_includes_selected_group_collaborations_and_job_links() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('proj','项目',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute_batch(
                    "INSERT INTO chat_groups(id,project_id,name,topic) VALUES
                       ('grp1','proj','协作群','搭建任务看板'),
                       ('grp2','proj','空闲群','无协作');
                     INSERT INTO group_members(group_id,agent_id,position) VALUES
                       ('grp1','planner',0),
                       ('grp1','programmer',1),
                       ('grp2','planner',0);
                     INSERT INTO messages(id,group_id,text) VALUES
                       ('req1','grp1','@策划 @程序 实现并验证任务看板');
                     INSERT INTO messages(id,group_id,reply_to,author_id,author_name,text) VALUES
                       ('res1','grp1','req1','planner','策划','已完成方案拆解');
                     UPDATE preferences SET selected='grp1';",
                )?;
                let collab_id = crate::collaboration::create_collaboration(
                    tx,
                    "grp1",
                    "req1",
                    &["planner".into(), "programmer".into()],
                )?;
                tx.execute(
                    "DELETE FROM reply_jobs WHERE collaboration_id=?",
                    [collab_id],
                )?;
                tx.execute(
                    "UPDATE collaborations SET status='active', rework_count=1, continuation_note='补充依赖展示' WHERE id=?",
                    [collab_id],
                )?;
                let first_task_id: i64 = tx.query_row(
                    "INSERT INTO collaboration_tasks
                        (collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,result_message_id,result_summary,attempt,created_by,position)
                     VALUES (?,'T1','planner','策划','拆解任务','拆解任务详情','[]','completed','res1','拆解完成',1,'planner',0)
                     RETURNING id",
                    [collab_id],
                    |row| row.get(0),
                )?;
                let second_task_id: i64 = tx.query_row(
                    "INSERT INTO collaboration_tasks
                        (collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,error,last_error,attempt,created_by,position)
                     VALUES (?,'R1','programmer','程序','返工修复','修复依赖排序','[\"T1\"]','running',NULL,'上次失败记录',2,'planner',1)
                     RETURNING id",
                    [collab_id],
                    |row| row.get(0),
                )?;
                tx.execute(
                    "INSERT INTO reply_jobs(group_id,agent_id,message_id,status,collaboration_id,collaboration_task_id)
                     VALUES ('grp1','programmer','req1','running',?,?)",
                    params![collab_id, second_task_id],
                )?;

                let workspace = snapshot_raw(tx, database.data_dir())?;
                assert_eq!(workspace.collaborations.len(), 1);
                let collab = &workspace.collaborations[0];
                assert_eq!(collab.id, collab_id);
                assert_eq!(collab.group_id, "grp1");
                assert_eq!(collab.request_id, "req1");
                assert_eq!(collab.anchor_message_id, "req1");
                assert_eq!(collab.coordinator_id.as_deref(), Some("planner"));
                assert_eq!(collab.participants, vec!["planner", "programmer"]);
                assert_eq!(collab.status, "active");
                assert_eq!(collab.rework_count, 1);
                assert_eq!(collab.continuation_note.as_deref(), Some("补充依赖展示"));
                assert!(collab.updated_at > 0);
                assert_eq!(collab.tasks.len(), 2);
                assert_eq!(collab.tasks[0].id, first_task_id);
                assert_eq!(collab.tasks[0].task_key, "T1");
                assert_eq!(collab.tasks[0].result_message_id.as_deref(), Some("res1"));
                assert_eq!(collab.tasks[0].result_summary.as_deref(), Some("拆解完成"));
                assert_eq!(collab.tasks[1].id, second_task_id);
                assert_eq!(collab.tasks[1].depends_on, vec!["T1"]);
                assert_eq!(collab.tasks[1].last_error.as_deref(), Some("上次失败记录"));
                assert_eq!(collab.tasks[1].attempt, 2);

                let group_one = workspace
                    .groups
                    .iter()
                    .find(|entry| entry.id == "grp1")
                    .unwrap();
                assert_eq!(group_one.jobs.len(), 1);
                assert_eq!(group_one.jobs[0].collaboration_id, Some(collab_id));
                assert_eq!(group_one.jobs[0].collaboration_task_id, Some(second_task_id));

                let serialized = serde_json::to_value(&workspace)?;
                assert_eq!(serialized["collaborations"][0]["reworkCount"], 1);
                assert_eq!(serialized["collaborations"][0]["tasks"][1]["taskKey"], "R1");
                assert_eq!(
                    serialized["collaborations"][0]["tasks"][1]["dependsOn"][0],
                    "T1"
                );

                apply_change(tx, Change::SelectGroup { id: "grp2".into() })?;
                let switched = snapshot_raw(tx, database.data_dir())?;
                assert!(switched.collaborations.is_empty());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn cancel_collaboration_change_cancels_round_and_prevents_continuation_resume() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('proj','项目',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute_batch(
                    "INSERT INTO chat_groups(id,project_id,name) VALUES ('grp','proj','协作群');
                     INSERT INTO group_members(group_id,agent_id,position) VALUES
                       ('grp','planner',0),
                       ('grp','programmer',1);
                     INSERT INTO messages(id,group_id,text) VALUES
                       ('req1','grp','@策划 @程序 联调接口');
                     UPDATE preferences SET selected='grp';",
                )?;
                let collab_id = crate::collaboration::create_collaboration(
                    tx,
                    "grp",
                    "req1",
                    &["planner".into(), "programmer".into()],
                )?;
                tx.execute(
                    "UPDATE collaborations SET status='failed' WHERE id=?",
                    [collab_id],
                )?;
                tx.execute(
                    "INSERT INTO collaboration_tasks
                        (collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,error,last_error,position)
                     VALUES
                        (?,'T1','planner','策划','接口设计','设计','[]','completed',NULL,NULL,0),
                        (?,'T2','programmer','程序','接口实现','实现','[\"T1\"]','failed','编译错误','编译错误',1)",
                    params![collab_id, collab_id],
                )?;

                let change: Change = serde_json::from_str(&format!(
                    r#"{{"type":"cancelCollaboration","id":{collab_id}}}"#
                ))?;
                apply_change(tx, change)?;

                let workspace = snapshot_raw(tx, database.data_dir())?;
                assert_eq!(workspace.collaborations[0].status, "cancelled");
                assert_eq!(workspace.collaborations[0].tasks[0].status, "completed");
                assert_eq!(workspace.collaborations[0].tasks[1].status, "cancelled");
                assert_eq!(workspace.collaborations[0].tasks[1].error, None);
                assert_eq!(
                    workspace.collaborations[0].tasks[1].last_error.as_deref(),
                    Some("编译错误")
                );
                assert!(workspace.groups[0].jobs.is_empty());

                send_message(tx, "grp", "继续")?;
                let after_follow_up = snapshot_raw(tx, database.data_dir())?;
                assert_eq!(after_follow_up.collaborations[0].status, "cancelled");
                assert_eq!(after_follow_up.groups[0].jobs.len(), 1);
                assert_eq!(after_follow_up.groups[0].jobs[0].collaboration_id, None);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn bot_session_creates_single_bot_chat_and_queues_naming_on_first_message() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                apply_change(
                    tx,
                    Change::CollapseAgent {
                        id: "programmer".into(),
                        collapsed: true,
                    },
                )?;
                let before = snapshot_raw(tx, database.data_dir())?;
                assert!(before.agents["programmer"].collapsed);

                apply_change(
                    tx,
                    Change::CreateBotGroup {
                        agent_id: "programmer".into(),
                    },
                )?;
                let created = snapshot_raw(tx, database.data_dir())?;
                assert!(!created.agents["programmer"].collapsed);
                assert_eq!(created.groups.len(), 1);
                let session = &created.groups[0];
                assert_eq!(session.project_id, None);
                assert_eq!(session.bot_id.as_deref(), Some("programmer"));
                assert_eq!(session.name, "新会话");
                assert_eq!(session.topic, "");
                assert_eq!(session.members, ["programmer"]);
                assert_eq!(created.selected.as_deref(), Some(session.id.as_str()));

                let reject = apply_change(
                    tx,
                    Change::AddGroupMembers {
                        id: session.id.clone(),
                        members: vec!["tester".into()],
                    },
                );
                assert!(reject.is_err());

                apply_change(
                    tx,
                    Change::SendMessage {
                        group_id: session.id.clone(),
                        text: "优化登录表单校验逻辑".into(),
                        attachments: Vec::new(),
                        quote_id: None,
                    },
                )?;
                let after = snapshot_raw(tx, database.data_dir())?;
                let updated = &after.groups[0];
                assert_eq!(updated.name, "优化登录表单校验逻辑");
                assert_eq!(updated.topic, "优化登录表单校验逻辑");
                assert_eq!(updated.jobs.len(), 1);
                assert_eq!(updated.jobs[0].agent_id, "programmer");
                let naming_count: i64 = tx.query_row(
                    "SELECT count(*) FROM group_naming_jobs WHERE group_id=? AND requirement=?",
                    rusqlite::params![updated.id, "优化登录表单校验逻辑"],
                    |row| row.get(0),
                )?;
                assert_eq!(naming_count, 1);

                Ok(())
            })
            .unwrap();
    }

}
