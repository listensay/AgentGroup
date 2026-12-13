use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use rusqlite::{OptionalExtension, Transaction, params_from_iter};
use serde::Serialize;
use tauri::State;

use crate::database::Database;

const FILE_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_SCAN_ENTRIES: usize = 10_000;
const MAX_SCAN_DEPTH: usize = 12;
const DEFAULT_FILE_LIMIT: usize = 30;
const DEFAULT_MESSAGE_LIMIT: usize = 30;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProjectFileEntry {
    pub path: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MessageSearchHit {
    pub id: String,
    pub group_id: String,
    pub group_name: String,
    pub project_id: String,
    pub project_name: String,
    pub author_name: Option<String>,
    pub text: String,
    pub at: i64,
}

struct CachedProjectFiles {
    root: PathBuf,
    scanned_at: Instant,
    entries: Vec<ProjectFileEntry>,
}

static FILE_CACHE: OnceLock<Mutex<HashMap<String, CachedProjectFiles>>> = OnceLock::new();

fn should_skip_name(name: &str, is_dir: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), ".ds_store" | "thumbs.db") {
        return true;
    }
    if is_dir {
        return matches!(
            lower.as_str(),
            ".git"
                | ".svn"
                | ".hg"
                | "node_modules"
                | "target"
                | "dist"
                | "build"
                | ".next"
                | ".nuxt"
                | ".turbo"
                | ".cache"
                | ".venv"
                | "venv"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".idea"
                | ".vscode"
                | ".claude"
                | ".codex"
                | ".gemini"
                | ".agents"
                | "vendor"
                | "pods"
                | ".gradle"
                | "out"
                | "coverage"
        );
    }
    false
}

fn scan_directory(root: &Path) -> Vec<ProjectFileEntry> {
    let mut entries = Vec::new();
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.to_path_buf(), String::new(), 0)];
    while let Some((dir, prefix, depth)) = stack.pop() {
        if entries.len() >= MAX_SCAN_ENTRIES {
            break;
        }
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children = Vec::new();
        for item in read_dir.flatten() {
            let Ok(file_type) = item.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let file_name = item.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let is_dir = file_type.is_dir();
            if !is_dir && !file_type.is_file() {
                continue;
            }
            if should_skip_name(name, is_dir) {
                continue;
            }
            children.push((name.to_owned(), item.path(), is_dir));
        }
        children.sort_by(|left, right| left.0.cmp(&right.0));
        // Push subdirs in reverse onto stack so shallower/alphabetical dirs traverse cleanly.
        let mut subdirs = Vec::new();
        for (name, full_path, is_dir) in children {
            if entries.len() >= MAX_SCAN_ENTRIES {
                break;
            }
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            entries.push(ProjectFileEntry {
                path: rel.clone(),
                is_dir,
            });
            if is_dir && depth + 1 < MAX_SCAN_DEPTH {
                subdirs.push((full_path, rel, depth + 1));
            }
        }
        for subdir in subdirs.into_iter().rev() {
            stack.push(subdir);
        }
    }
    entries
}

fn fuzzy_subsequence_score(haystack: &str, needle: &str) -> Option<i32> {
    let h_chars: Vec<char> = haystack.chars().collect();
    let n_chars: Vec<char> = needle.chars().collect();
    if n_chars.is_empty() {
        return Some(0);
    }
    let mut hi = 0usize;
    let mut first = None;
    let mut last = 0usize;
    let mut bonus = 0i32;
    let mut prev_match = None;
    for &nc in &n_chars {
        let mut found = None;
        while hi < h_chars.len() {
            if h_chars[hi] == nc {
                found = Some(hi);
                hi += 1;
                break;
            }
            hi += 1;
        }
        let pos = found?;
        if first.is_none() {
            first = Some(pos);
        }
        last = pos;
        if pos == 0 || matches!(h_chars[pos - 1], '/' | '_' | '-' | '.') {
            bonus += 12;
        }
        if prev_match.is_some_and(|prev| prev + 1 == pos) {
            bonus += 8;
        }
        prev_match = Some(pos);
    }
    let span = (last - first.unwrap_or(0) + 1) as i32;
    Some(400 + bonus - span.min(200))
}

pub(crate) fn filter_project_files(
    entries: &[ProjectFileEntry],
    query: &str,
    limit: usize,
) -> Vec<ProjectFileEntry> {
    let cleaned = query
        .trim()
        .trim_start_matches("./")
        .trim_start_matches('/')
        .replace('\\', "/")
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        let mut ranked: Vec<&ProjectFileEntry> = entries.iter().collect();
        ranked.sort_by(|left, right| {
            let left_depth = left.path.bytes().filter(|&b| b == b'/').count();
            let right_depth = right.path.bytes().filter(|&b| b == b'/').count();
            left.is_dir
                .cmp(&right.is_dir)
                .then_with(|| left_depth.cmp(&right_depth))
                .then_with(|| left.path.cmp(&right.path))
        });
        return ranked.into_iter().take(limit).cloned().collect();
    }
    let mut scored: Vec<(i32, &ProjectFileEntry)> = entries
        .iter()
        .filter_map(|entry| {
            let lower_path = entry.path.to_ascii_lowercase();
            let file_name = lower_path.rsplit('/').next().unwrap_or(&lower_path);
            let mut score = if file_name == cleaned {
                1000
            } else if lower_path == cleaned {
                980
            } else if file_name.starts_with(&cleaned) {
                900
            } else if lower_path.contains(&format!("/{cleaned}")) || lower_path.starts_with(&cleaned) {
                820
            } else if file_name.contains(&cleaned) {
                750
            } else if lower_path.contains(&cleaned) {
                650
            } else {
                fuzzy_subsequence_score(&lower_path, &cleaned)?
            };
            if !entry.is_dir {
                score += 15;
            }
            let depth = entry.path.bytes().filter(|&b| b == b'/').count() as i32;
            score -= depth * 4;
            score -= (entry.path.len().min(200) as i32) / 10;
            Some((score, entry))
        })
        .collect();
    scored.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| left.path.len().cmp(&right.path.len()))
            .then_with(|| left.path.cmp(&right.path))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, entry)| entry.clone())
        .collect()
}

fn load_project_files(project_id: &str, root: PathBuf) -> Vec<ProjectFileEntry> {
    let cache = FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(cached) = guard.get(project_id)
        && cached.root == root
        && cached.scanned_at.elapsed() < FILE_CACHE_TTL
    {
        return cached.entries.clone();
    }
    let entries = scan_directory(&root);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(
            project_id.to_owned(),
            CachedProjectFiles {
                root,
                scanned_at: Instant::now(),
                entries: entries.clone(),
            },
        );
    }
    entries
}

#[tauri::command]
pub(crate) async fn search_project_files(
    db: State<'_, Database>,
    project_id: String,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<ProjectFileEntry>, String> {
    let project_path = db
        .transaction(|tx| {
            Ok(tx
                .query_row(
                    "SELECT path FROM projects WHERE id=?",
                    [&project_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })?
        .ok_or_else(|| "项目不存在".to_owned())?;
    let root = PathBuf::from(project_path);
    if !root.is_absolute() || !root.is_dir() {
        return Ok(Vec::new());
    }
    let limit = limit.unwrap_or(DEFAULT_FILE_LIMIT).clamp(1, 100);
    tokio::task::spawn_blocking(move || {
        let entries = load_project_files(&project_id, root);
        filter_project_files(&entries, &query, limit)
    })
    .await
    .map_err(|error| format!("搜索项目文件失败：{error}"))
}

fn escape_like(term: &str) -> String {
    let mut escaped = String::with_capacity(term.len() + 2);
    escaped.push('%');
    for ch in term.chars() {
        match ch {
            '%' | '_' | '\\' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped.push('%');
    escaped
}

pub(crate) fn query_messages(
    tx: &Transaction<'_>,
    query: &str,
    group_id: Option<&str>,
    only_group: bool,
    limit: usize,
) -> rusqlite::Result<Vec<MessageSearchHit>> {
    let terms: Vec<&str> = query.split_whitespace().take(6).collect();
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = String::from(
        "SELECT m.id, m.group_id, g.name, p.id, p.name, m.author_name, m.text, m.at
         FROM messages m
         JOIN chat_groups g ON g.id = m.group_id
         JOIN projects p ON p.id = g.project_id
         WHERE 1=1",
    );
    let mut params: Vec<rusqlite::types::Value> = Vec::new();
    if only_group
        && let Some(gid) = group_id
    {
        sql.push_str(" AND m.group_id = ?");
        params.push(rusqlite::types::Value::Text(gid.to_owned()));
    }
    for term in terms {
        sql.push_str(" AND m.text LIKE ? ESCAPE '\\'");
        params.push(rusqlite::types::Value::Text(escape_like(term)));
    }
    if let Some(gid) = group_id {
        sql.push_str(" ORDER BY CASE WHEN m.group_id = ? THEN 0 ELSE 1 END, m.rowid DESC LIMIT ?");
        params.push(rusqlite::types::Value::Text(gid.to_owned()));
    } else {
        sql.push_str(" ORDER BY m.rowid DESC LIMIT ?");
    }
    params.push(rusqlite::types::Value::Integer(limit as i64));

    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params), |row| {
        Ok(MessageSearchHit {
            id: row.get(0)?,
            group_id: row.get(1)?,
            group_name: row.get(2)?,
            project_id: row.get(3)?,
            project_name: row.get(4)?,
            author_name: row.get(5)?,
            text: row.get(6)?,
            at: row.get(7)?,
        })
    })?;
    rows.collect()
}

#[tauri::command]
pub(crate) async fn search_messages(
    db: State<'_, Database>,
    query: String,
    group_id: Option<String>,
    only_group: Option<bool>,
    limit: Option<usize>,
) -> Result<Vec<MessageSearchHit>, String> {
    let limit = limit.unwrap_or(DEFAULT_MESSAGE_LIMIT).clamp(1, 100);
    let only_group = only_group.unwrap_or(false);
    db.transaction(|tx| Ok(query_messages(tx, &query, group_id.as_deref(), only_group, limit)?))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::database::Database;

    use super::{filter_project_files, query_messages, scan_directory};

    #[test]
    fn scans_project_files_skipping_ignored_dirs_and_ranks_matches() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src/components/chat")).unwrap();
        fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        fs::create_dir_all(dir.path().join(".git/objects")).unwrap();
        fs::write(dir.path().join("README.md"), "# readme").unwrap();
        fs::write(dir.path().join("src/App.tsx"), "").unwrap();
        fs::write(dir.path().join("src/components/chat/composer.tsx"), "").unwrap();
        fs::write(dir.path().join("src/components/chat/sidebar.tsx"), "").unwrap();
        fs::write(dir.path().join("node_modules/pkg/composer.tsx"), "").unwrap();
        fs::write(dir.path().join(".git/objects/head"), "").unwrap();

        let entries = scan_directory(dir.path());
        assert!(entries.iter().any(|e| e.path == "src/components/chat/composer.tsx"));
        assert!(!entries.iter().any(|e| e.path.contains("node_modules")));
        assert!(!entries.iter().any(|e| e.path.contains(".git")));

        let matched = filter_project_files(&entries, "composer", 10);
        assert_eq!(matched[0].path, "src/components/chat/composer.tsx");

        let fuzzy = filter_project_files(&entries, "ccside", 10);
        assert_eq!(fuzzy[0].path, "src/components/chat/sidebar.tsx");

        let empty = filter_project_files(&entries, "", 10);
        assert_eq!(empty[0].path, "README.md");
    }

    #[test]
    fn searches_messages_with_like_escaping_and_group_priority() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO projects(id,name,path) VALUES ('p1','项目A','/tmp');
                 INSERT INTO chat_groups(id,project_id,name) VALUES
                   ('g1','p1','群一'),
                   ('g2','p1','群二');
                 INSERT INTO messages(id,group_id,author_name,text,at) VALUES
                   ('m1','g1',NULL,'排查 100% CPU 问题',100),
                   ('m2','g1','程序','已定位 sidebar 状态问题',200),
                   ('m3','g2','测试','复现 100% 崩溃和 sidebar 问题',300);",
            )?;
            let hits = query_messages(tx, "100%", Some("g1"), false, 20)?;
            assert_eq!(hits.len(), 2);
            assert_eq!(hits[0].id, "m1");
            assert_eq!(hits[1].id, "m3");

            let scoped = query_messages(tx, "sidebar 状态", Some("g1"), true, 20)?;
            assert_eq!(scoped.len(), 1);
            assert_eq!(scoped[0].id, "m2");
            Ok(())
        })
        .unwrap();
    }
}
