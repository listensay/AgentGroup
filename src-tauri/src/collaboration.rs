use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt::Write,
};

use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;

use crate::{
    database::{Agent, DbResult, group_members, mentions},
    roles,
    terminal::TerminalSnapshot,
};

pub(crate) const MAX_REWORK_ROUNDS: i64 = 3;
const RESULT_SUMMARY_MAX_CHARS: usize = 600;
const FALLBACK_TASK_TITLE: &str = "确认本轮待办";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Collaboration {
    pub id: i64,
    pub group_id: String,
    pub request_id: String,
    pub anchor_message_id: String,
    pub coordinator_id: Option<String>,
    pub participants: Vec<String>,
    pub status: String,
    pub rework_count: i64,
    pub continuation_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CollaborationTask {
    pub id: i64,
    pub collaboration_id: i64,
    pub task_key: String,
    pub agent_id: Option<String>,
    pub agent_name: String,
    pub title: String,
    pub description: String,
    pub depends_on: Vec<String>,
    pub status: String,
    pub result_message_id: Option<String>,
    pub result_summary: Option<String>,
    pub error: Option<String>,
    pub last_error: Option<String>,
    pub attempt: i64,
    pub created_by: Option<String>,
    pub position: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParticipantInfo {
    pub id: String,
    pub name: String,
    pub role: String,
    pub description: String,
}

#[derive(Debug, Clone)]
pub(crate) struct CollaborationContext {
    pub collaboration: Collaboration,
    pub request_text: String,
    pub participants: Vec<ParticipantInfo>,
    pub tasks: Vec<CollaborationTask>,
    pub current_task: Option<CollaborationTask>,
    pub agent_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClaimResult {
    Claimed,
    RejectedAlreadyOwned {
        owner_id: String,
        owner_name: String,
    },
    RejectedCompleted,
    NotFound,
}

pub(crate) struct JobContext<'a> {
    pub job_id: i64,
    pub group_id: &'a str,
    pub agent_id: &'a str,
    pub agent: &'a Agent,
    pub collaboration_id: i64,
    pub collaboration_task_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RawCollabDecision {
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    silent: Option<bool>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    tasks: Vec<RawPlanTask>,
    #[serde(default)]
    claim: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    delegate: Vec<RawDelegate>,
    #[serde(default)]
    wait_for: Vec<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    bot: Option<String>,
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    resume_self: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RawPlanTask {
    #[serde(default)]
    id: Option<String>,
    #[serde(alias = "recipient", alias = "agent", alias = "owner")]
    bot: String,
    #[serde(alias = "description", alias = "work")]
    task: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawDelegate {
    #[serde(default)]
    id: Option<String>,
    #[serde(alias = "recipient", alias = "agent", alias = "owner")]
    bot: String,
    #[serde(alias = "description", alias = "work")]
    task: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
}

#[derive(Debug, Clone)]
struct NormalizedTask {
    key: String,
    agent_id: String,
    agent_name: String,
    title: String,
    description: String,
    depends_on: Vec<String>,
    completed_by_self: bool,
    failed_by_self: bool,
}

#[derive(Debug, Clone)]
enum Decision {
    Plan {
        tasks: Vec<NormalizedTask>,
        silent: bool,
        warnings: Vec<String>,
    },
    Complete,
    Skip {
        reason: Option<String>,
    },
    Fail {
        reason: String,
    },
    Rework {
        target_agent_id: String,
        target_agent_name: String,
        task: String,
        resume_self: bool,
    },
    Delegate {
        delegates: Vec<NormalizedTask>,
        wait_for_keys: Vec<String>,
        warnings: Vec<String>,
    },
    Claim {
        task_key: String,
    },
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    match trimmed.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", trimmed[..end].trim_end()),
        None => trimmed.to_owned(),
    }
}

fn short_title(task: &str) -> String {
    let first_line = task.lines().next().unwrap_or(task).trim();
    truncate_chars(first_line, 40)
}

fn status_label(status: &str) -> &'static str {
    match status {
        "waiting" => "等待依赖",
        "queued" => "待执行",
        "running" => "执行中",
        "completed" => "已完成",
        "failed" => "执行失败",
        "skipped" => "已跳过",
        "cancelled" => "已取消",
        _ => "未知",
    }
}

fn parse_fence(line: &str) -> Option<(char, usize, &str)> {
    let indented = line.starts_with('\t') || line.starts_with("    ");
    if indented {
        return None;
    }
    let trimmed = line.trim();
    let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let length = trimmed.chars().take_while(|c| *c == marker).count();
    if length < 3 {
        return None;
    }
    Some((marker, length, trimmed[length..].trim()))
}

/// Extract a trailing top-level ```agentgroup-collab JSON block, leaving nested
/// code examples untouched.
fn extract_collab_block(text: &str) -> (String, Option<Result<RawCollabDecision, String>>) {
    let normalized = text.replace("\r\n", "\n");
    let mut fence: Option<(char, usize)> = None;
    let mut candidate: Option<(usize, usize, Option<(usize, usize)>)> = None;
    let mut offset = 0;

    for line in normalized.split_inclusive('\n') {
        let line_end = offset + line.len();
        if let Some((open_marker, open_len)) = fence {
            if let Some((marker, length, info)) = parse_fence(line)
                && marker == open_marker
                && length >= open_len
                && info.is_empty()
            {
                fence = None;
                if let Some((start, _content_start, ref mut close)) = candidate
                    && close.is_none()
                    && start < offset
                {
                    *close = Some((offset, line_end));
                }
            }
        } else if let Some((marker, length, info)) = parse_fence(line) {
            fence = Some((marker, length));
            if marker == '`' && info == "agentgroup-collab" {
                candidate = Some((offset, line_end, None));
            }
        }
        offset = line_end;
    }

    let Some((block_start, content_start, close)) = candidate else {
        return (normalized.trim().to_owned(), None);
    };

    match close {
        Some((content_end, block_end)) => {
            if !normalized[block_end..].trim().is_empty() {
                // Block is not trailing (e.g. illustrative prose follows it).
                return (normalized.trim().to_owned(), None);
            }
            let body = normalized[..block_start].trim().to_owned();
            let json_str = normalized[content_start..content_end].trim();
            let parsed = serde_json::from_str::<RawCollabDecision>(json_str)
                .map_err(|_| "协作决策格式无效".to_owned());
            (body, Some(parsed))
        }
        None => {
            let body = normalized[..block_start].trim().to_owned();
            (body, Some(Err("协作决策格式无效".to_owned())))
        }
    }
}

pub(crate) fn strip_collab_block(text: &str) -> String {
    extract_collab_block(text).0
}

pub(crate) fn validate_acyclic(tasks: &[(String, Vec<String>)]) -> Result<(), String> {
    let keys: HashSet<&str> = tasks.iter().map(|(key, _)| key.as_str()).collect();
    let mut in_degree: HashMap<&str, usize> = keys.iter().map(|&k| (k, 0)).collect();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();

    for (key, deps) in tasks {
        let mut seen = HashSet::new();
        for dep in deps {
            if !keys.contains(dep.as_str()) {
                continue;
            }
            if dep == key {
                return Err("协作任务存在循环依赖".into());
            }
            if seen.insert(dep.as_str()) {
                *in_degree.entry(key.as_str()).or_insert(0) += 1;
                dependents
                    .entry(dep.as_str())
                    .or_default()
                    .push(key.as_str());
            }
        }
    }

    let mut queue: VecDeque<&str> = in_degree
        .iter()
        .filter_map(|(&k, &deg)| (deg == 0).then_some(k))
        .collect();
    let mut visited = 0usize;

    while let Some(node) = queue.pop_front() {
        visited += 1;
        if let Some(children) = dependents.get(node) {
            for &child in children {
                let deg = in_degree.get_mut(child).unwrap();
                *deg -= 1;
                if *deg == 0 {
                    queue.push_back(child);
                }
            }
        }
    }

    if visited != keys.len() {
        return Err("协作任务存在循环依赖".into());
    }
    Ok(())
}

pub(crate) fn has_continuation_intent(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();
    const CUES: &[&str] = &[
        "继续",
        "接着",
        "重试",
        "恢复",
        "再试",
        "重跑",
        "重新执行",
        "重新运行",
        "重新构建",
        "重新发布",
        "continue",
        "resume",
        "retry",
        "proceed",
    ];
    CUES.iter().any(|cue| lower.contains(cue))
}

pub(crate) fn create_collaboration(
    tx: &Transaction<'_>,
    group_id: &str,
    request_id: &str,
    participants: &[String],
) -> DbResult<i64> {
    let coordinator_id = participants
        .first()
        .ok_or("协作至少需要两个参与 Bot")?;
    let participants_json = serde_json::to_string(participants)?;
    let collab_id: i64 = tx.query_row(
        "INSERT INTO collaborations(group_id,request_id,anchor_message_id,coordinator_id,participants,status)
         VALUES (?,?,?,?,?,'planning') RETURNING id",
        params![group_id, request_id, request_id, coordinator_id, participants_json],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT INTO reply_jobs(group_id,agent_id,message_id,collaboration_id) VALUES (?,?,?,?)",
        params![group_id, coordinator_id, request_id, collab_id],
    )?;
    Ok(collab_id)
}

fn load_collaboration(tx: &Transaction<'_>, collaboration_id: i64) -> DbResult<Collaboration> {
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

pub(crate) fn load_tasks(tx: &Transaction<'_>, collaboration_id: i64) -> DbResult<Vec<CollaborationTask>> {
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

pub(crate) fn build_prompt_section(
    ctx: &CollaborationContext,
    prior_lines: &[String],
    handoff_lines: &[String],
) -> String {
    let mut out = String::new();
    let is_coordinator = ctx.current_task.is_none();

    if is_coordinator && !prior_lines.is_empty() {
        let _ = writeln!(out, "\n近期群聊背景：");
        for line in prior_lines {
            let _ = writeln!(out, "{line}");
        }
    }

    let _ = writeln!(out, "\n用户原始需求：{}", ctx.request_text);
    if let Some(note) = ctx
        .collaboration
        .continuation_note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty())
    {
        let _ = writeln!(out, "用户最新继续指令：{note}");
    }

    let _ = writeln!(out, "\n本次协作参与成员：");
    for member in &ctx.participants {
        if member.id == ctx.agent_id {
            let _ = writeln!(out, "- {}（你）：{}", member.name, member.description);
        } else {
            let _ = writeln!(out, "- {}：{}", member.name, member.description);
        }
    }

    if ctx.tasks.is_empty() {
        let _ = writeln!(out, "\n当前协作任务状态：");
        let _ = writeln!(out, "- 已认领任务：无");
        let _ = writeln!(out, "- 已完成任务：无");
    } else {
        let _ = writeln!(out, "\n当前协作任务表：");
        for task in &ctx.tasks {
            let owner = if task.agent_id.as_deref() == Some(ctx.agent_id.as_str()) {
                format!("{}（你）", task.agent_name)
            } else {
                task.agent_name.clone()
            };
            let deps = if task.depends_on.is_empty() {
                String::new()
            } else {
                format!(" | 依赖：{}", task.depends_on.join("、"))
            };
            let status = if ctx
                .current_task
                .as_ref()
                .is_some_and(|current| current.id == task.id)
            {
                "执行中"
            } else {
                status_label(&task.status)
            };
            let _ = write!(
                out,
                "- [{}] {} | 负责人：{} | 状态：{status}{deps}",
                task.task_key, task.description, owner
            );
            if let Some(summary) = task
                .result_summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = write!(out, " | 结果：{}", truncate_chars(summary, 240));
            }
            if let Some(error) = task
                .error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = write!(out, " | 失败原因：{}", truncate_chars(error, 200));
            }
            out.push('\n');
        }
    }

    if !handoff_lines.is_empty() {
        let _ = writeln!(out, "\n本轮已完成交接：");
        for line in handoff_lines {
            let _ = writeln!(out, "{line}");
        }
    }

    if let Some(current) = &ctx.current_task {
        let _ = writeln!(
            out,
            "\n你当前负责的任务：[{}] {}",
            current.task_key, current.description
        );
        if let Some(last_error) = current
            .last_error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = writeln!(out, "上次失败原因：{last_error}");
            out.push_str("请先验证前序已完成结果当前是否仍然有效；若有效，仅继续完成你负责的任务，不要重复执行已完成的前序工作。\n");
        }
        out.push_str("\n协作规则：\n");
        out.push_str("1. 只执行分配给你的当前任务，不要越界执行其他成员已认领、待执行或已完成的任务。\n");
        out.push_str("2. 正常完成时直接写出简洁清晰的群聊回复即可，无需附加协作决策块。\n");
        out.push_str("3. 仅在以下特殊情况时，在回复末尾附加 ```agentgroup-collab JSON 块：\n");
        out.push_str("   - 确认没有需要你处理的工作（静默退出，不输出正文）：{\"action\":\"skip\",\"reason\":\"简短原因\"}\n");
        out.push_str("   - 缺少外部条件或构建/发布失败需用户处理后继续：写出原因并附加 {\"action\":\"fail\",\"reason\":\"失败原因\"}\n");
        out.push_str("   - 验证未通过需其他成员返工修复（修复后自动重新唤醒你）：写出问题并附加 {\"action\":\"rework\",\"target\":\"成员名称\",\"task\":\"具体修复任务\",\"resume_self\":true}\n");
        out.push_str("   - 需要新增其他参与成员的协作任务：{\"action\":\"delegate\",\"delegate\":[{\"bot\":\"成员名称\",\"task\":\"具体任务\"}],\"wait_for\":[]}\n");
    } else {
        out.push_str("\n多 Bot 协作要求：\n");
        out.push_str("1. 你当前兼任本轮协作的临时协调者。先根据参与成员的职责描述与用户需求判断合理分工与前后依赖，不依赖用户的 @ 顺序，不要抢占更适合其他成员的工作。\n");
        out.push_str("2. 仅安排当前需求真正需要的成员；无需参与的成员不要列入任务表，系统会让他们保持静默。\n");
        out.push_str("3. 执行分支：\n");
        out.push_str("   - 若你的工作存在前置依赖（需其他成员先完成），或本轮无需你执行操作：不要执行修改代码、提交、构建或发布等操作，不要输出多余说明文字，仅输出协作决策块并设置 \"silent\": true；系统会按依赖顺序调度前置成员，完成后自动携带结果唤醒你。\n");
        out.push_str("   - 若首步工作就由你负责且无前置依赖：直接完成你自己的那部分工作（不要代做其他成员的任务），写出简洁的群聊回复，并在回复末尾附上协作决策块，将你已完成的任务标记为 \"status\": \"done\"，其余成员任务按依赖列出。\n");
        out.push_str("4. 协作决策块必须放在回复最末尾，使用 ```agentgroup-collab 代码块与严格 JSON：\n");
        out.push_str("```agentgroup-collab\n");
        out.push_str("{\n");
        out.push_str("  \"action\": \"plan\",\n");
        out.push_str("  \"silent\": false,\n");
        out.push_str("  \"tasks\": [\n");
        out.push_str("    {\"id\": \"T1\", \"bot\": \"成员名称\", \"task\": \"具体工作内容\", \"depends_on\": [], \"status\": \"pending\"}\n");
        out.push_str("  ]\n");
        out.push_str("}\n");
        out.push_str("```\n");
        out.push_str("其中 bot 必须使用上方参与成员的完整名称，depends_on 填前置任务的 id 数组（无依赖填 []），你已在本轮完成的任务填 \"status\": \"done\"，待执行填 \"pending\"。若无人需要处理，可输出 {\"action\": \"skip\", \"silent\": true}。\n");
    }

    out
}

fn resolve_participant<'a>(
    raw: &str,
    participants: &'a [ParticipantInfo],
) -> Option<&'a ParticipantInfo> {
    let needle = raw.trim().trim_start_matches('@').trim();
    if needle.is_empty() {
        return None;
    }
    let needle_lower = needle.to_lowercase();
    participants
        .iter()
        .find(|p| p.name.to_lowercase() == needle_lower)
        .or_else(|| {
            participants
                .iter()
                .find(|p| p.id.to_lowercase() == needle_lower)
        })
}

fn allocate_key(preferred: Option<&str>, used: &mut HashSet<String>, prefix: &str) -> String {
    if let Some(raw) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        let key = raw.to_owned();
        if used.insert(key.to_lowercase()) {
            return key;
        }
    }
    let mut index = 1usize;
    loop {
        let candidate = format!("{prefix}{index}");
        if used.insert(candidate.to_lowercase()) {
            return candidate;
        }
        index += 1;
    }
}

fn resolve_dep_tokens(
    raw_deps: &[String],
    self_key: &str,
    key_lookup: &HashMap<String, String>,
    bot_keys: &HashMap<String, Vec<String>>,
    participants: &[ParticipantInfo],
) -> Vec<String> {
    let mut resolved = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw_deps {
        let token = raw.trim().trim_start_matches('@').trim();
        if token.is_empty() {
            continue;
        }
        let lower = token.to_lowercase();
        if let Some(key) = key_lookup.get(&lower) {
            if key != self_key && seen.insert(key.clone()) {
                resolved.push(key.clone());
            }
            continue;
        }
        if let Some(member) = resolve_participant(token, participants)
            && let Some(keys) = bot_keys.get(&member.id)
        {
            for key in keys {
                if key != self_key && seen.insert(key.clone()) {
                    resolved.push(key.clone());
                }
            }
        }
    }
    resolved
}

fn normalize_decision(
    raw: RawCollabDecision,
    body: &str,
    sender_id: &str,
    participants: &[ParticipantInfo],
    existing_tasks: &[CollaborationTask],
    is_coordinator: bool,
) -> Result<Decision, String> {
    let action = raw
        .action
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());

    if action.as_deref() == Some("skip") && raw.tasks.is_empty() && raw.delegate.is_empty() {
        return Ok(Decision::Skip {
            reason: raw.reason.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
        });
    }

    if action.as_deref() == Some("fail") {
        let reason = raw
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                let b = body.trim();
                (!b.is_empty()).then(|| truncate_chars(b, 200))
            })
            .unwrap_or_else(|| "任务执行失败".to_owned());
        return Ok(Decision::Fail { reason });
    }

    if !is_coordinator {
        if action.as_deref() == Some("claim")
            || (raw.task_id.is_some() && raw.delegate.is_empty() && raw.tasks.is_empty())
        {
            let task_key = raw
                .task_id
                .or(raw.claim)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少认领任务编号".to_owned())?;
            return Ok(Decision::Claim { task_key });
        }

        if action.as_deref() == Some("rework") {
            let target_raw = raw
                .target
                .as_deref()
                .or(raw.bot.as_deref())
                .or_else(|| raw.delegate.first().map(|d| d.bot.as_str()))
                .ok_or_else(|| "返工缺少目标成员".to_owned())?;
            let target = resolve_participant(target_raw, participants)
                .ok_or_else(|| format!("返工目标不是本次参与成员：{target_raw}"))?;
            if target.id == sender_id {
                return Err("不能向自己发起返工".into());
            }
            let task_text = raw
                .task
                .as_deref()
                .or_else(|| raw.delegate.first().map(|d| d.task.as_str()))
                .or(raw.reason.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "返工缺少具体任务描述".to_owned())?;
            return Ok(Decision::Rework {
                target_agent_id: target.id.clone(),
                target_agent_name: target.name.clone(),
                task: task_text.to_owned(),
                resume_self: raw.resume_self.unwrap_or(true),
            });
        }

        if matches!(action.as_deref(), Some("complete" | "done"))
            && raw.delegate.is_empty()
            && raw.tasks.is_empty()
        {
            return Ok(Decision::Complete);
        }

        if !raw.delegate.is_empty() || !raw.tasks.is_empty() {
            let mut used_keys: HashSet<String> = existing_tasks
                .iter()
                .map(|t| t.task_key.to_lowercase())
                .collect();
            let mut key_lookup: HashMap<String, String> = existing_tasks
                .iter()
                .map(|t| (t.task_key.to_lowercase(), t.task_key.clone()))
                .collect();
            let mut bot_keys: HashMap<String, Vec<String>> = HashMap::new();
            let mut warnings = Vec::new();
            let mut staged = Vec::new();

            let raw_entries: Vec<(Option<String>, String, String, Option<String>, Vec<String>)> =
                if !raw.delegate.is_empty() {
                    raw.delegate
                        .into_iter()
                        .map(|d| (d.id, d.bot, d.task, d.title, d.depends_on))
                        .collect()
                } else {
                    raw.tasks
                        .into_iter()
                        .map(|t| (t.id, t.bot, t.task, t.title, t.depends_on))
                        .collect()
                };

            for (id, bot, task, title, deps) in raw_entries {
                let desc = task.trim().to_owned();
                if desc.is_empty() {
                    warnings.push("任务未派发（任务内容为空）".to_owned());
                    continue;
                }
                let Some(member) = resolve_participant(&bot, participants) else {
                    warnings.push(format!("任务未派发（非参与成员）：{}", bot.trim()));
                    continue;
                };
                if member.id == sender_id {
                    continue;
                }
                let key = allocate_key(id.as_deref(), &mut used_keys, "D");
                key_lookup.insert(key.to_lowercase(), key.clone());
                bot_keys.entry(member.id.clone()).or_default().push(key.clone());
                staged.push((key, member.id.clone(), member.name.clone(), title, desc, deps));
            }

            let mut delegates = Vec::new();
            for (key, agent_id, agent_name, title, description, raw_deps) in staged {
                let depends_on = resolve_dep_tokens(
                    &raw_deps,
                    &key,
                    &key_lookup,
                    &bot_keys,
                    participants,
                );
                delegates.push(NormalizedTask {
                    key,
                    agent_id,
                    agent_name,
                    title: title
                        .map(|t| t.trim().to_owned())
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| short_title(&description)),
                    description,
                    depends_on,
                    completed_by_self: false,
                    failed_by_self: false,
                });
            }

            let wait_for_keys = resolve_dep_tokens(
                &raw.wait_for,
                "",
                &key_lookup,
                &bot_keys,
                participants,
            );
            return Ok(Decision::Delegate {
                delegates,
                wait_for_keys,
                warnings,
            });
        }

        return Ok(Decision::Complete);
    }

    // Coordinator decision normalization (plan / claim+delegate+wait_for)
    let mut raw_tasks = raw.tasks;
    if raw_tasks.is_empty() && (raw.claim.is_some() || !raw.delegate.is_empty()) {
        let self_name = participants
            .iter()
            .find(|p| p.id == sender_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| sender_id.to_owned());
        let has_wait = !raw.wait_for.is_empty();
        let self_done = !has_wait && !body.trim().is_empty() && raw.silent != Some(true);
        let mut self_key: Option<String> = None;

        let self_claim_key = if raw
            .delegate
            .iter()
            .any(|d| d.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case("T1")))
        {
            "T0"
        } else {
            "T1"
        };

        if let Some(claim) = raw.claim.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && self_done
        {
            self_key = Some(self_claim_key.to_owned());
            raw_tasks.push(RawPlanTask {
                id: Some(self_claim_key.to_owned()),
                bot: self_name.clone(),
                task: claim.to_owned(),
                title: None,
                depends_on: Vec::new(),
                status: Some("done".to_owned()),
            });
        }

        for d in raw.delegate {
            let mut deps = d.depends_on;
            if deps.is_empty()
                && let Some(ref key) = self_key
            {
                deps.push(key.clone());
            }
            raw_tasks.push(RawPlanTask {
                id: d.id,
                bot: d.bot,
                task: d.task,
                title: d.title,
                depends_on: deps,
                status: Some("pending".to_owned()),
            });
        }

        if let Some(claim) = raw.claim.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && !self_done
        {
            raw_tasks.push(RawPlanTask {
                id: None,
                bot: self_name,
                task: claim.to_owned(),
                title: None,
                depends_on: raw.wait_for,
                status: Some("pending".to_owned()),
            });
        }
    }

    if raw_tasks.is_empty() {
        if raw.silent == Some(true) || body.trim().is_empty() {
            return Ok(Decision::Skip {
                reason: raw.reason.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
            });
        }
        return Ok(Decision::Plan {
            tasks: Vec::new(),
            silent: false,
            warnings: Vec::new(),
        });
    }

    let mut used_keys = HashSet::new();
    let mut key_lookup = HashMap::new();
    let mut bot_keys: HashMap<String, Vec<String>> = HashMap::new();
    let mut warnings = Vec::new();
    let mut staged = Vec::new();

    for entry in raw_tasks {
        let description = entry.task.trim().to_owned();
        if description.is_empty() {
            warnings.push("任务未派发（任务内容为空）".to_owned());
            continue;
        }
        let Some(member) = resolve_participant(&entry.bot, participants) else {
            warnings.push(format!("任务未派发（非参与成员）：{}", entry.bot.trim()));
            continue;
        };
        let key = allocate_key(entry.id.as_deref(), &mut used_keys, "T");
        key_lookup.insert(key.to_lowercase(), key.clone());
        bot_keys
            .entry(member.id.clone())
            .or_default()
            .push(key.clone());

        let status = entry
            .status
            .as_deref()
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_else(|| "pending".to_owned());
        // Only the coordinator itself can mark its own task done/failed in this turn.
        let completed_by_self = member.id == sender_id
            && matches!(status.as_str(), "done" | "completed")
            && !body.trim().is_empty();
        let failed_by_self = member.id == sender_id && status == "failed";

        staged.push((
            key,
            member.id.clone(),
            member.name.clone(),
            entry.title,
            description,
            entry.depends_on,
            completed_by_self,
            failed_by_self,
        ));
    }

    let mut tasks = Vec::new();
    for (
        key,
        agent_id,
        agent_name,
        title,
        description,
        raw_deps,
        completed_by_self,
        failed_by_self,
    ) in staged
    {
        let mut depends_on =
            resolve_dep_tokens(&raw_deps, &key, &key_lookup, &bot_keys, participants);
        if completed_by_self {
            depends_on.clear();
        }
        tasks.push(NormalizedTask {
            key,
            agent_id,
            agent_name,
            title: title
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| short_title(&description)),
            description,
            depends_on,
            completed_by_self,
            failed_by_self,
        });
    }

    let graph: Vec<(String, Vec<String>)> = tasks
        .iter()
        .map(|t| (t.key.clone(), t.depends_on.clone()))
        .collect();
    validate_acyclic(&graph)?;

    let has_completed_or_failed_self = tasks
        .iter()
        .any(|t| t.completed_by_self || t.failed_by_self);
    let has_pending_self = tasks
        .iter()
        .any(|t| t.agent_id == sender_id && !t.completed_by_self && !t.failed_by_self);

    let silent = if has_completed_or_failed_self {
        false
    } else if raw.silent == Some(true) || body.trim().is_empty() || has_pending_self {
        true
    } else {
        false
    };

    Ok(Decision::Plan {
        tasks,
        silent,
        warnings,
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
    let name: String = tx.query_row("SELECT name FROM agents WHERE id=?", [agent_id], |r| r.get(0))?;
    tx.execute(
        "UPDATE collaboration_tasks SET agent_id=?, agent_name=? WHERE id=?",
        params![agent_id, name, id],
    )?;
    Ok(ClaimResult::Claimed)
}

fn save_chat_message(
    tx: &Transaction<'_>,
    job: &JobContext<'_>,
    reply_to: &str,
    text: &str,
    model: Option<&str>,
    terminal: Option<&TerminalSnapshot>,
) -> DbResult<String> {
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
        |r| r.get(0),
    )?;
    if let Some(terminal) = terminal {
        tx.execute(
            "INSERT INTO reply_terminals(id,message_id,snapshot) VALUES (?,?,?)",
            params![job.job_id, message_id, serde_json::to_string(terminal)?],
        )?;
    }
    Ok(message_id)
}

fn touch_collaboration(tx: &Transaction<'_>, collaboration_id: i64, status: &str) -> DbResult<()> {
    tx.execute(
        "UPDATE collaborations SET status=?, updated_at=CAST(unixepoch('subsec') * 1000 AS INTEGER) WHERE id=?",
        params![status, collaboration_id],
    )?;
    Ok(())
}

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
        .any(|t| matches!(t.status.as_str(), "queued" | "running"))
    {
        return Ok(None);
    }
    if tasks.iter().any(|t| t.status == "failed") {
        touch_collaboration(tx, collaboration_id, "failed")?;
        return Ok(None);
    }

    let status_by_key: HashMap<&str, &str> = tasks
        .iter()
        .map(|t| (t.task_key.as_str(), t.status.as_str()))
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
                .is_none_or(|st| matches!(*st, "completed" | "skipped"))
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

        tx.execute(
            "UPDATE collaboration_tasks SET status='queued', attempt=attempt+1, error=NULL WHERE id=?",
            [task.id],
        )?;
        tx.execute(
            "INSERT INTO reply_jobs(group_id,agent_id,message_id,task,collaboration_id,collaboration_task_id)
             VALUES (?,?,?,?,?,?)",
            params![
                collab.group_id,
                agent_id,
                collab.anchor_message_id,
                task.description,
                collaboration_id,
                task.id,
            ],
        )?;
        touch_collaboration(tx, collaboration_id, "active")?;
        return Ok(Some(task.id));
    }

    let has_waiting = tasks.iter().any(|t| t.status == "waiting");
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

fn parse_legacy_mentions(
    text: &str,
    participants: &[ParticipantInfo],
    sender_id: &str,
) -> (String, Vec<(String, String, String)>) {
    let members: Vec<(String, String)> = participants
        .iter()
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();
    let mut lines = Vec::new();
    let mut offset = 0;
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let mut is_code = fence.is_some() || line.starts_with('\t') || line.starts_with("    ");
        if let Some((open_m, open_len)) = fence {
            if let Some((m, len, info)) = parse_fence(line)
                && m == open_m
                && len >= open_len
                && info.is_empty()
            {
                fence = None;
            }
        } else if let Some((m, len, _)) = parse_fence(line) {
            fence = Some((m, len));
            is_code = true;
        }
        lines.push((offset, line.trim(), is_code));
        offset += line.len();
    }

    let mut parsed = Vec::new();
    let mut body_end = text.len();
    for (offset, line, is_code) in lines.into_iter().rev() {
        if line.is_empty() {
            continue;
        }
        if is_code {
            break;
        }
        let Some((range, recipient)) = mentions(line, &members)
            .into_iter()
            .next()
            .filter(|(range, _)| range.start == 1)
        else {
            break;
        };
        let suffix = &line[range.end..];
        if !suffix.chars().next().is_some_and(|c| {
            c.is_whitespace() || matches!(c, ':' | '：' | ',' | '，')
        }) {
            break;
        }
        let task = suffix
            .trim_start()
            .trim_start_matches([':', '：', ',', '，'])
            .trim();
        if task.is_empty() {
            break;
        }
        if recipient != sender_id
            && let Some(member) = participants.iter().find(|p| p.id == recipient)
        {
            parsed.push((member.id.clone(), member.name.clone(), task.to_owned()));
        }
        body_end = offset;
    }
    parsed.reverse();
    let mut seen = HashSet::new();
    parsed.retain(|(id, _, _)| seen.insert(id.clone()));
    (text[..body_end].trim_end().to_owned(), parsed)
}

pub(crate) fn handle_output(
    tx: &Transaction<'_>,
    job: &JobContext<'_>,
    raw_text: String,
    model: Option<&str>,
    terminal: Option<&TerminalSnapshot>,
) -> DbResult<Result<(), String>> {
    let ctx = load_context(tx, job.collaboration_id, job.collaboration_task_id, job.agent_id)?;
    let (body, raw_block) = extract_collab_block(&raw_text);
    let is_coordinator = ctx.current_task.is_none();

    if is_coordinator {
        handle_coordinator_output(tx, job, &ctx, body, raw_block, model, terminal)
    } else {
        let Some(task) = ctx.current_task.clone() else {
            return Ok(Err("协作任务已不存在".to_owned()));
        };
        handle_worker_output(tx, job, &ctx, &task, body, raw_block, model, terminal)
    }
}

fn handle_coordinator_output(
    tx: &Transaction<'_>,
    job: &JobContext<'_>,
    ctx: &CollaborationContext,
    body: String,
    raw_block: Option<Result<RawCollabDecision, String>>,
    model: Option<&str>,
    terminal: Option<&TerminalSnapshot>,
) -> DbResult<Result<(), String>> {
    let decision = match raw_block {
        Some(Ok(raw)) => match normalize_decision(
            raw,
            &body,
            job.agent_id,
            &ctx.participants,
            &ctx.tasks,
            true,
        ) {
            Ok(decision) => decision,
            Err(error) => {
                if body.trim().is_empty() {
                    return Ok(Err(error));
                }
                let text = format!("{body}\n协作方案未生效（{error}）");
                save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &text,
                    model,
                    terminal,
                )?;
                tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                touch_collaboration(tx, job.collaboration_id, "failed")?;
                return Ok(Ok(()));
            }
        },
        Some(Err(error)) => {
            if body.trim().is_empty() {
                return Ok(Err(error));
            }
            let text = format!("{body}\n协作方案未生效（{error}）");
            save_chat_message(
                tx,
                job,
                &ctx.collaboration.anchor_message_id,
                &text,
                model,
                terminal,
            )?;
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            touch_collaboration(tx, job.collaboration_id, "failed")?;
            return Ok(Ok(()));
        }
        None => {
            // Fallback when coordinator replies without an ```agentgroup-collab block.
            if body.trim().is_empty() {
                return Ok(Err("CLI 未返回回复".to_owned()));
            }
            let (clean_body, mention_delegates) =
                parse_legacy_mentions(&body, &ctx.participants, job.agent_id);
            let display_body = if clean_body.is_empty() {
                body.clone()
            } else {
                clean_body
            };
            let msg_id = save_chat_message(
                tx,
                job,
                &ctx.collaboration.anchor_message_id,
                &display_body,
                model,
                terminal,
            )?;
            tx.execute(
                "INSERT INTO collaboration_tasks(collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,result_message_id,result_summary,attempt,created_by,position)
                 VALUES (?,'T0',?,?,?,?,'[]','completed',?,?,1,?,0)",
                params![
                    job.collaboration_id,
                    job.agent_id,
                    job.agent.name,
                    short_title(&ctx.request_text),
                    ctx.request_text,
                    msg_id,
                    truncate_chars(&display_body, RESULT_SUMMARY_MAX_CHARS),
                    job.agent_id,
                ],
            )?;
            if !mention_delegates.is_empty() {
                for (index, (agent_id, agent_name, desc)) in mention_delegates.into_iter().enumerate() {
                    let key = format!("T{}", index + 1);
                    tx.execute(
                        "INSERT INTO collaboration_tasks(collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,created_by,position)
                         VALUES (?,?,?,?,?,?,?,'waiting',?,?)",
                        params![
                            job.collaboration_id,
                            key,
                            agent_id,
                            agent_name,
                            short_title(&desc),
                            desc,
                            "[\"T0\"]",
                            job.agent_id,
                            (index + 1) as i64,
                        ],
                    )?;
                }
            } else {
                // Queue remaining participants for autonomous check/skip so no work is silently dropped.
                let mut pos = 1i64;
                for member in &ctx.participants {
                    if member.id == job.agent_id {
                        continue;
                    }
                    let key = format!("T{pos}");
                    let desc = format!(
                        "根据用户原始需求和已有回复，仅处理属于你职责的未完成部分；若无需处理请静默跳过。原始需求：{}",
                        ctx.request_text
                    );
                    tx.execute(
                        "INSERT INTO collaboration_tasks(collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,created_by,position)
                         VALUES (?,?,?,?,?,?,?,'waiting',?,?)",
                        params![
                            job.collaboration_id,
                            key,
                            member.id,
                            member.name,
                            FALLBACK_TASK_TITLE,
                            desc,
                            "[\"T0\"]",
                            job.agent_id,
                            pos,
                        ],
                    )?;
                    pos += 1;
                }
            }
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            touch_collaboration(tx, job.collaboration_id, "active")?;
            schedule_next_task(tx, job.collaboration_id)?;
            return Ok(Ok(()));
        }
    };

    match decision {
        Decision::Skip { .. } => {
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            touch_collaboration(tx, job.collaboration_id, "completed")?;
            Ok(Ok(()))
        }
        Decision::Fail { reason } => {
            if !body.trim().is_empty() {
                save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &body,
                    model,
                    terminal,
                )?;
                tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                touch_collaboration(tx, job.collaboration_id, "failed")?;
                Ok(Ok(()))
            } else {
                Ok(Err(reason))
            }
        }
        Decision::Plan {
            tasks,
            silent,
            warnings,
        } => {
            let mut message_id = None;
            let mut display_body = body.clone();
            for warning in &warnings {
                if !display_body.is_empty() {
                    display_body.push('\n');
                }
                display_body.push_str(warning);
            }
            if !silent && !display_body.trim().is_empty() {
                message_id = Some(save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &display_body,
                    model,
                    terminal,
                )?);
            }

            let summary = (!body.trim().is_empty())
                .then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS));
            let mut any_failed = false;

            for (index, task) in tasks.iter().enumerate() {
                let deps_json = serde_json::to_string(&task.depends_on)?;
                let (status, res_msg, res_summary, err, attempt) = if task.completed_by_self {
                    ("completed", message_id.as_deref(), summary.as_deref(), None, 1)
                } else if task.failed_by_self {
                    any_failed = true;
                    let fail_reason = summary.as_deref().unwrap_or("任务执行失败");
                    (
                        "failed",
                        message_id.as_deref(),
                        summary.as_deref(),
                        Some(fail_reason),
                        1,
                    )
                } else {
                    ("waiting", None, None, None, 0)
                };
                tx.execute(
                    "INSERT INTO collaboration_tasks(
                         collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,
                         status,result_message_id,result_summary,error,last_error,attempt,created_by,position
                     ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                    params![
                        job.collaboration_id,
                        task.key,
                        task.agent_id,
                        task.agent_name,
                        task.title,
                        task.description,
                        deps_json,
                        status,
                        res_msg,
                        res_summary,
                        err,
                        err,
                        attempt,
                        job.agent_id,
                        index as i64,
                    ],
                )?;
            }

            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            if any_failed {
                touch_collaboration(tx, job.collaboration_id, "failed")?;
            } else {
                touch_collaboration(tx, job.collaboration_id, "active")?;
                schedule_next_task(tx, job.collaboration_id)?;
            }
            Ok(Ok(()))
        }
        _ => Ok(Err("协调者决策无效".to_owned())),
    }
}

fn handle_worker_output(
    tx: &Transaction<'_>,
    job: &JobContext<'_>,
    ctx: &CollaborationContext,
    current: &CollaborationTask,
    body: String,
    raw_block: Option<Result<RawCollabDecision, String>>,
    model: Option<&str>,
    terminal: Option<&TerminalSnapshot>,
) -> DbResult<Result<(), String>> {
    let decision = match raw_block {
        Some(Ok(raw)) => match normalize_decision(
            raw,
            &body,
            job.agent_id,
            &ctx.participants,
            &ctx.tasks,
            false,
        ) {
            Ok(decision) => decision,
            Err(error) => {
                if body.trim().is_empty() {
                    return Ok(Err(error));
                }
                let text = format!("{body}\n协作操作未生效（{error}）");
                let msg_id = save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &text,
                    model,
                    terminal,
                )?;
                tx.execute(
                    "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                    params![msg_id, truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS), current.id],
                )?;
                tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                schedule_next_task(tx, job.collaboration_id)?;
                return Ok(Ok(()));
            }
        },
        Some(Err(error)) => {
            if body.trim().is_empty() {
                return Ok(Err(error));
            }
            let text = format!("{body}\n协作操作未生效（{error}）");
            let msg_id = save_chat_message(
                tx,
                job,
                &ctx.collaboration.anchor_message_id,
                &text,
                model,
                terminal,
            )?;
            tx.execute(
                "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                params![msg_id, truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS), current.id],
            )?;
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            schedule_next_task(tx, job.collaboration_id)?;
            return Ok(Ok(()));
        }
        None => Decision::Complete,
    };

    match decision {
        Decision::Complete => {
            if body.trim().is_empty() {
                return Ok(Err("CLI 未返回回复".to_owned()));
            }
            let msg_id = save_chat_message(
                tx,
                job,
                &ctx.collaboration.anchor_message_id,
                &body,
                model,
                terminal,
            )?;
            tx.execute(
                "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                params![msg_id, truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS), current.id],
            )?;
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            schedule_next_task(tx, job.collaboration_id)?;
            Ok(Ok(()))
        }
        Decision::Skip { reason } => {
            tx.execute(
                "UPDATE collaboration_tasks SET status='skipped', result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                params![reason.as_deref(), current.id],
            )?;
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            schedule_next_task(tx, job.collaboration_id)?;
            Ok(Ok(()))
        }
        Decision::Fail { reason } => {
            if !body.trim().is_empty() {
                let msg_id = save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &body,
                    model,
                    terminal,
                )?;
                tx.execute(
                    "UPDATE collaboration_tasks SET status='failed', result_message_id=?, result_summary=?, error=?, last_error=? WHERE id=?",
                    params![
                        msg_id,
                        truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS),
                        reason,
                        reason,
                        current.id,
                    ],
                )?;
                tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                touch_collaboration(tx, job.collaboration_id, "failed")?;
                Ok(Ok(()))
            } else {
                Ok(Err(reason))
            }
        }
        Decision::Claim { task_key } => {
            let outcome = claim_task(tx, job.collaboration_id, &task_key, job.agent_id)?;
            match outcome {
                ClaimResult::RejectedAlreadyOwned { owner_name, .. } => {
                    if !body.trim().is_empty() {
                        let msg_id = save_chat_message(
                            tx,
                            job,
                            &ctx.collaboration.anchor_message_id,
                            &body,
                            model,
                            terminal,
                        )?;
                        tx.execute(
                            "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                            params![msg_id, truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS), current.id],
                        )?;
                        tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                        schedule_next_task(tx, job.collaboration_id)?;
                        Ok(Ok(()))
                    } else {
                        // Keep current task waiting on the claimed task if it is still unfinished and acyclic.
                        let target_task = ctx
                            .tasks
                            .iter()
                            .find(|t| t.task_key.eq_ignore_ascii_case(&task_key));
                        if let Some(target) = target_task
                            && matches!(target.status.as_str(), "waiting" | "queued" | "running")
                        {
                            let mut next_deps = current.depends_on.clone();
                            if !next_deps.contains(&target.task_key) {
                                next_deps.push(target.task_key.clone());
                            }
                            let graph: Vec<(String, Vec<String>)> = ctx
                                .tasks
                                .iter()
                                .map(|t| {
                                    if t.id == current.id {
                                        (t.task_key.clone(), next_deps.clone())
                                    } else {
                                        (t.task_key.clone(), t.depends_on.clone())
                                    }
                                })
                                .collect();
                            if validate_acyclic(&graph).is_ok() {
                                tx.execute(
                                    "UPDATE collaboration_tasks SET status='waiting', depends_on=? WHERE id=?",
                                    params![serde_json::to_string(&next_deps)?, current.id],
                                )?;
                                tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                                schedule_next_task(tx, job.collaboration_id)?;
                                return Ok(Ok(()));
                            }
                        }
                        Ok(Err(format!("任务 {task_key} 已由 {owner_name} 负责，拒绝重复认领")))
                    }
                }
                ClaimResult::Claimed => {
                    if !body.trim().is_empty() {
                        let msg_id = save_chat_message(
                            tx,
                            job,
                            &ctx.collaboration.anchor_message_id,
                            &body,
                            model,
                            terminal,
                        )?;
                        tx.execute(
                            "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                            params![msg_id, truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS), current.id],
                        )?;
                    } else {
                        tx.execute(
                            "UPDATE collaboration_tasks SET status='completed', error=NULL, last_error=NULL WHERE id=?",
                            [current.id],
                        )?;
                    }
                    tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                    schedule_next_task(tx, job.collaboration_id)?;
                    Ok(Ok(()))
                }
                ClaimResult::RejectedCompleted | ClaimResult::NotFound => {
                    if !body.trim().is_empty() {
                        let msg_id = save_chat_message(
                            tx,
                            job,
                            &ctx.collaboration.anchor_message_id,
                            &body,
                            model,
                            terminal,
                        )?;
                        tx.execute(
                            "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                            params![msg_id, truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS), current.id],
                        )?;
                        tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                        schedule_next_task(tx, job.collaboration_id)?;
                        Ok(Ok(()))
                    } else {
                        Ok(Err("目标任务不可认领".to_owned()))
                    }
                }
            }
        }
        Decision::Rework {
            target_agent_id,
            target_agent_name,
            task: rework_task,
            resume_self,
        } => apply_rework(
            tx,
            job,
            ctx,
            current,
            body,
            model,
            terminal,
            &target_agent_id,
            &target_agent_name,
            &rework_task,
            resume_self,
        ),
        Decision::Delegate {
            delegates,
            wait_for_keys,
            warnings,
        } => {
            if !wait_for_keys.is_empty()
                && delegates.len() == 1
                && wait_for_keys.iter().any(|k| k == &delegates[0].key)
            {
                let d = &delegates[0];
                return apply_rework(
                    tx,
                    job,
                    ctx,
                    current,
                    body,
                    model,
                    terminal,
                    &d.agent_id,
                    &d.agent_name,
                    &d.description,
                    true,
                );
            }

            let mut display_body = body.clone();
            for warning in &warnings {
                if !display_body.is_empty() {
                    display_body.push('\n');
                }
                display_body.push_str(warning);
            }
            let msg_id = if !display_body.trim().is_empty() {
                Some(save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &display_body,
                    model,
                    terminal,
                )?)
            } else {
                None
            };

            let mut graph: Vec<(String, Vec<String>)> = ctx
                .tasks
                .iter()
                .map(|t| (t.task_key.clone(), t.depends_on.clone()))
                .collect();
            let mut next_position = ctx
                .tasks
                .iter()
                .map(|t| t.position)
                .max()
                .unwrap_or(0)
                + 1;
            let mut added_keys = Vec::new();
            let waiting_on_delegates = !wait_for_keys.is_empty();

            if waiting_on_delegates && ctx.collaboration.rework_count >= MAX_REWORK_ROUNDS {
                tx.execute(
                    "UPDATE collaboration_tasks SET status='failed', error='协作返工次数已达上限', last_error='协作返工次数已达上限' WHERE id=?",
                    [current.id],
                )?;
                tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                touch_collaboration(tx, job.collaboration_id, "failed")?;
                return Ok(Ok(()));
            }

            for d in delegates {
                // Prevent duplicate task creation for a bot that already owns an active or completed task
                // unless this is an explicit wait_for prerequisite round.
                let existing_for_bot = ctx
                    .tasks
                    .iter()
                    .find(|t| t.agent_id.as_deref() == Some(d.agent_id.as_str()));
                if let Some(existing) = existing_for_bot
                    && !waiting_on_delegates
                {
                    if existing.status == "waiting" && existing.title == FALLBACK_TASK_TITLE {
                        tx.execute(
                            "UPDATE collaboration_tasks SET title=?, description=? WHERE id=?",
                            params![d.title, d.description, existing.id],
                        )?;
                    }
                    continue;
                }

                let mut deps = d.depends_on.clone();
                if !waiting_on_delegates && !deps.contains(&current.task_key) {
                    deps.push(current.task_key.clone());
                }
                let mut candidate_graph = graph.clone();
                candidate_graph.push((d.key.clone(), deps.clone()));
                if waiting_on_delegates {
                    for (k, existing_deps) in &mut candidate_graph {
                        if k == &current.task_key && !existing_deps.contains(&d.key) {
                            existing_deps.push(d.key.clone());
                        }
                    }
                }
                if validate_acyclic(&candidate_graph).is_err() {
                    continue;
                }
                graph = candidate_graph;

                tx.execute(
                    "INSERT INTO collaboration_tasks(collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,created_by,position)
                     VALUES (?,?,?,?,?,?,?,'waiting',?,?)",
                    params![
                        job.collaboration_id,
                        d.key,
                        d.agent_id,
                        d.agent_name,
                        d.title,
                        d.description,
                        serde_json::to_string(&deps)?,
                        job.agent_id,
                        if waiting_on_delegates {
                            current.position
                        } else {
                            let p = next_position;
                            next_position += 1;
                            p
                        },
                    ],
                )?;
                added_keys.push(d.key);
            }

            // Also support waiting on existing unfinished tasks in the collaboration table.
            let mut wait_targets = added_keys.clone();
            for key in &wait_for_keys {
                if wait_targets.contains(key) || key == &current.task_key {
                    continue;
                }
                if ctx.tasks.iter().any(|t| {
                    t.task_key == *key
                        && matches!(t.status.as_str(), "waiting" | "queued" | "running")
                }) {
                    let mut candidate_graph = graph.clone();
                    for (k, existing_deps) in &mut candidate_graph {
                        if k == &current.task_key && !existing_deps.contains(key) {
                            existing_deps.push(key.clone());
                        }
                    }
                    if validate_acyclic(&candidate_graph).is_ok() {
                        graph = candidate_graph;
                        wait_targets.push(key.clone());
                    }
                }
            }

            if waiting_on_delegates && !wait_targets.is_empty() {
                tx.execute(
                    "UPDATE collaborations SET rework_count=rework_count+1 WHERE id=?",
                    [job.collaboration_id],
                )?;
                let mut next_deps = current.depends_on.clone();
                for k in wait_targets {
                    if !next_deps.contains(&k) {
                        next_deps.push(k);
                    }
                }
                tx.execute(
                    "UPDATE collaboration_tasks SET status='waiting', depends_on=?, result_message_id=coalesce(?,result_message_id), result_summary=coalesce(?,result_summary) WHERE id=?",
                    params![
                        serde_json::to_string(&next_deps)?,
                        msg_id.as_deref(),
                        (!body.trim().is_empty()).then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS)),
                        current.id,
                    ],
                )?;
            } else {
                tx.execute(
                    "UPDATE collaboration_tasks SET status='completed', result_message_id=coalesce(?,result_message_id), result_summary=coalesce(?,result_summary), error=NULL, last_error=NULL WHERE id=?",
                    params![
                        msg_id.as_deref(),
                        (!body.trim().is_empty()).then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS)),
                        current.id,
                    ],
                )?;
            }
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            schedule_next_task(tx, job.collaboration_id)?;
            Ok(Ok(()))
        }
        Decision::Plan { .. } => Ok(Err("执行阶段不支持重新覆盖协作方案".to_owned())),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_rework(
    tx: &Transaction<'_>,
    job: &JobContext<'_>,
    ctx: &CollaborationContext,
    current: &CollaborationTask,
    body: String,
    model: Option<&str>,
    terminal: Option<&TerminalSnapshot>,
    target_agent_id: &str,
    target_agent_name: &str,
    rework_task: &str,
    resume_self: bool,
) -> DbResult<Result<(), String>> {
    let over_limit = ctx.collaboration.rework_count >= MAX_REWORK_ROUNDS;
    let mut display_body = body.clone();
    if over_limit {
        if !display_body.is_empty() {
            display_body.push('\n');
        }
        display_body.push_str("协作返工次数已达上限，已停止自动返工。");
    }

    let msg_id = if !display_body.trim().is_empty() {
        Some(save_chat_message(
            tx,
            job,
            &ctx.collaboration.anchor_message_id,
            &display_body,
            model,
            terminal,
        )?)
    } else {
        None
    };

    if over_limit {
        tx.execute(
            "UPDATE collaboration_tasks SET status='failed', result_message_id=coalesce(?,result_message_id), result_summary=coalesce(?,result_summary), error='协作返工次数已达上限', last_error='协作返工次数已达上限' WHERE id=?",
            params![
                msg_id.as_deref(),
                (!body.trim().is_empty()).then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS)),
                current.id,
            ],
        )?;
        tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
        touch_collaboration(tx, job.collaboration_id, "failed")?;
        return Ok(Ok(()));
    }

    let mut used_keys: HashSet<String> = ctx
        .tasks
        .iter()
        .map(|t| t.task_key.to_lowercase())
        .collect();
    let next_round = ctx.collaboration.rework_count + 1;
    let rework_key = allocate_key(Some(&format!("R{next_round}")), &mut used_keys, "R");

    if resume_self {
        let mut next_deps = current.depends_on.clone();
        next_deps.push(rework_key.clone());
        let mut graph: Vec<(String, Vec<String>)> = ctx
            .tasks
            .iter()
            .map(|t| {
                if t.id == current.id {
                    (t.task_key.clone(), next_deps.clone())
                } else {
                    (t.task_key.clone(), t.depends_on.clone())
                }
            })
            .collect();
        graph.push((rework_key.clone(), Vec::new()));
        if let Err(err) = validate_acyclic(&graph) {
            return Ok(Err(err));
        }

        tx.execute(
            "UPDATE collaborations SET rework_count=? WHERE id=?",
            params![next_round, job.collaboration_id],
        )?;
        tx.execute(
            "INSERT INTO collaboration_tasks(collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,created_by,position)
             VALUES (?,?,?,?,?,?,'[]','waiting',?,?)",
            params![
                job.collaboration_id,
                rework_key,
                target_agent_id,
                target_agent_name,
                short_title(rework_task),
                rework_task,
                job.agent_id,
                current.position,
            ],
        )?;
        tx.execute(
            "UPDATE collaboration_tasks
             SET status='waiting', depends_on=?, result_message_id=coalesce(?,result_message_id), result_summary=coalesce(?,result_summary), error=NULL, last_error=NULL
             WHERE id=?",
            params![
                serde_json::to_string(&next_deps)?,
                msg_id.as_deref(),
                (!body.trim().is_empty()).then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS)),
                current.id,
            ],
        )?;
    } else {
        tx.execute(
            "UPDATE collaborations SET rework_count=? WHERE id=?",
            params![next_round, job.collaboration_id],
        )?;
        tx.execute(
            "INSERT INTO collaboration_tasks(collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,created_by,position)
             VALUES (?,?,?,?,?,?,?,'waiting',?,?)",
            params![
                job.collaboration_id,
                rework_key,
                target_agent_id,
                target_agent_name,
                short_title(rework_task),
                rework_task,
                serde_json::to_string(&[&current.task_key])?,
                job.agent_id,
                current.position,
            ],
        )?;
        for task in &ctx.tasks {
            if task.status == "waiting" && task.depends_on.contains(&current.task_key) {
                let mut deps = task.depends_on.clone();
                if !deps.contains(&rework_key) {
                    deps.push(rework_key.clone());
                }
                tx.execute(
                    "UPDATE collaboration_tasks SET depends_on=? WHERE id=?",
                    params![serde_json::to_string(&deps)?, task.id],
                )?;
            }
        }
        tx.execute(
            "UPDATE collaboration_tasks
             SET status='completed', result_message_id=coalesce(?,result_message_id), result_summary=coalesce(?,result_summary), error=NULL, last_error=NULL
             WHERE id=?",
            params![
                msg_id.as_deref(),
                (!body.trim().is_empty()).then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS)),
                current.id,
            ],
        )?;
    }

    tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
    schedule_next_task(tx, job.collaboration_id)?;
    Ok(Ok(()))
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
        "UPDATE collaboration_tasks SET status='running', error=NULL WHERE id=?",
        [task_id],
    )?;
    Ok(())
}

pub(crate) fn recover_interrupted(tx: &Transaction<'_>) -> DbResult<()> {
    let has_table: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='collaboration_tasks')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(());
    }
    tx.execute(
        "UPDATE collaboration_tasks SET status='failed', error='上次执行已中断', last_error='上次执行已中断'
         WHERE status='running'",
        [],
    )?;
    tx.execute(
        "UPDATE collaborations SET status='failed', updated_at=CAST(unixepoch('subsec') * 1000 AS INTEGER)
         WHERE status IN ('planning', 'active') AND (
             EXISTS (SELECT 1 FROM collaboration_tasks t WHERE t.collaboration_id=collaborations.id AND t.status='failed')
             OR EXISTS (SELECT 1 FROM reply_jobs j WHERE j.collaboration_id=collaborations.id AND j.status='failed')
         )",
        [],
    )?;
    Ok(())
}

pub(crate) fn on_retry_job(tx: &Transaction<'_>, job_id: i64) -> DbResult<()> {
    let links: Option<(Option<i64>, Option<i64>)> = tx
        .query_row(
            "SELECT collaboration_id, collaboration_task_id FROM reply_jobs WHERE id=?",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((Some(collab_id), task_id)) = links else {
        return Ok(());
    };
    if let Some(task_id) = task_id {
        tx.execute(
            "UPDATE collaboration_tasks SET status='queued', error=NULL WHERE id=? AND status='failed'",
            [task_id],
        )?;
        touch_collaboration(tx, collab_id, "active")?;
    } else {
        touch_collaboration(tx, collab_id, "planning")?;
    }
    Ok(())
}

pub(crate) fn job_collaboration_links(
    tx: &Transaction<'_>,
    job_id: i64,
) -> DbResult<Option<(i64, Option<i64>)>> {
    let links: Option<(Option<i64>, Option<i64>)> = tx
        .query_row(
            "SELECT collaboration_id, collaboration_task_id FROM reply_jobs WHERE id=? AND status='failed'",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(match links {
        Some((Some(collab_id), task_id)) => Some((collab_id, task_id)),
        _ => None,
    })
}

pub(crate) fn after_dismiss_job(
    tx: &Transaction<'_>,
    collab_id: i64,
    task_id: Option<i64>,
) -> DbResult<()> {
    let Some(task_id) = task_id else {
        touch_collaboration(tx, collab_id, "cancelled")?;
        return Ok(());
    };

    tx.execute(
        "UPDATE collaboration_tasks SET status='cancelled' WHERE id=?",
        [task_id],
    )?;

    // Cancel transitively dependent waiting tasks.
    let tasks = load_tasks(tx, collab_id)?;
    let mut cancelled_keys: HashSet<String> = tasks
        .iter()
        .filter(|t| t.status == "cancelled")
        .map(|t| t.task_key.clone())
        .collect();
    loop {
        let mut changed = false;
        for task in &tasks {
            if task.status == "waiting"
                && !cancelled_keys.contains(&task.task_key)
                && task.depends_on.iter().any(|d| cancelled_keys.contains(d))
            {
                tx.execute(
                    "UPDATE collaboration_tasks SET status='cancelled' WHERE id=?",
                    [task.id],
                )?;
                cancelled_keys.insert(task.task_key.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // If an independent branch can still run, continue it; otherwise close the collaboration.
    schedule_next_task(tx, collab_id)?;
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
        lines.push(format!("- {author}：{}", truncate_chars(&cleaned, max_chars)));
    }
    Ok(lines)
}

pub(crate) fn try_resume_on_user_message(
    tx: &Transaction<'_>,
    group_id: &str,
    new_message_id: &str,
    text: &str,
    mentioned_ids: &[String],
) -> DbResult<bool> {
    if mentioned_ids.len() >= 2 {
        return Ok(false);
    }

    // Check the latest user message in this group BEFORE new_message_id.
    let previous_user_message: Option<String> = tx
        .query_row(
            "SELECT id FROM messages
             WHERE group_id=? AND author_id IS NULL AND id<>?
             ORDER BY rowid DESC LIMIT 1",
            params![group_id, new_message_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(prev_msg_id) = previous_user_message else {
        return Ok(false);
    };

    let failed_collab_id: Option<i64> = tx
        .query_row(
            "SELECT id FROM collaborations
             WHERE group_id=? AND status='failed' AND anchor_message_id=?
             ORDER BY id DESC LIMIT 1",
            params![group_id, prev_msg_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(collab_id) = failed_collab_id else {
        return Ok(false);
    };

    let collab = load_collaboration(tx, collab_id)?;
    let tasks = load_tasks(tx, collab_id)?;
    let continuation = has_continuation_intent(text);

    let should_resume = if mentioned_ids.is_empty() {
        continuation
    } else {
        let target = &mentioned_ids[0];
        let addresses_failed_owner = tasks
            .iter()
            .any(|t| t.status == "failed" && t.agent_id.as_deref() == Some(target.as_str()))
            || (tasks.is_empty() && collab.coordinator_id.as_deref() == Some(target.as_str()));
        addresses_failed_owner || (continuation && collab.participants.iter().any(|p| p == target))
    };

    if !should_resume {
        return Ok(false);
    }

    // Clear stale failed jobs from the previous attempt so the resumed job anchors cleanly
    // beneath the new user message.
    tx.execute(
        "DELETE FROM reply_jobs WHERE collaboration_id=? AND status='failed'",
        [collab_id],
    )?;
    tx.execute(
        "UPDATE collaborations
         SET anchor_message_id=?, continuation_note=?, updated_at=CAST(unixepoch('subsec') * 1000 AS INTEGER)
         WHERE id=?",
        params![new_message_id, text.trim(), collab_id],
    )?;

    if tasks.is_empty() {
        let Some(coordinator_id) = collab.coordinator_id else {
            return Ok(false);
        };
        touch_collaboration(tx, collab_id, "planning")?;
        tx.execute(
            "INSERT INTO reply_jobs(group_id,agent_id,message_id,collaboration_id) VALUES (?,?,?,?)",
            params![group_id, coordinator_id, new_message_id, collab_id],
        )?;
        return Ok(true);
    }

    // Preserve all completed/skipped tasks; reset only failed tasks to waiting so
    // schedule_next_task resumes from the failure point.
    tx.execute(
        "UPDATE collaboration_tasks SET status='waiting', error=NULL WHERE collaboration_id=? AND status='failed'",
        [collab_id],
    )?;
    touch_collaboration(tx, collab_id, "active")?;
    schedule_next_task(tx, collab_id)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;

    #[test]
    fn acyclic_validation_accepts_dags_and_rejects_cycles() {
        assert!(validate_acyclic(&[
            ("T1".into(), vec![]),
            ("T2".into(), vec!["T1".into()]),
            ("T3".into(), vec!["T1".into(), "T2".into()]),
        ]).is_ok());
        assert!(validate_acyclic(&[
            ("T1".into(), vec!["T1".into()]),
        ]).is_err());
        assert!(validate_acyclic(&[
            ("T1".into(), vec!["T2".into()]),
            ("T2".into(), vec!["T1".into()]),
        ]).is_err());
        assert!(validate_acyclic(&[
            ("T1".into(), vec![]),
            ("T2".into(), vec!["T1".into(), "T3".into()]),
            ("T3".into(), vec!["T2".into()]),
        ]).is_err());
    }

    #[test]
    fn collab_block_extraction_ignores_nested_examples_and_mid_body_blocks() {
        let nested = "示例：\n````markdown\n```agentgroup-collab\n{\"action\":\"skip\"}\n```\n````";
        let (body, block) = extract_collab_block(nested);
        assert!(block.is_none());
        assert_eq!(body, nested);

        let mid = "```agentgroup-collab\n{\"action\":\"skip\"}\n```\n上面是示例格式。";
        let (body, block) = extract_collab_block(mid);
        assert!(block.is_none());
        assert_eq!(body, mid);

        let trailing = "代码已提交。\n\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[]}\n```\n";
        let (body, block) = extract_collab_block(trailing);
        assert_eq!(body, "代码已提交。");
        assert!(block.unwrap().is_ok());
    }

    #[test]
    fn continuation_intent_distinguishes_resume_from_new_requests() {
        for text in ["证书已经配置好了，继续。", "继续", "重试", "环境修好了，接着发布", "please continue"] {
            assert!(has_continuation_intent(text), "expected continuation for {text:?}");
        }
        for text in ["把首页标题改成产品中心", "帮我分析为什么登录失败", "新增一个用户管理页面"] {
            assert!(!has_continuation_intent(text), "unexpected continuation for {text:?}");
        }
    }

    #[test]
    fn task_claim_enforces_single_ownership() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database.transaction(|tx| {
            tx.execute("INSERT INTO projects(id,name,path) VALUES ('p','P',?)", [directory.path().to_str().unwrap()])?;
            tx.execute_batch(
                "INSERT INTO chat_groups(id,project_id,name) VALUES ('g','p','G');
                 INSERT INTO agents(id,name,role,cli) VALUES
                     ('git','Git助手','版本控制、代码提交、分支管理','codex'),
                     ('devops','DevOps','构建、部署、版本发布','codex');
                 INSERT INTO group_members(group_id,agent_id,position) VALUES ('g','git',0),('g','devops',1);
                 INSERT INTO messages(id,group_id,text) VALUES ('req','g','@Git助手 @DevOps 提交代码并发布');",
            )?;
            let collab_id = create_collaboration(tx, "g", "req", &["git".into(), "devops".into()])?;
            tx.execute(
                "INSERT INTO collaboration_tasks(collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,position)
                 VALUES (?,'T1','git','Git助手','提交代码','提交代码','[]','running',0),
                        (?,'T2','devops','DevOps','构建发布','构建发布','[\"T1\"]','waiting',1)",
                params![collab_id, collab_id],
            )?;
            let rejected = claim_task(tx, collab_id, "T1", "devops")?;
            assert_eq!(
                rejected,
                ClaimResult::RejectedAlreadyOwned {
                    owner_id: "git".into(),
                    owner_name: "Git助手".into(),
                }
            );
            assert_eq!(claim_task(tx, collab_id, "T1", "git")?, ClaimResult::Claimed);
            tx.execute(
                "UPDATE collaboration_tasks SET status='completed' WHERE collaboration_id=? AND task_key='T1'",
                [collab_id],
            )?;
            assert_eq!(claim_task(tx, collab_id, "T1", "devops")?, ClaimResult::RejectedCompleted);
            Ok(())
        }).unwrap();
    }
}
