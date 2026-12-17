use std::{ffi::OsString, path::PathBuf};

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::{attachments, database::DbResult};

const FINISH_REPLY: &str = "\n工作结束后必须调用 agentgroup_reply.finish_reply，以 text 提交完整最终回复（含需要派发的 agentgroup-tasks 任务块或 agentgroup-collab 协作决策块）。仅在任务完成时使用 success，执行失败或未完成时使用 failed。提交后本次会话结束。";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AccessMode {
    ReadOnly,
    #[default]
    Write,
}

impl AccessMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Write => "write",
        }
    }

    pub(crate) fn from_db(value: &str) -> Self {
        match value.trim() {
            "read_only" => Self::ReadOnly,
            _ => Self::Write,
        }
    }

    /// Determine a job's access mode conservatively at enqueue time.
    /// Read-only is only granted when the CLI provides real permission enforcement
    /// and the request either explicitly asks for read-only or clearly expresses
    /// read-only research/Q&A/review intent without any write cues.
    pub(crate) fn classify(cli: &str, text: &str, requested: Option<Self>) -> Self {
        let Ok(cli_adapter) = adapter(cli) else {
            return Self::Write;
        };
        if !cli_adapter.supports_read_only() {
            return Self::Write;
        }
        if let Some(mode) = requested {
            return cli_adapter.effective_access_mode(mode);
        }
        let normalized = text.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return Self::Write;
        }
        const WRITE_CUES: &[&str] = &[
            "修改", "改动", "更改", "实现", "修复", "修一下", "补丁", "新增", "添加", "增加",
            "删除", "移除", "清理", "重构", "编写", "写一个", "写入", "更新", "改造", "提交",
            "推送", "创建", "新建", "生成", "运行测试", "执行测试", "跑测试", "构建", "打包",
            "发布", "安装", "升级", "合并", "配置", "接入", "落盘", "同步", "修复问题", "返工",
            "调整", "优化代码", "完善代码", "补齐",
            "fix", "edit", "write", "implement", "create", "add ", "delete", "remove", "refactor",
            "update", "commit", "push", "build", "deploy", "install", "upgrade", "merge", "patch",
            "modify", "change ", "apply ", "run test", "execute test",
        ];
        if WRITE_CUES.iter().any(|cue| normalized.contains(cue)) {
            return Self::Write;
        }
        const READ_ONLY_CUES: &[&str] = &[
            "调研", "只读", "评审", "代码评审", "审查", "走查", "分析", "解释", "说明", "介绍",
            "梳理", "总结", "汇总", "查询", "查看", "检查", "对比", "评估", "盘点", "排查原因",
            "为什么", "为何", "如何工作", "原理", "是什么", "怎么回事", "哪里", "哪些", "有没有",
            "是否支持", "能不能", "请问", "帮我看", "看一下", "看看", "了解一下",
            "review", "research", "explain", "analyze", "analyse", "inspect", "audit",
            "summarize", "summarise", "read-only", "readonly", "what is", "how does", "why does",
            "where is", "which ", "compare", "overview",
        ];
        if READ_ONLY_CUES.iter().any(|cue| normalized.contains(cue))
            || normalized.ends_with('?')
            || normalized.ends_with('？')
        {
            Self::ReadOnly
        } else {
            Self::Write
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Driver {
    Codex,
    Claude,
    Agy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resume {
    Subcommand(&'static str),
    Flag(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    CodexRollout,
    Hook,
    HookWhenIdle,
    /// Reserved session/output capture mode for future CLIs such as Gemini CLI or OpenCode.
    #[allow(dead_code)]
    StdoutJson,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadOnlyPolicy {
    /// CLI cannot enforce read-only permissions reliably without breaking non-interactive execution.
    Unsupported,
    /// Codex OS-level read-only sandbox with approval prompts disabled.
    CodexSandbox,
    /// Claude Code tool allow/deny restriction in non-interactive dontAsk mode.
    ClaudeToolsRestriction,
    /// Reserved for future CLI adapters with dedicated read-only flags.
    #[allow(dead_code)]
    CustomArgs(&'static [&'static str]),
}

pub(crate) struct Adapter {
    pub name: &'static str,
    display_name: &'static str,
    pub driver: Driver,
    pub config: &'static str,
    pub mcp: &'static str,
    pub login: &'static str,
    pub permission_flag: &'static str,
    pub read_only_policy: ReadOnlyPolicy,
    pub resume: Resume,
    pub output: Output,
    pub probe_daemon: bool,
    prompt_flag: Option<&'static str>,
    prompt_suffix: &'static str,
    image_flag: Option<&'static str>,
    terminal_args: &'static [&'static str],
    naming_args: &'static [&'static str],
}

pub(crate) type CliAdapter = Adapter;

/// Reserved adapter contract specs for planned CLI integrations (Gemini CLI, OpenCode).
#[allow(dead_code)]
pub(crate) struct ReservedCliContract {
    pub command: &'static str,
    pub display_name: &'static str,
    pub config_dir: &'static str,
    pub mcp_file: &'static str,
    pub resume: Resume,
    pub output: Output,
    pub read_only_policy: ReadOnlyPolicy,
}

#[allow(dead_code)]
pub(crate) static RESERVED_CLI_CONTRACTS: &[ReservedCliContract] = &[
    ReservedCliContract {
        command: "gemini",
        display_name: "Gemini CLI",
        config_dir: ".gemini",
        mcp_file: "settings.json",
        resume: Resume::Flag("--resume"),
        output: Output::StdoutJson,
        read_only_policy: ReadOnlyPolicy::Unsupported,
    },
    ReservedCliContract {
        command: "opencode",
        display_name: "OpenCode",
        config_dir: ".config/opencode",
        mcp_file: "opencode.json",
        resume: Resume::Flag("--session"),
        output: Output::StdoutJson,
        read_only_policy: ReadOnlyPolicy::Unsupported,
    },
];

pub(crate) static ADAPTERS: &[CliAdapter] = &[
    Adapter {
        name: "codex",
        display_name: "Codex CLI",
        driver: Driver::Codex,
        config: ".codex",
        mcp: "config.toml",
        login: "login",
        permission_flag: "--dangerously-bypass-approvals-and-sandbox",
        read_only_policy: ReadOnlyPolicy::CodexSandbox,
        resume: Resume::Subcommand("resume"),
        output: Output::CodexRollout,
        probe_daemon: true,
        prompt_flag: None,
        prompt_suffix: "",
        image_flag: Some("--image="),
        terminal_args: &["--no-alt-screen"],
        naming_args: &[],
    },
    Adapter {
        name: "claude",
        display_name: "Claude Code CLI",
        driver: Driver::Claude,
        config: ".claude",
        mcp: "mcp.json",
        login: "auth login",
        permission_flag: "--dangerously-skip-permissions",
        read_only_policy: ReadOnlyPolicy::ClaudeToolsRestriction,
        resume: Resume::Flag("--resume"),
        output: Output::Hook,
        probe_daemon: false,
        prompt_flag: None,
        prompt_suffix: "",
        image_flag: None,
        terminal_args: &[],
        naming_args: &["--tools", "", "--print"],
    },
    Adapter {
        name: "agy",
        display_name: "Agy CLI",
        driver: Driver::Agy,
        config: "workspace/.agents",
        mcp: "mcp_config.json",
        login: "login",
        permission_flag: "--dangerously-skip-permissions",
        read_only_policy: ReadOnlyPolicy::Unsupported,
        resume: Resume::Flag("--conversation"),
        output: Output::HookWhenIdle,
        probe_daemon: false,
        prompt_flag: Some("--prompt-interactive"),
        prompt_suffix: FINISH_REPLY,
        image_flag: None,
        terminal_args: &[],
        naming_args: &[],
    },
];

pub(crate) fn adapter(name: &str) -> DbResult<&'static CliAdapter> {
    ADAPTERS
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| "不支持的 CLI".into())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CliTool {
    command: &'static str,
    name: &'static str,
    mcp_format: &'static str,
    supports_read_only: bool,
    supports_session_resume: bool,
}

pub(crate) fn tools() -> Vec<CliTool> {
    ADAPTERS
        .iter()
        .map(|adapter| CliTool {
            command: adapter.name,
            name: adapter.display_name,
            mcp_format: if adapter.mcp.ends_with(".toml") {
                "TOML"
            } else {
                "JSON"
            },
            supports_read_only: adapter.supports_read_only(),
            supports_session_resume: adapter.supports_session_resume(),
        })
        .collect()
}

impl Adapter {
    pub(crate) fn supports_read_only(&self) -> bool {
        !matches!(self.read_only_policy, ReadOnlyPolicy::Unsupported)
    }

    pub(crate) fn supports_session_resume(&self) -> bool {
        true
    }

    pub(crate) fn effective_access_mode(&self, requested: AccessMode) -> AccessMode {
        if requested == AccessMode::ReadOnly && self.supports_read_only() {
            AccessMode::ReadOnly
        } else {
            AccessMode::Write
        }
    }

    pub(crate) fn apply_permission_args(&self, command: &mut Command, mode: AccessMode) {
        match self.effective_access_mode(mode) {
            AccessMode::Write => {
                command.arg(self.permission_flag);
            }
            AccessMode::ReadOnly => match self.read_only_policy {
                ReadOnlyPolicy::CodexSandbox => {
                    command.args(["--sandbox", "read-only", "--ask-for-approval", "never"]);
                }
                ReadOnlyPolicy::ClaudeToolsRestriction => {
                    command.args([
                        "--permission-mode",
                        "dontAsk",
                        "--allowed-tools",
                        "Read,Glob,Grep,LS,WebSearch,WebFetch",
                        "--disallowed-tools",
                        "Edit,Write,NotebookEdit,Bash",
                    ]);
                }
                ReadOnlyPolicy::CustomArgs(args) => {
                    command.args(args);
                }
                ReadOnlyPolicy::Unsupported => {
                    command.arg(self.permission_flag);
                }
            },
        }
    }

    pub(crate) fn is_invalid_session_error(error: &str) -> bool {
        let lower = error.trim().to_ascii_lowercase();
        [
            "原会话记录不可用",
            "原会话与当前 cli 或项目目录不匹配",
            "no conversation found",
            "conversation not found",
            "session not found",
            "unknown session",
            "invalid session",
            "invalid conversation",
            "could not find session",
            "could not find conversation",
            "failed to resume",
            "unable to resume",
            "thread not found",
            "rollout not found",
        ]
        .iter()
        .any(|cue| lower.contains(cue))
    }
    pub(crate) fn reply_options(&self, command: &mut Command, images: &[PathBuf], naming: bool) {
        if let Some(flag) = self.image_flag {
            for image in images {
                if attachments::is_codex_inline_image(image) && image.is_file() {
                    let mut arg = OsString::from(flag);
                    arg.push(image.as_os_str());
                    command.arg(arg);
                }
            }
        }
        command.args(self.terminal_args);
        if naming {
            command.args(self.naming_args);
        }
    }

    pub(crate) fn append_prompt(
        &self,
        command: &mut Command,
        resume_id: Option<&str>,
        prompt: &str,
        resume_input: Option<&str>,
    ) {
        let prompt = if let Some(id) = resume_id {
            if let Resume::Flag(flag) = self.resume {
                command.arg(flag);
            }
            command.arg(id);
            resume_input.unwrap_or("继续")
        } else {
            prompt
        };
        if let Some(flag) = self.prompt_flag {
            command.arg(flag);
        }
        if self.prompt_suffix.is_empty() {
            command.arg(prompt);
        } else {
            command.arg(format!("{prompt}{}", self.prompt_suffix));
        }
    }

    pub(crate) fn session_id<'a>(&self, stored: &'a str) -> Option<&'a str> {
        let (owner, id) = stored.split_once(':').unwrap_or(("codex", stored));
        let id = id.trim();
        (owner == self.name
            && !id.is_empty()
            && !id.starts_with('-')
            && !id.contains(char::is_control))
        .then_some(id)
    }
}

#[derive(Debug)]
pub(crate) struct NativeFailure(pub String);

impl std::fmt::Display for NativeFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for NativeFailure {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    Interrupted,
    Transient,
    RateLimited,
    Permanent,
}

impl Failure {
    pub(crate) fn classify(error: &str) -> Self {
        let text = error.trim().to_ascii_lowercase();
        let contains = |patterns: &[&str]| patterns.iter().any(|pattern| text.contains(pattern));
        if contains(&[
            "执行已中断",
            "任务已取消",
            "user_canceled",
            "user_cancelled",
            "interrupted by user",
            "canceled by user",
            "cancelled by user",
        ]) {
            return Self::Interrupted;
        }
        if contains(&[
            "unauthorized",
            "forbidden",
            "authentication",
            "invalid_api_key",
            "invalid api key",
            "permission denied",
            "insufficient_quota",
            "quota exceeded",
            "over_quota",
            "out of credits",
            "usage limit",
            "billing",
            "credit balance",
            "额度不足",
            "额度已用完",
            "未登录",
            "配额不足",
            "权限不足",
            "认证失败",
            "context_length_exceeded",
            "context window",
        ]) {
            return Self::Permanent;
        }
        let status = text
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .take(16)
            .find(|word| {
                word.len() == 3 && word.starts_with(['4', '5']) && word.parse::<u16>().is_ok()
            });
        let http = text.starts_with(|ch: char| ch.is_ascii_digit())
            || contains(&[
                "http",
                "status",
                "api error",
                "upstream",
                "code:",
                "上游",
                "状态码",
                "服务端",
            ]);
        if matches!(status, Some("401" | "403" | "400" | "404")) {
            return Self::Permanent;
        }
        if (http && status == Some("429"))
            || contains(&[
                "rate limit",
                "rate_limit",
                "rate-limit",
                "too many requests",
                "限流",
                "请求过于频繁",
            ])
        {
            return Self::RateLimited;
        }
        if (http && matches!(status, Some("408" | "500" | "502" | "503" | "504" | "529")))
            || contains(&[
                "overloaded",
                "temporarily unavailable",
                "service unavailable",
                "bad gateway",
                "gateway timeout",
                "request timed out",
                "request timeout",
                "request_timeout",
                "connection timeout",
                "connection timed out",
                "connection reset",
                "econnreset",
                "etimedout",
                "network error",
                "network_error",
                "stream disconnected",
                "deadline exceeded",
                "api_connection_error",
                "connection error",
                "connection refused",
                "econnrefused",
                "网络超时",
                "连接超时",
                "请求超时",
                "服务暂不可用",
                "上游超时",
            ])
            || matches!(
                text.as_str(),
                "timeout" | "server_error" | "unavailable" | "deadline_exceeded"
            )
        {
            return Self::Transient;
        }
        Self::Permanent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_unique_names_and_native_session_boundaries() {
        for entry in ADAPTERS {
            assert_eq!(
                ADAPTERS
                    .iter()
                    .filter(|item| item.name == entry.name)
                    .count(),
                1
            );
            assert_eq!(adapter(entry.name).unwrap().driver, entry.driver);
            for other in ADAPTERS {
                let stored = format!("{}:thread:12", other.name);
                assert_eq!(
                    entry.session_id(&stored),
                    (entry.name == other.name).then_some("thread:12")
                );
            }
            for suffix in ["", " ", "--last", "hi\nthere"] {
                assert!(
                    entry
                        .session_id(&format!("{}:{suffix}", entry.name))
                        .is_none()
                );
            }
        }
        assert!(adapter("unknown").is_err());
    }

    #[test]
    fn a_new_hook_cli_can_reuse_the_same_command_builder() {
        let custom = Adapter {
            name: "custom",
            resume: Resume::Flag("--thread"),
            ..ADAPTERS[1]
        };
        let mut command = Command::new("custom");
        custom.append_prompt(
            &mut command,
            custom.session_id("custom:thread:12"),
            "原始任务",
            None,
        );
        assert_eq!(
            command.as_std().get_args().collect::<Vec<_>>(),
            ["--thread", "thread:12", "继续"]
        );
    }

    #[test]
    fn recognizes_native_failures_without_treating_arbitrary_numbers_as_status_codes() {
        for error in [
            "API Error: 502",
            "server_error · API Error: 502 fixture upstream interruption",
            "code: 503",
            "unexpected status 503",
            "request timed out",
            "ECONNRESET",
            "上游超时",
        ] {
            assert_eq!(Failure::classify(error), Failure::Transient, "{error}");
        }
        for error in ["429", "rate_limit", "HTTP 429", "Too many requests"] {
            assert_eq!(Failure::classify(error), Failure::RateLimited, "{error}");
        }
        for error in [
            "line 502",
            "任务 500 执行失败",
            "已使用 429 条",
            "HTTP 429 insufficient_quota",
            "403 rate limit",
        ] {
            assert_eq!(Failure::classify(error), Failure::Permanent, "{error}");
        }
    }
}
