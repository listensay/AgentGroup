use rusqlite::{Transaction, params};

use super::{
    ClaimResult, CollaborationContext, CollaborationTask, FALLBACK_TASK_TITLE, JobContext,
    RESULT_SUMMARY_MAX_CHARS,
    decision::{Decision, normalize_decision, validate_acyclic},
    protocol::{RawCollabDecision, extract_collab_block, parse_legacy_mentions, worker_handoff},
    recovery::apply_rework,
    scheduler::schedule_next_task,
    short_title,
    store::{claim_task, load_context, save_chat_message, touch_collaboration},
    truncate_chars,
};
use crate::{database::DbResult, terminal_storage::EncodedTerminalSnapshot};

pub(crate) fn handle_output(
    tx: &Transaction<'_>,
    job: &JobContext<'_>,
    raw_text: String,
    model: Option<&str>,
    terminal: Option<&EncodedTerminalSnapshot>,
) -> DbResult<Result<usize, String>> {
    let ctx = load_context(
        tx,
        job.collaboration_id,
        job.collaboration_task_id,
        job.agent_id,
    )?;
    let (body, raw_block) = extract_collab_block(&raw_text);
    let is_coordinator = ctx.current_task.is_none();

    if is_coordinator {
        handle_coordinator_output(tx, job, &ctx, body, raw_block, model, terminal)
    } else {
        let Some(task) = ctx.current_task.clone() else {
            return Ok(Err("协作任务已不存在".to_owned()));
        };
        let decision = raw_block.or_else(|| worker_handoff(&raw_text, &ctx).map(Ok));
        handle_worker_output(tx, job, &ctx, &task, body, decision, model, terminal)
    }
}

fn handle_coordinator_output(
    tx: &Transaction<'_>,
    job: &JobContext<'_>,
    ctx: &CollaborationContext,
    body: String,
    raw_block: Option<Result<RawCollabDecision, String>>,
    model: Option<&str>,
    terminal: Option<&EncodedTerminalSnapshot>,
) -> DbResult<Result<usize, String>> {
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
                let (_, evicted) = save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &text,
                    model,
                    terminal,
                )?;
                tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                touch_collaboration(tx, job.collaboration_id, "failed")?;
                return Ok(Ok(evicted));
            }
        },
        Some(Err(error)) => {
            if body.trim().is_empty() {
                return Ok(Err(error));
            }
            let text = format!("{body}\n协作方案未生效（{error}）");
            let (_, evicted) = save_chat_message(
                tx,
                job,
                &ctx.collaboration.anchor_message_id,
                &text,
                model,
                terminal,
            )?;
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            touch_collaboration(tx, job.collaboration_id, "failed")?;
            return Ok(Ok(evicted));
        }
        None => {
            if body.trim().is_empty() {
                return Ok(Err("CLI 未返回回复".to_owned()));
            }
            let (clean_body, mention_delegates, withheld) =
                parse_legacy_mentions(&body, &ctx.participants, job.agent_id);
            let display_body = if clean_body.is_empty() {
                body.clone()
            } else {
                clean_body
            };
            let (msg_id, evicted) = save_chat_message(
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
                for (index, (agent_id, agent_name, desc)) in
                    mention_delegates.into_iter().enumerate()
                {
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
                let mut position = 1i64;
                for member in &ctx.participants {
                    if member.id == job.agent_id || withheld.contains(&member.id) {
                        continue;
                    }
                    let key = format!("T{position}");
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
                            position,
                        ],
                    )?;
                    position += 1;
                }
            }
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            touch_collaboration(tx, job.collaboration_id, "active")?;
            schedule_next_task(tx, job.collaboration_id)?;
            return Ok(Ok(evicted));
        }
    };

    match decision {
        Decision::Skip { reason } => {
            let text = if !body.trim().is_empty() {
                body
            } else if let Some(reason) = reason.as_deref().map(str::trim).filter(|r| !r.is_empty())
            {
                reason.to_owned()
            } else {
                "无需处理".to_owned()
            };
            let (_, evicted) = save_chat_message(
                tx,
                job,
                &ctx.collaboration.anchor_message_id,
                &text,
                model,
                terminal,
            )?;
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            touch_collaboration(tx, job.collaboration_id, "completed")?;
            Ok(Ok(evicted))
        }
        Decision::Fail { reason } => {
            if !body.trim().is_empty() {
                let (_, evicted) = save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &body,
                    model,
                    terminal,
                )?;
                tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                touch_collaboration(tx, job.collaboration_id, "failed")?;
                Ok(Ok(evicted))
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
            let mut evicted = 0usize;
            let mut display_body = body.clone();
            for warning in &warnings {
                if !display_body.is_empty() {
                    display_body.push('\n');
                }
                display_body.push_str(warning);
            }
            let has_warnings = !warnings.is_empty();
            let should_save_message =
                !display_body.trim().is_empty() && (!silent || has_warnings);
            if should_save_message {
                let (saved_id, count) = save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &display_body,
                    model,
                    terminal,
                )?;
                message_id = Some(saved_id);
                evicted = count;
            }

            let summary =
                (!body.trim().is_empty()).then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS));
            let mut any_failed = false;

            for (index, task) in tasks.iter().enumerate() {
                let deps_json = serde_json::to_string(&task.depends_on)?;
                let (status, res_msg, res_summary, err, attempt) = if task.completed_by_self {
                    (
                        "completed",
                        message_id.as_deref(),
                        summary.as_deref(),
                        None,
                        1,
                    )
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
            if any_failed || (tasks.is_empty() && has_warnings) {
                touch_collaboration(tx, job.collaboration_id, "failed")?;
            } else {
                touch_collaboration(tx, job.collaboration_id, "active")?;
                schedule_next_task(tx, job.collaboration_id)?;
            }
            Ok(Ok(evicted))
        }
        _ => Ok(Err("协调者决策无效".to_owned())),
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_worker_output(
    tx: &Transaction<'_>,
    job: &JobContext<'_>,
    ctx: &CollaborationContext,
    current: &CollaborationTask,
    body: String,
    raw_block: Option<Result<RawCollabDecision, String>>,
    model: Option<&str>,
    terminal: Option<&EncodedTerminalSnapshot>,
) -> DbResult<Result<usize, String>> {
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
                let (msg_id, evicted) = save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &text,
                    model,
                    terminal,
                )?;
                tx.execute(
                    "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                    params![
                        msg_id,
                        truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS),
                        current.id
                    ],
                )?;
                tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                schedule_next_task(tx, job.collaboration_id)?;
                return Ok(Ok(evicted));
            }
        },
        Some(Err(error)) => {
            if body.trim().is_empty() {
                return Ok(Err(error));
            }
            let text = format!("{body}\n协作操作未生效（{error}）");
            let (msg_id, evicted) = save_chat_message(
                tx,
                job,
                &ctx.collaboration.anchor_message_id,
                &text,
                model,
                terminal,
            )?;
            tx.execute(
                "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                params![
                    msg_id,
                    truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS),
                    current.id
                ],
            )?;
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            schedule_next_task(tx, job.collaboration_id)?;
            return Ok(Ok(evicted));
        }
        None => Decision::Complete,
    };

    match decision {
        Decision::Complete => {
            if body.trim().is_empty() {
                return Ok(Err("CLI 未返回回复".to_owned()));
            }
            let (msg_id, evicted) = save_chat_message(
                tx,
                job,
                &ctx.collaboration.anchor_message_id,
                &body,
                model,
                terminal,
            )?;
            tx.execute(
                "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                params![
                    msg_id,
                    truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS),
                    current.id
                ],
            )?;
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            schedule_next_task(tx, job.collaboration_id)?;
            Ok(Ok(evicted))
        }
        Decision::Skip { reason } => {
            tx.execute(
                "UPDATE collaboration_tasks SET status='skipped', result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                params![reason.as_deref(), current.id],
            )?;
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            schedule_next_task(tx, job.collaboration_id)?;
            Ok(Ok(0))
        }
        Decision::Fail { reason } => {
            if !body.trim().is_empty() {
                let (msg_id, evicted) = save_chat_message(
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
                Ok(Ok(evicted))
            } else {
                Ok(Err(reason))
            }
        }
        Decision::Claim { task_key } => {
            let outcome = claim_task(tx, job.collaboration_id, &task_key, job.agent_id)?;
            match outcome {
                ClaimResult::RejectedAlreadyOwned { owner_name, .. } => {
                    if !body.trim().is_empty() {
                        let (msg_id, evicted) = save_chat_message(
                            tx,
                            job,
                            &ctx.collaboration.anchor_message_id,
                            &body,
                            model,
                            terminal,
                        )?;
                        tx.execute(
                            "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                            params![
                                msg_id,
                                truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS),
                                current.id
                            ],
                        )?;
                        tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                        schedule_next_task(tx, job.collaboration_id)?;
                        Ok(Ok(evicted))
                    } else {
                        let target_task = ctx
                            .tasks
                            .iter()
                            .find(|task| task.task_key.eq_ignore_ascii_case(&task_key));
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
                                .map(|task| {
                                    if task.id == current.id {
                                        (task.task_key.clone(), next_deps.clone())
                                    } else {
                                        (task.task_key.clone(), task.depends_on.clone())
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
                                return Ok(Ok(0));
                            }
                        }
                        Ok(Err(format!(
                            "任务 {task_key} 已由 {owner_name} 负责，拒绝重复认领"
                        )))
                    }
                }
                ClaimResult::Claimed => {
                    let evicted = if !body.trim().is_empty() {
                        let (msg_id, count) = save_chat_message(
                            tx,
                            job,
                            &ctx.collaboration.anchor_message_id,
                            &body,
                            model,
                            terminal,
                        )?;
                        tx.execute(
                            "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                            params![
                                msg_id,
                                truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS),
                                current.id
                            ],
                        )?;
                        count
                    } else {
                        tx.execute(
                            "UPDATE collaboration_tasks SET status='completed', error=NULL, last_error=NULL WHERE id=?",
                            [current.id],
                        )?;
                        0
                    };
                    tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                    schedule_next_task(tx, job.collaboration_id)?;
                    Ok(Ok(evicted))
                }
                ClaimResult::RejectedCompleted | ClaimResult::NotFound => {
                    if !body.trim().is_empty() {
                        let (msg_id, evicted) = save_chat_message(
                            tx,
                            job,
                            &ctx.collaboration.anchor_message_id,
                            &body,
                            model,
                            terminal,
                        )?;
                        tx.execute(
                            "UPDATE collaboration_tasks SET status='completed', result_message_id=?, result_summary=?, error=NULL, last_error=NULL WHERE id=?",
                            params![
                                msg_id,
                                truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS),
                                current.id
                            ],
                        )?;
                        tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
                        schedule_next_task(tx, job.collaboration_id)?;
                        Ok(Ok(evicted))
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
                && wait_for_keys.iter().any(|key| key == &delegates[0].key)
            {
                let item = &delegates[0];
                return apply_rework(
                    tx,
                    job,
                    ctx,
                    current,
                    body,
                    model,
                    terminal,
                    &item.agent_id,
                    &item.agent_name,
                    &item.description,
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
            let (msg_id, evicted) = if !display_body.trim().is_empty() {
                let (saved_id, count) = save_chat_message(
                    tx,
                    job,
                    &ctx.collaboration.anchor_message_id,
                    &display_body,
                    model,
                    terminal,
                )?;
                (Some(saved_id), count)
            } else {
                (None, 0)
            };

            let mut graph: Vec<(String, Vec<String>)> = ctx
                .tasks
                .iter()
                .map(|task| (task.task_key.clone(), task.depends_on.clone()))
                .collect();
            let mut next_position = ctx
                .tasks
                .iter()
                .map(|task| task.position)
                .max()
                .unwrap_or(0)
                + 1;
            let mut added_keys = Vec::new();
            let waiting_on_delegates = !wait_for_keys.is_empty();

            let repeats_member = delegates.iter().any(|item| ctx.can_revisit(&item.agent_id));
            for item in delegates {
                if let Some(existing) = ctx.pending_task(&item.agent_id)
                    && !waiting_on_delegates
                {
                    if existing.status == "waiting" && existing.title == FALLBACK_TASK_TITLE {
                        tx.execute(
                            "UPDATE collaboration_tasks SET title=?, description=? WHERE id=?",
                            params![item.title, item.description, existing.id],
                        )?;
                    }
                    continue;
                }

                let mut deps = item.depends_on.clone();
                if !waiting_on_delegates && !deps.contains(&current.task_key) {
                    deps.push(current.task_key.clone());
                }
                let mut candidate_graph = graph.clone();
                candidate_graph.push((item.key.clone(), deps.clone()));
                if waiting_on_delegates {
                    for (node_key, existing_deps) in &mut candidate_graph {
                        if node_key == &current.task_key && !existing_deps.contains(&item.key) {
                            existing_deps.push(item.key.clone());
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
                        item.key,
                        item.agent_id,
                        item.agent_name,
                        item.title,
                        item.description,
                        serde_json::to_string(&deps)?,
                        job.agent_id,
                        if waiting_on_delegates {
                            current.position
                        } else {
                            let position = next_position;
                            next_position += 1;
                            position
                        },
                    ],
                )?;
                added_keys.push(item.key);
            }

            let mut wait_targets = added_keys.clone();
            for key in &wait_for_keys {
                if wait_targets.contains(key) || key == &current.task_key {
                    continue;
                }
                if ctx.tasks.iter().any(|task| {
                    task.task_key == *key
                        && matches!(task.status.as_str(), "waiting" | "queued" | "running")
                }) {
                    let mut candidate_graph = graph.clone();
                    for (node_key, existing_deps) in &mut candidate_graph {
                        if node_key == &current.task_key && !existing_deps.contains(key) {
                            existing_deps.push(key.clone());
                        }
                    }
                    if validate_acyclic(&candidate_graph).is_ok() {
                        graph = candidate_graph;
                        wait_targets.push(key.clone());
                    }
                }
            }

            if (waiting_on_delegates && !wait_targets.is_empty())
                || (repeats_member && !added_keys.is_empty())
            {
                tx.execute(
                    "UPDATE collaborations SET rework_count=rework_count+1 WHERE id=?",
                    [job.collaboration_id],
                )?;
            }
            if waiting_on_delegates && !wait_targets.is_empty() {
                let mut next_deps = current.depends_on.clone();
                for key in wait_targets {
                    if !next_deps.contains(&key) {
                        next_deps.push(key);
                    }
                }
                tx.execute(
                    "UPDATE collaboration_tasks SET status='waiting', depends_on=?, result_message_id=coalesce(?,result_message_id), result_summary=coalesce(?,result_summary) WHERE id=?",
                    params![
                        serde_json::to_string(&next_deps)?,
                        msg_id.as_deref(),
                        (!body.trim().is_empty())
                            .then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS)),
                        current.id,
                    ],
                )?;
            } else {
                tx.execute(
                    "UPDATE collaboration_tasks SET status='completed', result_message_id=coalesce(?,result_message_id), result_summary=coalesce(?,result_summary), error=NULL, last_error=NULL WHERE id=?",
                    params![
                        msg_id.as_deref(),
                        (!body.trim().is_empty())
                            .then(|| truncate_chars(&body, RESULT_SUMMARY_MAX_CHARS)),
                        current.id,
                    ],
                )?;
            }
            tx.execute("DELETE FROM reply_jobs WHERE id=?", [job.job_id])?;
            schedule_next_task(tx, job.collaboration_id)?;
            Ok(Ok(evicted))
        }
        Decision::Plan { .. } => Ok(Err("执行阶段不支持重新覆盖协作方案".to_owned())),
    }
}
