use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::Serialize;
use tauri::AppHandle;
use tokio::{process::Command, time::timeout};

use crate::workbench::{Workbench, session_directory};

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CliStatus {
    Installed,
    Missing,
    Unknown,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CliModel {
    id: String,
    name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CliModelReport {
    models: Vec<CliModel>,
    default_model: Option<String>,
}

#[derive(serde::Deserialize)]
struct CodexCatalog {
    #[serde(default)]
    models: Vec<CodexCatalogModel>,
}

#[derive(serde::Deserialize)]
struct CodexCatalogModel {
    slug: String,
    display_name: Option<String>,
}

#[derive(Default, serde::Deserialize)]
struct ClaudeSettings {
    model: Option<String>,
    env: Option<BTreeMap<String, String>>,
}

// Apps launched from the desktop may not inherit paths set by the user's shell.
#[cfg(unix)]
async fn login_shell_path() -> Option<std::ffi::OsString> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let shell = env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    let mut command = Command::new(shell);
    command
        .args(["-ilc", r#"exec /bin/sh -c 'printf "\000%s\000" "$PATH"'"#])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = timeout(Duration::from_secs(5), command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // Ignore startup banners and preserve non-UTF-8 path entries.
    let path = output.stdout.rsplit(|&byte| byte == 0).nth(1)?;
    (!path.is_empty()).then(|| OsStr::from_bytes(path).to_owned())
}

pub(crate) struct CliEnvironment {
    paths: OsString,
    complete: bool,
}

impl CliEnvironment {
    fn executable(&self, name: &str) -> Option<PathBuf> {
        which::which_in_global(name, Some(&self.paths)).ok()?.next()
    }

    pub(crate) fn command(&self, name: &str) -> Result<Command, String> {
        let binary = self
            .executable(name)
            .ok_or_else(|| format!("未找到 {name} 命令"))?;
        let mut command = Command::new(binary);
        command
            .env("PATH", &self.paths)
            .env("NO_COLOR", "1")
            .kill_on_drop(true);
        Ok(command)
    }
}

pub(crate) async fn cli_environment() -> Result<CliEnvironment, String> {
    let inherited = env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = env::split_paths(&inherited).collect();
    if let Some(home) = env::home_dir() {
        dirs.push(home.join(".local").join("bin"));
    }
    #[cfg(target_os = "macos")]
    dirs.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
    #[cfg(windows)]
    if let Some(appdata) = env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("npm"));
    }

    #[cfg(unix)]
    let complete = if let Some(path) = login_shell_path().await {
        dirs.extend(env::split_paths(&path));
        true
    } else {
        false
    };
    #[cfg(not(unix))]
    let complete = !inherited.is_empty();

    let paths = env::join_paths(dirs.into_iter().filter(|dir| dir.is_absolute()))
        .map_err(|err| err.to_string())?;
    Ok(CliEnvironment { paths, complete })
}

#[tauri::command]
pub(crate) async fn detect_cli_environment() -> Result<BTreeMap<&'static str, CliStatus>, String> {
    let environment = cli_environment().await?;
    let mut report = BTreeMap::new();
    for name in ["codex", "claude", "agy"] {
        let status = if environment.executable(name).is_some() {
            CliStatus::Installed
        } else if environment.complete {
            CliStatus::Missing
        } else {
            CliStatus::Unknown
        };
        report.insert(name, status);
    }
    Ok(report)
}

#[tauri::command]
pub(crate) async fn get_cli_models(app: AppHandle, cli: String, member_id: Option<String>) -> Result<CliModelReport, String> {
    let session = session_directory().map_err(|error| error.to_string())?;
    let bench = match member_id {
        Some(id) => Workbench::member(&app, &id, &cli)?,
        None => Workbench::open(session.path().join("profile"), &cli).map_err(|e| e.to_string())?,
    };
    match cli.as_str() {
        "codex" => codex_models(&bench, session.path()).await,
        "claude" => claude_models(&bench),
        "agy" => agy_models(&bench, session.path()).await,
        _ => Err(format!("Unsupported CLI: {cli}")),
    }
}

async fn codex_models(bench: &Workbench, session: &Path) -> Result<CliModelReport, String> {
    let codex_home = &bench.config_dir;
    let config_path = codex_home.join("config.toml");
    let config: toml::Value = match std::fs::read_to_string(&config_path) {
        Ok(text) => toml::from_str(&text).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            toml::Value::Table(toml::Table::new())
        }
        Err(error) => return Err(error.to_string()),
    };
    let default_model = config
        .get("model")
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    let mut models = Vec::new();

    if let Some(catalog_path) = config
        .get("model_catalog_json")
        .and_then(toml::Value::as_str)
    {
        let catalog_path = Path::new(catalog_path);
        let catalog_path = if catalog_path.is_absolute() {
            catalog_path.to_path_buf()
        } else {
            codex_home.join(catalog_path)
        };
        if catalog_path.exists() {
            let catalog_text =
                std::fs::read_to_string(catalog_path).map_err(|error| error.to_string())?;
            let catalog: CodexCatalog =
                serde_json::from_str(&catalog_text).map_err(|error| error.to_string())?;
            models.extend(catalog.models.into_iter().map(|model| {
                let name = model.display_name.unwrap_or_else(|| model.slug.clone());
                CliModel {
                    id: model.slug,
                    name,
                }
            }));
        }
    }

    if let Some(default_model) = &default_model {
        add_model(&mut models, default_model, default_model);
    }
    let probe = async {
        let mut command = cli_environment().await.ok()?.command("codex").ok()?;
        bench.configure(&mut command, session);
        command.args(["debug", "models"]).stdin(Stdio::null()).output().await.ok()
    };
    if let Ok(Some(output)) = timeout(Duration::from_secs(15), probe).await
        && output.status.success()
        && let Ok(catalog) = serde_json::from_slice::<CodexCatalog>(&output.stdout)
    {
        models.clear();
        models.extend(catalog.models.into_iter().map(|model| {
            let name = model.display_name.unwrap_or_else(|| model.slug.clone());
            CliModel {
                id: model.slug,
                name,
            }
        }));
        if let Some(default_model) = &default_model {
            add_model(&mut models, default_model, default_model);
        }
    }

    Ok(CliModelReport {
        models,
        default_model,
    })
}

fn claude_settings(dir: &Path) -> Result<ClaudeSettings, String> {
    match std::fs::read_to_string(dir.join("settings.json")) {
        Ok(contents) => serde_json::from_str(&contents).map_err(|_| "Claude 设置格式无效".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ClaudeSettings::default()),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) fn claude_provider_env() -> Result<BTreeMap<String, String>, String> {
    let mut vars = BTreeMap::new();
    let host = env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| env::home_dir().map(|p| p.join(".claude")));
    if let Some(dir) = host {
        let settings = claude_settings(&dir)?;
        vars = settings.env.unwrap_or_default();
        vars.retain(|name, _| name.starts_with("ANTHROPIC_") || name.starts_with("CLAUDE_CODE_USE_"));
        if let Some(model) = settings.model { vars.entry("ANTHROPIC_MODEL".into()).or_insert(model); }
        vars.retain(|name, _| env::var_os(name).is_none());
    }
    Ok(vars)
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn read_codex_model(config_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(config_dir.join("config.toml")).ok()?;
    let config: toml::Value = toml::from_str(&text).ok()?;
    non_empty(config.get("model").and_then(toml::Value::as_str).map(str::to_owned))
}

pub(crate) fn default_model(data_dir: &Path, member_id: &str, cli: &str) -> Option<String> {
    let valid_member = !member_id.is_empty() && member_id.bytes().all(|b| b.is_ascii_alphanumeric());
    match cli {
        "codex" => {
            if valid_member {
                let dir = data_dir.join("workbenches").join(member_id).join("codex").join(".codex");
                if let Some(model) = read_codex_model(&dir) {
                    return Some(model);
                }
            }
            let host = env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| env::home_dir().map(|p| p.join(".codex")));
            host.and_then(|dir| read_codex_model(&dir))
        }
        "claude" => {
            if let Some(model) = non_empty(env::var("ANTHROPIC_MODEL").ok()) {
                return Some(model);
            }
            if valid_member {
                let dir = data_dir.join("workbenches").join(member_id).join("claude").join(".claude");
                if let Ok(settings) = claude_settings(&dir) {
                    let env_model = settings.env.as_ref().and_then(|vars| vars.get("ANTHROPIC_MODEL").cloned());
                    if let Some(model) = non_empty(env_model).or_else(|| non_empty(settings.model)) {
                        return Some(model);
                    }
                }
            }
            claude_provider_env()
                .ok()
                .and_then(|mut vars| non_empty(vars.remove("ANTHROPIC_MODEL")))
        }
        _ => None,
    }
}

fn claude_models(bench: &Workbench) -> Result<CliModelReport, String> {
    let settings = claude_settings(&bench.config_dir)?;
    let mut settings_env = claude_provider_env()?;
    settings_env.extend(settings.env.unwrap_or_default());
    let default_model = env::var("ANTHROPIC_MODEL")
        .ok()
        .or_else(|| settings_env.get("ANTHROPIC_MODEL").cloned())
        .or(settings.model);
    let mut models = Vec::new();

    for (key, value) in &settings_env {
        if is_claude_model_variable(key) && !value.trim().is_empty() {
            add_model(&mut models, value, value);
        }
    }
    for (key, value) in env::vars() {
        if is_claude_model_variable(&key) && !value.trim().is_empty() {
            add_model(&mut models, &value, &value);
        }
    }
    if let Some(model) = &default_model {
        add_model(&mut models, model, model);
    }
    Ok(CliModelReport {
        models,
        default_model,
    })
}

fn is_claude_model_variable(key: &str) -> bool {
    key == "ANTHROPIC_MODEL"
        || key == "ANTHROPIC_SMALL_FAST_MODEL"
        || key.starts_with("ANTHROPIC_DEFAULT_") && key.ends_with("_MODEL")
}

async fn agy_models(bench: &Workbench, session: &Path) -> Result<CliModelReport, String> {
    let mut command = cli_environment().await?.command("agy")?;
    bench.configure(&mut command, session);
    command.arg("models").stdin(Stdio::null());
    let output = timeout(Duration::from_secs(15), command.output())
        .await
        .map_err(|_| "Timed out while reading Agy models".to_owned())?
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }

    let mut models = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((id, name)) = line.trim().split_once('\t') else {
            continue;
        };
        if !id.trim().is_empty() {
            add_model(&mut models, id.trim(), name.trim());
        }
    }
    Ok(CliModelReport {
        models,
        default_model: None,
    })
}

fn add_model(models: &mut Vec<CliModel>, id: &str, name: &str) {
    if models.iter().any(|model| model.id == id) {
        return;
    }
    models.push(CliModel {
        id: id.to_owned(),
        name: name.to_owned(),
    });
}
