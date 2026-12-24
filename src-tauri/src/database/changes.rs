use std::{collections::HashSet, path::Path};

use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;

use super::{
    Database, DbResult, changed, collect_rows,
    mentions::{mentions, rewrite_draft_mentions},
    workspace::{self, Agent, Workspace, group_members, normalize_agent_tags},
};
use crate::{
    attachments::{self, MAX_ATTACHMENTS_PER_MESSAGE, StagedAttachment},
    collaboration, group_naming,
    replies::ReplyQueue,
    roles::ROLES,
    worktrees::{self, PreparedWorktree, WorktreeConfig},
};

const DEFAULT_BOT_SESSION_NAME: &str = "新会话";
const DEFAULT_GROUP_NAME: &str = "新会话";

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn send_message(tx: &Transaction<'_>, group_id: &str, text: &str) -> DbResult<()> {
    send_message_with_options(tx, None, group_id, text, &[], None)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn send_message_with_options(
    tx: &Transaction<'_>,
    data_dir: Option<&Path>,
    group_id: &str,
    text: &str,
    attachments_list: &[StagedAttachment],
    quote_id: Option<&str>,
) -> DbResult<()> {
    if attachments_list.len() > MAX_ATTACHMENTS_PER_MESSAGE {
        return Err(format!("单条消息最多添加 {MAX_ATTACHMENTS_PER_MESSAGE} 张图片").into());
    }
    let text = text.trim();
    if text.is_empty() && attachments_list.is_empty() {
        return Err("请输入消息内容".into());
    }
    let quote_id = quote_id
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let quoted_author_id = if let Some(qid) = quote_id {
        tx.query_row(
            "SELECT author_id FROM messages WHERE id=? AND group_id=?",
            params![qid, group_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .ok_or("引用的消息已不存在")?
    } else {
        None
    };
    for attachment in attachments_list {
        if !attachments::is_valid_storage_name(&attachment.storage_name) {
            return Err("图片附件无效".into());
        }
        if let Some(dir) = data_dir {
            let Some(path) = attachments::resolve_path(dir, &attachment.storage_name) else {
                return Err("图片附件无效".into());
            };
            if !path.is_file() {
                return Err("图片附件已丢失，请重新添加".into());
            }
        }
    }
    let stored_text = if text.is_empty() { "[图片]" } else { text };
    let message_id: String = tx.query_row(
        "INSERT INTO messages(group_id,text,quote_id) VALUES (?,?,?) RETURNING id",
        params![group_id, stored_text, quote_id],
        |r| r.get(0),
    )?;
    for (position, attachment) in attachments_list.iter().enumerate() {
        let name = attachment.name.trim();
        let name = if name.is_empty() { "image.png" } else { name };
        tx.execute(
            "INSERT INTO message_attachments(message_id,name,mime_type,storage_name,byte_size,position)
             VALUES (?,?,?,?,?,?)",
            params![
                message_id,
                name,
                attachment.mime_type.trim(),
                attachment.storage_name,
                attachment.byte_size.max(0),
                i64::try_from(position)?,
            ],
        )?;
    }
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
        stored_text,
        &mentioned_ids,
    )? {
        let quoted_member = quoted_author_id
            .as_deref()
            .and_then(|aid| members.iter().find(|(id, _)| id == aid))
            .map(|(id, _)| id);
        let default_recipient = quoted_member
            .or_else(|| members.iter().find(|(id, _)| id == "planner").map(|(id, _)| id))
            .or_else(|| members.first().map(|(id, _)| id));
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
    if !text.is_empty() {
        let group_naming_state: Option<(Option<String>, String, String)> = tx
            .query_row(
                "SELECT bot_id, name, topic FROM chat_groups WHERE id=?",
                [group_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((bot_id, current_name, current_topic)) = group_naming_state
            && current_topic.is_empty()
            && ((bot_id.is_some() && current_name == DEFAULT_BOT_SESSION_NAME)
                || (bot_id.is_none() && current_name == DEFAULT_GROUP_NAME))
        {
            tx.execute(
                "UPDATE chat_groups SET name=?, topic=? WHERE id=?",
                params![text, text, group_id],
            )?;
            group_naming::enqueue(tx, group_id, text)?;
        }
    }
    Ok(())
}

pub(super) fn set_members(tx: &Transaction<'_>, group_id: &str, members: &[String]) -> DbResult<()> {
    for (id, _) in group_members(tx, group_id)? {
        if id == "assistant" || !members.contains(&id) {
            tx.execute(
                "DELETE FROM group_members WHERE group_id=? AND agent_id=?",
                (group_id, id),
            )?;
        }
    }
    for (position, id) in members
        .iter()
        .filter(|id| id.as_str() != "assistant")
        .enumerate()
    {
        tx.execute(
            "INSERT INTO group_members(group_id,agent_id,position) VALUES (?,?,?)
             ON CONFLICT(group_id,agent_id) DO UPDATE SET position=excluded.position",
            params![group_id, id, i64::try_from(position)?],
        )?;
    }
    Ok(())
}

pub(super) fn save_agent(tx: &Transaction<'_>, id: Option<String>, agent: Agent) -> DbResult<()> {
    crate::cli::adapter(&agent.cli)?;
    if agent.avatar.is_some_and(|avatar| !(1..=100).contains(&avatar)) {
        return Err("头像无效".into());
    }
    let name = agent.name.trim();
    let role = agent.role.trim();
    let strengths = serde_json::to_string(&normalize_agent_tags(&agent.strengths))?;
    let taboos = serde_json::to_string(&normalize_agent_tags(&agent.taboos))?;
    if let Some(id) = id {
        let old_name: String =
            tx.query_row("SELECT name FROM agents WHERE id=?", [&id], |r| r.get(0))?;
        if old_name != name {
            rewrite_draft_mentions(tx, &id, name)?;
        }
        changed(tx.execute(
            "UPDATE agents SET name=?,role=?,cli=?,model=?,avatar=coalesce(?,avatar,abs(random() % 100)+1),strengths=?,taboos=? WHERE id=?",
            params![name, role, agent.cli, agent.model, agent.avatar, strengths, taboos, id],
        )?)?;
    } else {
        let next_position: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM agents",
            [],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO agents(name,role,cli,model,avatar,collapsed,position,strengths,taboos) VALUES (?,?,?,?,coalesce(?,abs(random() % 100)+1),1,?,?,?)",
            params![name, role, agent.cli, agent.model, agent.avatar, next_position, strengths, taboos],
        )?;
    }
    Ok(())
}

fn reorder_agents(tx: &Transaction<'_>, ids: &[String]) -> DbResult<()> {
    let existing = collect_rows(
        tx,
        "SELECT id FROM agents ORDER BY position, rowid",
        [],
        |r| r.get::<_, String>(0),
    )?;
    let existing_set: HashSet<&str> = existing.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    let mut ordered = Vec::with_capacity(existing.len());
    for id in ids {
        if existing_set.contains(id.as_str()) && seen.insert(id.as_str()) {
            ordered.push(id.as_str());
        }
    }
    for id in &existing {
        if seen.insert(id.as_str()) {
            ordered.push(id.as_str());
        }
    }
    for (index, id) in ordered.into_iter().enumerate() {
        tx.execute(
            "UPDATE agents SET position=? WHERE id=?",
            params![i64::try_from(index)?, id],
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
    CollapseAgent {
        id: String,
        collapsed: bool,
    },
    SetAgentEnabled {
        id: String,
        enabled: bool,
    },
    CreateBotGroup {
        agent_id: String,
    },
    SaveGroup {
        id: Option<String>,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        name: String,
        topic: String,
        members: Option<Vec<String>>,
        #[serde(default)]
        worktree: Option<WorktreeConfig>,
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
    ReorderAgents {
        ids: Vec<String>,
    },
    DeleteAgent {
        id: String,
    },
    SendMessage {
        group_id: String,
        text: String,
        #[serde(default)]
        attachments: Vec<StagedAttachment>,
        #[serde(default)]
        quote_id: Option<String>,
    },
    RetryJob {
        id: i64,
    },
    RestartJob { id: i64 },
    CancelRetry { id: i64 },
    DismissJob {
        id: i64,
    },
    CancelCollaboration {
        id: i64,
    },
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn apply_change(tx: &Transaction<'_>, change: Change) -> DbResult<()> {
    apply_change_with_prepared(tx, None, change, None)
}

fn apply_change_with_prepared(
    tx: &Transaction<'_>,
    data_dir: Option<&Path>,
    change: Change,
    prepared_worktree: Option<&PreparedWorktree>,
) -> DbResult<()> {
    match change {
        Change::SaveProject { id, name, path } => {
            let directory = Path::new(&path);
            if !directory.is_absolute() || !directory.is_dir() {
                return Err("请选择有效的项目目录".into());
            }
            if let Some(id) = id {
                changed(tx.execute(
                    "UPDATE projects SET name=?,path=? WHERE id=?",
                    (name.trim(), path, id),
                )?)?;
            } else {
                tx.execute(
                    "INSERT INTO projects(name,path) VALUES (?,?)",
                    (name.trim(), path),
                )?;
            }
        }
        Change::DeleteProject { id } => {
            changed(tx.execute("DELETE FROM projects WHERE id=?", [id])?)?
        }
        Change::CollapseProject { id, collapsed } => changed(tx.execute(
            "UPDATE projects SET collapsed=? WHERE id=?",
            (collapsed, id),
        )?)?,
        Change::CollapseAgent { id, collapsed } => changed(tx.execute(
            "UPDATE agents SET collapsed=? WHERE id=?",
            (collapsed, id),
        )?)?,
        Change::SetAgentEnabled { id, enabled } => changed(tx.execute(
            "UPDATE agents SET enabled=? WHERE id=?",
            (enabled, id),
        )?)?,
        Change::CreateBotGroup { agent_id } => {
            if agent_id == "assistant" {
                return Err("不能为群助手AI创建会话".into());
            }
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?)",
                [&agent_id],
                |r| r.get(0),
            )?;
            if !exists {
                return Err("Bot 不存在".into());
            }
            let id: String = tx.query_row(
                "INSERT INTO chat_groups(project_id,bot_id,name,topic) VALUES (NULL,?,?,?) RETURNING id",
                params![&agent_id, DEFAULT_BOT_SESSION_NAME, ""],
                |r| r.get(0),
            )?;
            set_members(tx, &id, std::slice::from_ref(&agent_id))?;
            tx.execute("UPDATE agents SET collapsed=0 WHERE id=?", [&agent_id])?;
            tx.execute("UPDATE preferences SET selected=? WHERE id=1", [&id])?;
        }
        Change::SaveGroup {
            id,
            project_id,
            name,
            topic,
            members,
            worktree,
        } => {
            let new = id.is_none();
            let topic = topic.trim();
            let is_bot_group = if let Some(group_id) = &id {
                tx.query_row(
                    "SELECT bot_id IS NOT NULL FROM chat_groups WHERE id=?",
                    [group_id],
                    |r| r.get::<_, bool>(0),
                )
                .optional()?
                .ok_or("记录已不存在")?
            } else {
                false
            };
            let mut inline_prepared: Option<PreparedWorktree> = None;
            let resolved_worktree = if is_bot_group {
                None
            } else if let Some(pre) = prepared_worktree {
                Some(pre)
            } else if let Some(config) = &worktree {
                let project_id = project_id.as_deref().ok_or("项目不存在")?;
                let project_path: String = tx
                    .query_row("SELECT path FROM projects WHERE id=?", [project_id], |r| {
                        r.get(0)
                    })
                    .optional()?
                    .ok_or("项目不存在")?;
                let hint = if !name.trim().is_empty() {
                    Some(name.trim())
                } else {
                    Some(topic)
                };
                let prepared = worktrees::prepare_worktree(
                    Path::new(&project_path),
                    data_dir,
                    project_id,
                    hint,
                    config,
                )?;
                inline_prepared = Some(prepared);
                inline_prepared.as_ref()
            } else {
                None
            };

            let save_result = (|| -> DbResult<()> {
                let id = match id {
                    Some(id) => {
                        if let Some(wt) = resolved_worktree {
                            let existing_wt: Option<String> = tx
                                .query_row(
                                    "SELECT worktree_path FROM chat_groups WHERE id=?",
                                    [&id],
                                    |r| r.get(0),
                                )
                                .optional()?
                                .ok_or("记录已不存在")?;
                            if existing_wt != wt.path {
                                let has_running: bool = tx.query_row(
                                    "SELECT EXISTS(SELECT 1 FROM reply_jobs WHERE group_id=? AND status='running')",
                                    [&id],
                                    |r| r.get(0),
                                )?;
                                if has_running {
                                    return Err("群组有任务正在执行，完成后再更改 Worktree".into());
                                }
                            }
                        }
                        tx.execute(
                            "DELETE FROM group_naming_jobs WHERE group_id=? AND EXISTS (
                                SELECT 1 FROM chat_groups WHERE id=? AND (name<>? OR topic<>?)
                             )",
                            params![id, id, name.trim(), topic],
                        )?;
                        if let Some(wt) = resolved_worktree {
                            let old_wt: Option<String> = tx
                                .query_row(
                                    "SELECT worktree_path FROM chat_groups WHERE id=?",
                                    [&id],
                                    |r| r.get(0),
                                )
                                .optional()?
                                .flatten();
                            changed(tx.execute(
                                "UPDATE chat_groups
                                 SET name=?, topic=?, worktree_path=?, worktree_branch=?, worktree_managed=?
                                 WHERE id=?",
                                params![
                                    name.trim(),
                                    topic,
                                    wt.path,
                                    wt.branch,
                                    wt.managed,
                                    &id
                                ],
                            )?)?;
                            if old_wt != wt.path {
                                tx.execute(
                                    "DELETE FROM group_cli_sessions WHERE group_id=?",
                                    [&id],
                                )?;
                            }
                        } else {
                            changed(tx.execute(
                                "UPDATE chat_groups SET name=?,topic=? WHERE id=?",
                                (name.trim(), topic, &id),
                            )?)?;
                        }
                        id
                    }
                    None => {
                        let project_id = project_id.as_deref().ok_or("项目不存在")?;
                        let (wt_path, wt_branch, wt_managed) = match resolved_worktree {
                            Some(wt) => (wt.path.as_deref(), wt.branch.as_deref(), wt.managed),
                            None => (None, None, false),
                        };
                        let initial_name = if !topic.is_empty() {
                            topic
                        } else if !name.trim().is_empty() {
                            name.trim()
                        } else {
                            DEFAULT_GROUP_NAME
                        };
                        tx.query_row(
                            "INSERT INTO chat_groups(project_id,bot_id,name,topic,worktree_path,worktree_branch,worktree_managed)
                             VALUES (?,NULL,?,?,?,?,?) RETURNING id",
                            params![
                                project_id,
                                initial_name,
                                topic,
                                wt_path,
                                wt_branch,
                                wt_managed
                            ],
                            |r| r.get(0),
                        )?
                    }
                };
                if !is_bot_group {
                    if let Some(members) = members {
                        set_members(tx, &id, &members)?;
                    } else if new {
                        let mut members = collect_rows(
                            tx,
                            "SELECT id FROM agents WHERE id<>'assistant' ORDER BY name,id",
                            [],
                            |row| row.get::<_, String>(0),
                        )?;
                        members.sort_by_key(|id| {
                            ROLES.iter().position(|role| role.id == id).unwrap_or(ROLES.len())
                        });
                        set_members(tx, &id, &members)?;
                    }
                }
                if new {
                    let project_id = project_id.as_deref().ok_or("项目不存在")?;
                    tx.execute("UPDATE projects SET collapsed=0 WHERE id=?", [project_id])?;
                    tx.execute("UPDATE preferences SET selected=? WHERE id=1", [&id])?;
                    if !topic.is_empty() {
                        send_message(tx, &id, topic)?;
                        group_naming::enqueue(tx, &id, topic)?;
                    }
                }
                Ok(())
            })();
            if let Err(error) = save_result {
                if let Some(prepared) = &inline_prepared {
                    prepared.rollback_if_created();
                }
                return Err(error);
            }
        }
        Change::AddGroupMembers { id, members } => {
            let bot_id: Option<Option<String>> = tx
                .query_row("SELECT bot_id FROM chat_groups WHERE id=?", [&id], |row| {
                    row.get(0)
                })
                .optional()?;
            let Some(bot_id) = bot_id else {
                return Err("群组已不存在".into());
            };
            if bot_id.is_some() {
                return Err("Bot 会话仅支持单个 Bot".into());
            }
            let mut position: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position),-1)+1 FROM group_members WHERE group_id=?",
                [&id],
                |row| row.get(0),
            )?;
            for member in members
                .iter()
                .filter(|member| member.as_str() != "assistant")
            {
                position += i64::try_from(tx.execute(
                    "INSERT INTO group_members(group_id,agent_id,position) VALUES (?,?,?)
                     ON CONFLICT(group_id,agent_id) DO NOTHING",
                    params![id, member, position],
                )?)?;
            }
        }
        Change::DeleteGroup { id } => {
            changed(tx.execute("DELETE FROM chat_groups WHERE id=?", [id])?)?
        }
        Change::PinGroup { id } => changed(tx.execute(
            "UPDATE chat_groups SET pinned_at=CASE WHEN pinned_at IS NULL THEN CAST(unixepoch('subsec')*1000 AS INTEGER) END WHERE id=?",
            [id],
        )?)?,
        Change::SelectGroup { id } => {
            tx.execute("UPDATE preferences SET selected=? WHERE id=1", [id])?;
        }
        Change::SaveAgent { id, profile } => save_agent(tx, id, profile)?,
        Change::ReorderAgents { ids } => reorder_agents(tx, &ids)?,
        Change::DeleteAgent { id } => {
            if id == "assistant" {
                tx.execute("DELETE FROM group_naming_jobs", [])?;
            }
            changed(tx.execute("DELETE FROM agents WHERE id=?", [id])?)?;
        }
        Change::SendMessage {
            group_id,
            text,
            attachments,
            quote_id,
        } => send_message_with_options(
            tx,
            data_dir,
            &group_id,
            &text,
            &attachments,
            quote_id.as_deref(),
        )?,
        Change::RetryJob { id } => crate::replies::requeue(tx, id, false)?,
        Change::RestartJob { id } => crate::replies::requeue(tx, id, true)?,
        Change::CancelRetry { id } => crate::replies::cancel_retry(tx, id)?,
        Change::DismissJob { id } => {
            let links = collaboration::job_collaboration_links(tx, id)?;
            changed(tx.execute(
                "DELETE FROM reply_jobs WHERE id=? AND status='failed'",
                [id],
            )?)?;
            if let Some((collab_id, task_id)) = links {
                collaboration::after_dismiss_job(tx, collab_id, task_id)?;
            }
            crate::replies::stop_orphaned_dependents(tx)?;
        }
        Change::CancelCollaboration { id } => {
            collaboration::cancel_collaboration(tx, id)?;
        }
    }
    Ok(())
}

pub(super) fn save_draft(db: &Database, group_id: String, text: String) -> Result<(), String> {
    db.transaction(|tx| {
        changed(tx.execute(
            "UPDATE chat_groups SET draft=? WHERE id=?",
            params![text, group_id],
        )?)
    })
}

pub(super) fn change_workspace(
    db: &Database,
    queue: &ReplyQueue,
    change: Change,
) -> Result<Workspace, String> {
    let deleted_agent_id = match &change {
        Change::DeleteAgent { id } => Some(id.clone()),
        _ => None,
    };
    let should_reclaim = matches!(
        change,
        Change::DeleteProject { .. } | Change::DeleteGroup { .. } | Change::DeleteAgent { .. }
    );
    let prepared_worktree = match &change {
        Change::SaveGroup {
            id,
            project_id: Some(project_id),
            name,
            topic,
            worktree: Some(config),
            ..
        } => {
            let (project_path, has_running) = db.transaction(|tx| {
                let project_path: String = tx
                    .query_row("SELECT path FROM projects WHERE id=?", [project_id], |r| {
                        r.get(0)
                    })
                    .optional()?
                    .ok_or("项目不存在")?;
                let has_running = if let Some(group_id) = id {
                    tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM reply_jobs WHERE group_id=? AND status='running')",
                        [group_id],
                        |r| r.get::<_, bool>(0),
                    )?
                } else {
                    false
                };
                Ok((project_path, has_running))
            })?;
            if has_running && !matches!(config, WorktreeConfig::None) {
                return Err("群组有任务正在执行，完成后再更改 Worktree".into());
            }
            let hint = if !name.trim().is_empty() {
                Some(name.trim())
            } else {
                Some(topic.trim())
            };
            Some(worktrees::prepare_worktree(
                Path::new(&project_path),
                Some(db.data_dir()),
                project_id,
                hint,
                config,
            )?)
        }
        _ => None,
    };

    let tx_result = db.transaction(|tx| {
        let removed_attachments = match &change {
            Change::DeleteProject { id } => collect_rows(
                tx,
                "SELECT a.storage_name FROM message_attachments a
                 JOIN messages m ON m.id = a.message_id
                 JOIN chat_groups g ON g.id = m.group_id
                 WHERE g.project_id = ?",
                [id],
                |row| row.get::<_, String>(0),
            )?,
            Change::DeleteGroup { id } => collect_rows(
                tx,
                "SELECT a.storage_name FROM message_attachments a
                 JOIN messages m ON m.id = a.message_id
                 WHERE m.group_id = ?",
                [id],
                |row| row.get::<_, String>(0),
            )?,
            Change::DeleteAgent { id } => collect_rows(
                tx,
                "SELECT a.storage_name FROM message_attachments a
                 JOIN messages m ON m.id = a.message_id
                 JOIN chat_groups g ON g.id = m.group_id
                 WHERE g.bot_id = ?",
                [id],
                |row| row.get::<_, String>(0),
            )?,
            _ => Vec::new(),
        };
        apply_change_with_prepared(tx, Some(db.data_dir()), change, prepared_worktree.as_ref())?;
        tx.execute(
            "UPDATE preferences SET selected=(SELECT id FROM chat_groups ORDER BY pinned_at DESC,rowid DESC LIMIT 1)
             WHERE id=1 AND selected IS NULL",
            [],
        )?;
        Ok((workspace::snapshot_raw(tx, db.data_dir())?, removed_attachments))
    });
    let (mut updated, removed_attachments) = match tx_result {
        Ok(value) => value,
        Err(error) => {
            if let Some(prepared) = &prepared_worktree {
                prepared.rollback_if_created();
            }
            return Err(error);
        }
    };
    queue.wake();
    workspace::populate_default_models(&mut updated, db.data_dir());
    if !removed_attachments.is_empty() {
        attachments::remove_files(db.data_dir(), &removed_attachments);
    }
    if let Some(agent_id) = deleted_agent_id {
        db.schedule_workbench_removal(&agent_id);
    }
    if should_reclaim {
        db.reclaim_space();
    }
    Ok(updated)
}
