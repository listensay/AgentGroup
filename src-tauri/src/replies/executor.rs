use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tauri::{AppHandle, Manager};

use super::{ExecutionOutput, Job, queue::cancelled, session::ReplySession};
use crate::{
    attachments,
    cli::Adapter,
    database::{Agent, Database, DbResult, WorkbenchLease},
    environment::{cli_environment, default_model},
    reply_control,
    terminal::{Session, Terminals},
    workbench::{Workbench, session_directory},
};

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
            collapsed: false,
            enabled: true,
            position: agent.position,
            strengths: agent.strengths.clone(),
            taboos: agent.taboos.clone(),
        },
        members: Vec::new(),
        prompt,
        attachments: Vec::new(),
        session_id: None,
        resume_input: None,
        resume_required: false,
        collaboration_id: None,
        collaboration_task_id: None,
        dispatcher_id: None,
        group_session_resume: false,
        is_context_summary: false,
    };
    Ok(execute(app, &job).await?.text)
}

pub(super) async fn generate_context_summary(
    app: &AppHandle,
    terminal_id: i64,
    group_id: &str,
    agent: &Agent,
    prompt: String,
) -> DbResult<String> {
    let directory = session_directory()?;
    let job = Job {
        id: terminal_id,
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
            collapsed: false,
            enabled: true,
            position: agent.position,
            strengths: agent.strengths.clone(),
            taboos: agent.taboos.clone(),
        },
        members: Vec::new(),
        prompt,
        attachments: Vec::new(),
        session_id: None,
        resume_input: None,
        resume_required: false,
        collaboration_id: None,
        collaboration_task_id: None,
        dispatcher_id: None,
        group_session_resume: false,
        is_context_summary: true,
    };
    Ok(execute(app, &job).await?.text)
}

pub(super) async fn execute(
    app: &AppHandle,
    job: &Job,
) -> Result<ExecutionOutput, Box<dyn std::error::Error + Send + Sync>> {
    match execute_once(app, job).await {
        Ok(output) => Ok(output),
        Err(error)
            if job.group_session_resume
                && !job.resume_required
                && Adapter::is_invalid_session_error(&error.to_string()) =>
        {
            let db = app.state::<Database>();
            let _ = db.transaction(|tx| {
                tx.execute(
                    "DELETE FROM group_cli_sessions WHERE group_id=? AND agent_id=? AND cli=?",
                    (&job.group_id, &job.agent_id, &job.agent.cli),
                )?;
                Ok(())
            });
            app.state::<Terminals>().remove(job.id);
            let fresh = job.clone_for_fresh_retry();
            execute_once(app, &fresh).await
        }
        Err(error) => Err(error),
    }
}

async fn execute_once(
    app: &AppHandle,
    job: &Job,
) -> Result<ExecutionOutput, Box<dyn std::error::Error + Send + Sync>> {
    if !job.path.is_absolute() || !job.path.is_dir() {
        return Err("项目目录不可用，请编辑项目目录".into());
    }
    let db = app.state::<Database>();
    let workbench_lease = db.acquire_workbench(&job.agent_id);
    let cancellation = cancelled(app, job);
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
    let mut session = ReplySession::open(job, &bench, control.path())?;
    let attachments_dir = if !job.attachments.is_empty() {
        let dir = attachments::attachments_dir(db.data_dir());
        dir.is_dir().then_some(dir)
    } else {
        None
    };
    let extra_dirs: Vec<&Path> = attachments_dir.iter().map(PathBuf::as_path).collect();
    let no_daemon = if session.needs_daemon_probe() {
        let mut help = environment.command(cli)?;
        session.configure_help(&mut help);
        tokio::select! {
            biased;
            _ = &mut cancellation => return Err("任务已取消".into()),
            output = tokio::time::timeout(Duration::from_secs(5), help.output()) => {
                matches!(output, Ok(Ok(output)) if String::from_utf8_lossy(&output.stdout).contains("--no-daemon"))
            }
        }
    } else {
        false
    };
    session.configure(&mut command, no_daemon, configured_model, &extra_dirs)?;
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
            let completion = session.poll(&db)?;
            let status = terminal.status()?;
            if let Some(status) = &status
                && !status.success()
            {
                return Err(format!("{cli} 执行失败（退出码 {}）", status.exit_code()).into());
            }
            if let Some(completion) = completion {
                if completion.text.trim().is_empty() {
                    return Err(format!("{cli} 未返回回复").into());
                }
                terminal.stop();
                if let Some(late) = reply_control::result(control.path())? {
                    late.checked()?;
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
    if let Err(error) = session.persist_on_exit(&db) {
        eprintln!("保存 CLI 会话失败：{error}");
    }
    let text = result?;
    let model = configured_model
        .or_else(|| session.model())
        .map(str::to_owned)
        .or_else(|| default_model(db.data_dir(), &job.agent_id, cli));
    Ok(ExecutionOutput { text, model })
}
