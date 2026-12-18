use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    process::Command,
    sync::Mutex,
};

use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::State;

use crate::{database::Database, worktrees};

const MAX_DIFF_BYTES: usize = 256 * 1024;
const MAX_DIFF_LINES: usize = 2_000;
const MAX_FINGERPRINT_BYTES: usize = 2 * 1024 * 1024;
const MAX_UNTRACKED_DIFF_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitChangedFile {
    pub path: String,
    pub display_path: String,
    pub absolute_path: String,
    pub status: String,
    pub additions: u32,
    pub deletions: u32,
    pub binary: bool,
    pub staged: bool,
    pub unstaged: bool,
    pub in_round: bool,
    pub committed_in_round: bool,
    pub old_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProjectGitOverview {
    pub is_repo: bool,
    pub branch: Option<String>,
    pub detached: bool,
    pub head_short: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub has_round_tracking: bool,
    pub round_file_count: usize,
    pub total_file_count: usize,
    pub files: Vec<GitChangedFile>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitFileDiff {
    pub path: String,
    pub diff: String,
    pub binary: bool,
    pub truncated: bool,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileFingerprint {
    xy: String,
    worktree_hash: [u8; 32],
    worktree_len: u64,
    index_oid: String,
}

#[derive(Clone)]
struct GroupRoundTracker {
    request_id: String,
    repo_root: PathBuf,
    baseline_head: Option<String>,
    baseline_fingerprints: HashMap<String, FileFingerprint>,
    touched_paths: BTreeSet<String>,
}

#[derive(Default)]
pub(crate) struct GitChangeTracker {
    rounds: Mutex<HashMap<String, GroupRoundTracker>>,
}

impl GitChangeTracker {
    pub(crate) fn begin_round(&self, group_id: &str, request_id: &str, project_path: &Path) {
        if group_id.is_empty() || request_id.is_empty() {
            return;
        }
        let Some(repo_root) = detect_repo_root(project_path) else {
            return;
        };
        if let Ok(guard) = self.rounds.lock()
            && let Some(existing) = guard.get(group_id)
            && existing.request_id == request_id
            && existing.repo_root == repo_root
        {
            return;
        }
        let baseline_head = read_head_oid(&repo_root);
        let baseline_fingerprints = capture_fingerprints(&repo_root);
        if let Ok(mut guard) = self.rounds.lock() {
            guard.insert(
                group_id.to_owned(),
                GroupRoundTracker {
                    request_id: request_id.to_owned(),
                    repo_root,
                    baseline_head,
                    baseline_fingerprints,
                    touched_paths: BTreeSet::new(),
                },
            );
        }
    }

    pub(crate) fn record_round_progress(
        &self,
        group_id: &str,
        request_id: &str,
        project_path: &Path,
    ) {
        let Some(repo_root) = detect_repo_root(project_path) else {
            return;
        };
        let baseline = {
            let Ok(guard) = self.rounds.lock() else {
                return;
            };
            guard.get(group_id).cloned()
        };
        let Some(mut entry) = baseline else {
            return;
        };
        if entry.request_id != request_id || entry.repo_root != repo_root {
            return;
        }
        let delta = compute_touched_since_baseline(&repo_root, &entry);
        entry.touched_paths.extend(delta);
        if let Ok(mut guard) = self.rounds.lock()
            && guard
                .get(group_id)
                .is_some_and(|current| current.request_id == request_id)
        {
            guard.insert(group_id.to_owned(), entry);
        }
    }

    fn snapshot_for(&self, group_id: &str, repo_root: &Path) -> Option<GroupRoundTracker> {
        let guard = self.rounds.lock().ok()?;
        let entry = guard.get(group_id)?;
        (entry.repo_root == repo_root).then(|| entry.clone())
    }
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
    let root_path = PathBuf::from(root);
    Some(root_path.canonicalize().unwrap_or(root_path))
}

fn read_head_oid(repo_root: &Path) -> Option<String> {
    git_stdout_trimmed(repo_root, &["rev-parse", "--verify", "--quiet", "HEAD"])
}

fn read_branch_info(repo_root: &Path, head_oid: Option<&str>) -> (Option<String>, bool) {
    if let Some(branch) = git_stdout_trimmed(repo_root, &["symbolic-ref", "--quiet", "--short", "HEAD"]) {
        return (Some(branch), false);
    }
    if let Some(oid) = head_oid {
        let short: String = oid.chars().take(7).collect();
        return (Some(format!("HEAD @ {short}")), true);
    }
    (None, false)
}

fn read_ahead_behind(repo_root: &Path) -> (u32, u32) {
    let Some(text) = git_stdout_trimmed(
        repo_root,
        &["rev-list", "--left-right", "--count", "@{upstream}...HEAD"],
    ) else {
        return (0, 0);
    };
    let mut parts = text.split_whitespace();
    let behind = parts.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    let ahead = parts.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    (ahead, behind)
}

#[derive(Debug, Clone)]
struct PorcelainEntry {
    xy: String,
    path: String,
    old_path: Option<String>,
}

fn parse_porcelain_z(bytes: &[u8]) -> Vec<PorcelainEntry> {
    let mut entries = Vec::new();
    let mut parts = bytes.split(|&byte| byte == 0);
    while let Some(part) = parts.next() {
        if part.len() < 4 || part[2] != b' ' {
            continue;
        }
        let x = part[0] as char;
        let y = part[1] as char;
        if x == '!' && y == '!' {
            continue;
        }
        let path = String::from_utf8_lossy(&part[3..]).into_owned();
        if path.is_empty() {
            continue;
        }
        let old_path = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            parts
                .next()
                .map(|raw| String::from_utf8_lossy(raw).into_owned())
                .filter(|value| !value.is_empty())
        } else {
            None
        };
        entries.push(PorcelainEntry {
            xy: format!("{x}{y}"),
            path,
            old_path,
        });
    }
    entries
}

fn read_porcelain(repo_root: &Path) -> Result<Vec<PorcelainEntry>, String> {
    let output = run_git(repo_root, &["status", "--porcelain=v1", "-z", "-uall"])?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(parse_porcelain_z(&output.stdout))
}

fn read_index_oids(repo_root: &Path, paths: &[String]) -> HashMap<String, String> {
    if paths.is_empty() {
        return HashMap::new();
    }
    let mut command = Command::new("git");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command
        .arg("-C")
        .arg(repo_root)
        .args(["-c", "core.quotepath=false", "ls-files", "-s", "-z", "--"])
        .args(paths)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    let Ok(output) = command.output() else {
        return HashMap::new();
    };
    if !output.status.success() {
        return HashMap::new();
    }
    let mut map = HashMap::new();
    for record in output.stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&record[..tab]);
        let path = String::from_utf8_lossy(&record[tab + 1..]).into_owned();
        if let Some(oid) = meta.split_whitespace().nth(1) {
            map.insert(path, oid.to_owned());
        }
    }
    map
}

fn hash_worktree_file(path: &Path) -> ([u8; 32], u64) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return ([0u8; 32], 0);
    };
    if meta.file_type().is_symlink() {
        let mut hasher = Sha256::new();
        if let Ok(target) = fs::read_link(path) {
            hasher.update(target.to_string_lossy().as_bytes());
        }
        return (hasher.finalize().into(), meta.len());
    }
    if !meta.file_type().is_file() {
        return ([0u8; 32], 0);
    }
    let len = meta.len();
    let Ok(mut file) = fs::File::open(path) else {
        return ([0u8; 32], len);
    };
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut remaining = MAX_FINGERPRINT_BYTES;
    while remaining > 0 {
        let to_read = remaining.min(buf.len());
        match file.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                remaining -= n;
            }
            Err(_) => break,
        }
    }
    if len as usize > MAX_FINGERPRINT_BYTES {
        hasher.update(len.to_le_bytes());
    }
    (hasher.finalize().into(), len)
}

fn capture_fingerprints(repo_root: &Path) -> HashMap<String, FileFingerprint> {
    let Ok(entries) = read_porcelain(repo_root) else {
        return HashMap::new();
    };
    let paths: Vec<String> = entries.iter().map(|entry| entry.path.clone()).collect();
    let index_oids = read_index_oids(repo_root, &paths);
    let mut map = HashMap::with_capacity(entries.len());
    for entry in entries {
        let (worktree_hash, worktree_len) = hash_worktree_file(&repo_root.join(&entry.path));
        let index_oid = index_oids.get(&entry.path).cloned().unwrap_or_default();
        map.insert(
            entry.path,
            FileFingerprint {
                xy: entry.xy,
                worktree_hash,
                worktree_len,
                index_oid,
            },
        );
    }
    map
}

fn committed_paths_since(
    repo_root: &Path,
    baseline_head: Option<&str>,
    current_head: Option<&str>,
) -> Vec<String> {
    let Some(current) = current_head else {
        return Vec::new();
    };
    if baseline_head == Some(current) {
        return Vec::new();
    }
    let output = if let Some(base) = baseline_head {
        run_git(repo_root, &["diff", "--name-only", "-z", base, current])
    } else {
        run_git(
            repo_root,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", "--root", "-z", current],
        )
    };
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    output
        .stdout
        .split(|&b| b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

fn compute_touched_since_baseline(
    repo_root: &Path,
    baseline: &GroupRoundTracker,
) -> BTreeSet<String> {
    let mut touched = baseline.touched_paths.clone();
    let current_fingerprints = capture_fingerprints(repo_root);
    for (path, fp) in &current_fingerprints {
        if baseline.baseline_fingerprints.get(path) != Some(fp) {
            touched.insert(path.clone());
        }
    }
    for path in baseline.baseline_fingerprints.keys() {
        if !current_fingerprints.contains_key(path) {
            touched.insert(path.clone());
        }
    }
    let current_head = read_head_oid(repo_root);
    for path in committed_paths_since(
        repo_root,
        baseline.baseline_head.as_deref(),
        current_head.as_deref(),
    ) {
        touched.insert(path);
    }
    touched
}

#[derive(Debug, Default, Clone, Copy)]
struct Numstat {
    additions: u32,
    deletions: u32,
    binary: bool,
}

fn parse_numstat_z(bytes: &[u8]) -> HashMap<String, Numstat> {
    let mut map = HashMap::new();
    let mut parts = bytes.split(|&b| b == 0);
    while let Some(part) = parts.next() {
        if part.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(part);
        let mut fields = text.splitn(3, '\t');
        let Some(add_raw) = fields.next() else {
            continue;
        };
        let Some(del_raw) = fields.next() else {
            continue;
        };
        let Some(path_part) = fields.next() else {
            continue;
        };
        let binary = add_raw == "-" || del_raw == "-";
        let additions = add_raw.parse::<u32>().unwrap_or(0);
        let deletions = del_raw.parse::<u32>().unwrap_or(0);
        let path = if path_part.is_empty() {
            // Rename format in -z: "<add>\t<del>\t\0<old>\0<new>\0"
            let _old = parts.next();
            let Some(new_raw) = parts.next() else {
                continue;
            };
            String::from_utf8_lossy(new_raw).into_owned()
        } else {
            path_part.to_owned()
        };
        if !path.is_empty() {
            map.insert(
                path,
                Numstat {
                    additions,
                    deletions,
                    binary,
                },
            );
        }
    }
    map
}

fn read_numstat(repo_root: &Path, args: &[&str]) -> HashMap<String, Numstat> {
    let Ok(output) = run_git(repo_root, args) else {
        return HashMap::new();
    };
    if !output.status.success() {
        return HashMap::new();
    }
    parse_numstat_z(&output.stdout)
}

fn parse_name_status_z(bytes: &[u8]) -> HashMap<String, (String, Option<String>)> {
    let mut map = HashMap::new();
    let mut parts = bytes.split(|&b| b == 0).filter(|p| !p.is_empty());
    while let Some(status_raw) = parts.next() {
        let status_text = String::from_utf8_lossy(status_raw);
        let code = status_text.chars().next().unwrap_or('M');
        if matches!(code, 'R' | 'C') {
            let Some(old_raw) = parts.next() else {
                break;
            };
            let Some(new_raw) = parts.next() else {
                break;
            };
            map.insert(
                String::from_utf8_lossy(new_raw).into_owned(),
                ("R".to_owned(), Some(String::from_utf8_lossy(old_raw).into_owned())),
            );
        } else {
            let Some(path_raw) = parts.next() else {
                break;
            };
            let normalized = match code {
                'A' => "A",
                'D' => "D",
                _ => "M",
            };
            map.insert(
                String::from_utf8_lossy(path_raw).into_owned(),
                (normalized.to_owned(), None),
            );
        }
    }
    map
}

fn inspect_untracked_file(path: &Path) -> Numstat {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Numstat::default();
    };
    if !meta.file_type().is_file() {
        return Numstat::default();
    }
    let Ok(mut file) = fs::File::open(path) else {
        return Numstat::default();
    };
    let mut sample = Vec::new();
    let _ = file
        .by_ref()
        .take(MAX_UNTRACKED_DIFF_BYTES as u64)
        .read_to_end(&mut sample);
    let check_len = sample.len().min(8192);
    if sample[..check_len].contains(&0) {
        return Numstat {
            additions: 0,
            deletions: 0,
            binary: true,
        };
    }
    let lines = if sample.is_empty() {
        0
    } else {
        let count = sample.iter().filter(|&&b| b == b'\n').count();
        let extra = usize::from(!sample.ends_with(b"\n"));
        (count + extra) as u32
    };
    Numstat {
        additions: lines,
        deletions: 0,
        binary: false,
    }
}

fn classify_porcelain_status(xy: &str) -> (&'static str, bool, bool) {
    let mut chars = xy.chars();
    let x = chars.next().unwrap_or(' ');
    let y = chars.next().unwrap_or(' ');
    if x == '?' && y == '?' {
        return ("U", false, true);
    }
    let staged = x != ' ' && x != '?';
    let unstaged = y != ' ';
    let status = if x == 'R' || y == 'R' {
        "R"
    } else if x == 'D' || y == 'D' {
        "D"
    } else if x == 'A' {
        "A"
    } else {
        "M"
    };
    (status, staged, unstaged)
}

fn to_display_path(repo_root: &Path, project_root: &Path, repo_rel: &str) -> String {
    let full = repo_root.join(repo_rel);
    if let Ok(rel) = full.strip_prefix(project_root) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    repo_rel.to_owned()
}

pub(crate) fn is_safe_relative_path(path: &str) -> bool {
    if path.is_empty() || path.contains('\0') {
        return false;
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return false;
    }
    candidate
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
}

fn build_git_overview(
    project_path: &Path,
    round: Option<&GroupRoundTracker>,
) -> ProjectGitOverview {
    let Some(repo_root) = detect_repo_root(project_path) else {
        return ProjectGitOverview {
            is_repo: false,
            branch: None,
            detached: false,
            head_short: None,
            ahead: 0,
            behind: 0,
            has_round_tracking: false,
            round_file_count: 0,
            total_file_count: 0,
            files: Vec::new(),
            error: None,
        };
    };
    let canonical_project = project_path
        .canonicalize()
        .unwrap_or_else(|_| project_path.to_path_buf());
    let head_oid = read_head_oid(&repo_root);
    let head_short = head_oid.as_deref().map(|oid| oid.chars().take(7).collect());
    let (branch, detached) = read_branch_info(&repo_root, head_oid.as_deref());
    let (ahead, behind) = read_ahead_behind(&repo_root);

    let porcelain = match read_porcelain(&repo_root) {
        Ok(entries) => entries,
        Err(error) => {
            return ProjectGitOverview {
                is_repo: true,
                branch,
                detached,
                head_short,
                ahead,
                behind,
                has_round_tracking: false,
                round_file_count: 0,
                total_file_count: 0,
                files: Vec::new(),
                error: Some(if error.is_empty() {
                    "读取 Git 状态失败".to_owned()
                } else {
                    error
                }),
            };
        }
    };

    let numstats = if head_oid.is_some() {
        read_numstat(&repo_root, &["diff", "--numstat", "-z", "HEAD"])
    } else {
        read_numstat(&repo_root, &["diff", "--cached", "--numstat", "-z"])
    };

    let round_touched = round
        .filter(|entry| entry.repo_root == repo_root)
        .map(|entry| compute_touched_since_baseline(&repo_root, entry))
        .unwrap_or_default();
    let has_round_tracking = round.is_some_and(|entry| entry.repo_root == repo_root);

    let mut by_path: BTreeMap<String, GitChangedFile> = BTreeMap::new();
    for entry in porcelain {
        let (status, staged, unstaged) = classify_porcelain_status(&entry.xy);
        let full = repo_root.join(&entry.path);
        let stats = if status == "U" {
            inspect_untracked_file(&full)
        } else if let Some(stat) = numstats.get(&entry.path) {
            *stat
        } else if status == "A" {
            inspect_untracked_file(&full)
        } else {
            Numstat::default()
        };
        let in_round = round_touched.contains(&entry.path);
        let display_path = to_display_path(&repo_root, &canonical_project, &entry.path);
        by_path.insert(
            entry.path.clone(),
            GitChangedFile {
                path: entry.path,
                display_path,
                absolute_path: full.to_string_lossy().into_owned(),
                status: status.to_owned(),
                additions: stats.additions,
                deletions: stats.deletions,
                binary: stats.binary,
                staged,
                unstaged,
                in_round,
                committed_in_round: false,
                old_path: entry.old_path,
            },
        );
    }

    // Include files committed during the current round even when working tree is clean.
    if let Some(round_entry) = round.filter(|entry| entry.repo_root == repo_root)
        && let Some(current) = head_oid.as_deref()
        && round_entry.baseline_head.as_deref() != Some(current)
    {
        let (committed_numstats, committed_statuses) = if let Some(base) =
            round_entry.baseline_head.as_deref()
        {
            let ns = read_numstat(&repo_root, &["diff", "--numstat", "-z", base, current]);
            let st = run_git(&repo_root, &["diff", "--name-status", "-z", base, current])
                .ok()
                .filter(|out| out.status.success())
                .map(|out| parse_name_status_z(&out.stdout))
                .unwrap_or_default();
            (ns, st)
        } else {
            let ns = read_numstat(
                &repo_root,
                &["diff-tree", "--no-commit-id", "--numstat", "-r", "--root", "-z", current],
            );
            let st = run_git(
                &repo_root,
                &["diff-tree", "--no-commit-id", "--name-status", "-r", "--root", "-z", current],
            )
            .ok()
            .filter(|out| out.status.success())
            .map(|out| parse_name_status_z(&out.stdout))
            .unwrap_or_default();
            (ns, st)
        };
        for (path, (status, old_path)) in committed_statuses {
            if by_path.contains_key(&path) {
                continue;
            }
            let stats = committed_numstats.get(&path).copied().unwrap_or_default();
            let full = repo_root.join(&path);
            let display_path = to_display_path(&repo_root, &canonical_project, &path);
            by_path.insert(
                path.clone(),
                GitChangedFile {
                    path,
                    display_path,
                    absolute_path: full.to_string_lossy().into_owned(),
                    status,
                    additions: stats.additions,
                    deletions: stats.deletions,
                    binary: stats.binary,
                    staged: false,
                    unstaged: false,
                    in_round: true,
                    committed_in_round: true,
                    old_path,
                },
            );
        }
    }

    let mut files: Vec<GitChangedFile> = by_path.into_values().collect();
    files.sort_by(|left, right| {
        right
            .in_round
            .cmp(&left.in_round)
            .then_with(|| left.display_path.cmp(&right.display_path))
    });

    let round_file_count = files.iter().filter(|file| file.in_round).count();
    let total_file_count = files.len();

    ProjectGitOverview {
        is_repo: true,
        branch,
        detached,
        head_short,
        ahead,
        behind,
        has_round_tracking,
        round_file_count,
        total_file_count,
        files,
        error: None,
    }
}

fn cap_diff_text(raw: &str) -> (String, bool, u32, u32) {
    let mut out = String::new();
    let mut additions = 0u32;
    let mut deletions = 0u32;
    let mut truncated = false;
    let mut count = 0usize;

    for line in raw.lines() {
        if count >= MAX_DIFF_LINES || out.len() + line.len() + 1 > MAX_DIFF_BYTES {
            truncated = true;
            break;
        }
        if line.starts_with('+') && !line.starts_with("+++") {
            additions = additions.saturating_add(1);
        } else if line.starts_with('-') && !line.starts_with("---") {
            deletions = deletions.saturating_add(1);
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
        count += 1;
    }

    (out, truncated, additions, deletions)
}

fn build_untracked_diff(repo_root: &Path, rel_path: &str) -> Result<GitFileDiff, String> {
    let full = repo_root.join(rel_path);
    let meta = fs::symlink_metadata(&full).map_err(|_| "文件不存在".to_owned())?;
    if !meta.file_type().is_file() {
        return Ok(GitFileDiff {
            path: rel_path.to_owned(),
            diff: String::new(),
            binary: false,
            truncated: false,
            additions: 0,
            deletions: 0,
        });
    }
    let mut file = fs::File::open(&full).map_err(|error| format!("读取文件失败：{error}"))?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take((MAX_UNTRACKED_DIFF_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("读取文件失败：{error}"))?;
    let size_truncated = bytes.len() > MAX_UNTRACKED_DIFF_BYTES;
    if size_truncated {
        bytes.truncate(MAX_UNTRACKED_DIFF_BYTES);
    }
    let check_len = bytes.len().min(8192);
    if bytes[..check_len].contains(&0) {
        return Ok(GitFileDiff {
            path: rel_path.to_owned(),
            diff: String::new(),
            binary: true,
            truncated: false,
            additions: 0,
            deletions: 0,
        });
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let visible = lines.len().min(MAX_DIFF_LINES);
    let truncated = size_truncated || lines.len() > MAX_DIFF_LINES;
    let mut diff = format!("--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{visible} @@");
    for line in lines.iter().take(visible) {
        diff.push('\n');
        diff.push('+');
        diff.push_str(line);
    }
    Ok(GitFileDiff {
        path: rel_path.to_owned(),
        diff,
        binary: false,
        truncated,
        additions: visible as u32,
        deletions: 0,
    })
}

fn build_file_diff(
    project_path: &Path,
    rel_path: &str,
    round: Option<&GroupRoundTracker>,
    scope: &str,
) -> Result<GitFileDiff, String> {
    if !is_safe_relative_path(rel_path) {
        return Err("文件路径无效".into());
    }
    let Some(repo_root) = detect_repo_root(project_path) else {
        return Err("当前目录未初始化 Git".into());
    };
    let head_oid = read_head_oid(&repo_root);
    let porcelain = read_porcelain(&repo_root).unwrap_or_default();
    let porcelain_entry = porcelain.iter().find(|entry| entry.path == rel_path);

    if porcelain_entry.is_some_and(|entry| entry.xy == "??") {
        return build_untracked_diff(&repo_root, rel_path);
    }

    let round_base = round
        .filter(|entry| entry.repo_root == repo_root)
        .and_then(|entry| entry.baseline_head.as_deref());
    let use_round_base = scope == "round" && round_base.is_some() && round_base != head_oid.as_deref();

    let output = if let Some(base) = round_base.filter(|_| use_round_base) {
        run_git(&repo_root, &["diff", "--no-color", "--unified=3", base, "--", rel_path])?
    } else if head_oid.is_some() {
        let working = run_git(&repo_root, &["diff", "--no-color", "--unified=3", "HEAD", "--", rel_path])?;
        if working.status.success() && working.stdout.is_empty() && round_base.is_some() {
            // File was committed during this round and is now clean in working tree.
            run_git(
                &repo_root,
                &["diff", "--no-color", "--unified=3", round_base.unwrap(), "HEAD", "--", rel_path],
            )?
        } else {
            working
        }
    } else {
        let staged = run_git(&repo_root, &["diff", "--cached", "--no-color", "--unified=3", "--", rel_path])?;
        if staged.status.success() && !staged.stdout.is_empty() {
            staged
        } else {
            return build_untracked_diff(&repo_root, rel_path);
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "读取文件 Diff 失败".to_owned()
        } else {
            stderr
        });
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    let binary = raw
        .lines()
        .any(|line| line.starts_with("Binary files ") || line == "GIT binary patch");
    if binary {
        return Ok(GitFileDiff {
            path: rel_path.to_owned(),
            diff: String::new(),
            binary: true,
            truncated: false,
            additions: 0,
            deletions: 0,
        });
    }
    let (diff, truncated, additions, deletions) = cap_diff_text(&raw);
    Ok(GitFileDiff {
        path: rel_path.to_owned(),
        diff,
        binary: false,
        truncated,
        additions,
        deletions,
    })
}

fn lookup_execution_path(
    db: &Database,
    project_id: &str,
    group_id: Option<&str>,
) -> Result<PathBuf, String> {
    db.transaction(|tx| {
        worktrees::resolve_project_or_group_dir(tx, project_id, group_id).map_err(Into::into)
    })
}

#[tauri::command]
pub(crate) async fn get_project_git_changes(
    db: State<'_, Database>,
    tracker: State<'_, GitChangeTracker>,
    project_id: String,
    group_id: Option<String>,
) -> Result<ProjectGitOverview, String> {
    let project_path = lookup_execution_path(&db, &project_id, group_id.as_deref())?;
    let round = group_id
        .as_deref()
        .and_then(|gid| detect_repo_root(&project_path).and_then(|root| tracker.snapshot_for(gid, &root)));
    tokio::task::spawn_blocking(move || build_git_overview(&project_path, round.as_ref()))
        .await
        .map_err(|error| format!("读取 Git 变更失败：{error}"))
}

#[tauri::command]
pub(crate) async fn get_project_git_diff(
    db: State<'_, Database>,
    tracker: State<'_, GitChangeTracker>,
    project_id: String,
    path: String,
    group_id: Option<String>,
    scope: Option<String>,
) -> Result<GitFileDiff, String> {
    let project_path = lookup_execution_path(&db, &project_id, group_id.as_deref())?;
    let round = group_id
        .as_deref()
        .and_then(|gid| detect_repo_root(&project_path).and_then(|root| tracker.snapshot_for(gid, &root)));
    let scope = scope.unwrap_or_else(|| "all".to_owned());
    tokio::task::spawn_blocking(move || build_file_diff(&project_path, &path, round.as_ref(), &scope))
        .await
        .map_err(|error| format!("读取 Git Diff 失败：{error}"))?
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, process::Command};

    use super::{GitChangeTracker, build_file_diff, build_git_overview, is_safe_relative_path};

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn non_git_directory_returns_clean_not_repo_overview() {
        let dir = tempfile::tempdir().unwrap();
        let overview = build_git_overview(dir.path(), None);
        assert!(!overview.is_repo);
        assert!(overview.files.is_empty());
        assert!(overview.error.is_none());
    }

    #[test]
    fn tracks_round_bot_edits_separately_from_preexisting_dirty_files_and_supports_diff() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("README.md"), "hello\n").unwrap();
        fs::write(dir.path().join("src/app.ts"), "const x = 1;\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-m", "init"]);

        // Pre-existing user edit before Bot round starts.
        fs::write(dir.path().join("README.md"), "hello\nuser note\n").unwrap();

        let tracker = GitChangeTracker::default();
        tracker.begin_round("g1", "req-1", dir.path());

        // Bot modifies src/app.ts and creates a new file src/新组件.ts.
        fs::write(dir.path().join("src/app.ts"), "const x = 2;\nconst y = 3;\n").unwrap();
        fs::write(dir.path().join("src/新组件.ts"), "export const ok = true;\n").unwrap();
        tracker.record_round_progress("g1", "req-1", dir.path());

        let root = dir.path().canonicalize().unwrap();
        let round = tracker.snapshot_for("g1", &root).unwrap();
        let overview = build_git_overview(dir.path(), Some(&round));

        assert!(overview.is_repo);
        assert_eq!(overview.branch.as_deref(), Some("main"));
        assert!(!overview.detached);
        assert_eq!(overview.total_file_count, 3);
        assert_eq!(overview.round_file_count, 2);

        let readme = overview.files.iter().find(|f| f.path == "README.md").unwrap();
        assert!(!readme.in_round);
        assert_eq!(readme.status, "M");

        let app = overview.files.iter().find(|f| f.path == "src/app.ts").unwrap();
        assert!(app.in_round);
        assert_eq!(app.status, "M");
        assert_eq!(app.additions, 2);
        assert_eq!(app.deletions, 1);

        let added = overview.files.iter().find(|f| f.path == "src/新组件.ts").unwrap();
        assert!(added.in_round);
        assert_eq!(added.status, "U");
        assert_eq!(added.additions, 1);

        let app_diff = build_file_diff(dir.path(), "src/app.ts", Some(&round), "round").unwrap();
        assert!(app_diff.diff.contains("-const x = 1;"));
        assert!(app_diff.diff.contains("+const x = 2;"));
        assert!(!app_diff.binary);

        let new_diff = build_file_diff(dir.path(), "src/新组件.ts", Some(&round), "round").unwrap();
        assert!(new_diff.diff.contains("+export const ok = true;"));

        // If Bot commits its changes, committed round files remain reviewable.
        git(dir.path(), &["add", "src/app.ts", "src/新组件.ts"]);
        git(dir.path(), &["commit", "-m", "bot update"]);
        tracker.record_round_progress("g1", "req-1", dir.path());
        let round_after_commit = tracker.snapshot_for("g1", &root).unwrap();
        let overview_after = build_git_overview(dir.path(), Some(&round_after_commit));
        let committed_app = overview_after.files.iter().find(|f| f.path == "src/app.ts").unwrap();
        assert!(committed_app.in_round);
        assert!(committed_app.committed_in_round);
        let committed_diff =
            build_file_diff(dir.path(), "src/app.ts", Some(&round_after_commit), "round").unwrap();
        assert!(committed_diff.diff.contains("+const y = 3;"));
    }

    #[test]
    fn rejects_unsafe_relative_paths() {
        assert!(is_safe_relative_path("src/components/chat/sidebar.tsx"));
        assert!(!is_safe_relative_path("../secret.txt"));
        assert!(!is_safe_relative_path("/etc/passwd"));
        assert!(!is_safe_relative_path(""));
    }
}
