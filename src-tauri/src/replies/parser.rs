use std::collections::HashSet;

use serde::Deserialize;

use crate::{database::mentions, roles};

#[derive(Deserialize)]
pub(crate) struct Assignment {
    pub(crate) recipient: String,
    pub(crate) task: String,
    #[serde(skip)]
    pub(super) inline: bool,
    #[serde(skip)]
    pub(super) follow_up: bool,
}

pub(super) struct Reply {
    pub(super) text: String,
    pub(super) assignments: Vec<Assignment>,
}

const NEGATIVE: &[&str] = &[
    "无需", "不用", "不需要", "不需", "不要", "暂不", "先不", "请勿", "禁止", "暂停", "暂缓",
    "不得", "不能", "不可", "不再", "请别",
];

fn withheld_task(task: &str) -> bool {
    let task = task.trim_start_matches('*').trim_start();
    let task = task.strip_prefix('请').unwrap_or(task).trim_start();
    task.starts_with(['勿', '别']) || NEGATIVE.iter().any(|cue| task.starts_with(cue))
}

fn explicit_request(task: &str) -> bool {
    task.split(['。', '，', ',', '；', ';', '！', '!'])
        .any(|part| {
            let part = part.trim_start_matches([' ', '*']);
            if part.starts_with("请问") || withheld_task(part) {
                return false;
            }
            if part.starts_with('请') || part.starts_with("麻烦") || part.to_ascii_lowercase().starts_with("please ") {
                return true;
            }
            !["无需", "不需要", "不用", "不需"].iter().any(|cue| part.contains(cue))
                && ["需要修复", "需要返工", "待修复", "需修复"]
                    .iter()
                    .any(|cue| part.contains(cue))
        })
}

fn status_only(task: &str) -> bool {
    const ACK: &[&str] = &["请问", "谢谢", "感谢", "收到", "辛苦", "已", "未"];
    const DONE: &[&str] = &[
        "验收通过",
        "复测通过",
        "已完成",
        "已修复",
        "修复完成",
        "已通过",
        "已验证",
    ];
    ACK.iter().any(|cue| task.starts_with(cue))
        || DONE.iter().any(|cue| task.contains(cue))
}

enum MentionIntent {
    Assign,
    Withhold,
    Ignore,
}

fn inline_intent(prefix: &str, suffix: &str) -> MentionIntent {
    const DIRECT: &[&str] = &["请", "麻烦", "交给", "交由", "派给", "安排", "please"];
    const EXCLUDED: &[&str] = &["示例", "例如", "已经", "已交", "已请"];
    if prefix.matches('`').count() % 2 != 0 || prefix.ends_with('\\') {
        return MentionIntent::Ignore;
    }
    let clause = prefix
        .rsplit(['。', '，', ',', '；', ';', '！', '!'])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if EXCLUDED.iter().any(|cue| clause.contains(cue)) {
        return MentionIntent::Ignore;
    }
    let before_directive = DIRECT.iter().find_map(|cue| clause.strip_suffix(cue));
    if let Some(before) = before_directive {
        if before.trim_end().ends_with(['不', '勿', '别'])
            || NEGATIVE.iter().any(|cue| before.contains(cue))
        {
            return MentionIntent::Withhold;
        }
    } else if !clause.is_empty() {
        return MentionIntent::Ignore;
    }
    let task = suffix.trim_start_matches([' ', '\t', ':', '：', ',', '，']);
    if withheld_task(task) {
        MentionIntent::Withhold
    } else if explicit_request(task)
        || (before_directive.is_some() && task.len() < suffix.len() && !status_only(task))
    {
        MentionIntent::Assign
    } else {
        MentionIntent::Ignore
    }
}

pub(crate) fn mention_assignments<'a>(
    text: &'a str,
    members: &[(String, String)],
) -> (&'a str, Vec<Assignment>, HashSet<String>) {
    let (body, trailing) = Reply::mention_tasks(text, members);
    let mut assignments = Vec::new();
    let mut withheld = HashSet::new();
    let mut fence = None;
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        offset += line.len();
        if Reply::code_line(line, &mut fence) || line.trim_start().starts_with('>') {
            continue;
        }
        let mut mentions = mentions(line, members).into_iter().peekable();
        while let Some((range, recipient)) = mentions.next() {
            let prefix = &line[..range.start - 1];
            let suffix = if let Some((next, _)) = mentions.peek() {
                let between = &line[range.end..next.start - 1];
                between
                    .rsplit_once(['。', '，', ',', '；', ';'])
                    .map_or(between, |(task, _)| task)
            } else {
                &line[range.end..]
            };
            match inline_intent(prefix, suffix) {
                MentionIntent::Ignore => continue,
                MentionIntent::Withhold => {
                    withheld.insert(recipient.to_owned());
                    continue;
                }
                MentionIntent::Assign => {}
            }
            let task = suffix
                .trim_start_matches([' ', '\t', ':', '：', ',', '，'])
                .trim();
            if task.is_empty() {
                continue;
            }
            let mut task = task.to_owned();
            let details = &body[offset..];
            if mentions.peek().is_none() && !details.contains('@') && !details.trim().is_empty() {
                task.push('\n');
                task.push_str(details);
            }
            assignments.push(Assignment {
                recipient: recipient.to_owned(),
                task,
                inline: true,
                follow_up: true,
            });
        }
    }
    assignments.extend(trailing);
    (body, assignments, withheld)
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
                        Ok(mut assignment) => {
                            let target = assignment.recipient.trim().trim_start_matches('@');
                            assignment.recipient = members
                                .iter()
                                .find(|(_, name)| name.eq_ignore_ascii_case(target))
                                .map_or_else(|| target.to_owned(), |(id, _)| id.clone());
                            assignment.follow_up = true;
                            candidates.push(assignment);
                        }
                        Err(_) => warnings.push("任务未派发（格式无效）".to_owned()),
                    }
                }
            } else {
                warnings.push("任务未派发（格式无效）".to_owned());
            }
            (body.trim_end().to_owned(), candidates)
        } else {
            let (body, assignments, _) = mention_assignments(&text, members);
            (body.to_owned(), assignments)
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

    pub(super) fn mention_tasks<'a>(
        text: &'a str,
        members: &[(String, String)],
    ) -> (&'a str, Vec<Assignment>) {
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
            let follow_up = explicit_request(task);
            if task.is_empty() || withheld_task(task) || (!follow_up && status_only(task)) {
                break;
            }
            assignments.push(Assignment {
                recipient: recipient.to_owned(),
                task: task.to_owned(),
                inline: false,
                follow_up,
            });
            body_end = offset;
        }
        assignments.reverse();
        (text[..body_end].trim_end(), assignments)
    }
}
