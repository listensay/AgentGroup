use std::path::Path;

use tokio::process::Command;

use super::Job;
use crate::{
    cli::{Output, Resume},
    codex_rollout::Rollout,
    database::{Database, DbResult},
    reply_control::{self, Completion},
    workbench::Workbench,
};

fn session_key(cli: &str, id: &str) -> String {
    format!("{cli}:{id}")
}

pub(super) struct ReplySession<'a> {
    job: &'a Job,
    bench: &'a Workbench,
    control: &'a Path,
    resume_id: Option<&'a str>,
    rollout: Option<Rollout>,
    saved: bool,
}

impl<'a> ReplySession<'a> {
    pub(super) fn open(job: &'a Job, bench: &'a Workbench, control: &'a Path) -> DbResult<Self> {
        let protocol = bench.adapter;
        let resume_id = job
            .session_id
            .as_deref()
            .and_then(|id| protocol.session_id(id));
        if job.resume_required && resume_id.is_none() {
            return Err("原会话与当前 CLI 或项目目录不匹配".into());
        }
        let mut rollout = None;
        if protocol.output == Output::CodexRollout {
            if let Some(id) = resume_id {
                rollout = Some(
                    Rollout::resume(&bench.config_dir, &job.path, id)?.ok_or("原会话记录不可用")?,
                );
            } else {
                rollout = Some(Rollout::new_for_prompt(
                    &bench.config_dir,
                    &job.path,
                    Some(&job.prompt),
                )?);
            }
        } else if let Some(id) = resume_id {
            reply_control::bind_session(control, id)?;
        }
        Ok(Self {
            job,
            bench,
            control,
            resume_id,
            rollout,
            saved: job.id < 0 || (resume_id.is_some() && job.resume_input.is_none()),
        })
    }

    fn subcommand(&self, command: &mut Command) {
        if self.resume_id.is_some()
            && let Resume::Subcommand(name) = self.bench.adapter.resume
        {
            command.arg(name);
        }
    }

    pub(super) fn needs_daemon_probe(&self) -> bool {
        self.bench.adapter.probe_daemon
    }

    pub(super) fn configure_help(&self, command: &mut Command) {
        self.subcommand(command);
        command.arg("--help");
    }

    pub(super) fn configure(
        &self,
        command: &mut Command,
        no_daemon: bool,
        model: Option<&str>,
        extra_dirs: &[&Path],
    ) -> DbResult<()> {
        self.subcommand(command);
        if no_daemon {
            command.arg("--no-daemon");
        }
        self.bench.for_task_with_dirs(
            command,
            &self.job.path,
            self.control,
            extra_dirs,
            self.resume_id.is_some() && self.job.resume_input.is_some(),
            self.job.access_mode,
        )?;
        if let Some(model) = model {
            command.arg("--model").arg(model);
        }
        let images = if self.resume_id.is_none() || self.job.resume_input.is_some() {
            self.job.attachments.as_slice()
        } else {
            &[]
        };
        self.bench
            .adapter
            .reply_options(command, images, self.job.agent_id == "assistant");
        self.bench.adapter.append_prompt(
            command,
            self.resume_id,
            &self.job.prompt,
            self.job.resume_input.as_deref(),
        );
        Ok(())
    }

    fn save_session(&mut self, db: &Database) -> DbResult<()> {
        if self.saved || (self.resume_id.is_some() && !reply_control::input_received(self.control))
        {
            return Ok(());
        }
        let id = match &mut self.rollout {
            Some(rollout) => rollout.session_id().map(str::to_owned),
            None => reply_control::session_id(self.control),
        };
        if let Some(id) = id {
            let stored = session_key(&self.job.agent.cli, &id);
            let working_dir = self.job.path.to_string_lossy().into_owned();
            db.transaction(|tx| {
                tx.execute(
                    "UPDATE reply_jobs SET session_id=?, session_dir=?, session_message_id=? WHERE id=?",
                    (&stored, &working_dir, &self.job.request_id, self.job.id),
                )?;
                if self.job.id > 0 && self.job.collaboration_task_id.is_none() {
                    tx.execute(
                        "INSERT INTO group_cli_sessions(group_id, agent_id, cli, session_id, working_dir, updated_at)
                         VALUES (?, ?, ?, ?, ?, CAST(unixepoch('subsec') * 1000 AS INTEGER))
                         ON CONFLICT(group_id, agent_id, cli) DO UPDATE SET
                             session_id=excluded.session_id,
                             working_dir=excluded.working_dir,
                             updated_at=excluded.updated_at",
                        (
                            &self.job.group_id,
                            &self.job.agent_id,
                            &self.job.agent.cli,
                            &stored,
                            &working_dir,
                        ),
                    )?;
                }
                Ok(())
            })?;
            self.saved = true;
        }
        Ok(())
    }

    pub(super) fn persist_on_exit(&mut self, db: &Database) -> DbResult<()> {
        if !self.saved
            && let Some(rollout) = &mut self.rollout
        {
            if self.resume_id.is_some() {
                rollout.poll(self.control)?;
            } else if rollout.session_id().is_none() {
                rollout.discover_files()?;
            }
        }
        self.save_session(db)
    }

    pub(super) fn poll(&mut self, db: &Database) -> DbResult<Option<Completion>> {
        let native = match &mut self.rollout {
            Some(rollout) => rollout.poll(self.control)?,
            None => None,
        };
        let _ = self.save_session(db);
        let controlled = reply_control::result(self.control)?
            .map(Completion::checked)
            .transpose()?;
        Ok(match self.bench.adapter.output {
            Output::CodexRollout => native.map(Completion::checked).transpose()?,
            Output::HookWhenIdle if !self.control.join("idle").is_file() => None,
            _ => controlled,
        })
    }

    pub(super) fn model(&self) -> Option<&str> {
        self.rollout.as_ref().and_then(Rollout::model)
    }
}

#[cfg(test)]
mod tests {
    fn stored_id<'a>(cli: &str, id: &'a str) -> Option<&'a str> {
        crate::cli::adapter(cli).ok()?.session_id(id)
    }

    #[test]
    fn stored_sessions_are_scoped_to_the_cli_including_legacy_records() {
        assert_eq!(stored_id("codex", "old-id"), Some("old-id"));
        assert_eq!(stored_id("agy", "agy:old-id"), Some("old-id"));
        assert_eq!(stored_id("claude", "old-id"), None);
        assert_eq!(stored_id("agy", "old-id"), None);
        assert_eq!(stored_id("codex", "agy:other"), None);
        assert_eq!(stored_id("claude", "codex:other"), None);
        assert_eq!(stored_id("agy", "claude:other"), None);
        assert_eq!(stored_id("claude", "claude:  "), None);
    }
}
