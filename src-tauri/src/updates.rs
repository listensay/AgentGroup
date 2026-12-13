use std::{sync::Mutex, time::Duration};

use reqwest::{Client, StatusCode};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, State, ipc::Channel};
use tauri::utils::{config::BundleType, platform::bundle_type};
use tauri_plugin_updater::UpdaterExt;

const REPOSITORY: &str = "listensay/AgentGroup";
const PAGE_SIZE: usize = 20;
const MAX_UPDATE_SIZE: u64 = 512 * 1024 * 1024;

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
#[serde(tag = "phase")]
pub enum UpdateProgress {
    Downloading { downloaded: u64, total: u64 },
    Installing,
}

#[derive(Default)]
pub struct Updates {
    report: Mutex<Option<UpdateReport>>,
    install_lock: tokio::sync::Mutex<()>,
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

fn signed_asset<'a>(release: &'a Release, bundle: BundleType, arch: &str) -> Option<(&'a Asset, &'a Asset)> {
    let extension = match bundle {
        BundleType::App => ".app.tar.gz",
        BundleType::Nsis => "-setup.exe",
        BundleType::Msi => ".msi",
        BundleType::AppImage => ".appimage",
        BundleType::Deb => ".deb",
        BundleType::Rpm => ".rpm",
        _ => return None,
    };
    let trusted = |asset: &Asset| valid_asset(asset, &release.tag);
    release.assets.iter().filter_map(|asset| {
        let name = asset.name.to_ascii_lowercase();
        if !name.ends_with(extension) || asset.size > MAX_UPDATE_SIZE || !trusted(asset) { return None; }
        let arm = name.contains("aarch64") || name.contains("arm64");
        let x64 = name.contains("x86_64") || name.contains("x64") || name.contains("amd64");
        let universal = bundle == BundleType::App && name.contains("universal") && !arm && !x64;
        if !universal && !matches!((arch, arm, x64), ("aarch64", true, false) | ("x86_64", false, true)) { return None; }
        let signature = format!("{}.sig", asset.name);
        release.assets.iter().find(|file| file.name == signature && file.size <= 4096 && trusted(file))
            .map(|file| (universal, asset, file))
    }).min_by_key(|entry| entry.0).map(|(_, asset, signature)| (asset, signature))
}

fn installed_bundle() -> Option<BundleType> {
    if cfg!(dev) { return None; }
    let bundle = bundle_type()?;
    #[cfg(target_os = "macos")]
    {
        let executable = std::env::current_exe().ok()?;
        let folder = executable.parent()?;
        if !folder.ends_with("Contents/MacOS") || folder.parent()?.parent()?.extension()? != "app" { return None; }
    }
    #[cfg(target_os = "linux")]
    if bundle == BundleType::AppImage && std::env::var_os("APPIMAGE").is_none() { return None; }
    Some(bundle)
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
    let asset = latest.as_ref().and_then(|release| {
        let (asset, _) = signed_asset(release, installed_bundle()?, std::env::consts::ARCH)?;
        Some(asset.clone())
    });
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

fn valid_asset(asset: &Asset, tag: &str) -> bool {
    asset.size > 0 && !asset.name.is_empty() && !asset.name.contains(['/', '\\', ':']) && !asset.name.starts_with('.')
        && asset.url == format!("https://github.com/{REPOSITORY}/releases/download/{tag}/{}", asset.name)
}

fn ensure_idle(app: &AppHandle) -> Result<(), String> {
    let busy: bool = app.state::<crate::database::Database>().transaction(|tx| {
        Ok(tx.query_row("SELECT EXISTS(SELECT 1 FROM reply_jobs WHERE status IN ('queued', 'running'))
            OR EXISTS(SELECT 1 FROM group_naming_jobs WHERE status IN ('queued', 'running'))", [], |row| row.get(0))?)
    })?;
    if busy { return Err("任务执行中，请稍后更新".into()); }
    Ok(())
}

#[tauri::command]
pub async fn install_app_update(app: AppHandle, state: State<'_, Updates>, asset_id: u64, on_progress: Channel<UpdateProgress>) -> Result<(), String> {
    let _guard = state.install_lock.try_lock().map_err(|_| "正在更新")?;
    let report = state.report.lock().map_err(|_| "无法读取更新状态")?.clone()
        .filter(|report| report.available && report.asset.as_ref().is_some_and(|asset| asset.id == asset_id))
        .ok_or("请重新检查更新")?;
    let release = report.latest.ok_or("请重新检查更新")?;
    let bundle = installed_bundle().ok_or("当前应用不支持自动更新")?;
    let (asset, signature) = signed_asset(&release, bundle, std::env::consts::ARCH)
        .filter(|(asset, _)| asset.id == asset_id).ok_or("请重新检查更新")?;
    ensure_idle(&app)?;
    let client = client()?;
    let signature_bytes = download(&client, signature, None).await?;
    let signature = std::str::from_utf8(&signature_bytes).map_err(|_| "更新签名无效")?;
    let updater = app.updater_builder();
    #[cfg(windows)]
    let updater = {
        let handle = app.clone();
        updater.on_before_exit(move || {
            handle.state::<crate::terminal::Terminals>().stop_all();
            handle.cleanup_before_exit();
        })
    };
    let update = updater.build().map_err(|_| "无法启动更新服务")?
        .restore_update(serde_json::json!({
            "version": release.tag.trim_start_matches(['v', 'V']),
            "url": asset.url,
            "signature": signature.trim(),
        })).map_err(|_| "更新信息无效")?.ok_or("请重新检查更新")?;
    let bytes = download(&client, asset, Some(&on_progress)).await?;
    ensure_idle(&app)?;
    let _ = on_progress.send(UpdateProgress::Installing);
    tauri::async_runtime::spawn_blocking(move || update.install(bytes)).await
        .map_err(|_| "安装失败，请重试")?.map_err(|error| {
            use tauri_plugin_updater::Error;
            match error {
                Error::Minisign(_) | Error::Base64(_) | Error::SignatureUtf8(_)
                | Error::SignedVersionMismatch { .. } | Error::MissingSignedVersion => "更新签名无效",
                Error::AuthenticationFailed => "安装未获授权",
                _ => "安装失败，请重试",
            }
        })?;
    app.request_restart();
    Ok(())
}

async fn download(client: &Client, asset: &Asset, progress: Option<&Channel<UpdateProgress>>) -> Result<Vec<u8>, String> {
    let response = client.get(&asset.url).timeout(Duration::from_secs(3600)).send().await
        .map_err(|_| "下载失败，请重试")?.error_for_status().map_err(|_| "下载失败，请重试")?;
    read_download(response, asset, progress).await
}

async fn read_download(mut response: reqwest::Response, asset: &Asset, progress: Option<&Channel<UpdateProgress>>) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut downloaded = 0;
    let mut hasher = Sha256::new();
    let mut last_progress = std::time::Instant::now();
    while let Some(chunk) = response.chunk().await.map_err(|_| "下载中断，请重试")? {
        downloaded += chunk.len() as u64;
        if downloaded > asset.size { return Err("安装包大小不符，请重试".into()); }
        hasher.update(&chunk);
        bytes.extend_from_slice(&chunk);
        if let Some(channel) = progress && (downloaded == asset.size || last_progress.elapsed() >= Duration::from_millis(150)) {
            let _ = channel.send(UpdateProgress::Downloading { downloaded, total: asset.size });
            last_progress = std::time::Instant::now();
        }
    }
    if downloaded != asset.size || downloaded == 0 { return Err("下载不完整，请重试".into()); }
    if let Some(digest) = &asset.digest {
        let actual: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        if digest != &format!("sha256:{actual}") { return Err("安装包校验失败，请重试".into()); }
    }
    Ok(bytes)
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

    fn release_with_assets(names: &[&str]) -> Release {
        let mut release = changelog_releases("## [1.0.0] - 2026-12-12").remove(0);
        for name in names {
            for file in [name.to_string(), format!("{name}.sig")] {
                release.assets.push(Asset {
                    id: release.assets.len() as u64 + 1, size: 12, digest: None,
                    url: format!("https://github.com/{REPOSITORY}/releases/download/v1.0.0/{file}"), name: file,
                });
            }
        }
        release
    }

    #[test]
    fn selects_signed_updates_for_the_installed_bundle_and_architecture() {
        use BundleType::*;
        let cases = [
            (App, "aarch64", "AgentGroup_aarch64.app.tar.gz"),
            (App, "x86_64", "AgentGroup_x64.app.tar.gz"),
            (Nsis, "x86_64", "AgentGroup_x64-setup.exe"),
            (Msi, "aarch64", "AgentGroup_arm64_en-US.msi"),
            (Deb, "x86_64", "AgentGroup_amd64.deb"),
            (Rpm, "x86_64", "AgentGroup.x86_64.rpm"),
            (AppImage, "x86_64", "AgentGroup_amd64.AppImage"),
        ];
        let mut release = release_with_assets(&["AgentGroup_universal.app.tar.gz"]);
        assert!(signed_asset(&release, App, "aarch64").is_some());
        release.assets.extend(release_with_assets(&cases.each_ref().map(|case| case.2)).assets);
        for (bundle, arch, name) in cases {
            let (asset, signature) = signed_asset(&release, bundle, arch).unwrap();
            assert_eq!(asset.name, name);
            assert_eq!(signature.name, format!("{name}.sig"));
        }
        assert!(signed_asset(&release, Msi, "x86_64").is_none());
        assert!(signed_asset(&release, AppImage, "aarch64").is_none());
    }

    #[test]
    fn rejects_untrusted_downloads_and_paths() {
        let rejected = |release: &Release| signed_asset(release, BundleType::App, "aarch64").is_none();
        assert!(rejected(&release_with_assets(&["AgentGroup_aarch64.dmg", "../escape_aarch64.app.tar.gz", "AgentGroup.app.tar.gz"])));
        let mut release = release_with_assets(&["AgentGroup_aarch64.app.tar.gz"]);
        release.assets[0].size = MAX_UPDATE_SIZE + 1;
        assert!(rejected(&release));
        release.assets[0].size = 12;
        release.tag = "v2.0.0".into();
        assert!(rejected(&release));
        release.tag = "v1.0.0".into();
        release.assets[1].url = "https://example.com/file.sig".into();
        assert!(rejected(&release));
        release.assets.pop();
        assert!(rejected(&release));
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
        assert!(valid_asset(&release.assets[0], &release.tag));
        let serialized = serde_json::to_value(&release).unwrap();
        assert_eq!(serialized["tag"], "v0.2.0");
        assert_eq!(serialized["publishedAt"], "2026-12-12T00:00:00Z");
        assert!(serialized["assets"][0]["url"].as_str().unwrap().starts_with("https://github.com/"));
    }

    #[test]
    fn progress_matches_frontend_contract() {
        let download = UpdateProgress::Downloading { downloaded: 1, total: 3 };
        assert_eq!(serde_json::to_value(download).unwrap(), serde_json::json!({"phase":"downloading","downloaded":1,"total":3}));
        assert_eq!(serde_json::to_value(UpdateProgress::Installing).unwrap(), serde_json::json!({"phase":"installing"}));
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
    async fn downloads_validate_content_before_installation() {
        let asset = Asset { id: 1, name: "AgentGroup_aarch64.app.tar.gz".into(), size: 3, url: String::new(),
            digest: Some("sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into()) };
        let channel = Channel::new(|_| Ok(()));
        assert_eq!(read_download(response().await, &asset, Some(&channel)).await.unwrap(), b"abc");
        let corrupt = Asset { digest: Some("sha256:invalid".into()), ..asset.clone() };
        assert!(read_download(response().await, &corrupt, None).await.unwrap_err().contains("校验失败"));
        for size in [2, 4] {
            let mismatch = Asset { size, ..asset.clone() };
            assert!(read_download(response().await, &mismatch, None).await.is_err());
        }
    }
}
