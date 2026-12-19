use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::database::Database;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub(crate) enum WorktreeConfig {
    /// Unbind any Worktree and use the main project directory (never deletes disk files).
    None,
    /// Bind an existing linked Git Worktree belonging to the project repository.
    Existing { path: String },
    /// Create and bind a new managed Git Worktree on an isolated branch.
    Create {
        #[serde(default)]
        branch: Option<String>,
        #[serde(default, rename = "baseRef")]
        base_ref: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitWorktreeEntry {
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub detached: bool,
    pub is_main: bool,
    pub locked: bool,
    pub prunable: bool,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProjectWorktreesReport {
    pub is_repo: bool,
    pub repo_root: Option<String>,
    pub worktrees: Vec<GitWorktreeEntry>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedWorktree {
    pub path: Option<String>,
    pub branch: Option<String>,
    pub managed: bool,
    created_repo_root: Option<PathBuf>,
    created_worktree_root: Option<PathBuf>,
    created_branch: Option<String>,
}

impl PreparedWorktree {
    pub(crate) fn unbound() -> Self {
        Self {
            path: None,
            branch: None,
            managed: false,
            created_repo_root: None,
            created_worktree_root: None,
            created_branch: None,
        }
    }

    /// Best-effort rollback ONLY if the enclosing group-creation DB transaction fails.
    pub(crate) fn rollback_if_created(&self) {
        let Some(repo_root) = self.created_repo_root.as_deref() else {
            return;
        };
        if let Some(worktree_root) = self.created_worktree_root.as_deref() {
            let _ = run_git(
                repo_root,
                &[
                    "worktree",
                    "remove",
                    "--force",
                    &worktree_root.to_string_lossy(),
                ],
            );
            if worktree_root.exists() {
                let _ = fs::remove_dir_all(worktree_root);
            }
        }
        if let Some(branch) = self.created_branch.as_deref() {
            let _ = run_git(repo_root, &["branch", "-D", branch]);
        }
    }
}

/// Normalize a directory path for lock keys and overlap checks, resolving symlinks
/// on the longest existing prefix as well as `.` / `..` components.
pub(crate) fn normalize_lock_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    let mut existing = path.to_path_buf();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        if !existing.pop() {
            break;
        }
    }
    let base = existing.canonicalize().unwrap_or(existing);
    let mut combined = base;
    for part in tail.into_iter().rev() {
        combined.push(part);
    }
    lexical_normalize(&combined)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => (),
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Returns true if two directory paths are identical, symlink aliases, or parent/child directories.
pub(crate) fn paths_overlap(left: &Path, right: &Path) -> bool {
    let left = normalize_lock_path(left);
    let right = normalize_lock_path(right);
    left == right || left.starts_with(&right) || right.starts_with(&left)
}

fn has_git_marker(path: &Path) -> bool {
    let mut current = Some(path);
    while let Some(dir) = current {
        if dir.join(".git").exists() {
            return true;
        }
        current = dir.parent();
    }
    false
}

fn validate_gitdir_pointer(worktree_dir: &Path) -> Result<(), String> {
    let dot_git = worktree_dir.join(".git");
    if !dot_git.is_file() {
        return Ok(());
    }
    let content = fs::read_to_string(&dot_git)
        .map_err(|_| "群组绑定的 Worktree 已失效，请重新绑定或解绑".to_owned())?;
    let Some(raw) = content
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Err("群组绑定的 Worktree 已失效，请重新绑定或解绑".to_owned());
    };
    let target = Path::new(raw);
    let resolved = if target.is_absolute() {
        target.to_path_buf()
    } else {
        worktree_dir.join(target)
    };
    if !resolved.is_dir() {
        return Err("群组绑定的 Worktree 已失效，请重新绑定或解绑".to_owned());
    }
    Ok(())
}

/// Unified execution directory resolution.
/// When a group has a bound `worktree_path`, NEVER fall back to `project_path` if the Worktree
/// is missing, invalid, or disconnected.
pub(crate) fn resolve_execution_dir(
    project_path: &str,
    worktree_path: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(worktree) = worktree_path.map(str::trim).filter(|value| !value.is_empty()) {
        let wt_path = Path::new(worktree);
        if !wt_path.is_absolute() || !wt_path.is_dir() {
            return Err("群组绑定的 Worktree 目录不可用，请重新绑定或解绑".into());
        }
        validate_gitdir_pointer(wt_path)?;
        let main_path = Path::new(project_path);
        if main_path.is_dir() && has_git_marker(main_path) && !has_git_marker(wt_path) {
            return Err("群组绑定的 Worktree 已失效，请重新绑定或解绑".into());
        }
        return Ok(normalize_lock_path(wt_path));
    }

    let project = Path::new(project_path);
    if !project.is_absolute() || !project.is_dir() {
        return Err("项目目录不可用，请编辑项目目录".into());
    }
    Ok(normalize_lock_path(project))
}

pub(crate) fn bot_chat_dir(data_dir: &Path, group_id: &str) -> PathBuf {
    data_dir.join("bot-chats").join(group_id)
}

#[allow(dead_code)]
pub(crate) fn resolve_group_execution_dir(
    tx: &Transaction<'_>,
    group_id: &str,
) -> Result<PathBuf, String> {
    let row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT p.path, g.worktree_path
             FROM chat_groups g
             JOIN projects p ON p.id = g.project_id
             WHERE g.id = ?",
            [group_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    let Some((project_path, worktree_path)) = row else {
        return Err("群组不存在".into());
    };
    resolve_execution_dir(&project_path, worktree_path.as_deref())
}

pub(crate) fn resolve_project_or_group_dir(
    tx: &Transaction<'_>,
    project_id: &str,
    group_id: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(gid) = group_id.map(str::trim).filter(|value| !value.is_empty()) {
        let row: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT p.path, g.worktree_path
                 FROM chat_groups g
                 JOIN projects p ON p.id = g.project_id
                 WHERE g.id = ? AND g.project_id = ?",
                [gid, project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        if let Some((project_path, worktree_path)) = row {
            return resolve_execution_dir(&project_path, worktree_path.as_deref());
        }
    }
    let project_path: Option<String> = tx
        .query_row("SELECT path FROM projects WHERE id = ?", [project_id], |row| {
            row.get(0)
        })
        .optional()
        .map_err(|error| error.to_string())?;
    let Some(project_path) = project_path else {
        return Err("项目不存在".into());
    };
    resolve_execution_dir(&project_path, None)
}

fn run_git(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let mut command = Command::new("git");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotepath=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|error| format!("执行 git 失败：{error}"))
}

fn git_stdout_trimmed(dir: &Path, args: &[&str]) -> Option<String> {
    let output = run_git(dir, args).ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn detect_repo_root(path: &Path) -> Option<PathBuf> {
    if !path.is_dir() {
        return None;
    }
    let root = git_stdout_trimmed(path, &["rev-parse", "--show-toplevel"])?;
    Some(normalize_lock_path(Path::new(&root)))
}

fn parse_worktree_porcelain(raw: &str) -> Vec<GitWorktreeEntry> {
    let mut entries = Vec::new();
    let mut current: Option<GitWorktreeEntry> = None;

    let flush = |slot: &mut Option<GitWorktreeEntry>, out: &mut Vec<GitWorktreeEntry>| {
        if let Some(mut entry) = slot.take() {
            let path = Path::new(&entry.path);
            entry.exists = path.is_dir();
            if entry.exists {
                entry.path = normalize_lock_path(path).to_string_lossy().into_owned();
            }
            entry.is_main = out.is_empty();
            out.push(entry);
        }
    };

    for line in raw.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            flush(&mut current, &mut entries);
            continue;
        }
        if let Some(path) = trimmed.strip_prefix("worktree ") {
            flush(&mut current, &mut entries);
            current = Some(GitWorktreeEntry {
                path: path.to_owned(),
                branch: None,
                head: None,
                detached: false,
                is_main: false,
                locked: false,
                prunable: false,
                exists: false,
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(head) = trimmed.strip_prefix("HEAD ") {
            entry.head = Some(head.trim().to_owned());
        } else if let Some(branch) = trimmed.strip_prefix("branch ") {
            let name = branch
                .trim()
                .strip_prefix("refs/heads/")
                .unwrap_or(branch.trim());
            entry.branch = Some(name.to_owned());
        } else if trimmed == "detached" {
            entry.detached = true;
        } else if trimmed == "locked" || trimmed.starts_with("locked ") {
            entry.locked = true;
        } else if trimmed == "prunable" || trimmed.starts_with("prunable ") {
            entry.prunable = true;
        }
    }
    flush(&mut current, &mut entries);
    entries
}

pub(crate) fn list_project_worktrees_for_path(project_path: &Path) -> ProjectWorktreesReport {
    let Some(repo_root) = detect_repo_root(project_path) else {
        return ProjectWorktreesReport {
            is_repo: false,
            repo_root: None,
            worktrees: Vec::new(),
            error: None,
        };
    };
    let output = match run_git(&repo_root, &["worktree", "list", "--porcelain"]) {
        Ok(output) => output,
        Err(error) => {
            return ProjectWorktreesReport {
                is_repo: true,
                repo_root: Some(repo_root.to_string_lossy().into_owned()),
                worktrees: Vec::new(),
                error: Some(error),
            };
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return ProjectWorktreesReport {
            is_repo: true,
            repo_root: Some(repo_root.to_string_lossy().into_owned()),
            worktrees: Vec::new(),
            error: Some(if stderr.is_empty() {
                "读取 Git Worktree 列表失败".to_owned()
            } else {
                stderr
            }),
        };
    }
    let worktrees = parse_worktree_porcelain(&String::from_utf8_lossy(&output.stdout));
    ProjectWorktreesReport {
        is_repo: true,
        repo_root: Some(repo_root.to_string_lossy().into_owned()),
        worktrees,
        error: None,
    }
}

fn sanitize_segment(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "worktree".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn branch_exists(repo_root: &Path, branch: &str) -> bool {
    let ref_name = format!("refs/heads/{branch}");
    run_git(repo_root, &["show-ref", "--verify", "--quiet", &ref_name])
        .is_ok_and(|output| output.status.success())
}

fn unique_branch_name(repo_root: &Path, hint: Option<&str>) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let suffix = format!("{:x}", millis & 0xffff_ffff);
    let slug = hint
        .map(sanitize_segment)
        .filter(|value| value != "worktree")
        .unwrap_or_else(|| "group".to_owned());
    let base = format!("agentgroup/{slug}-{suffix}");
    if !branch_exists(repo_root, &base) {
        return base;
    }
    for index in 1..100 {
        let candidate = format!("{base}-{index}");
        if !branch_exists(repo_root, &candidate) {
            return candidate;
        }
    }
    format!("agentgroup/wt-{millis}")
}

fn allocate_worktree_dir(
    repo_root: &Path,
    data_dir: &Path,
    project_id: &str,
    branch: &str,
) -> Result<PathBuf, String> {
    let mut base = data_dir.join("worktrees").join(sanitize_segment(project_id));
    if paths_overlap(repo_root, &base) {
        base = std::env::temp_dir()
            .join("agentgroup-worktrees")
            .join(sanitize_segment(project_id));
    }
    fs::create_dir_all(&base).map_err(|error| format!("创建 Worktree 目录失败：{error}"))?;
    let slug = sanitize_segment(branch);
    let candidate = base.join(&slug);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    for index in 0..100 {
        let next = base.join(format!("{slug}-{:x}-{index}", millis & 0xffff));
        if !next.exists() {
            return Ok(next);
        }
    }
    Err("无法分配可用的 Worktree 目录".into())
}

fn resolve_worktree_subdir(project_path: &Path, repo_root: &Path, worktree_root: &Path) -> PathBuf {
    let canonical_project = normalize_lock_path(project_path);
    let canonical_repo = normalize_lock_path(repo_root);
    let canonical_wt = normalize_lock_path(worktree_root);
    if let Ok(rel) = canonical_project.strip_prefix(&canonical_repo)
        && !rel.as_os_str().is_empty()
    {
        let sub = canonical_wt.join(rel);
        if sub.is_dir() {
            return sub;
        }
    }
    canonical_wt
}

pub(crate) fn prepare_worktree(
    project_path: &Path,
    data_dir: Option<&Path>,
    project_id: &str,
    topic_hint: Option<&str>,
    config: &WorktreeConfig,
) -> Result<PreparedWorktree, String> {
    match config {
        WorktreeConfig::None => Ok(PreparedWorktree::unbound()),
        WorktreeConfig::Existing { path } => {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                return Err("请选择有效的 Worktree 目录".into());
            }
            let target = Path::new(trimmed);
            if !target.is_absolute() || !target.is_dir() {
                return Err("所选 Worktree 目录不存在".into());
            }
            let report = list_project_worktrees_for_path(project_path);
            if !report.is_repo {
                return Err("当前项目未初始化 Git，无法绑定 Worktree".into());
            }
            if let Some(error) = report.error {
                return Err(error);
            }
            let normalized_target = normalize_lock_path(target);
            let Some(entry) = report.worktrees.iter().find(|item| {
                let item_path = normalize_lock_path(Path::new(&item.path));
                item_path == normalized_target
                    || normalized_target.starts_with(&item_path)
            }) else {
                return Err("所选目录不属于当前项目的 Git Worktree".into());
            };
            if entry.is_main {
                return Err("主目录无需绑定为 Worktree".into());
            }
            if entry.prunable || !entry.exists {
                return Err("所选 Worktree 已失效，无法绑定".into());
            }
            let repo_root = report
                .repo_root
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| project_path.to_path_buf());
            let effective_path = if normalize_lock_path(Path::new(&entry.path)) == normalized_target
            {
                resolve_worktree_subdir(project_path, &repo_root, Path::new(&entry.path))
            } else {
                normalized_target
            };
            Ok(PreparedWorktree {
                path: Some(effective_path.to_string_lossy().into_owned()),
                branch: entry.branch.clone(),
                managed: false,
                created_repo_root: None,
                created_worktree_root: None,
                created_branch: None,
            })
        }
        WorktreeConfig::Create { branch, base_ref } => {
            let Some(repo_root) = detect_repo_root(project_path) else {
                return Err("当前项目未初始化 Git，无法创建 Worktree".into());
            };
            let base_ref = base_ref
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());
            let verify_target = base_ref.unwrap_or("HEAD");
            let has_base = run_git(&repo_root, &["rev-parse", "--verify", "--quiet", verify_target])
                .is_ok_and(|output| output.status.success());
            if !has_base {
                return Err(if base_ref.is_some() {
                    format!("基准提交或分支不可用：{verify_target}")
                } else {
                    "当前 Git 仓库尚无提交，请先完成首次提交后再创建 Worktree".into()
                });
            }

            let branch_name = match branch.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
                Some(custom) => {
                    let valid = run_git(&repo_root, &["check-ref-format", "--branch", custom])
                        .is_ok_and(|output| output.status.success());
                    if !valid {
                        return Err("分支名称格式无效".into());
                    }
                    if branch_exists(&repo_root, custom) {
                        return Err(format!("分支「{custom}」已存在，请使用新的独立分支名称"));
                    }
                    custom.to_owned()
                }
                None => unique_branch_name(&repo_root, topic_hint),
            };

            let fallback_base = std::env::temp_dir().join("agentgroup-worktrees");
            let worktree_root = allocate_worktree_dir(
                &repo_root,
                data_dir.unwrap_or(fallback_base.as_path()),
                project_id,
                &branch_name,
            )?;
            let wt_str = worktree_root.to_string_lossy().into_owned();
            let mut args = vec!["worktree", "add", "-b", branch_name.as_str(), wt_str.as_str()];
            if let Some(base) = base_ref {
                args.push(base);
            }
            let output = run_git(&repo_root, &args)?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                return Err(if stderr.is_empty() {
                    "创建 Git Worktree 失败".into()
                } else {
                    format!("创建 Git Worktree 失败：{stderr}")
                });
            }
            let canonical_wt = normalize_lock_path(&worktree_root);
            let execution_path = resolve_worktree_subdir(project_path, &repo_root, &canonical_wt);
            Ok(PreparedWorktree {
                path: Some(execution_path.to_string_lossy().into_owned()),
                branch: Some(branch_name.clone()),
                managed: true,
                created_repo_root: Some(repo_root),
                created_worktree_root: Some(canonical_wt),
                created_branch: Some(branch_name),
            })
        }
    }
}

#[tauri::command]
pub(crate) async fn list_project_worktrees(
    db: State<'_, Database>,
    project_id: String,
) -> Result<ProjectWorktreesReport, String> {
    let project_path = db
        .transaction(|tx| {
            Ok(tx
                .query_row("SELECT path FROM projects WHERE id = ?", [&project_id], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?)
        })?
        .ok_or_else(|| "项目不存在".to_owned())?;
    let path = PathBuf::from(project_path);
    tokio::task::spawn_blocking(move || list_project_worktrees_for_path(&path))
        .await
        .map_err(|error| format!("读取 Worktree 列表失败：{error}"))
}
