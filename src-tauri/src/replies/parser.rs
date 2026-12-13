use std::collections::HashSet;

use serde::Deserialize;

use crate::{database::mentions, roles};

#[derive(Deserialize)]
pub(super) struct Assignment {
    pub(super) recipient: String,
    pub(super) task: String,
}

pub(super) struct Reply {
    pub(super) text: String,
    pub(super) assignments: Vec<Assignment>,
}

impl Reply {
    pub(super) fn parse(
        text: String,
        sender: &str,
        members: &[(String, String)],
    ) -> Result<Self, String> {
        let text = text.replace("\r\n", "\n");
        let mut warnings = Vec::new();
        let (mut body, candidates) = if let Some((body, block)) = text
            .rsplit_once("```agentgroup-tasks\n")
            .filter(|(body, _)| {
                if !body.is_empty() && !body.ends_with('\n') {
                    return false;
                }
                let mut fence = None;
                for line in body.lines() {
                    Self::code_line(line, &mut fence);
                }
                fence.is_none()
            }) {
            let entries = block
                .trim_end()
                .strip_suffix("\n```")
                .and_then(|json| serde_json::from_str::<Vec<serde_json::Value>>(json).ok());
            let mut candidates = Vec::new();
            if let Some(entries) = entries {
                for entry in entries {
                    match serde_json::from_value::<Assignment>(entry) {
                        Ok(assignment) => candidates.push(assignment),
                        Err(_) => warnings.push("任务未派发（格式无效）".to_owned()),
                    }
                }
            } else {
                warnings.push("任务未派发（格式无效）".to_owned());
            }
            (body.trim_end().to_owned(), candidates)
        } else {
            Self::mention_tasks(text, members)
        };
        let mut recipients = HashSet::new();
        let mut assignments = Vec::new();
        for assignment in candidates {
            let recipient = &assignment.recipient;
            let reason = if recipient.trim().is_empty() || assignment.task.trim().is_empty() {
                "对象或任务为空"
            } else if !roles::can_assign(sender, recipient) {
                "无派发权限"
            } else if !recipients.insert(recipient.clone()) {
                "重复派发"
            } else {
                assignments.push(assignment);
                continue;
            };
            let mut warning = format!("任务未派发（{reason}）");
            if let Some((_, name)) = members.iter().find(|(id, _)| id == recipient) {
                warning.push_str(&format!("：{name}"));
            }
            warnings.push(warning);
        }
        if assignments.is_empty() && body.trim().is_empty() {
            return Err(warnings
                .into_iter()
                .next()
                .unwrap_or_else(|| "CLI 未返回回复".to_owned()));
        }
        for warning in warnings {
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(&warning);
        }
        Ok(Self {
            text: body,
            assignments,
        })
    }

    fn code_line(line: &str, fence: &mut Option<(char, usize)>) -> bool {
        let trimmed = line.trim();
        let indented = line.starts_with('\t') || line.starts_with("    ");
        let mut code = fence.is_some() || indented;
        if !indented {
            if let Some(marker) = trimmed
                .chars()
                .next()
                .filter(|character| *character == '`' || *character == '~')
            {
                let length = trimmed
                    .chars()
                    .take_while(|character| *character == marker)
                    .count();
                if length >= 3 {
                    match *fence {
                        None => {
                            *fence = Some((marker, length));
                            code = true;
                        }
                        Some((open, minimum))
                            if marker == open
                                && length >= minimum
                                && trimmed[length..].trim().is_empty() =>
                        {
                            *fence = None;
                        }
                        _ => {}
                    }
                }
            }
        }
        code
    }

    pub(super) fn mention_tasks(
        mut text: String,
        members: &[(String, String)],
    ) -> (String, Vec<Assignment>) {
        let mut lines = Vec::new();
        let mut offset = 0;
        let mut fence: Option<(char, usize)> = None;
        for line in text.split_inclusive('\n') {
            let code = Self::code_line(line, &mut fence);
            lines.push((offset, line.trim(), code));
            offset += line.len();
        }
        let mut assignments = Vec::new();
        let mut body_end = text.len();
        for (offset, line, code) in lines.into_iter().rev() {
            if line.is_empty() {
                continue;
            }
            if code {
                break;
            }
            let Some((range, recipient)) = mentions(line, members)
                .into_iter()
                .next()
                .filter(|(range, _)| range.start == 1)
            else {
                break;
            };
            let suffix = &line[range.end..];
            if !suffix.chars().next().is_some_and(|character| {
                character.is_whitespace() || matches!(character, ':' | '：' | ',' | '，')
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
            assignments.push(Assignment {
                recipient: recipient.to_owned(),
                task: task.to_owned(),
            });
            body_end = offset;
        }
        assignments.reverse();
        text.truncate(body_end);
        (text.trim_end().to_owned(), assignments)
    }
}
