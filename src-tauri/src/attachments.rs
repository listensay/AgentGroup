use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::State;

use crate::database::Database;

pub(crate) const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
pub(crate) const MAX_ATTACHMENTS_PER_MESSAGE: usize = 8;

static ATTACHMENT_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StagedAttachment {
    pub name: String,
    pub mime_type: String,
    pub storage_name: String,
    pub byte_size: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MessageAttachment {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub path: String,
    pub byte_size: i64,
}

pub(crate) fn attachments_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("attachments")
}

pub(crate) fn is_valid_storage_name(name: &str) -> bool {
    let Some((stem, ext)) = name.split_once('.') else {
        return false;
    };
    if ext.contains('.') {
        return false;
    }
    (16..=64).contains(&stem.len())
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && matches!(ext, "png" | "jpg" | "gif" | "webp" | "bmp" | "avif" | "svg")
}

pub(crate) fn resolve_path(data_dir: &Path, storage_name: &str) -> Option<PathBuf> {
    if !is_valid_storage_name(storage_name) {
        return None;
    }
    Some(attachments_dir(data_dir).join(storage_name))
}

pub(crate) fn is_codex_inline_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp")
    )
}

pub(crate) fn detect_image_format(
    bytes: &[u8],
    hinted_mime: Option<&str>,
) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(("png", "image/png"));
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some(("jpg", "image/jpeg"));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(("gif", "image/gif"));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("webp", "image/webp"));
    }
    if bytes.starts_with(b"BM") {
        return Some(("bmp", "image/bmp"));
    }
    if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && matches!(&bytes[8..12], b"avif" | b"avis" | b"mif1")
        && hinted_mime.is_none_or(|mime| mime.to_ascii_lowercase().contains("avif") || mime.is_empty())
    {
        return Some(("avif", "image/avif"));
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        let trimmed = text.trim_start_matches('\u{feff}').trim_start();
        let lower = trimmed.get(..trimmed.len().min(512)).unwrap_or(trimmed).to_ascii_lowercase();
        let looks_svg = lower.starts_with("<svg")
            || (lower.starts_with("<?xml") && text.to_ascii_lowercase().contains("<svg"));
        if looks_svg {
            return Some(("svg", "image/svg+xml"));
        }
    }
    None
}

fn sanitize_display_name(raw: &str, ext: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>();
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return format!("image.{ext}");
    }
    trimmed.chars().take(120).collect()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hi = (bytes[index + 1] as char).to_digit(16);
            let lo = (bytes[index + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push(((hi << 4) | lo) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unique_storage_name(bytes: &[u8], ext: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = ATTACHMENT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.update(nanos.to_le_bytes());
    hasher.update(seq.to_le_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    format!("{hex}.{ext}")
}

pub(crate) fn save_bytes(
    data_dir: &Path,
    raw_name: &str,
    hinted_mime: Option<&str>,
    bytes: &[u8],
) -> Result<StagedAttachment, String> {
    if bytes.is_empty() {
        return Err("图片内容为空".into());
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("图片大小不能超过 20 MB".into());
    }
    let Some((ext, mime_type)) = detect_image_format(bytes, hinted_mime) else {
        return Err("仅支持 PNG、JPG、GIF、WebP、BMP、AVIF 或 SVG 图片".into());
    };
    let dir = attachments_dir(data_dir);
    fs::create_dir_all(&dir).map_err(|error| format!("创建附件目录失败：{error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let storage_name = unique_storage_name(bytes, ext);
    let target = dir.join(&storage_name);
    let mut temp = tempfile::NamedTempFile::new_in(&dir)
        .map_err(|error| format!("保存图片失败：{error}"))?;
    temp.write_all(bytes)
        .map_err(|error| format!("写入图片失败：{error}"))?;
    temp.persist_noclobber(&target)
        .map_err(|error| format!("保存图片失败：{}", error.error))?;
    let name = sanitize_display_name(raw_name, ext);
    Ok(StagedAttachment {
        name,
        mime_type: mime_type.to_owned(),
        storage_name,
        byte_size: i64::try_from(bytes.len()).unwrap_or(i64::MAX),
    })
}

pub(crate) fn remove_files(data_dir: &Path, storage_names: &[String]) {
    let dir = attachments_dir(data_dir);
    let Ok(dir_meta) = fs::symlink_metadata(&dir) else {
        return;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return;
    }
    for storage_name in storage_names {
        if !is_valid_storage_name(storage_name) {
            continue;
        }
        let path = dir.join(storage_name);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_file() {
            let _ = fs::remove_file(&path);
        }
    }
}

pub(crate) fn cleanup_orphan_files(data_dir: &Path, active_storage_names: &HashSet<String>) {
    let dir = attachments_dir(data_dir);
    let Ok(dir_meta) = fs::symlink_metadata(&dir) else {
        return;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_valid_storage_name(name) || active_storage_names.contains(name) {
            continue;
        }
        let _ = fs::remove_file(entry.path());
    }
}

#[tauri::command]
pub(crate) async fn save_image_attachment(
    db: State<'_, Database>,
    request: tauri::ipc::Request<'_>,
) -> Result<StagedAttachment, String> {
    let bytes = match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) => bytes.clone(),
        tauri::ipc::InvokeBody::Json(_) => return Err("图片上传格式无效".into()),
    };
    let raw_name = request
        .headers()
        .get("x-file-name")
        .and_then(|value| value.to_str().ok())
        .map(percent_decode)
        .unwrap_or_default();
    let hinted_mime = request
        .headers()
        .get("x-mime-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let data_dir = db.data_dir().to_path_buf();
    tokio::task::spawn_blocking(move || {
        save_bytes(&data_dir, &raw_name, hinted_mime.as_deref(), &bytes)
    })
    .await
    .map_err(|error| format!("保存图片任务失败：{error}"))?
}

#[tauri::command]
pub(crate) async fn remove_staged_attachment(
    db: State<'_, Database>,
    storage_name: String,
) -> Result<(), String> {
    if !is_valid_storage_name(&storage_name) {
        return Ok(());
    }
    let referenced = db.transaction(|tx| {
        Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM message_attachments WHERE storage_name=?)",
            [&storage_name],
            |row| row.get::<_, bool>(0),
        )?)
    })?;
    if !referenced {
        remove_files(db.data_dir(), &[storage_name]);
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn read_message_attachment(
    db: State<'_, Database>,
    id: String,
) -> Result<tauri::ipc::Response, String> {
    let storage_name = db
        .transaction(|tx| {
            Ok(tx
                .query_row(
                    "SELECT storage_name FROM message_attachments WHERE id=?",
                    [&id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })?
        .ok_or_else(|| "图片附件不存在".to_owned())?;
    let Some(path) = resolve_path(db.data_dir(), &storage_name) else {
        return Err("图片附件路径无效".into());
    };
    let bytes = tokio::task::spawn_blocking(move || fs::read(&path))
        .await
        .map_err(|error| format!("读取图片任务失败：{error}"))?
        .map_err(|error| format!("读取图片失败：{error}"))?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{
        cleanup_orphan_files, detect_image_format, is_valid_storage_name, percent_decode,
        remove_files, resolve_path, save_bytes,
    };

    const TINY_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
    ];

    #[test]
    fn validates_magic_bytes_and_rejects_non_images() {
        assert_eq!(detect_image_format(TINY_PNG, None), Some(("png", "image/png")));
        assert_eq!(
            detect_image_format(&[0xFF, 0xD8, 0xFF, 0xE0], None),
            Some(("jpg", "image/jpeg"))
        );
        assert_eq!(
            detect_image_format(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>", None),
            Some(("svg", "image/svg+xml"))
        );
        assert_eq!(detect_image_format(b"plain text file", Some("image/png")), None);
    }

    #[test]
    fn saves_validates_and_cleans_orphan_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let saved = save_bytes(dir.path(), "../dir/报错截图.png", Some("image/png"), TINY_PNG).unwrap();
        assert_eq!(saved.name, "报错截图.png");
        assert_eq!(saved.mime_type, "image/png");
        assert!(is_valid_storage_name(&saved.storage_name));
        assert!(!is_valid_storage_name("../escape.png"));
        assert!(!is_valid_storage_name("short.png"));
        assert!(!is_valid_storage_name("0123456789abcdef.exe"));

        let saved2 = save_bytes(dir.path(), "second.png", None, TINY_PNG).unwrap();
        assert_ne!(saved.storage_name, saved2.storage_name);

        let path1 = resolve_path(dir.path(), &saved.storage_name).unwrap();
        let path2 = resolve_path(dir.path(), &saved2.storage_name).unwrap();
        assert!(path1.is_file());
        assert!(path2.is_file());

        let active = HashSet::from([saved.storage_name.clone()]);
        cleanup_orphan_files(dir.path(), &active);
        assert!(path1.is_file());
        assert!(!path2.exists());

        remove_files(dir.path(), &[saved.storage_name]);
        assert!(!path1.exists());
    }

    #[test]
    fn percent_decodes_utf8_filenames() {
        assert_eq!(
            percent_decode("%E6%8A%A5%E9%94%99%E5%9B%BE.png"),
            "报错图.png"
        );
    }
}
