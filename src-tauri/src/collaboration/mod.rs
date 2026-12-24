mod decision;
mod handlers;
mod prompt;
mod protocol;
mod recovery;
mod scheduler;
mod store;

pub(crate) use handlers::handle_output;
pub(crate) use prompt::build_prompt_section;
pub(crate) use protocol::strip_collab_block;
pub(crate) use recovery::{
    after_dismiss_job, cancel_collaboration, job_collaboration_links, on_retry_job,
    recover_interrupted, try_resume_on_user_message,
};
pub(crate) use store::{
    collect_handoff_lines, create_collaboration, fail_job,
    load_context, mark_task_running,
};
#[cfg(test)]
pub(crate) use store::{claim_task, load_tasks};

use crate::database::Agent;

pub(super) const RESULT_SUMMARY_MAX_CHARS: usize = 600;
pub(super) const FALLBACK_TASK_TITLE: &str = "确认本轮待办";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Collaboration {
    pub id: i64,
    pub group_id: String,
    pub request_id: String,
    pub anchor_message_id: String,
    pub coordinator_id: Option<String>,
    pub participants: Vec<String>,
    pub status: String,
    pub rework_count: i64,
    pub continuation_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CollaborationTask {
    pub id: i64,
    pub collaboration_id: i64,
    pub task_key: String,
    pub agent_id: Option<String>,
    pub agent_name: String,
    pub title: String,
    pub description: String,
    pub depends_on: Vec<String>,
    pub status: String,
    pub result_message_id: Option<String>,
    pub result_summary: Option<String>,
    pub error: Option<String>,
    pub last_error: Option<String>,
    pub attempt: i64,
    pub created_by: Option<String>,
    pub position: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParticipantInfo {
    pub id: String,
    pub name: String,
    pub role: String,
    pub description: String,
}

#[derive(Debug, Clone)]
pub(crate) struct CollaborationContext {
    pub collaboration: Collaboration,
    pub request_text: String,
    pub participants: Vec<ParticipantInfo>,
    pub tasks: Vec<CollaborationTask>,
    pub current_task: Option<CollaborationTask>,
    pub agent_id: String,
}

impl CollaborationContext {
    fn pending_task(&self, agent_id: &str) -> Option<&CollaborationTask> {
        self.tasks.iter().find(|task| {
            task.agent_id.as_deref() == Some(agent_id)
                && matches!(task.status.as_str(), "waiting" | "queued" | "running")
        })
    }

    fn can_revisit(&self, agent_id: &str) -> bool {
        self.pending_task(agent_id).is_none()
            && self.tasks.iter().any(|task| {
                task.agent_id.as_deref() == Some(agent_id) && task.status == "completed"
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClaimResult {
    Claimed,
    RejectedAlreadyOwned {
        owner_id: String,
        owner_name: String,
    },
    RejectedCompleted,
    NotFound,
}

pub(crate) struct JobContext<'a> {
    pub job_id: i64,
    pub group_id: &'a str,
    pub agent_id: &'a str,
    pub agent: &'a Agent,
    pub collaboration_id: i64,
    pub collaboration_task_id: Option<i64>,
}

pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    match trimmed.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", trimmed[..end].trim_end()),
        None => trimmed.to_owned(),
    }
}

pub(super) fn short_title(task: &str) -> String {
    let first_line = task.lines().next().unwrap_or(task).trim();
    truncate_chars(first_line, 40)
}

pub(super) fn status_label(status: &str) -> &'static str {
    match status {
        "waiting" => "等待依赖",
        "queued" => "待执行",
        "running" => "执行中",
        "completed" => "已完成",
        "failed" => "执行失败",
        "skipped" => "已跳过",
        "cancelled" => "已取消",
        _ => "未知",
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::{
        ClaimResult, cancel_collaboration, claim_task, create_collaboration, load_tasks,
        decision::validate_acyclic,
        protocol::{extract_collab_block, has_continuation_intent},
    };
    use crate::database::Database;

    #[test]
    fn acyclic_validation_accepts_dags_and_rejects_cycles() {
        assert!(
            validate_acyclic(&[
                ("T1".into(), vec![]),
                ("T2".into(), vec!["T1".into()]),
                ("T3".into(), vec!["T1".into(), "T2".into()]),
            ])
            .is_ok()
        );
        assert!(validate_acyclic(&[("T1".into(), vec!["T1".into()])]).is_err());
        assert!(
            validate_acyclic(&[
                ("T1".into(), vec!["T2".into()]),
                ("T2".into(), vec!["T1".into()]),
            ])
            .is_err()
        );
        assert!(
            validate_acyclic(&[
                ("T1".into(), vec![]),
                ("T2".into(), vec!["T1".into(), "T3".into()]),
                ("T3".into(), vec!["T2".into()]),
            ])
            .is_err()
        );
    }

    #[test]
    fn collab_block_extraction_ignores_nested_examples_and_mid_body_blocks() {
        let nested = "示例：\n````markdown\n```agentgroup-collab\n{\"action\":\"skip\"}\n```\n````";
        let (body, block) = extract_collab_block(nested);
        assert!(block.is_none());
        assert_eq!(body, nested);

        let mid = "```agentgroup-collab\n{\"action\":\"skip\"}\n```\n上面是示例格式。";
        let (body, block) = extract_collab_block(mid);
        assert!(block.is_none());
        assert_eq!(body, mid);

        let trailing =
            "代码已提交。\n\n```agentgroup-collab\n{\"action\":\"plan\",\"tasks\":[]}\n```\n";
        let (body, block) = extract_collab_block(trailing);
        assert_eq!(body, "代码已提交。");
        assert!(block.unwrap().is_ok());
    }

    #[test]
    fn continuation_intent_distinguishes_resume_from_new_requests() {
        for text in [
            "证书已经配置好了，继续。",
            "继续",
            "重试",
            "环境修好了，接着发布",
            "please continue",
        ] {
            assert!(
                has_continuation_intent(text),
                "expected continuation for {text:?}"
            );
        }
        for text in [
            "把首页标题改成产品中心",
            "帮我分析为什么登录失败",
            "新增一个用户管理页面",
        ] {
            assert!(
                !has_continuation_intent(text),
                "unexpected continuation for {text:?}"
            );
        }
    }

    #[test]
    fn task_claim_enforces_single_ownership() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('p','P',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute_batch(
                    "INSERT INTO chat_groups(id,project_id,name) VALUES ('g','p','G');
                     INSERT INTO agents(id,name,role,cli) VALUES
                         ('git','Git助手','版本控制、代码提交、分支管理','codex'),
                         ('devops','DevOps','构建、部署、版本发布','codex');
                     INSERT INTO group_members(group_id,agent_id,position) VALUES ('g','git',0),('g','devops',1);
                     INSERT INTO messages(id,group_id,text) VALUES ('req','g','@Git助手 @DevOps 提交代码并发布');",
                )?;
                let collab_id =
                    create_collaboration(tx, "g", "req", &["git".into(), "devops".into()])?;
                tx.execute(
                    "INSERT INTO collaboration_tasks(collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,position)
                     VALUES (?,'T1','git','Git助手','提交代码','提交代码','[]','running',0),
                            (?,'T2','devops','DevOps','构建发布','构建发布','[\"T1\"]','waiting',1)",
                    params![collab_id, collab_id],
                )?;
                let rejected = claim_task(tx, collab_id, "T1", "devops")?;
                assert_eq!(
                    rejected,
                    ClaimResult::RejectedAlreadyOwned {
                        owner_id: "git".into(),
                        owner_name: "Git助手".into(),
                    }
                );
                assert_eq!(
                    claim_task(tx, collab_id, "T1", "git")?,
                    ClaimResult::Claimed
                );
                tx.execute(
                    "UPDATE collaboration_tasks SET status='completed' WHERE collaboration_id=? AND task_key='T1'",
                    [collab_id],
                )?;
                assert_eq!(
                    claim_task(tx, collab_id, "T1", "devops")?,
                    ClaimResult::RejectedCompleted
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn cancel_collaboration_stops_unfinished_tasks_and_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        database
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO projects(id,name,path) VALUES ('proj','P',?)",
                    [directory.path().to_str().unwrap()],
                )?;
                tx.execute_batch(
                    "INSERT INTO chat_groups(id,project_id,name) VALUES ('grp','proj','G');
                     INSERT INTO agents(id,name,role,cli) VALUES
                         ('dev','程序员','实现','codex'),
                         ('qa','测试员','验证','codex');
                     INSERT INTO group_members(group_id,agent_id,position) VALUES ('grp','dev',0),('grp','qa',1);
                     INSERT INTO messages(id,group_id,text) VALUES
                         ('req1','grp','@程序员 @测试员 第一轮'),
                         ('req2','grp','@程序员 @测试员 第二轮'),
                         ('req3','grp','@程序员 @测试员 第三轮'),
                         ('normal','grp','@程序员 单独消息');",
                )?;
                let active_id =
                    create_collaboration(tx, "grp", "req1", &["dev".into(), "qa".into()])?;
                tx.execute(
                    "INSERT INTO collaboration_tasks
                        (collaboration_id,task_key,agent_id,agent_name,title,description,depends_on,status,error,last_error,position)
                     VALUES
                        (?,'T1','dev','程序员','已完成任务','完成','[]','completed',NULL,NULL,0),
                        (?,'T2','qa','测试员','已跳过任务','跳过','[\"T1\"]','skipped',NULL,NULL,1),
                        (?,'T3','dev','程序员','失败任务','失败','[\"T1\"]','failed','构建失败','构建失败',2),
                        (?,'T4','qa','测试员','执行中任务','运行','[\"T1\"]','running',NULL,'上次超时',3),
                        (?,'T5','qa','测试员','等待任务','等待','[\"T4\"]','waiting',NULL,NULL,4)",
                    params![active_id, active_id, active_id, active_id, active_id],
                )?;
                tx.execute(
                    "UPDATE collaborations SET status='active' WHERE id=?",
                    [active_id],
                )?;
                tx.execute(
                    "INSERT INTO reply_jobs(group_id,agent_id,message_id,status) VALUES ('grp','dev','normal','queued')",
                    [],
                )?;

                cancel_collaboration(tx, active_id)?;

                let status: String = tx.query_row(
                    "SELECT status FROM collaborations WHERE id=?",
                    [active_id],
                    |row| row.get(0),
                )?;
                assert_eq!(status, "cancelled");
                let collab_jobs: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM reply_jobs WHERE collaboration_id=?",
                    [active_id],
                    |row| row.get(0),
                )?;
                assert_eq!(collab_jobs, 0);
                let unrelated_jobs: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM reply_jobs WHERE message_id='normal'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(unrelated_jobs, 1);

                let tasks = load_tasks(tx, active_id)?;
                assert_eq!(tasks[0].status, "completed");
                assert_eq!(tasks[1].status, "skipped");
                assert_eq!(tasks[2].status, "cancelled");
                assert_eq!(tasks[2].error, None);
                assert_eq!(tasks[2].last_error.as_deref(), Some("构建失败"));
                assert_eq!(tasks[3].status, "cancelled");
                assert_eq!(tasks[3].last_error.as_deref(), Some("上次超时"));
                assert_eq!(tasks[4].status, "cancelled");

                cancel_collaboration(tx, active_id)?;

                let planning_id =
                    create_collaboration(tx, "grp", "req2", &["dev".into(), "qa".into()])?;
                cancel_collaboration(tx, planning_id)?;
                let planning_status: String = tx.query_row(
                    "SELECT status FROM collaborations WHERE id=?",
                    [planning_id],
                    |row| row.get(0),
                )?;
                assert_eq!(planning_status, "cancelled");

                let completed_id =
                    create_collaboration(tx, "grp", "req3", &["dev".into(), "qa".into()])?;
                tx.execute(
                    "UPDATE collaborations SET status='completed' WHERE id=?",
                    [completed_id],
                )?;
                cancel_collaboration(tx, completed_id)?;
                let completed_status: String = tx.query_row(
                    "SELECT status FROM collaborations WHERE id=?",
                    [completed_id],
                    |row| row.get(0),
                )?;
                assert_eq!(completed_status, "completed");

                assert!(cancel_collaboration(tx, 999_999).is_err());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn coordinator_skip_saves_reply_instead_of_silent_completion() {
        let dir = std::env::temp_dir().join(format!(
            "agentgroup-collab-skip-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = crate::database::Database::open(&dir).unwrap();
        db.transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id,name,path) VALUES ('p','P','/tmp');
                 INSERT INTO chat_groups(id,project_id,name,topic) VALUES ('grp','p','G','T');
                 INSERT INTO agents(id,name,role,cli) VALUES
                     ('git','Git助手','提交','codex'),
                     ('devops','构建与发布','发布','codex');
                 INSERT INTO group_members(group_id,agent_id,position) VALUES ('grp','git',0),('grp','devops',1);
                 INSERT INTO messages(id,group_id,text) VALUES ('req','grp','@Git助手 @构建与发布 提交并发布');",
            )?;
            let collab_id = create_collaboration(tx, "grp", "req", &["git".into(), "devops".into()])?;
            let job_id: i64 = tx.query_row(
                "SELECT id FROM reply_jobs WHERE collaboration_id=?",
                [collab_id],
                |row| row.get(0),
            )?;
            let agent = crate::database::Agent {
                name: "Git助手".into(),
                avatar: None,
                role: "提交".into(),
                cli: "codex".into(),
                model: None,
                default_model: None,
                collapsed: false,
                enabled: true,
                position: 0,
                strengths: Vec::new(),
                taboos: Vec::new(),
            };
            let ctx = super::JobContext {
                job_id,
                group_id: "grp",
                agent_id: "git",
                agent: &agent,
                collaboration_id: collab_id,
                collaboration_task_id: None,
            };
            let output = "```agentgroup-collab\n{\"action\":\"skip\",\"silent\":true}\n```";
            let result = super::handle_output(tx, &ctx, output.into(), None, None)?;
            assert!(result.is_ok());

            let status: String = tx.query_row(
                "SELECT status FROM collaborations WHERE id=?",
                [collab_id],
                |row| row.get(0),
            )?;
            assert_eq!(status, "completed");
            let reply_text: String = tx.query_row(
                "SELECT text FROM messages WHERE reply_to='req'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(reply_text, "无需处理");
            Ok(())
        })
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn coordinator_silent_plan_with_unmatched_bots_saves_warning_and_fails() {
        let dir = std::env::temp_dir().join(format!(
            "agentgroup-collab-warn-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = crate::database::Database::open(&dir).unwrap();
        db.transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id,name,path) VALUES ('p','P','/tmp');
                 INSERT INTO chat_groups(id,project_id,name,topic) VALUES ('grp','p','G','T');
                 INSERT INTO agents(id,name,role,cli) VALUES
                     ('git','Git助手','提交','codex'),
                     ('devops','构建与发布','发布','codex');
                 INSERT INTO group_members(group_id,agent_id,position) VALUES ('grp','git',0),('grp','devops',1);
                 INSERT INTO messages(id,group_id,text) VALUES ('req','grp','@Git助手 @构建与发布 提交并发布');",
            )?;
            let collab_id = create_collaboration(tx, "grp", "req", &["git".into(), "devops".into()])?;
            let job_id: i64 = tx.query_row(
                "SELECT id FROM reply_jobs WHERE collaboration_id=?",
                [collab_id],
                |row| row.get(0),
            )?;
            let agent = crate::database::Agent {
                name: "Git助手".into(),
                avatar: None,
                role: "提交".into(),
                cli: "codex".into(),
                model: None,
                default_model: None,
                collapsed: false,
                enabled: true,
                position: 0,
                strengths: Vec::new(),
                taboos: Vec::new(),
            };
            let ctx = super::JobContext {
                job_id,
                group_id: "grp",
                agent_id: "git",
                agent: &agent,
                collaboration_id: collab_id,
                collaboration_task_id: None,
            };
            let output = "```agentgroup-collab\n{\"action\":\"plan\",\"silent\":true,\"tasks\":[{\"id\":\"T1\",\"bot\":\"构建与发布（DevOps）\",\"task\":\"发布版本\",\"depends_on\":[],\"status\":\"pending\"}]}\n```";
            let result = super::handle_output(tx, &ctx, output.into(), None, None)?;
            assert!(result.is_ok());

            let status: String = tx.query_row(
                "SELECT status FROM collaborations WHERE id=?",
                [collab_id],
                |row| row.get(0),
            )?;
            assert_eq!(status, "failed");
            let reply_text: String = tx.query_row(
                "SELECT text FROM messages WHERE reply_to='req'",
                [],
                |row| row.get(0),
            )?;
            assert!(reply_text.contains("任务未派发（非参与成员）：构建与发布（DevOps）"));
            Ok(())
        })
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
