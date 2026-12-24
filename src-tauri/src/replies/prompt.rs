use std::{
    collections::HashSet,
    fmt::Write,
    path::{Path, PathBuf},
};

use rusqlite::{OptionalExtension, Transaction, params};

use super::{Job, context, parser::Reply};
use crate::{
    attachments,
    collaboration,
    database::{Agent, DbResult, append_trait_summary, parse_agent_tags},
    roles,
};

const PRIOR_HISTORY_LIMIT: i64 = context::RECENT_RAW_WINDOW;
const PRIOR_MESSAGE_MAX_CHARS: usize = 500;
const SUMMARY_PROMPT_BUDGET_CHARS: usize = 1400;
const RECENT_HISTORY_BUDGET_CHARS: usize = 2200;
const HANDOFF_BUDGET_CHARS: usize = 2400;
const DISPATCHER_HANDOFF_MAX_CHARS: usize = 600;
const TEAMMATE_HANDOFF_MAX_CHARS: usize = 400;

pub(super) struct StandardPromptInput {
    pub(super) turn: i64,
    pub(super) request: String,
    pub(super) extra_context: String,
    pub(super) task: Option<String>,
    pub(super) source_message_id: String,
    pub(super) dispatcher_name: String,
    pub(super) targets: String,
}

fn load_message_attachments(
    tx: &Transaction<'_>,
    data_dir: Option<&Path>,
    message_id: &str,
) -> DbResult<Vec<(String, PathBuf)>> {
    let Some(data_dir) = data_dir else {
        return Ok(Vec::new());
    };
    let mut stmt = tx.prepare(
        "SELECT name, storage_name FROM message_attachments WHERE message_id=? ORDER BY position, rowid",
    )?;
    let rows = stmt
        .query_map([message_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut resolved = Vec::new();
    for (name, storage_name) in rows {
        if let Some(path) = attachments::resolve_path(data_dir, &storage_name)
            && path.is_file()
        {
            resolved.push((name, path));
        }
    }
    Ok(resolved)
}

pub(super) fn load_quote_and_attachments(
    tx: &Transaction<'_>,
    data_dir: Option<&Path>,
    request_id: &str,
    quote_id: Option<&str>,
) -> DbResult<(String, Vec<PathBuf>)> {
    let mut section = String::new();
    let mut attachment_entries = load_message_attachments(tx, data_dir, request_id)?;
    let mut seen: HashSet<PathBuf> = attachment_entries
        .iter()
        .map(|(_, path)| path.clone())
        .collect();
    if let Some(qid) = quote_id {
        if let Some((author, text)) = tx
            .query_row(
                "SELECT coalesce(author_name, '用户'), text FROM messages WHERE id=?",
                [qid],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        {
            writeln!(
                section,
                "\n引用消息（{author}）：\n{}",
                truncate_chars(&text, DISPATCHER_HANDOFF_MAX_CHARS)
            )?;
        }
        for (name, path) in load_message_attachments(tx, data_dir, qid)? {
            if seen.insert(path.clone()) {
                attachment_entries.push((name, path));
            }
        }
    }
    if !attachment_entries.is_empty() {
        writeln!(section, "\n随附图片（请直接查看分析）：")?;
        for (name, path) in &attachment_entries {
            writeln!(section, "- {name}：{}", path.display())?;
        }
    }
    let paths = attachment_entries.into_iter().map(|(_, path)| path).collect();
    Ok((section, paths))
}

pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    match trimmed.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", trimmed[..end].trim_end()),
        None => trimmed.to_owned(),
    }
}

pub(super) fn strip_dispatch_lines(text: &str, members: &[(String, String)]) -> String {
    let normalized = collaboration::strip_collab_block(&text.replace("\r\n", "\n"));
    if let Some((body, _)) = normalized.rsplit_once("```agentgroup-tasks\n") {
        return body.trim().to_owned();
    }
    Reply::mention_tasks(&normalized, members)
        .0
        .trim()
        .to_owned()
}

pub(super) fn build_base_prompt(
    agent_id: &str,
    agent: &Agent,
    group_name: &str,
    topic: &str,
) -> String {
    let mut prompt = String::new();
    if let Some(role) = roles::role(agent_id) {
        writeln!(
            prompt,
            "{}",
            role.instructions(group_name, &agent.name, &agent.role)
        )
        .expect("writing to String cannot fail");
    } else {
        writeln!(
            prompt,
            "你在「{group_name}」工作群里是「{}」，负责{}。",
            agent.name, agent.role
        )
        .expect("writing to String cannot fail");
    }
    if !agent.strengths.is_empty() {
        writeln!(prompt, "你的特长：{}。", agent.strengths.join("、"))
            .expect("writing to String cannot fail");
    }
    if !agent.taboos.is_empty() {
        writeln!(
            prompt,
            "你的禁忌：{}。严禁执行禁忌范围内的事项，遇到此类需求请交由合适的成员处理或明确说明无法执行。",
            agent.taboos.join("、")
        )
        .expect("writing to String cannot fail");
    }
    prompt.push_str("在工作群里自然、简洁地沟通与交接，不写官腔或长篇报告；完成后简要说明做了什么、关键改动和需要下游留意的细节。\n");
    prompt.push_str("仅在当前工作目录内操作，遵守用户范围限制；单次工具报错时自行排查重试，只有最终无法完成时才停止派发并说明原因。\n");
    if !topic.trim().is_empty() {
        writeln!(prompt, "群组背景：{}", topic.trim()).expect("writing to String cannot fail");
    }
    prompt
}

pub(super) fn load_members_and_targets(
    tx: &Transaction<'_>,
    group_id: &str,
    agent_id: &str,
) -> DbResult<(Vec<(String, String)>, String)> {
    let mut member_query = tx.prepare(
        "SELECT a.id,a.name,a.role,a.strengths,a.taboos FROM group_members m JOIN agents a ON a.id=m.agent_id WHERE m.group_id=? ORDER BY m.position",
    )?;
    let mut recipients = member_query.query([group_id])?;
    let mut members = Vec::new();
    let mut targets = String::new();
    while let Some(row) = recipients.next()? {
        let member_id: String = row.get(0)?;
        let name: String = row.get(1)?;
        members.push((member_id.clone(), name.clone()));
        if roles::can_assign(agent_id, &member_id) {
            let specialty: String = row.get(2)?;
            let strengths_raw: String = row.get(3)?;
            let taboos_raw: String = row.get(4)?;
            let boundary = roles::role(&member_id).map_or(specialty.as_str(), |role| role.boundary);
            let description = append_trait_summary(
                boundary,
                &parse_agent_tags(&strengths_raw),
                &parse_agent_tags(&taboos_raw),
            );
            writeln!(targets, "@{name}：{description}")?;
        }
    }
    Ok((members, targets))
}

fn load_prior_lines(
    tx: &Transaction<'_>,
    group_id: &str,
    turn: i64,
    members: &[(String, String)],
) -> DbResult<Vec<String>> {
    let (summary, covered_until) = match context::load_summary(tx, group_id)? {
        Some(record) if record.covered_until_rowid < turn => (
            Some(truncate_chars(&record.summary, SUMMARY_PROMPT_BUDGET_CHARS)),
            record.covered_until_rowid,
        ),
        _ => (None, 0),
    };
    let mut prior_query = tx.prepare(
        "SELECT coalesce(m.author_name,'用户'), m.author_id IS NOT NULL, m.text FROM messages m
         LEFT JOIN messages original ON original.id=m.reply_to
         WHERE m.group_id=? AND coalesce(original.rowid,m.rowid)<? AND m.rowid>?
         ORDER BY m.rowid DESC LIMIT ?",
    )?;
    let prior_messages: Vec<(String, bool, String)> = prior_query
        .query_map(
            params![group_id, turn, covered_until, PRIOR_HISTORY_LIMIT],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?
        .collect::<Result<_, _>>()?;
    let mut recent_rev = Vec::new();
    let mut used_chars = 0usize;
    for (author, is_agent, text) in prior_messages {
        let cleaned = if is_agent {
            strip_dispatch_lines(&text, members)
        } else {
            text.trim().to_owned()
        };
        if cleaned.is_empty() {
            continue;
        }
        let entry = format!(
            "{author}：{}",
            truncate_chars(&cleaned, PRIOR_MESSAGE_MAX_CHARS)
        );
        let entry_chars = entry.chars().count();
        if !recent_rev.is_empty() && used_chars + entry_chars > RECENT_HISTORY_BUDGET_CHARS {
            break;
        }
        used_chars += entry_chars;
        recent_rev.push(entry);
    }
    let mut lines = Vec::new();
    if let Some(summary) = summary {
        lines.push(format!("历史对话摘要：\n{summary}"));
    }
    for line in recent_rev.into_iter().rev() {
        lines.push(line);
    }
    Ok(lines)
}

fn fit_handoff_lines(lines: Vec<String>) -> Vec<String> {
    let mut kept = Vec::new();
    let mut used_chars = 0usize;
    for line in lines.into_iter().rev() {
        let len = line.chars().count();
        if !kept.is_empty() && used_chars + len > HANDOFF_BUDGET_CHARS {
            break;
        }
        used_chars += len;
        kept.push(line);
    }
    kept.reverse();
    kept
}

pub(super) fn append_collaboration_prompt(
    tx: &Transaction<'_>,
    job: &mut Job,
    collaboration_id: i64,
    turn: i64,
) -> DbResult<()> {
    let collab_ctx = collaboration::load_context(
        tx,
        collaboration_id,
        job.collaboration_task_id,
        &job.agent_id,
    )?;
    let prior_lines = if job.collaboration_task_id.is_none() {
        load_prior_lines(tx, &job.group_id, turn, &job.members)?
    } else {
        Vec::new()
    };
    let handoff_lines = collaboration::collect_handoff_lines(
        tx,
        &collab_ctx,
        &job.members,
        strip_dispatch_lines,
        DISPATCHER_HANDOFF_MAX_CHARS,
    )?;
    let section = collaboration::build_prompt_section(
        &collab_ctx,
        &prior_lines,
        &fit_handoff_lines(handoff_lines),
    );
    job.prompt.push_str(&section);
    if job.group_session_resume && job.resume_input.is_none() {
        job.resume_input = Some(section.trim().to_owned());
    }
    Ok(())
}

pub(super) fn append_standard_prompt(
    tx: &Transaction<'_>,
    job: &mut Job,
    input: StandardPromptInput,
) -> DbResult<()> {
    let task = input
        .task
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let mut turn_section = String::new();
    if task.is_none() {
        let prior_lines = load_prior_lines(tx, &job.group_id, input.turn, &job.members)?;
        if !prior_lines.is_empty() {
            writeln!(job.prompt, "\n近期群聊背景：")?;
            for line in prior_lines {
                writeln!(job.prompt, "{line}")?;
            }
        }
        if !input.extra_context.is_empty() {
            turn_section.push_str(&input.extra_context);
        }
        writeln!(turn_section, "\n用户需求：{}", input.request)?;
    } else {
        if !input.extra_context.is_empty() {
            turn_section.push_str(&input.extra_context);
        }
        writeln!(turn_section, "\n用户原始需求：{}", input.request)?;
        writeln!(
            turn_section,
            "{}交办给你的任务：{}",
            input.dispatcher_name,
            task.as_deref().unwrap_or_default()
        )?;
    }
    let mut handoff_query = tx.prepare(
        "SELECT m.id, coalesce(m.author_name,'Bot'), m.text FROM messages m
         WHERE m.group_id=? AND m.reply_to=?
         ORDER BY m.rowid",
    )?;
    let handoffs: Vec<(String, String, String)> = handoff_query
        .query_map(params![job.group_id, job.request_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut handoff_lines = Vec::new();
    for (message_id, author, text) in handoffs {
        let cleaned = strip_dispatch_lines(&text, &job.members);
        if cleaned.is_empty()
            || (message_id == input.source_message_id
                && cleaned.starts_with('@')
                && task
                    .as_deref()
                    .is_some_and(|task| task.contains('\n') && cleaned.ends_with(task)))
        {
            continue;
        }
        let limit = if message_id == input.source_message_id {
            DISPATCHER_HANDOFF_MAX_CHARS
        } else {
            TEAMMATE_HANDOFF_MAX_CHARS
        };
        handoff_lines.push(format!("- {author}：{}", truncate_chars(&cleaned, limit)));
    }
    let handoff_lines = fit_handoff_lines(handoff_lines);
    if !handoff_lines.is_empty() {
        writeln!(turn_section, "\n本轮 Bot 交接：")?;
        for line in handoff_lines {
            writeln!(turn_section, "{line}")?;
        }
    }
    if !input.targets.is_empty() {
        writeln!(turn_section, "\n可协作派发的 Bot：\n{}", input.targets)?;
        turn_section.push_str("以上是可用 Bot，不是必须安排的任务清单。仅在当前需求确实需要对应职责时派发具体任务；未派发的 Bot 不参与本轮。无需协作时直接回复，后续阶段的任务在需要交接时再派发。\n");
        if job.agent_id == "planner" {
            turn_section.push_str("先理解用户需求和已有交付，再决定派发对象。修改文字内容不涉及绘图或素材制作时，只安排负责修改的 Bot，不派发美术；不因 Bot 在群内而为其安排等待任务。\n");
        }
        let mut assigned_query = tx.prepare(
            "SELECT a.name FROM reply_jobs j
             JOIN agents a ON a.id=j.agent_id JOIN messages m ON m.id=j.message_id
             WHERE j.group_id=? AND coalesce(m.reply_to,m.id)=? AND j.agent_id<>?
             UNION ALL
             SELECT coalesce(m.author_name,a.name) FROM messages m
             LEFT JOIN agents a ON a.id=m.author_id
             WHERE m.group_id=? AND m.reply_to=? AND m.author_id IS NOT NULL AND m.author_id<>?
               AND m.author_id IS NOT ?",
        )?;
        let mut assigned_rows = assigned_query.query(params![
            job.group_id,
            job.request_id,
            job.agent_id,
            job.group_id,
            job.request_id,
            job.agent_id,
            job.dispatcher_id
        ])?;
        let mut seen_assigned = HashSet::new();
        let mut assigned_names = Vec::new();
        while let Some(row) = assigned_rows.next()? {
            let name: String = row.get(0)?;
            if seen_assigned.insert(name.clone()) {
                assigned_names.push(name);
            }
        }
        if !assigned_names.is_empty() {
            writeln!(
                turn_section,
                "本轮已安排：{}（勿重复派发）",
                assigned_names.join("、")
            )?;
        }
        turn_section.push_str("根据成员职责和本轮交付选择负责人，派发时优先匹配成员特长并避开其禁忌。需要交接、返工或复核时，在回复末尾附加以下 JSON 任务块，recipient 填上方完整名称，每名成员只列一次。正文无需 @。\n```agentgroup-tasks\n[{\"recipient\":\"成员名称\",\"task\":\"具体任务和交付要求\"}]\n```\n");
        turn_section.push_str("有新问题可交还已完成工作的负责人，处理后需要复核时派回提出问题的成员。不要重复派发相同任务。仅汇报结果时不附任务块。\n");
    }
    job.prompt.push_str(&turn_section);
    if job.group_session_resume && job.resume_input.is_none() {
        job.resume_input = Some(turn_section.trim().to_owned());
    }
    Ok(())
}
