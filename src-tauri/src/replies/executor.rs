use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use rusqlite::params;
use tauri::{AppHandle, Manager};

use super::{ExecutionOutput, Job, queue::cancelled};
use crate::{
    attachments,
    codex_rollout::Rollout,
    database::{Agent, Database, DbResult, WorkbenchLease},
    environment::{cli_environment, default_model},
    reply_control,
    terminal::{Session, Terminals},
    workbench::{Workbench, session_directory},
};

const CODEX_RESUME_PROMPT: &str = "继续";

struct WorkbenchExecution {
    session: Arc<Session>,
    lease: WorkbenchLease,
}

impl Drop for WorkbenchExecution {
    fn drop(&mut self) {
        if !self.session.stop() {
            self.lease.defer_until_restart();
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn configure_codex_command(
    command: &mut tokio::process::Command,
    no_daemon: bool,
    model: Option<&str>,
    prompt: &str,
    resume_session: Option<&str>,
    configure_task: impl FnOnce(&mut tokio::process::Command) -> DbResult<()>,
) -> DbResult<()> {
    configure_codex_command_with_images(
        command,
        no_daemon,
        model,
        prompt,
        resume_session,
        &[],
        configure_task,
    )
}

pub(super) fn configure_codex_command_with_images(
    command: &mut tokio::process::Command,
    no_daemon: bool,
    model: Option<&str>,
    prompt: &str,
    resume_session: Option<&str>,
    images: &[PathBuf],
    configure_task: impl FnOnce(&mut tokio::process::Command) -> DbResult<()>,
) -> DbResult<()> {
    if resume_session.is_some() {
        command.arg("resume");
    }
    if no_daemon {
        command.arg("--no-daemon");
    }
    configure_task(command)?;
    if let Some(model) = model {
        command.arg("--model").arg(model);
    }
    if resume_session.is_none() {
        for image in images {
            if attachments::is_codex_inline_image(image) && image.is_file() {
                let mut arg = OsString::from("--image=");
                arg.push(image.as_os_str());
                command.arg(arg);
            }
        }
    }
    command.arg("--no-alt-screen");
    if let Some(session_id) = resume_session {
        command.arg(session_id).arg(CODEX_RESUME_PROMPT);
    } else {
        command.arg(prompt);
    }
    Ok(())
}

fn persist_session_id(
    app: &AppHandle,
    job_id: i64,
    rollout: &mut Option<Rollout>,
    saved_session_id: &mut Option<String>,
) {
    if job_id < 0 {
        return;
    }
    let Some(rollout) = rollout.as_mut() else {
        return;
    };
    let _ = rollout.discover_files();
    let Some(session_id) = rollout.session_id() else {
        return;
    };
    if saved_session_id.as_deref() == Some(session_id) {
        return;
    }
    let db = app.state::<Database>();
    if db
        .transaction(|tx| {
            tx.execute(
                "UPDATE reply_jobs SET session_id=? WHERE id=?",
                params![session_id, job_id],
            )?;
            Ok(())
        })
        .is_ok()
    {
        *saved_session_id = Some(session_id.to_owned());
    }
}

pub(crate) async fn generate_group_name(
    app: &AppHandle,
    id: i64,
    group_id: &str,
    agent: &Agent,
    prompt: String,
) -> DbResult<String> {
    let directory = session_directory()?;
    let job = Job {
        id: -id,
        group_id: group_id.to_owned(),
        agent_id: "assistant".to_owned(),
        request_id: String::new(),
        path: directory.path().to_owned(),
        agent: Agent {
            name: agent.name.clone(),
            avatar: agent.avatar,
            role: agent.role.clone(),
            cli: agent.cli.clone(),
            model: agent.model.clone(),
            default_model: None,
        },
        members: Vec::new(),
        prompt,
        attachments: Vec::new(),
        session_id: None,
        collaboration_id: None,
        collaboration_task_id: None,
        dispatcher_id: None,
    };
    Ok(execute(app, &job).await?.text)
}

pub(super) async fn execute(
    app: &AppHandle,
    job: &Job,
) -> Result<ExecutionOutput, Box<dyn std::error::Error + Send + Sync>> {
    if !job.path.is_absolute() || !job.path.is_dir() {
        return Err("项目目录不可用，请编辑项目目录".into());
    }
    let workbench_lease = app.state::<Database>().acquire_workbench(&job.agent_id);
    let cancellation = cancelled(app, job.id);
    tokio::pin!(cancellation);
    let environment = tokio::select! {
        biased;
        _ = &mut cancellation => return Err("任务已取消".into()),
        environment = cli_environment() => environment?,
    };
    let cli = job.agent.cli.as_str();
    let configured_model = job
        .agent
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty());
    let mut command = environment.command(cli)?;
    let bench = Workbench::member(app, &job.agent_id, cli)?;
    let control = session_directory()?;
    let mut resumed_session = None;
    let mut saved_session_id = None;
    let mut rollout = if cli == "codex" {
        if let Some(session_id) = job.session_id.as_deref() {
            if let Some(existing) = Rollout::resume(&bench.config_dir, &job.path, session_id)? {
                resumed_session = Some(session_id);
                saved_session_id = Some(session_id.to_owned());
                Some(existing)
            } else {
                let _ = app.state::<Database>().transaction(|tx| {
                    tx.execute("UPDATE reply_jobs SET session_id=NULL WHERE id=?", [job.id])?;
                    Ok(())
                });
                Some(Rollout::new(&bench.config_dir, &job.path)?)
            }
        } else {
            Some(Rollout::new(&bench.config_dir, &job.path)?)
        }
    } else {
        None
    };
    let attachments_dir = if !job.attachments.is_empty() {
        let dir = attachments::attachments_dir(app.state::<Database>().data_dir());
        dir.is_dir().then_some(dir)
    } else {
        None
    };
    let extra_dirs: Vec<&Path> = attachments_dir.iter().map(PathBuf::as_path).collect();
    if cli == "codex" {
        let mut help = environment.command(cli)?;
        if resumed_session.is_some() {
            help.arg("resume");
        }
        help.arg("--help");
        let supported = tokio::select! {
            biased;
            _ = &mut cancellation => return Err("任务已取消".into()),
            output = tokio::time::timeout(Duration::from_secs(5), help.output()) => {
                matches!(output, Ok(Ok(output)) if String::from_utf8_lossy(&output.stdout).contains("--no-daemon"))
            }
        };
        configure_codex_command_with_images(
            &mut command,
            supported,
            configured_model,
            &job.prompt,
            resumed_session,
            &job.attachments,
            |cmd| bench.for_task_with_dirs(cmd, &job.path, control.path(), &extra_dirs),
        )?;
    } else {
        bench.for_task_with_dirs(&mut command, &job.path, control.path(), &extra_dirs)?;
        if let Some(model) = configured_model {
            command.arg("--model").arg(model);
        }
        match cli {
            "claude" => {
                command.arg(&job.prompt);
            }
            "agy" => {
                command.arg("--prompt-interactive").arg(format!(
                    "{}\n工作结束后必须调用 agentgroup_reply.finish_reply，以 text 提交完整最终回复（含需要派发的 agentgroup-tasks 任务块或 agentgroup-collab 协作决策块）。仅在任务完成时使用 success，执行失败或未完成时使用 failed。提交后本次会话结束。",
                    job.prompt
                ));
            }
            _ => return Err("不支持的 CLI".into()),
        }
    }
    let terminal = app
        .state::<Terminals>()
        .start(job.id, command)
        .map_err(|error| format!("启动 {cli} 失败：{error}"))?;
    let _execution = WorkbenchExecution {
        session: terminal.clone(),
        lease: workbench_lease,
    };
    let mut interval = tokio::time::interval(Duration::from_millis(150));
    let mut exited = None;
    let result: Result<String, Box<dyn std::error::Error + Send + Sync>> = async {
        loop {
            tokio::select! {
                biased;
                _ = &mut cancellation => return Err("任务已取消".into()),
                _ = interval.tick() => (),
            }
            if let Some(error) = terminal.error() {
                return Err(error.into());
            }
            let native = match &mut rollout {
                Some(rollout) => rollout.poll(control.path())?,
                None => None,
            };
            persist_session_id(app, job.id, &mut rollout, &mut saved_session_id);
            let controlled = reply_control::result(control.path())?;
            if let Some(error) = controlled
                .as_ref()
                .and_then(|result| result.error.as_ref())
            {
                return Err(error.clone().into());
            }
            let status = terminal.status()?;
            if let Some(status) = &status {
                if !status.success() {
                    return Err(
                        format!("{cli} 执行失败（退出码 {}）", status.exit_code()).into(),
                    );
                }
            }
            let completion = match cli {
                "codex" => native,
                "agy" if !control.path().join("idle").is_file() => None,
                _ => controlled,
            };
            if let Some(completion) = completion {
                if let Some(error) = completion.error {
                    return Err(error.into());
                }
                if completion.text.trim().is_empty() {
                    return Err(format!("{cli} 未返回回复").into());
                }
                terminal.stop();
                if let Some(error) =
                    reply_control::result(control.path())?.and_then(|result| result.error)
                {
                    return Err(error.into());
                }
                return Ok(completion.text.trim().to_owned());
            }
            if status.is_some() || terminal.closed() {
                let since = exited.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() > Duration::from_secs(2) {
                    return Err(format!("{cli} 已停止，任务未完成").into());
                }
            }
        }
    }
    .await;
    persist_session_id(app, job.id, &mut rollout, &mut saved_session_id);
    let text = result?;
    let db = app.state::<Database>();
    let model = configured_model
        .map(str::to_owned)
        .or_else(|| {
            rollout
                .as_ref()
                .and_then(|entry| entry.model())
                .map(str::to_owned)
        })
        .or_else(|| default_model(db.data_dir(), &job.agent_id, cli));
    Ok(ExecutionOutput { text, model })
}
