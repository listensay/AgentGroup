use std::{path::PathBuf, sync::Mutex, time::Duration};

use reqwest::{Client, StatusCode};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, State, ipc::Channel};
use tauri_plugin_opener::OpenerExt;
use tokio::io::AsyncWriteExt;

const REPOSITORY: &str = "listensay/AgentGroup";
const PAGE_SIZE: usize = 20;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Asset {
    id: u64,
    name: String,
    size: u64,
    #[serde(rename(deserialize = "browser_download_url"))]
    url: String,
    digest: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    id: u64,
    #[serde(rename(deserialize = "tag_name"))]
    tag: String,
    name: Option<String>,
    body: Option<String>,
    #[serde(rename(deserialize = "published_at"))]
    published_at: Option<String>,
    #[serde(rename(deserialize = "html_url"))]
    url: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateReport {
    current_version: String,
    latest: Option<Release>,
    available: bool,
    asset: Option<Asset>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleasePage {
    releases: Vec<Release>,
    has_more: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    downloaded: u64,
    total: u64,
}

#[derive(Default)]
pub struct Updates {
    report: Mutex<Option<UpdateReport>>,
    downloaded: Mutex<Option<PathBuf>>,
    download_lock: tokio::sync::Mutex<()>,
}

fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent(concat!("AgentGroup/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| "无法连接更新服务".into())
}

async fn github(path: &str) -> Result<reqwest::Response, String> {
    let response = client()?.get(format!("https://api.github.com/repos/{REPOSITORY}/{path}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(Duration::from_secs(30))
        .send().await.map_err(|_| "检查更新失败，请重试".to_string())?;
    match response.status() {
        StatusCode::OK | StatusCode::NOT_FOUND => Ok(response),
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => Err("检查过于频繁，请稍后重试".into()),
        _ => Err("更新服务暂不可用，请稍后重试".into()),
    }
}

fn version(tag: &str) -> Option<Version> {
    Version::parse(tag.trim().trim_start_matches(['v', 'V'])).ok()
}

fn newer(tag: &str, current: &str) -> bool {
    match (version(tag), version(current)) {
        (Some(latest), Some(current)) => latest.cmp_precedence(&current).is_gt(),
        _ => false,
    }
}

fn asset_rank(name: &str, os: &str, arch: &str) -> Option<u8> {
    let name = name.to_ascii_lowercase();
    let arm = name.contains("aarch64") || name.contains("arm64");
    let x64 = name.contains("x86_64") || name.contains("x64") || name.contains("amd64");
    let universal = name.contains("universal");
    let matches_arch = match arch {
        "aarch64" => arm || (os == "macos" && universal),
        "x86_64" => x64 || (os == "macos" && universal),
        _ => false,
    };
    if !matches_arch || (arm && x64) { return None; }
    match os {
        "macos" if name.ends_with(".dmg") => Some(u8::from(universal)),
        "windows" if name.ends_with(".exe") => Some(0),
        "windows" if name.ends_with(".msi") => Some(1),
        "linux" if name.ends_with(".appimage") => Some(0),
        "linux" if name.ends_with(".deb") => Some(1),
        "linux" if name.ends_with(".rpm") => Some(2),
        _ => None,
    }
}

#[tauri::command]
pub async fn check_app_update(app: AppHandle, state: State<'_, Updates>) -> Result<UpdateReport, String> {
    let response = github("releases/latest").await?;
    let latest: Option<Release> = if response.status() == StatusCode::NOT_FOUND { None } else {
        Some(response.json().await.map_err(|_| "版本信息无效".to_string())?)
    };
    if latest.as_ref().is_some_and(|release| release.draft || release.prerelease || version(&release.tag).is_none()) {
        return Err("版本信息无效".into());
    }
    let current_version = app.package_info().version.to_string();
    let available = latest.as_ref().is_some_and(|release| newer(&release.tag, &current_version));
    let asset = latest.as_ref().and_then(|release| release.assets.iter()
        .filter_map(|asset| asset_rank(&asset.name, std::env::consts::OS, std::env::consts::ARCH).map(|rank| (rank, asset)))
        .min_by_key(|(rank, _)| *rank).map(|(_, asset)| asset.clone()));
    let report = UpdateReport { current_version, latest, available, asset };
    *state.report.lock().map_err(|_| "无法读取更新状态")? = Some(report.clone());
    Ok(report)
}

#[tauri::command]
pub async fn get_app_releases(page: u32) -> Result<ReleasePage, String> {
    if page == 0 || page > 1000 { return Err("页码无效".into()); }
    let releases = changelog_releases(include_str!("../../CHANGELOG.md"));
    let offset = (page as usize - 1) * PAGE_SIZE;
    let has_more = releases.len() > offset + PAGE_SIZE;
    Ok(ReleasePage { releases: releases.into_iter().skip(offset).take(PAGE_SIZE).collect(), has_more })
}

fn changelog_releases(source: &str) -> Vec<Release> {
    let mut releases: Vec<Release> = Vec::new();
    let mut active = false;
    let mut fence: Option<(char, usize)> = None;
    for line in source.lines() {
        let trimmed = line.trim_start();
        if let Some(marker @ ('`' | '~')) = trimmed.chars().next() {
            let count = trimmed.chars().take_while(|&c| c == marker).count();
            if count >= 3 {
                match fence {
                    None => fence = Some((marker, count)),
                    Some((open, length)) if marker == open && count >= length => fence = None,
                    _ => {},
                }
            }
        }
        if fence.is_none() && let Some(heading) = line.strip_prefix("## ") {
            active = false;
            if let Some((number, date)) = heading.strip_prefix('[').and_then(|h| h.split_once("] - "))
                && let Ok(parsed) = Version::parse(number)
                && parsed.pre.is_empty()
            {
                let tag = format!("v{number}");
                releases.push(Release {
                    id: releases.len() as u64 + 1,
                    name: Some(format!("AgentGroup {tag}")),
                    url: format!("https://github.com/{REPOSITORY}/releases/tag/{tag}"),
                    tag,
                    body: Some(String::new()),
                    published_at: Some(date.trim().to_string()),
                    draft: false,
                    prerelease: false,
                    assets: Vec::new(),
                });
                active = true;
            }
            continue;
        }
        if active && let Some(body) = releases.last_mut().and_then(|release| release.body.as_mut()) {
            body.push_str(line);
            body.push('\n');
        }
    }
    for release in &mut releases {
        release.body = release.body.take().map(|body| body.trim().to_string());
    }
    releases
}

fn valid_asset(asset: &Asset) -> bool {
    !asset.name.is_empty() && !asset.name.contains(['/', '\\', ':']) && !asset.name.starts_with('.')
        && asset.url.starts_with(&format!("https://github.com/{REPOSITORY}/releases/download/"))
}

#[tauri::command]
pub async fn download_app_update(app: AppHandle, state: State<'_, Updates>, asset_id: u64, on_progress: Channel<DownloadProgress>) -> Result<String, String> {
    let _guard = state.download_lock.try_lock().map_err(|_| "正在下载更新")?;
    // Only download an asset selected from a successful GitHub check, never a caller-supplied URL or path.
    let asset = state.report.lock().map_err(|_| "无法读取更新状态")?.as_ref()
        .filter(|report| report.available).and_then(|report| report.asset.as_ref())
        .filter(|asset| asset.id == asset_id && valid_asset(asset)).cloned().ok_or("请重新检查更新")?;
    let directory = app.path().app_cache_dir().map_err(|_| "无法读取下载目录")?.join("updates");
    let response = client()?.get(&asset.url).timeout(Duration::from_secs(3600)).send().await
        .map_err(|_| "下载失败，请重试")?.error_for_status().map_err(|_| "下载失败，请重试")?;
    let destination = save_download(response, &asset, &directory, &on_progress).await?;
    *state.downloaded.lock().map_err(|_| "无法读取下载状态")? = Some(destination);
    Ok(asset.name)
}

async fn save_download(mut response: reqwest::Response, asset: &Asset, directory: &std::path::Path, on_progress: &Channel<DownloadProgress>) -> Result<PathBuf, String> {
    tokio::fs::create_dir_all(&directory).await.map_err(|_| "无法创建下载目录")?;
    let temporary = tempfile::NamedTempFile::new_in(&directory).map_err(|_| "无法创建下载文件")?;
    let mut file = tokio::fs::File::from_std(temporary.reopen().map_err(|_| "无法写入下载文件")?);
    let mut downloaded = 0;
    let mut hasher = Sha256::new();
    let mut last_progress = std::time::Instant::now();
    let _ = on_progress.send(DownloadProgress { downloaded, total: asset.size });
    while let Some(chunk) = response.chunk().await.map_err(|_| "下载中断，请重试")? {
        downloaded += chunk.len() as u64;
        if downloaded > asset.size { return Err("安装包大小不符，请重试".into()); }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(|_| "无法写入下载文件")?;
        if last_progress.elapsed() >= Duration::from_millis(150) {
            let _ = on_progress.send(DownloadProgress { downloaded, total: asset.size });
            last_progress = std::time::Instant::now();
        }
    }
    if downloaded != asset.size || downloaded == 0 { return Err("下载不完整，请重试".into()); }
    if let Some(digest) = &asset.digest {
        let actual: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        if digest != &format!("sha256:{actual}") { return Err("安装包校验失败，请重试".into()); }
    }
    file.sync_all().await.map_err(|_| "无法保存安装包")?;
    drop(file);
    let destination = directory.join(format!("{}-{}", asset.id, asset.name));
    temporary.persist(&destination).map_err(|_| "无法保存安装包")?;
    let _ = on_progress.send(DownloadProgress { downloaded, total: asset.size });
    Ok(destination)
}

#[tauri::command]
pub fn reveal_app_update(app: AppHandle, state: State<'_, Updates>) -> Result<(), String> {
    let path = state.downloaded.lock().map_err(|_| "无法读取下载状态")?.clone().ok_or("请先下载更新")?;
    if !path.is_file() { return Err("安装包已移除，请重新下载".into()); }
    app.opener().reveal_item_in_dir(path).map_err(|_| "无法打开下载目录".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changelog_preserves_notes_and_ignores_unreleased_sections() {
        let releases = changelog_releases("# 更新记录\r\n\r\n## [Unreleased]\r\n不显示\r\n## [0.2.0] - 2026-12-12\r\n### 新增\r\n- 更新\r\n```md\r\n## [9.0.0] - 2026-12-12\r\n```\r\n## [0.2.0-rc.1] - 2026-12-11\r\n预发布\r\n## [0.1.0] - 2026-12-10\r\n首次发布\r\n");
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].tag, "v0.2.0");
        assert_eq!(releases[0].published_at.as_deref(), Some("2026-12-12"));
        assert_eq!(releases[0].body.as_deref(), Some("### 新增\n- 更新\n```md\n## [9.0.0] - 2026-12-12\n```"));
        assert_eq!(releases[1].body.as_deref(), Some("首次发布"));
        assert_ne!(releases[0].id, releases[1].id);
    }

    #[tokio::test]
    async fn bundled_history_includes_current_version_and_paginates() {
        let page = get_app_releases(1).await.unwrap();
        assert_eq!(page.releases[0].tag, format!("v{}", env!("CARGO_PKG_VERSION")));
        assert!(!page.releases[0].body.as_ref().unwrap().is_empty());
        assert!(!page.has_more);
        assert!(get_app_releases(2).await.unwrap().releases.is_empty());
        assert!(get_app_releases(0).await.is_err());
    }

    #[test]
    fn versions_follow_semver_precedence() {
        assert!(newer("v0.10.0", "0.9.0"));
        assert!(newer("1.0.0", "1.0.0-rc.1"));
        assert!(!newer("1.0.0+build.2", "1.0.0+build.1"));
        assert!(!newer("v0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("nightly", "0.1.0"));
    }

    #[test]
    fn selects_only_compatible_installers() {
        assert_eq!(asset_rank("AgentGroup_1.0.0_aarch64.dmg", "macos", "aarch64"), Some(0));
        assert_eq!(asset_rank("AgentGroup_1.0.0_x64.dmg", "macos", "aarch64"), None);
        assert_eq!(asset_rank("AgentGroup_universal.dmg", "macos", "x86_64"), Some(1));
        assert_eq!(asset_rank("AgentGroup_x64-setup.exe", "windows", "x86_64"), Some(0));
        assert_eq!(asset_rank("AgentGroup_arm64.msi", "windows", "x86_64"), None);
        assert_eq!(asset_rank("AgentGroup_amd64.deb", "linux", "x86_64"), Some(1));
        assert_eq!(asset_rank("AgentGroup_x86_64.AppImage", "linux", "x86_64"), Some(0));
        assert_eq!(asset_rank("AgentGroup_x86_64.AppImage.sig", "linux", "x86_64"), None);
        assert_eq!(asset_rank("AgentGroup.app.tar.gz", "macos", "aarch64"), None);
    }

    #[test]
    fn rejects_untrusted_downloads_and_paths() {
        let mut asset = Asset { id: 1, name: "AgentGroup_x64.dmg".into(), size: 12, digest: None,
            url: format!("https://github.com/{REPOSITORY}/releases/download/v1.0.0/AgentGroup_x64.dmg") };
        assert!(valid_asset(&asset));
        asset.name = "../escape.dmg".into();
        assert!(!valid_asset(&asset));
        asset.name = "AgentGroup_x64.dmg".into();
        asset.url = "https://example.com/file.dmg".into();
        assert!(!valid_asset(&asset));
    }

    #[test]
    fn github_fields_map_to_frontend_contract() {
        let release: Release = serde_json::from_value(serde_json::json!({
            "id": 1, "tag_name": "v0.2.0", "name": null, "body": null,
            "published_at": "2026-12-12T00:00:00Z", "html_url": "https://github.com/listensay/AgentGroup/releases/tag/v0.2.0",
            "draft": false, "prerelease": false,
            "assets": [{ "id": 2, "name": "AgentGroup_aarch64.dmg", "size": 3,
                "browser_download_url": "https://github.com/listensay/AgentGroup/releases/download/v0.2.0/AgentGroup_aarch64.dmg" }]
        })).unwrap();
        assert!(valid_asset(&release.assets[0]));
        let serialized = serde_json::to_value(&release).unwrap();
        assert_eq!(serialized["tag"], "v0.2.0");
        assert_eq!(serialized["publishedAt"], "2026-12-12T00:00:00Z");
        assert!(serialized["assets"][0]["url"].as_str().unwrap().starts_with("https://github.com/"));
    }

    async fn response() -> reqwest::Response {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            let _ = stream.read(&mut request);
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc").unwrap();
        });
        Client::builder().no_proxy().build().unwrap().get(format!("http://{address}"))
            .send().await.unwrap()
    }

    #[tokio::test]
    async fn downloads_validate_content_and_clean_up_failed_files() {
        let directory = tempfile::tempdir().unwrap();
        let asset = Asset { id: 1, name: "AgentGroup_aarch64.dmg".into(), size: 3, url: String::new(),
            digest: Some("sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into()) };
        let channel = Channel::new(|_| Ok(()));
        let path = save_download(response().await, &asset, directory.path(), &channel).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        // A retry can replace an earlier download only after validation succeeds.
        save_download(response().await, &asset, directory.path(), &channel).await.unwrap();
        let corrupt = Asset { digest: Some("sha256:invalid".into()), ..asset.clone() };
        assert!(save_download(response().await, &corrupt, directory.path(), &channel).await.unwrap_err().contains("校验失败"));
        for size in [2, 4] {
            let mismatch = Asset { size, ..asset.clone() };
            assert!(save_download(response().await, &mismatch, directory.path(), &channel).await.is_err());
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}
