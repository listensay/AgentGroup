use std::collections::HashSet;

use serde::Deserialize;

use super::{CollaborationContext, ParticipantInfo};
use crate::replies::mention_assignments;

#[derive(Debug, Default, Deserialize)]
pub(super) struct RawCollabDecision {
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub silent: Option<bool>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub tasks: Vec<RawPlanTask>,
    #[serde(default)]
    pub claim: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub delegate: Vec<RawDelegate>,
    #[serde(default)]
    pub wait_for: Vec<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub bot: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub resume_self: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawPlanTask {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(alias = "recipient", alias = "agent", alias = "owner")]
    pub bot: String,
    #[serde(alias = "description", alias = "work")]
    pub task: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawDelegate {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(alias = "recipient", alias = "agent", alias = "owner")]
    pub bot: String,
    #[serde(alias = "description", alias = "work")]
    pub task: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
}

pub(super) fn parse_fence(line: &str) -> Option<(char, usize, &str)> {
    let indented = line.starts_with('\t') || line.starts_with("    ");
    if indented {
        return None;
    }
    let trimmed = line.trim();
    let marker = trimmed
        .chars()
        .next()
        .filter(|character| *character == '`' || *character == '~')?;
    let length = trimmed
        .chars()
        .take_while(|character| *character == marker)
        .count();
    if length < 3 {
        return None;
    }
    Some((marker, length, trimmed[length..].trim()))
}

pub(super) fn extract_collab_block(
    text: &str,
) -> (String, Option<Result<RawCollabDecision, String>>) {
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

pub(super) fn parse_legacy_mentions(
    text: &str,
    participants: &[ParticipantInfo],
    sender_id: &str,
) -> (String, Vec<(String, String, String)>, HashSet<String>) {
    let members: Vec<(String, String)> = participants
        .iter()
        .map(|participant| (participant.id.clone(), participant.name.clone()))
        .collect();
    let (body, assignments, withheld) = mention_assignments(text, &members);
    let mut seen = HashSet::new();
    let mut parsed = Vec::new();
    for assignment in assignments {
        if crate::roles::can_assign(sender_id, &assignment.recipient)
            && seen.insert(assignment.recipient.clone())
            && let Some((id, name)) = members.iter().find(|(id, _)| id == &assignment.recipient)
        {
            parsed.push((id.clone(), name.clone(), assignment.task));
        }
    }
    (body.to_owned(), parsed, withheld)
}

pub(super) fn worker_handoff(text: &str, ctx: &CollaborationContext) -> Option<RawCollabDecision> {
    let (_, assignments, withheld) = parse_legacy_mentions(text, &ctx.participants, &ctx.agent_id);
    let mut raw = RawCollabDecision::default();
    let blocked = ctx.tasks.iter().any(|task| {
        task.status == "waiting" && task.agent_id.as_ref().is_some_and(|id| withheld.contains(id))
    });
    if let [(id, name, task)] = assignments.as_slice()
        && (ctx.can_revisit(id) || (blocked && ctx.pending_task(id).is_none()))
    {
        raw.action = Some("rework".into());
        raw.target = Some(name.clone());
        raw.task = Some(task.clone());
        return Some(raw);
    }
    for (id, name, task) in assignments {
        if blocked {
            if ctx.pending_task(&id).is_some() {
                continue;
            }
            raw.wait_for.push(name.clone());
        }
        raw.delegate.push(RawDelegate {
            id: None,
            bot: name,
            task,
            title: None,
            depends_on: Vec::new(),
        });
    }
    if blocked && raw.delegate.is_empty() {
        raw.action = Some("fail".into());
    }
    (blocked || !raw.delegate.is_empty()).then_some(raw)
}
