use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use rusqlite::Transaction;
use serde::{Deserialize, Serialize};

use super::{DbResult, collect_rows};
use crate::{
    attachments::{self, MessageAttachment},
    environment,
    roles::{ROLES, Role},
};

#[derive(Serialize)]
pub(super) struct Project {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) path: String,
    pub(super) collapsed: bool,
}

fn default_enabled() -> bool {
    true
}

pub(crate) fn normalize_agent_tags(tags: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for raw in tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_lowercase()) {
            normalized.push(trimmed.to_owned());
        }
    }
    normalized
}

pub(crate) fn parse_agent_tags(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw)
        .map(|tags| normalize_agent_tags(&tags))
        .unwrap_or_default()
}

pub(crate) fn append_trait_summary(
    base: &str,
    strengths: &[String],
    taboos: &[String],
) -> String {
    let mut parts = Vec::new();
    if !strengths.is_empty() {
        parts.push(format!("特长：{}", strengths.join("、")));
    }
    if !taboos.is_empty() {
        parts.push(format!("禁忌：{}", taboos.join("、")));
    }
    if parts.is_empty() {
        return base.to_owned();
    }
    let base = base.trim();
    if base.is_empty() {
        return format!("{}。", parts.join("；"));
    }
    let sep = if base.ends_with(['。', '！', '？', '.', '!', '?']) {
        ""
    } else {
        "。"
    };
    format!("{base}{sep}{}。", parts.join("；"))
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
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub position: i64,
    #[serde(default)]
    pub strengths: Vec<String>,
    #[serde(default)]
    pub taboos: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReplyJob {
    pub(super) id: i64,
    pub(super) agent_id: String,
    pub(super) message_id: String,
    pub(super) status: String,
    pub(super) error: Option<String>,
    pub(super) retry_count: u32,
    pub(super) retry_at: Option<i64>,
    pub(super) has_session: bool,
    pub(super) can_resume: bool,
    pub(super) collaboration_id: Option<i64>,
    pub(super) collaboration_task_id: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CollaborationTask {
    pub(super) id: i64,
    pub(super) collaboration_id: i64,
    pub(super) task_key: String,
    pub(super) agent_id: Option<String>,
    pub(super) agent_name: String,
    pub(super) title: String,
    pub(super) description: String,
    pub(super) depends_on: Vec<String>,
    pub(super) status: String,
    pub(super) result_message_id: Option<String>,
    pub(super) result_summary: Option<String>,
    pub(super) error: Option<String>,
    pub(super) last_error: Option<String>,
    pub(super) attempt: i64,
    pub(super) created_by: Option<String>,
    pub(super) position: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Collaboration {
    pub(super) id: i64,
    pub(super) group_id: String,
    pub(super) request_id: String,
    pub(super) anchor_message_id: String,
    pub(super) coordinator_id: Option<String>,
    pub(super) participants: Vec<String>,
    pub(super) status: String,
    pub(super) rework_count: i64,
    pub(super) continuation_note: Option<String>,
    pub(super) updated_at: i64,
    pub(super) tasks: Vec<CollaborationTask>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Group {
    pub(super) id: String,
    pub(super) project_id: Option<String>,
    pub(super) bot_id: Option<String>,
    pub(super) name: String,
    pub(super) topic: String,
    pub(super) draft: String,
    pub(super) pinned_at: Option<i64>,
    pub(super) worktree_path: Option<String>,
    pub(super) worktree_branch: Option<String>,
    pub(super) worktree_managed: bool,
    pub(super) members: Vec<String>,
    pub(super) jobs: Vec<ReplyJob>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Message {
    pub(super) id: String,
    pub(super) reply_to: Option<String>,
    pub(super) quote_id: Option<String>,
    pub(super) author_id: Option<String>,
    pub(super) author_name: Option<String>,
    pub(super) author_role: Option<String>,
    pub(super) author_cli: Option<String>,
    pub(super) author_model: Option<String>,
    pub(super) author_avatar: Option<u16>,
    pub(super) text: String,
    pub(super) at: i64,
    pub(super) terminal_id: Option<i64>,
    pub(super) attachments: Vec<MessageAttachment>,
}

#[derive(Serialize)]
pub(crate) struct Workspace {
    #[serde(rename = "cliTools")]
    pub(super) cli_tools: Vec<crate::cli::CliTool>,
    pub(super) projects: Vec<Project>,
    pub(super) agents: HashMap<String, Agent>,
    pub(super) roles: &'static [Role],
    pub(super) groups: Vec<Group>,
    pub(super) selected: Option<String>,
    pub(super) messages: Vec<Message>,
    pub(super) collaborations: Vec<Collaboration>,
    pub(super) imported: bool,
}

pub(super) fn snapshot_raw(tx: &Transaction<'_>, data_dir: &Path) -> DbResult<Workspace> {
    let (selected, imported) = tx.query_row(
        "SELECT selected, imported FROM preferences WHERE id=1",
        [],
        |r| Ok((r.get::<_, Option<String>>(0)?, r.get(1)?)),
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
        "SELECT id,name,role,cli,model,avatar,collapsed,enabled,position,strengths,taboos FROM agents ORDER BY position,rowid",
        [],
        |r| {
            let strengths_raw: String = r.get(9)?;
            let taboos_raw: String = r.get(10)?;
            Ok((
                r.get::<_, String>(0)?,
                Agent {
                    name: r.get(1)?,
                    avatar: r.get(5)?,
                    role: r.get(2)?,
                    cli: r.get(3)?,
                    model: r.get(4)?,
                    default_model: None,
                    collapsed: r.get(6)?,
                    enabled: r.get(7)?,
                    position: r.get(8)?,
                    strengths: parse_agent_tags(&strengths_raw),
                    taboos: parse_agent_tags(&taboos_raw),
                },
            ))
        },
    )?
    .into_iter()
    .collect();
    let mut groups = collect_rows(
        tx,
        "SELECT id,project_id,bot_id,name,topic,draft,pinned_at,worktree_path,worktree_branch,worktree_managed FROM chat_groups ORDER BY pinned_at DESC,rowid DESC",
        [],
        |r| {
            Ok(Group {
                id: r.get(0)?,
                project_id: r.get(1)?,
                bot_id: r.get(2)?,
                name: r.get(3)?,
                topic: r.get(4)?,
                draft: r.get(5)?,
                pinned_at: r.get(6)?,
                worktree_path: r.get(7)?,
                worktree_branch: r.get(8)?,
                worktree_managed: r.get(9)?,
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
        "SELECT j.group_id,j.id,j.agent_id,j.message_id,
                CASE WHEN j.status='queued' AND j.retry_at IS NOT NULL THEN 'retrying'
                     WHEN j.status='failed' AND j.pause_reason='interrupted' THEN 'interrupted'
                     WHEN j.status='failed' AND j.pause_reason='blocked' THEN 'waiting'
                     ELSE j.status END,
                j.error,j.collaboration_id,j.collaboration_task_id,
                j.retry_count,j.retry_at,j.session_id,j.session_dir,a.cli,coalesce(g.worktree_path,p.path)
         FROM reply_jobs j JOIN agents a ON a.id=j.agent_id
         JOIN chat_groups g ON g.id=j.group_id LEFT JOIN projects p ON p.id=g.project_id
         ORDER BY j.id",
        [],
        |row| {
            let group_id = row.get::<_, String>(0)?;
            let session = row.get::<_, Option<String>>(10)?;
            let fallback_dir = row
                .get::<_, Option<String>>(13)?
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| crate::worktrees::bot_chat_dir(data_dir, &group_id));
            Ok((
                group_id,
                ReplyJob {
                    id: row.get(1)?,
                    agent_id: row.get(2)?,
                    message_id: row.get(3)?,
                    status: row.get(4)?,
                    error: row.get(5)?,
                    collaboration_id: row.get(6)?,
                    collaboration_task_id: row.get(7)?,
                    retry_count: row.get(8)?,
                    retry_at: row.get(9)?,
                    has_session: session.is_some(),
                    can_resume: crate::replies::session_matches(
                        &row.get::<_, String>(12)?,
                        session.as_deref(),
                        row.get::<_, Option<String>>(11)?.as_deref(),
                        &fallback_dir,
                    ),
                },
            ))
        },
    )?;
    for (id, job) in jobs {
        if let Some(group) = by_id.get_mut(&id) {
            group.jobs.push(job);
        }
    }
    let mut messages = if let Some(selected_id) = selected.as_deref() {
        collect_rows(
            tx,
            "SELECT m.id,m.reply_to,m.quote_id,m.author_id,m.author_name,m.author_role,m.author_cli,m.author_model,m.text,m.at,t.id,m.author_avatar
             FROM messages m LEFT JOIN reply_terminals t ON t.message_id=m.id
             WHERE m.group_id=? ORDER BY m.rowid",
            [selected_id],
            |r| {
                Ok(Message {
                    id: r.get(0)?,
                    reply_to: r.get(1)?,
                    quote_id: r.get(2)?,
                    author_id: r.get(3)?,
                    author_name: r.get(4)?,
                    author_role: r.get(5)?,
                    author_cli: r.get(6)?,
                    author_model: r.get(7)?,
                    text: r.get(8)?,
                    at: r.get(9)?,
                    terminal_id: r.get(10)?,
                    author_avatar: r.get(11)?,
                    attachments: Vec::new(),
                })
            },
        )?
    } else {
        Vec::new()
    };
    if let Some(selected_id) = selected.as_deref()
        && !messages.is_empty()
    {
        let mut by_message: HashMap<String, usize> = messages
            .iter()
            .enumerate()
            .map(|(index, message)| (message.id.clone(), index))
            .collect();
        let rows = collect_rows(
            tx,
            "SELECT a.message_id, a.id, a.name, a.mime_type, a.storage_name, a.byte_size
             FROM message_attachments a
             JOIN messages m ON m.id = a.message_id
             WHERE m.group_id = ?
             ORDER BY a.message_id, a.position, a.rowid",
            [selected_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )?;
        for (message_id, id, name, mime_type, storage_name, byte_size) in rows {
            if let Some(&index) = by_message.get(&message_id) {
                let path = attachments::resolve_path(data_dir, &storage_name)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                messages[index].attachments.push(MessageAttachment {
                    id,
                    name,
                    mime_type,
                    path,
                    byte_size,
                });
            }
        }
        let _ = &mut by_message;
    }
    let mut collaborations = if let Some(selected_id) = selected.as_deref() {
        collect_rows(
            tx,
            "SELECT id,group_id,request_id,anchor_message_id,coordinator_id,participants,status,rework_count,continuation_note,updated_at
             FROM collaborations
             WHERE group_id=?
             ORDER BY id DESC",
            [selected_id],
            |row| {
                let participants_json: String = row.get(5)?;
                let participants = serde_json::from_str(&participants_json).unwrap_or_default();
                Ok(Collaboration {
                    id: row.get(0)?,
                    group_id: row.get(1)?,
                    request_id: row.get(2)?,
                    anchor_message_id: row.get(3)?,
                    coordinator_id: row.get(4)?,
                    participants,
                    status: row.get(6)?,
                    rework_count: row.get(7)?,
                    continuation_note: row.get(8)?,
                    updated_at: row.get(9)?,
                    tasks: Vec::new(),
                })
            },
        )?
    } else {
        Vec::new()
    };
    if let Some(selected_id) = selected.as_deref()
        && !collaborations.is_empty()
    {
        let by_collaboration: HashMap<i64, usize> = collaborations
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.id, index))
            .collect();
        let tasks = collect_rows(
            tx,
            "SELECT t.id,t.collaboration_id,t.task_key,t.agent_id,t.agent_name,t.title,t.description,t.depends_on,t.status,
                    t.result_message_id,t.result_summary,t.error,t.last_error,t.attempt,t.created_by,t.position
             FROM collaboration_tasks t
             JOIN collaborations c ON c.id=t.collaboration_id
             WHERE c.group_id=?
             ORDER BY t.collaboration_id,t.position,t.id",
            [selected_id],
            |row| {
                let deps_json: String = row.get(7)?;
                let depends_on = serde_json::from_str(&deps_json).unwrap_or_default();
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
            },
        )?;
        for task in tasks {
            if let Some(&index) = by_collaboration.get(&task.collaboration_id) {
                collaborations[index].tasks.push(task);
            }
        }
    }
    Ok(Workspace {
        cli_tools: crate::cli::tools(),
        projects,
        agents,
        roles: ROLES,
        groups,
        selected,
        messages,
        collaborations,
        imported,
    })
}

pub(super) fn populate_default_models(workspace: &mut Workspace, data_dir: &Path) {
    let mut resolver = environment::DefaultModelResolver::new(data_dir);
    for (id, agent) in &mut workspace.agents {
        if agent.model.is_none() {
            agent.default_model = resolver.resolve(id, &agent.cli);
        }
    }
}

#[cfg(test)]
pub(super) fn snapshot(tx: &Transaction<'_>, data_dir: &Path) -> DbResult<Workspace> {
    let mut workspace = snapshot_raw(tx, data_dir)?;
    populate_default_models(&mut workspace, data_dir);
    Ok(workspace)
}

pub(crate) fn group_members(tx: &Transaction<'_>, group_id: &str) -> DbResult<Vec<(String, String)>> {
    Ok(collect_rows(
        tx,
        "SELECT a.id, a.name FROM group_members m JOIN agents a ON a.id=m.agent_id WHERE m.group_id=? ORDER BY m.position",
        [group_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}
