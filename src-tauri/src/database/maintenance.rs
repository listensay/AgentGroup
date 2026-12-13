use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rusqlite::Connection;

const IGNORED_WORKBENCH_METADATA_FILES: &[&str] = &[".DS_Store", "Thumbs.db"];

pub(crate) fn is_valid_member_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn is_managed_agent_id(id: &str) -> bool {
    crate::roles::role(id).is_some()
        || (id.len() == 32
            && id
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
}

#[derive(Default)]
struct WorkbenchTrackerState {
    active_uses: HashMap<String, usize>,
    pending_removals: HashSet<String>,
    deferred_until_restart: HashSet<String>,
}

#[derive(Clone, Default)]
pub(super) struct WorkbenchTracker {
    state: Arc<Mutex<WorkbenchTrackerState>>,
}

pub(crate) struct WorkbenchLease {
    tracker: Arc<Mutex<WorkbenchTrackerState>>,
    data_dir: PathBuf,
    member_id: String,
}

impl WorkbenchLease {
    pub(crate) fn defer_until_restart(&self) {
        let mut state = self
            .tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.deferred_until_restart.insert(self.member_id.clone());
        state.pending_removals.remove(&self.member_id);
    }
}

impl WorkbenchTracker {
    pub(super) fn acquire(&self, data_dir: &Path, member_id: &str) -> WorkbenchLease {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state.active_uses.entry(member_id.to_owned()).or_insert(0) += 1;
        WorkbenchLease {
            tracker: Arc::clone(&self.state),
            data_dir: data_dir.to_path_buf(),
            member_id: member_id.to_owned(),
        }
    }

    pub(super) fn schedule_removal(&self, data_dir: &Path, member_id: &str) {
        let remove_now = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.deferred_until_restart.contains(member_id) {
                state.pending_removals.remove(member_id);
                false
            } else if state.active_uses.get(member_id).copied().unwrap_or(0) > 0 {
                state.pending_removals.insert(member_id.to_owned());
                false
            } else {
                state.pending_removals.remove(member_id);
                true
            }
        };
        if remove_now {
            remove_agent_workbench(data_dir, member_id);
        }
    }
}

impl Drop for WorkbenchLease {
    fn drop(&mut self) {
        let remove_now = {
            let mut state = self
                .tracker
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let remaining = match state.active_uses.get_mut(&self.member_id) {
                Some(count) if *count > 1 => {
                    *count -= 1;
                    *count
                }
                Some(_) => {
                    state.active_uses.remove(&self.member_id);
                    0
                }
                None => 0,
            };
            if state.deferred_until_restart.contains(&self.member_id) {
                state.pending_removals.remove(&self.member_id);
                false
            } else {
                remaining == 0 && state.pending_removals.remove(&self.member_id)
            }
        };
        if remove_now {
            remove_agent_workbench(&self.data_dir, &self.member_id);
        }
    }
}

pub(super) fn ensure_incremental_auto_vacuum(conn: &Connection) -> bool {
    let mode: i64 = match conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0)) {
        Ok(mode) => mode,
        Err(error) => {
            eprintln!("读取 SQLite auto_vacuum 模式失败：{error}");
            return false;
        }
    };
    if mode == 2 {
        return true;
    }
    if let Err(error) = conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;") {
        eprintln!("设置 SQLite 增量空间回收模式失败，将在下次启动重试：{error}");
        return false;
    }
    if let Err(error) = conn.execute_batch("VACUUM;") {
        eprintln!("执行 SQLite VACUUM 切换增量空间回收失败，将在下次启动重试：{error}");
        return false;
    }
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    match conn.query_row("PRAGMA auto_vacuum", [], |row| row.get::<_, i64>(0)) {
        Ok(2) => true,
        Ok(actual) => {
            eprintln!("SQLite 增量空间回收未生效（当前模式 {actual}），将在下次启动重试");
            false
        }
        Err(error) => {
            eprintln!("校验 SQLite auto_vacuum 模式失败：{error}");
            false
        }
    }
}

pub(super) fn reclaim_space(conn: &Connection, incremental_enabled: bool) {
    if incremental_enabled {
        let _ =
            conn.execute_batch("PRAGMA incremental_vacuum(256); PRAGMA wal_checkpoint(PASSIVE);");
    } else {
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
    }
}

pub(super) fn startup_maintenance(conn: &Connection, incremental_enabled: bool) {
    if incremental_enabled {
        let _ = conn.execute_batch(
            "PRAGMA incremental_vacuum(256); PRAGMA wal_checkpoint(PASSIVE); PRAGMA optimize;",
        );
    } else {
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE); PRAGMA optimize;");
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| !metadata.file_type().is_symlink() && metadata.file_type().is_dir())
        .unwrap_or(false)
}

fn is_real_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| !metadata.file_type().is_symlink() && metadata.file_type().is_file())
        .unwrap_or(false)
}

fn has_real_dir(base: &Path, segments: &[&str]) -> bool {
    let mut current = base.to_path_buf();
    for segment in segments {
        current.push(segment);
        if !is_real_dir(&current) {
            return false;
        }
    }
    true
}

fn has_real_file(base: &Path, dir_segments: &[&str], file_name: &str) -> bool {
    let mut current = base.to_path_buf();
    for segment in dir_segments {
        current.push(segment);
        if !is_real_dir(&current) {
            return false;
        }
    }
    current.push(file_name);
    is_real_file(&current)
}

fn is_confirmed_cli_workbench(cli_dir: &Path, cli: &str) -> bool {
    match cli {
        "codex" => {
            has_real_file(cli_dir, &[".codex"], "config.toml")
                && has_real_dir(cli_dir, &[".agents", "skills"])
        }
        "claude" => {
            has_real_file(cli_dir, &[".claude"], "mcp.json")
                && has_real_dir(cli_dir, &[".claude", "skills"])
        }
        "agy" => {
            (has_real_file(cli_dir, &["workspace", ".agents"], "mcp_config.json")
                && has_real_dir(cli_dir, &["workspace", ".agents", "skills"]))
                || (has_real_file(cli_dir, &[".gemini", "config"], "mcp_config.json")
                    && has_real_dir(cli_dir, &[".gemini", "config", "skills"]))
        }
        _ => false,
    }
}

fn is_confirmed_workbench_dir(path: &Path) -> bool {
    if !is_real_dir(path) {
        return false;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return false;
    };
    let mut confirmed_cli_dirs = 0usize;
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let Ok(file_type) = entry.file_type() else {
            return false;
        };
        if file_type.is_symlink() {
            return false;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            return false;
        };
        if file_type.is_file() && IGNORED_WORKBENCH_METADATA_FILES.contains(&name) {
            continue;
        }
        if !file_type.is_dir() || !is_confirmed_cli_workbench(&entry.path(), name) {
            return false;
        }
        confirmed_cli_dirs += 1;
    }
    confirmed_cli_dirs > 0
}

pub(super) fn remove_agent_workbench(data_dir: &Path, member_id: &str) {
    if !is_valid_member_id(member_id) {
        return;
    }
    let root = data_dir.join("workbenches");
    if !is_real_dir(&root) {
        return;
    }
    let path = root.join(member_id);
    if !is_confirmed_workbench_dir(&path) {
        return;
    }
    let _ = fs::remove_dir_all(&path);
}

pub(super) fn cleanup_orphan_workbenches(data_dir: &Path, active_agent_ids: &HashSet<String>) {
    let root = data_dir.join("workbenches");
    if !is_real_dir(&root) {
        return;
    }
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_managed_agent_id(name) || active_agent_ids.contains(name) {
            continue;
        }
        let path = entry.path();
        if !is_confirmed_workbench_dir(&path) {
            continue;
        }
        let _ = fs::remove_dir_all(path);
    }
}
