use std::collections::{HashMap, HashSet, VecDeque};

use super::{
    CollaborationTask, ParticipantInfo,
    protocol::{RawCollabDecision, RawPlanTask},
    short_title, truncate_chars,
};

#[derive(Debug, Clone)]
pub(super) struct NormalizedTask {
    pub key: String,
    pub agent_id: String,
    pub agent_name: String,
    pub title: String,
    pub description: String,
    pub depends_on: Vec<String>,
    pub completed_by_self: bool,
    pub failed_by_self: bool,
}

#[derive(Debug, Clone)]
pub(super) enum Decision {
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

pub(crate) fn validate_acyclic(tasks: &[(String, Vec<String>)]) -> Result<(), String> {
    let keys: HashSet<&str> = tasks.iter().map(|(key, _)| key.as_str()).collect();
    let mut in_degree: HashMap<&str, usize> = keys.iter().map(|&key| (key, 0)).collect();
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
        .filter_map(|(&key, &degree)| (degree == 0).then_some(key))
        .collect();
    let mut visited = 0usize;

    while let Some(node) = queue.pop_front() {
        visited += 1;
        if let Some(children) = dependents.get(node) {
            for &child in children {
                let degree = in_degree.get_mut(child).unwrap();
                *degree -= 1;
                if *degree == 0 {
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
        .find(|participant| participant.name.to_lowercase() == needle_lower)
        .or_else(|| {
            participants
                .iter()
                .find(|participant| participant.id.to_lowercase() == needle_lower)
        })
}

pub(super) fn allocate_key(
    preferred: Option<&str>,
    used: &mut HashSet<String>,
    prefix: &str,
) -> String {
    if let Some(raw) = preferred.map(str::trim).filter(|value| !value.is_empty()) {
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

pub(super) fn normalize_decision(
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
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty());

    if action.as_deref() == Some("skip") && raw.tasks.is_empty() && raw.delegate.is_empty() {
        return Ok(Decision::Skip {
            reason: raw
                .reason
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
        });
    }

    if action.as_deref() == Some("fail") {
        let reason = raw
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                let trimmed = body.trim();
                (!trimmed.is_empty()).then(|| truncate_chars(trimmed, 200))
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
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "缺少认领任务编号".to_owned())?;
            return Ok(Decision::Claim { task_key });
        }

        if action.as_deref() == Some("rework") {
            let target_raw = raw
                .target
                .as_deref()
                .or(raw.bot.as_deref())
                .or_else(|| raw.delegate.first().map(|item| item.bot.as_str()))
                .ok_or_else(|| "返工缺少目标成员".to_owned())?;
            let target = resolve_participant(target_raw, participants)
                .ok_or_else(|| format!("返工目标不是本次参与成员：{target_raw}"))?;
            if target.id == sender_id {
                return Err("不能向自己发起返工".into());
            }
            let task_text = raw
                .task
                .as_deref()
                .or_else(|| raw.delegate.first().map(|item| item.task.as_str()))
                .or(raw.reason.as_deref())
                .map(str::trim)
                .filter(|value| !value.is_empty())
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
                .map(|task| task.task_key.to_lowercase())
                .collect();
            let mut key_lookup: HashMap<String, String> = existing_tasks
                .iter()
                .map(|task| (task.task_key.to_lowercase(), task.task_key.clone()))
                .collect();
            let mut bot_keys: HashMap<String, Vec<String>> = HashMap::new();
            let mut warnings = Vec::new();
            let mut staged = Vec::new();

            let raw_entries: Vec<(Option<String>, String, String, Option<String>, Vec<String>)> =
                if !raw.delegate.is_empty() {
                    raw.delegate
                        .into_iter()
                        .map(|item| (item.id, item.bot, item.task, item.title, item.depends_on))
                        .collect()
                } else {
                    raw.tasks
                        .into_iter()
                        .map(|item| (item.id, item.bot, item.task, item.title, item.depends_on))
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
                bot_keys
                    .entry(member.id.clone())
                    .or_default()
                    .push(key.clone());
                staged.push((
                    key,
                    member.id.clone(),
                    member.name.clone(),
                    title,
                    desc,
                    deps,
                ));
            }

            let mut delegates = Vec::new();
            for (key, agent_id, agent_name, title, description, raw_deps) in staged {
                let depends_on =
                    resolve_dep_tokens(&raw_deps, &key, &key_lookup, &bot_keys, participants);
                delegates.push(NormalizedTask {
                    key,
                    agent_id,
                    agent_name,
                    title: title
                        .map(|value| value.trim().to_owned())
                        .filter(|value| !value.is_empty())
                        .unwrap_or_else(|| short_title(&description)),
                    description,
                    depends_on,
                    completed_by_self: false,
                    failed_by_self: false,
                });
            }

            let wait_for_keys =
                resolve_dep_tokens(&raw.wait_for, "", &key_lookup, &bot_keys, participants);
            return Ok(Decision::Delegate {
                delegates,
                wait_for_keys,
                warnings,
            });
        }

        return Ok(Decision::Complete);
    }

    let mut raw_tasks = raw.tasks;
    if raw_tasks.is_empty() && (raw.claim.is_some() || !raw.delegate.is_empty()) {
        let self_name = participants
            .iter()
            .find(|participant| participant.id == sender_id)
            .map(|participant| participant.name.clone())
            .unwrap_or_else(|| sender_id.to_owned());
        let has_wait = !raw.wait_for.is_empty();
        let self_done = !has_wait && !body.trim().is_empty() && raw.silent != Some(true);
        let mut self_key: Option<String> = None;

        let self_claim_key = if raw.delegate.iter().any(|item| {
            item.id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case("T1"))
        }) {
            "T0"
        } else {
            "T1"
        };

        if let Some(claim) = raw
            .claim
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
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

        for item in raw.delegate {
            let mut deps = item.depends_on;
            if deps.is_empty()
                && let Some(ref key) = self_key
            {
                deps.push(key.clone());
            }
            raw_tasks.push(RawPlanTask {
                id: item.id,
                bot: item.bot,
                task: item.task,
                title: item.title,
                depends_on: deps,
                status: Some("pending".to_owned()),
            });
        }

        if let Some(claim) = raw
            .claim
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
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
                reason: raw
                    .reason
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty()),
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
            .map(|value| value.trim().to_lowercase())
            .unwrap_or_else(|| "pending".to_owned());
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
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| short_title(&description)),
            description,
            depends_on,
            completed_by_self,
            failed_by_self,
        });
    }

    let graph: Vec<(String, Vec<String>)> = tasks
        .iter()
        .map(|task| (task.key.clone(), task.depends_on.clone()))
        .collect();
    validate_acyclic(&graph)?;

    let has_completed_or_failed_self = tasks
        .iter()
        .any(|task| task.completed_by_self || task.failed_by_self);
    let has_pending_self = tasks
        .iter()
        .any(|task| task.agent_id == sender_id && !task.completed_by_self && !task.failed_by_self);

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
