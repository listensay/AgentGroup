use std::collections::HashSet;

use serde::Deserialize;

use super::ParticipantInfo;
use crate::database::mentions;

#[derive(Debug, Deserialize)]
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
) -> (String, Vec<(String, String, String)>) {
    let members: Vec<(String, String)> = participants
        .iter()
        .map(|participant| (participant.id.clone(), participant.name.clone()))
        .collect();
    let mut lines = Vec::new();
    let mut offset = 0;
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let mut is_code = fence.is_some() || line.starts_with('\t') || line.starts_with("    ");
        if let Some((open_marker, open_len)) = fence {
            if let Some((marker, length, info)) = parse_fence(line)
                && marker == open_marker
                && length >= open_len
                && info.is_empty()
            {
                fence = None;
            }
        } else if let Some((marker, length, _)) = parse_fence(line) {
            fence = Some((marker, length));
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
        if !suffix
            .chars()
            .next()
            .is_some_and(|character| {
                character.is_whitespace() || matches!(character, ':' | '：' | ',' | '，')
            })
        {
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
            && let Some(member) = participants
                .iter()
                .find(|participant| participant.id == recipient)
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
