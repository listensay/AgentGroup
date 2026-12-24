use std::collections::HashMap;

use rusqlite::params;
use serde::Deserialize;
use tauri::State;

use crate::{database::{Agent, Database, mentions}, roles};

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct LegacyWorkspace {
    projects: Vec<LegacyProject>,
    agents: HashMap<String, LegacyAgent>,
    groups: Vec<LegacyGroup>,
    drafts: HashMap<String, String>,
    selected: Option<String>,
}

#[derive(Deserialize)]
struct LegacyProject {
    id: String,
    name: String,
    path: String,
    #[serde(default)]
    collapsed: bool,
}

#[derive(Deserialize)]
struct LegacyAgent {
    #[serde(flatten)]
    profile: Agent,
    #[serde(default)]
    deleted: bool,
}

struct ImportedMember {
    id: String,
    previous_name: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyGroup {
    id: String,
    project_id: String,
    name: String,
    #[serde(default)]
    topic: String,
    pinned_at: Option<i64>,
    members: Vec<String>,
    messages: Vec<LegacyMessage>,
}

#[derive(Deserialize)]
struct LegacyMessage {
    author: String,
    text: String,
    at: i64,
}

// Old installations automatically populated these profiles. Keep ones the user configured.
fn untouched_profile(id: &str, agent: &Agent) -> bool {
    let preset = match id {
        "planner" => ("策划 AI", "需求分析与任务派发", "claude"),
        "programmer" => ("程序员 AI", "代码实现与问题修复", "codex"),
        "artist" => ("美术 AI", "视觉素材制作", "agy"),
        "tester" => ("测试员 AI", "自动化测试与结果确认", "codex"),
        "iris" => ("Iris", "产品策略", "claude"),
        "moss" => ("Moss", "用户研究", "claude"),
        "nova" => ("Nova", "交互设计", "agy"),
        "byte" => ("Byte", "工程开发", "codex"),
        "quill" => ("Quill", "内容编辑", "claude"),
        _ => return false,
    };
    preset == (agent.name.as_str(), agent.role.as_str(), agent.cli.as_str())
        && agent.model.as_deref().unwrap_or("").is_empty()
        && agent.avatar.is_none()
}

#[tauri::command]
pub(crate) async fn import_workspace(
    db: State<'_, Database>,
    legacy: Option<LegacyWorkspace>,
) -> Result<(), String> {
    db.transaction(|tx| {
        let imported: bool = tx.query_row("SELECT imported FROM preferences WHERE id=1", [], |r| r.get(0))?;
        if imported {
            return Ok(());
        }
        let old = legacy.unwrap_or_default();
        let mut agents = HashMap::new();
        for (id, member) in old.agents {
            let profile = member.profile;
            let preset = roles::role(&id);
            if member.deleted {
                continue;
            }
            crate::cli::adapter(&profile.cli)?;
            if profile.avatar.is_some_and(|avatar| !(1..=100).contains(&avatar)) {
                return Err("头像无效".into());
            }
            if untouched_profile(&id, &profile) {
                if preset.is_some() {
                    let name = tx.query_row("SELECT name FROM agents WHERE id=?", [&id], |r| r.get(0))?;
                    agents.insert(id.clone(), ImportedMember { id, name, previous_name: profile.name });
                }
                continue;
            }
            let mut name = profile.name.clone();
            let mut suffix = 1;
            while tx.query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE name=? AND id IS NOT ?)",
                params![name, preset.map(|r| r.id)], |r| r.get::<_, bool>(0))? {
                name = format!("{}（导入{}）", profile.name, suffix);
                suffix += 1;
            }
            let new_id: String = if let Some(role) = preset {
                tx.execute("UPDATE agents SET name=?,role=?,cli=?,model=?,avatar=coalesce(?,avatar,abs(random() % 100)+1) WHERE id=?",
                    params![name, profile.role, profile.cli, profile.model, profile.avatar, role.id])?;
                role.id.to_owned()
            } else {
                let next_position: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(position), -1) + 1 FROM agents",
                    [],
                    |r| r.get(0),
                )?;
                tx.query_row(
                    "INSERT INTO agents(name,role,cli,model,avatar,position) VALUES (?,?,?,?,coalesce(?,abs(random() % 100)+1),?) RETURNING id",
                    params![name, profile.role, profile.cli, profile.model, profile.avatar, next_position], |r| r.get(0),
                )?
            };
            agents.insert(id, ImportedMember { id: new_id, name, previous_name: profile.name });
        }
        let mut projects = HashMap::new();
        for project in old.projects {
            let id: String = tx.query_row(
                "INSERT INTO projects(name,path,collapsed) VALUES (?,?,?) RETURNING id",
                (project.name, project.path, project.collapsed),
                |r| r.get(0),
            )?;
            projects.entry(project.id).or_insert(id);
        }
        // The old ID counter restarted at launch. Allocate fresh keys, including for messages.
        let mut selected = None;
        for group in old.groups.into_iter().rev() {
            let Some(project_id) = projects.get(&group.project_id) else { continue; };
            let mut draft = old.drafts.get(&group.id).cloned().unwrap_or_default();
            if draft.contains('@') {
                let members: Vec<_> = group.members.iter().filter_map(|id| {
                    agents.get(id).map(|agent| (id.clone(), agent.previous_name.clone()))
                }).collect();
                for (range, member) in mentions(&draft, &members).into_iter().rev() {
                    let agent = &agents[member];
                    if agent.name != agent.previous_name { draft.replace_range(range, &agent.name); }
                }
            }
            let id: String = tx.query_row(
                "INSERT INTO chat_groups(project_id,name,topic,draft,pinned_at) VALUES (?,?,?,?,?) RETURNING id",
                params![project_id, group.name, group.topic, draft, group.pinned_at],
                |r| r.get(0),
            )?;
            for (position, member) in group.members.iter().enumerate() {
                if let Some(agent) = agents.get(member) {
                    tx.execute(
                        "INSERT OR IGNORE INTO group_members(group_id,agent_id,position) VALUES (?,?,?)",
                        params![id, agent.id, i64::try_from(position)?],
                    )?;
                }
            }
            for message in group.messages {
                if message.author == "me" && !message.text.trim().is_empty() {
                    tx.execute(
                        "INSERT INTO messages(group_id,text,at) VALUES (?,?,?)",
                        params![id, message.text, message.at],
                    )?;
                }
            }
            if old.selected.as_ref() == Some(&group.id) {
                selected = Some(id);
            }
        }
        tx.execute(
            "UPDATE preferences SET imported=1, selected=coalesce(selected,?,
                 (SELECT id FROM chat_groups ORDER BY pinned_at DESC,rowid DESC LIMIT 1)) WHERE id=1",
            [selected],
        )?;
        Ok(())
    })
}
