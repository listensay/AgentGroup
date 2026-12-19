use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::Serialize;
use tauri::{AppHandle, Manager};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    time::{Instant, timeout},
};

use crate::{
    cli::{self, Driver},
    database::{Database, WorkbenchLease},
    workbench::{Workbench, session_directory},
};

const PROBE_EXIT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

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
#[serde(rename_all = "camelCase")]
struct ClaudeSettings {
    model: Option<String>,
    env: Option<BTreeMap<String, String>>,
    model_picker: Option<ClaudeModelPicker>,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ClaudeModelPicker {
    options: Vec<ClaudeModelOption>,
    replace_built_in_options: bool,
}

#[derive(serde::Deserialize)]
struct ClaudeModelOption {
    model: String,
    label: Option<String>,
}

enum ProbeError {
    TimedOut,
    Io(std::io::Error),
}

struct ProbeChild<'a> {
    child: tokio::process::Child,
    lease: Option<&'a WorkbenchLease>,
    confirmed_exit: bool,
}

impl ProbeChild<'_> {
    async fn terminate_and_confirm(&mut self) {
        if self.confirmed_exit {
            return;
        }
        #[cfg(unix)]
        let mut group_kill_failed = false;
        #[cfg(not(unix))]
        let group_kill_failed = false;
        #[cfg(unix)]
        let mut killed_group = false;
        #[cfg(not(unix))]
        let killed_group = false;

        #[cfg(unix)]
        if let Some(pid) = self
            .child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            .filter(|&pid| pid > 0 && pid != std::process::id() as i32)
        {
            if unsafe { libc::kill(-pid, libc::SIGKILL) } == 0 {
                killed_group = true;
            } else if std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                group_kill_failed = true;
            }
        }

        if matches!(self.child.try_wait(), Ok(Some(_))) {
            if !group_kill_failed {
                self.confirmed_exit = true;
            }
            return;
        }

        if !killed_group && self.child.start_kill().is_err() {
            if matches!(self.child.try_wait(), Ok(Some(_))) && !group_kill_failed {
                self.confirmed_exit = true;
            }
            return;
        }

        if matches!(
            timeout(PROBE_EXIT_WAIT_TIMEOUT, self.child.wait()).await,
            Ok(Ok(_))
        ) && !group_kill_failed
        {
            self.confirmed_exit = true;
        }
    }
}

impl Drop for ProbeChild<'_> {
    fn drop(&mut self) {
        if self.confirmed_exit {
            return;
        }
        #[cfg(unix)]
        if let Some(pid) = self
            .child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            .filter(|&pid| pid > 0 && pid != std::process::id() as i32)
        {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        if let Some(lease) = self.lease {
            lease.defer_until_restart();
        }
    }
}

async fn read_pipe<Reader: AsyncRead + Unpin>(pipe: Option<Reader>) -> std::io::Result<Vec<u8>> {
    let mut buffer = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut buffer).await?;
    }
    Ok(buffer)
}

async fn run_probe_command(
    mut command: Command,
    duration: Duration,
    workbench_lease: Option<&WorkbenchLease>,
) -> Result<std::process::Output, ProbeError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = command.spawn().map_err(ProbeError::Io)?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut probe = ProbeChild {
        child,
        lease: workbench_lease,
        confirmed_exit: false,
    };

    let outcome = timeout(duration, async {
        let (stdout, stderr) = tokio::try_join!(read_pipe(stdout), read_pipe(stderr))?;
        let status = probe.child.wait().await?;
        Ok::<_, std::io::Error>(std::process::Output {
            status,
            stdout,
            stderr,
        })
    })
    .await;

    match outcome {
        Ok(Ok(output)) => {
            probe.confirmed_exit = true;
            Ok(output)
        }
        Ok(Err(error)) => {
            probe.terminate_and_confirm().await;
            Err(ProbeError::Io(error))
        }
        Err(_) => {
            probe.terminate_and_confirm().await;
            Err(ProbeError::TimedOut)
        }
    }
}

#[cfg(unix)]
const ENV_START: &[u8] = b"\0__AGENTGROUP_ENV_START__\0";
#[cfg(unix)]
const ENV_END: &[u8] = b"\0__AGENTGROUP_ENV_END__\0";
#[cfg(unix)]
const ENV_NL_START: &[u8] = b"\0__AGENTGROUP_ENV_NL_START__\0";
#[cfg(unix)]
const ENV_NL_END: &[u8] = b"\0__AGENTGROUP_ENV_NL_END__\0";
#[cfg(unix)]
const SHELL_ENV_SCRIPT: &str = r#"exec /bin/sh -c 'printf "\000__AGENTGROUP_ENV_START__\000"; if env -0 2>/dev/null; then printf "\000__AGENTGROUP_ENV_END__\000"; else printf "\000__AGENTGROUP_ENV_NL_START__\000"; env; printf "\000__AGENTGROUP_ENV_NL_END__\000"; fi'"#;

#[cfg(unix)]
fn shell_env_script(shell: &Path) -> String {
    let detect = if shell.file_name() == Some(OsStr::new("fish")) {
        "functions -q agy; and set -gx AGENTGROUP_SHELL_AGY 1"
    } else {
        r#"case "$(command -v agy 2>/dev/null)" in
            /*) ;;
            ?*) export AGENTGROUP_SHELL_AGY=1 ;;
        esac"#
    };
    format!("{detect}\n{SHELL_ENV_SCRIPT}")
}

#[cfg(unix)]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(unix)]
fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

#[cfg(unix)]
fn parse_login_shell_env(stdout: &[u8]) -> Option<BTreeMap<OsString, OsString>> {
    use std::os::unix::ffi::OsStrExt;

    if let Some(start) = rfind_subslice(stdout, ENV_START) {
        let body = &stdout[start + ENV_START.len()..];
        if let Some(end) = find_subslice(body, ENV_END) {
            let mut vars = BTreeMap::new();
            for entry in body[..end].split(|&byte| byte == 0) {
                if let Some(eq) = entry.iter().position(|&byte| byte == b'=') {
                    let key = &entry[..eq];
                    let value = &entry[eq + 1..];
                    if !key.is_empty() {
                        vars.insert(
                            OsStr::from_bytes(key).to_owned(),
                            OsStr::from_bytes(value).to_owned(),
                        );
                    }
                }
            }
            return (!vars.is_empty()).then_some(vars);
        }
    }

    if let Some(start) = rfind_subslice(stdout, ENV_NL_START) {
        let body = &stdout[start + ENV_NL_START.len()..];
        if let Some(end) = find_subslice(body, ENV_NL_END) {
            let mut vars = BTreeMap::new();
            for line in body[..end].split(|&byte| byte == b'\n') {
                if let Some(eq) = line.iter().position(|&byte| byte == b'=') {
                    let key = &line[..eq];
                    let value = &line[eq + 1..];
                    if !key.is_empty()
                        && key
                            .iter()
                            .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    {
                        vars.insert(
                            OsStr::from_bytes(key).to_owned(),
                            OsStr::from_bytes(value).to_owned(),
                        );
                    }
                }
            }
            return (!vars.is_empty()).then_some(vars);
        }
    }

    None
}

#[cfg(unix)]
fn should_inherit_shell_env(key: &OsStr) -> bool {
    let Some(name) = key.to_str() else {
        return false;
    };
    if name.is_empty() || name.starts_with("BASH_FUNC_") {
        return false;
    }
    !matches!(
        name,
        "PATH"
            | "_"
            | "SHLVL"
            | "PWD"
            | "OLDPWD"
            | "HOME"
            | "USERPROFILE"
            | "XDG_CONFIG_HOME"
            | "XDG_DATA_HOME"
            | "XDG_STATE_HOME"
            | "XDG_CACHE_HOME"
            | "APPDATA"
            | "LOCALAPPDATA"
            | "CODEX_HOME"
            | "CLAUDE_CONFIG_DIR"
            | "CLAUDECODE"
            | "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD"
            | "CLAUDE_CODE_PLUGIN_CACHE_DIR"
            | "CODEX_THREAD_ID"
            | "BASH_ENV"
            | "ENV"
            | "ZDOTDIR"
            | "TERM"
            | "COLORTERM"
            | "CLICOLOR"
            | "NO_COLOR"
            | "LINES"
            | "COLUMNS"
            | "PS1"
            | "PS2"
            | "PS3"
            | "PS4"
            | "PROMPT"
            | "RPROMPT"
    )
}

// Apps launched from the desktop may not inherit paths or proxy/auth variables set by the user's shell.
#[cfg(unix)]
async fn login_shell_env(shell: &Path) -> Option<BTreeMap<OsString, OsString>> {
    let mut command = Command::new(shell);
    command
        .arg("-ilc")
        .arg(shell_env_script(shell))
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
    parse_login_shell_env(&output.stdout)
}

#[derive(Clone)]
pub(crate) struct CliEnvironment {
    paths: OsString,
    env: BTreeMap<OsString, OsString>,
    complete: bool,
    agy_shell: Option<PathBuf>,
}

impl CliEnvironment {
    fn executable(&self, name: &str) -> Option<PathBuf> {
        which::which_in_global(name, Some(&self.paths)).ok()?.next()
    }

    pub(crate) fn command(&self, name: &str) -> Result<Command, String> {
        let mut command = if let ("agy", Some(shell)) = (name, &self.agy_shell) {
            let mut command = Command::new(shell);
            if shell.file_name() == Some(OsStr::new("fish")) {
                command.args(["-ilc", "agy $argv", "--"]);
            } else {
                command.args(["-ilc", r#"agy "$@""#, "agentgroup"]);
            }
            command
        } else {
            let binary = self
                .executable(name)
                .ok_or_else(|| format!("未找到 {name} 命令"))?;
            Command::new(binary)
        };
        command
            .envs(&self.env)
            .env("PATH", &self.paths)
            .env("NO_COLOR", "1")
            .kill_on_drop(true);
        Ok(command)
    }
}

fn cli_paths(inherited: &OsStr, shell_path: Option<&OsStr>) -> Result<OsString, String> {
    let mut dirs: Vec<PathBuf> = shell_path
        .map(env::split_paths)
        .into_iter()
        .flatten()
        .collect();
    dirs.extend(env::split_paths(inherited));
    if let Some(home) = env::home_dir() {
        dirs.push(home.join(".local").join("bin"));
    }
    #[cfg(target_os = "macos")]
    dirs.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
    #[cfg(windows)]
    if let Some(appdata) = env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("npm"));
    }

    let mut seen = std::collections::HashSet::new();
    env::join_paths(
        dirs.into_iter()
            .filter(|dir| dir.is_absolute() && seen.insert(dir.clone())),
    )
    .map_err(|err| err.to_string())
}

pub(crate) async fn cli_environment() -> Result<CliEnvironment, String> {
    let inherited = env::var_os("PATH").unwrap_or_default();

    #[cfg(unix)]
    let shell = PathBuf::from(env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()));
    #[cfg(unix)]
    let (shell_env, shell_path, complete, agy_shell) = if let Some(mut vars) = login_shell_env(&shell).await {
        let shell_path = vars.remove(OsStr::new("PATH"));
        let agy_shell = vars.remove(OsStr::new("AGENTGROUP_SHELL_AGY")).map(|_| shell);
        vars.retain(|key, _| should_inherit_shell_env(key) && env::var_os(key).is_none());
        (vars, shell_path, true, agy_shell)
    } else {
        (BTreeMap::new(), None, false, None)
    };
    #[cfg(not(unix))]
    let (shell_env, shell_path, complete, agy_shell): (_, Option<OsString>, _, _) =
        (BTreeMap::new(), None, !inherited.is_empty(), None);

    let paths = cli_paths(&inherited, shell_path.as_deref())?;
    Ok(CliEnvironment {
        paths,
        env: shell_env,
        complete,
        agy_shell,
    })
}

fn parse_cli_version(output: &str) -> Option<String> {
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    for token in line.split(|ch: char| ch.is_whitespace() || ch == ',' || ch == ')' || ch == '(') {
        let candidate = token.trim_start_matches(['v', 'V']);
        if let Some(first) = candidate.chars().next()
            && first.is_ascii_digit()
            && candidate.contains('.')
            && candidate
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
        {
            return Some(candidate.to_owned());
        }
    }
    Some(line.chars().take(32).collect())
}

async fn probe_cli_version(environment: &CliEnvironment, name: &'static str) -> Option<String> {
    let mut command = environment.command(name).ok()?;
    command.arg("--version");
    let output = run_probe_command(command, Duration::from_secs(5), None)
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_cli_version(&stdout).or_else(|| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        parse_cli_version(&stderr)
    })
}

#[tauri::command]
pub(crate) async fn detect_cli_versions() -> Result<BTreeMap<&'static str, Option<String>>, String> {
    let environment = cli_environment().await?;
    let mut tasks = tokio::task::JoinSet::new();
    for adapter in cli::ADAPTERS {
        let env_clone = environment.clone();
        let name = adapter.name;
        tasks.spawn(async move { (name, probe_cli_version(&env_clone, name).await) });
    }
    let mut report = BTreeMap::new();
    while let Some(result) = tasks.join_next().await {
        if let Ok((name, version)) = result {
            report.insert(name, version);
        }
    }
    Ok(report)
}

#[tauri::command]
pub(crate) async fn detect_cli_environment() -> Result<BTreeMap<&'static str, CliStatus>, String> {
    let environment = cli_environment().await?;
    let mut report = BTreeMap::new();
    for adapter in cli::ADAPTERS {
        let name = adapter.name;
        let status = if environment.command(name).is_ok() {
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
    let workbench_lease = member_id
        .as_deref()
        .map(|id| app.state::<Database>().acquire_workbench(id));
    let bench = match member_id {
        Some(id) => Workbench::member(&app, &id, &cli)?,
        None => Workbench::open(session.path().join("profile"), &cli).map_err(|e| e.to_string())?,
    };
    match bench.adapter.driver {
        Driver::Codex => codex_models(&bench, session.path(), workbench_lease.as_ref()).await,
        Driver::Claude => claude_models(&bench).await,
        Driver::Agy => agy_models(&bench, session.path(), workbench_lease.as_ref()).await,
    }
}

async fn codex_models(
    bench: &Workbench,
    session: &Path,
    workbench_lease: Option<&WorkbenchLease>,
) -> Result<CliModelReport, String> {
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
    let deadline = Instant::now() + Duration::from_secs(15);
    let environment = timeout(
        deadline.saturating_duration_since(Instant::now()),
        cli_environment(),
    )
    .await
    .ok()
    .and_then(Result::ok);
    if let Some(environment) = environment
        && let Ok(mut command) = environment.command(bench.adapter.name)
    {
        bench.configure(&mut command, session);
        command.args(["debug", "models"]);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !remaining.is_zero()
            && let Ok(output) = run_probe_command(command, remaining, workbench_lease).await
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

fn host_claude_settings() -> Result<ClaudeSettings, String> {
    let host = env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| env::home_dir().map(|p| p.join(".claude")));
    host.as_deref().map(claude_settings).unwrap_or_else(|| Ok(ClaudeSettings::default()))
}

pub(crate) fn claude_provider_env() -> Result<BTreeMap<String, String>, String> {
    let settings = host_claude_settings()?;
    let mut vars = settings.env.unwrap_or_default();
    vars.retain(|name, _| name.starts_with("ANTHROPIC_") || name.starts_with("CLAUDE_CODE_USE_"));
    if let Some(model) = settings.model { vars.entry("ANTHROPIC_MODEL".into()).or_insert(model); }
    vars.retain(|name, _| env::var_os(name).is_none());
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

pub(crate) struct DefaultModelResolver<'a> {
    data_dir: &'a Path,
    host_codex: Option<Option<String>>,
    env_claude: Option<Option<String>>,
    host_claude: Option<Option<String>>,
}

impl<'a> DefaultModelResolver<'a> {
    pub(crate) fn new(data_dir: &'a Path) -> Self {
        Self {
            data_dir,
            host_codex: None,
            env_claude: None,
            host_claude: None,
        }
    }

    fn host_codex_model(&mut self) -> Option<String> {
        self.host_codex
            .get_or_insert_with(|| {
                let host = env::var_os("CODEX_HOME")
                    .map(PathBuf::from)
                    .or_else(|| env::home_dir().map(|p| p.join(".codex")));
                host.and_then(|dir| read_codex_model(&dir))
            })
            .clone()
    }

    fn env_claude_model(&mut self) -> Option<String> {
        self.env_claude
            .get_or_insert_with(|| non_empty(env::var("ANTHROPIC_MODEL").ok()))
            .clone()
    }

    fn host_claude_model(&mut self) -> Option<String> {
        self.host_claude
            .get_or_insert_with(|| {
                claude_provider_env()
                    .ok()
                    .and_then(|mut vars| non_empty(vars.remove("ANTHROPIC_MODEL")))
            })
            .clone()
    }

    pub(crate) fn resolve(&mut self, member_id: &str, cli: &str) -> Option<String> {
        let valid_member =
            !member_id.is_empty() && member_id.bytes().all(|b| b.is_ascii_alphanumeric());
        let adapter = cli::adapter(cli).ok()?;
        match adapter.driver {
            Driver::Codex => {
                if valid_member {
                    let dir = self
                        .data_dir
                        .join("workbenches")
                        .join(member_id)
                        .join(adapter.name)
                        .join(adapter.config);
                    if let Some(model) = read_codex_model(&dir) {
                        return Some(model);
                    }
                }
                self.host_codex_model()
            }
            Driver::Claude => {
                if let Some(model) = self.env_claude_model() {
                    return Some(model);
                }
                if valid_member {
                    let dir = self
                        .data_dir
                        .join("workbenches")
                        .join(member_id)
                        .join(adapter.name)
                        .join(adapter.config);
                    if let Ok(settings) = claude_settings(&dir) {
                        let env_model = settings
                            .env
                            .as_ref()
                            .and_then(|vars| vars.get("ANTHROPIC_MODEL").cloned());
                        if let Some(model) =
                            non_empty(env_model).or_else(|| non_empty(settings.model))
                        {
                            return Some(model);
                        }
                    }
                }
                self.host_claude_model()
            }
            _ => None,
        }
    }
}

pub(crate) fn default_model(data_dir: &Path, member_id: &str, cli: &str) -> Option<String> {
    DefaultModelResolver::new(data_dir).resolve(member_id, cli)
}

async fn claude_models(bench: &Workbench) -> Result<CliModelReport, String> {
    let member = claude_settings(&bench.config_dir)?;
    let host = host_claude_settings()?;
    let environment = cli_environment().await?;
    let vars = environment.env.into_iter().chain(env::vars_os()).filter_map(|(key, value)| {
        if !is_claude_model_variable(key.to_str()?) {
            return None;
        }
        Some((key.into_string().ok()?, value.into_string().ok()?))
    });
    Ok(claude_model_report(host, member, vars))
}

fn claude_model_report(
    host: ClaudeSettings,
    member: ClaudeSettings,
    environment: impl Iterator<Item = (String, String)>,
) -> CliModelReport {
    let mut vars = host.env.unwrap_or_default();
    if let Some(model) = member.model {
        vars.insert("ANTHROPIC_MODEL".into(), model);
    }
    vars.extend(member.env.unwrap_or_default());
    vars.extend(environment);
    let default_model = non_empty(vars.get("ANTHROPIC_MODEL").cloned()).or(host.model);
    let picker = member.model_picker.or(host.model_picker).unwrap_or_default();
    let mut models = Vec::new();
    for option in picker.options {
        let id = option.model.trim();
        if !id.is_empty() {
            add_model(&mut models, id, non_empty(option.label).as_deref().unwrap_or(id));
        }
    }
    if !picker.replace_built_in_options {
        for (key, value) in vars {
            if is_claude_model_variable(&key) && !value.trim().is_empty() {
                add_model(&mut models, value.trim(), value.trim());
            }
        }
        if let Some(model) = &default_model {
            add_model(&mut models, model, model);
        }
    }
    CliModelReport { models, default_model }
}

fn is_claude_model_variable(key: &str) -> bool {
    key == "ANTHROPIC_MODEL"
        || key == "ANTHROPIC_SMALL_FAST_MODEL"
        || key.starts_with("ANTHROPIC_DEFAULT_") && key.ends_with("_MODEL")
}

async fn agy_models(
    bench: &Workbench,
    session: &Path,
    workbench_lease: Option<&WorkbenchLease>,
) -> Result<CliModelReport, String> {
    let mut command = cli_environment().await?.command(bench.adapter.name)?;
    bench.configure(&mut command, session);
    command.arg("models");
    let output = run_probe_command(command, Duration::from_secs(15), workbench_lease)
        .await
        .map_err(|error| match error {
            ProbeError::TimedOut => "Timed out while reading Agy models".to_owned(),
            ProbeError::Io(error) => error.to_string(),
        })?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }

    Ok(CliModelReport {
        models: parse_agy_models(&String::from_utf8_lossy(&output.stdout)),
        default_model: None,
    })
}

fn parse_agy_models(output: &str) -> Vec<CliModel> {
    let mut models = Vec::new();
    for line in output.lines() {
        let Some((id, name)) = line.trim().split_once('\t') else {
            continue;
        };
        let (id, name) = (id.trim(), name.trim());
        if id.is_empty() {
            continue;
        }
        if id.starts_with("gemini-") && !id.contains('/')
            && let Some((base, effort)) = id.rsplit_once('-')
            && matches!(effort, "none" | "low" | "medium" | "high" | "xhigh" | "max")
            && let Some((label, suffix)) = name.rsplit_once(" (")
            && suffix.strip_suffix(')').is_some_and(|value| value.eq_ignore_ascii_case(effort))
        {
            add_model(&mut models, base, label);
        } else {
            add_model(&mut models, id, name);
        }
    }
    models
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn claude_picker_keeps_labels_order_and_distinct_aliases() {
        let host = serde_json::from_str(r#"{
            "model":"sonnet[1m]",
            "env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"provider/opus[1m]"},
            "modelPicker":{"replaceBuiltInOptions":true,"options":[
                {"label":"Provider · Opus","model":"provider/opus[1m]"},
                {"label":"Provider (Sonnet)","model":"sonnet"},
                {"model":"haiku"}
            ]}
        }"#).unwrap();
        let report = claude_model_report(host, ClaudeSettings::default(), std::iter::empty());
        assert_eq!(report.default_model.as_deref(), Some("sonnet[1m]"));
        assert_eq!(report.models.len(), 3);
        assert_eq!(report.models[0].name, "Provider · Opus");
        assert_eq!(report.models[1].id, "sonnet");
        assert_eq!(report.models[2].name, "haiku");
    }

    #[test]
    fn claude_additive_picker_preserves_member_and_environment_models() {
        let member = serde_json::from_str(r#"{
            "model":"custom",
            "modelPicker":{"options":[{"model":"custom","label":"Custom"}]},
            "env":{"ANTHROPIC_DEFAULT_HAIKU_MODEL":"light"}
        }"#).unwrap();
        let vars = [("ANTHROPIC_MODEL".into(), "override".into())];
        let report = claude_model_report(ClaudeSettings::default(), member, vars.into_iter());
        assert_eq!(report.default_model.as_deref(), Some("override"));
        assert_eq!(report.models.len(), 3);
        assert_eq!(report.models[0].name, "Custom");
        assert_eq!(report.models[1].id, "light");
    }

    #[test]
    fn agy_groups_builtin_efforts_but_keeps_provider_variants() {
        let models = parse_agy_models(concat!(
            "Fetching available models...\n",
            "gemini-4-neon-high\tGemini 4 Neon (High)\n",
            "gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)\n",
            "custom/model\tCustom Model\n",
            "custom/model:high\tCustom Model (High)\n",
            "gemini-custom-high\tCustom\n",
        ));
        assert_eq!(models.len(), 4);
        assert_eq!(models[0].id, "gemini-4-neon");
        assert_eq!(models[0].name, "Gemini 4 Neon");
        assert_eq!(models[2].id, "custom/model:high");
        assert_eq!(models[3].id, "gemini-custom-high");
    }

    #[tokio::test]
    async fn model_probe_has_no_controlling_terminal() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "if (: </dev/tty) 2>/dev/null; then exit 1; fi"]);
        let Ok(output) = run_probe_command(command, Duration::from_secs(3), None).await else {
            panic!("probe did not exit");
        };
        assert!(output.status.success());
    }

    #[tokio::test]
    async fn cancelled_probe_defers_pending_and_later_removals_until_restart() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        let member = "0123456789abcdef0123456789abcdef";
        let path = directory.path().join("workbenches").join(member);
        Workbench::open(path.join("claude"), "claude").unwrap();
        let running = database.acquire_workbench(member);
        let probe = database.acquire_workbench(member);
        database.schedule_workbench_removal(member);

        let mut command = Command::new("sleep");
        command.arg("10");
        let cancelled = timeout(
            Duration::from_millis(50),
            run_probe_command(command, Duration::from_secs(5), Some(&probe)),
        )
        .await;
        assert!(cancelled.is_err());
        drop(probe);
        drop(running);
        assert!(path.is_dir());
        database.schedule_workbench_removal(member);
        assert!(path.is_dir());
        drop(database);

        let _reopened = Database::open(directory.path()).unwrap();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn timed_out_probe_allows_removal_after_confirmed_exit() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path()).unwrap();
        let path = directory.path().join("workbenches/planner");
        Workbench::open(path.join("claude"), "claude").unwrap();
        let probe = database.acquire_workbench("planner");
        database.schedule_workbench_removal("planner");
        let mut command = Command::new("sleep");
        command.arg("10");
        let result = run_probe_command(command, Duration::from_millis(50), Some(&probe)).await;
        assert!(matches!(result, Err(ProbeError::TimedOut)));
        assert!(path.is_dir());
        drop(probe);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn commands_and_child_tools_prefer_the_login_shell_path() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let shell_bin = root.path().join("shell bin");
        let inherited_bin = root.path().join("inherited bin");
        std::fs::create_dir(&shell_bin).unwrap();
        std::fs::create_dir(&inherited_bin).unwrap();
        for (dir, version) in [(&shell_bin, "shell"), (&inherited_bin, "inherited")] {
            let tool = dir.join("agentgroup-test-tool");
            std::fs::write(&tool, format!("#!/bin/sh\nprintf '{version}'\n")).unwrap();
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let inherited = env::join_paths([inherited_bin.as_path(), Path::new("/bin")]).unwrap();
        let shell_path = env::join_paths([shell_bin.as_path(), inherited_bin.as_path()]).unwrap();
        let mut cli_env = CliEnvironment {
            agy_shell: None,
            paths: cli_paths(&inherited, Some(&shell_path)).unwrap(),
            env: BTreeMap::new(),
            complete: true,
        };

        let output = cli_env.command("agentgroup-test-tool").unwrap().output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"shell");
        let output = cli_env.command("sh").unwrap()
            .args(["-c", "agentgroup-test-tool"])
            .output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"shell");

        cli_env.paths = cli_paths(&inherited, None).unwrap();
        let output = cli_env.command("agentgroup-test-tool").unwrap().output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"inherited");
    }

    #[test]
    fn parses_nul_delimited_login_shell_env_and_ignores_banners() {
        let mut stdout = b"Welcome to zsh!\nbanner=ignored\n".to_vec();
        stdout.extend_from_slice(ENV_START);
        stdout.extend_from_slice(
            b"PATH=/opt/bin:/usr/bin\0NO_PROXY=127.0.0.1,localhost\0MULTILINE=line1\nline2=kept\0EMPTY=\0",
        );
        stdout.extend_from_slice(ENV_END);
        stdout.extend_from_slice(b"trailing noise");

        let parsed = parse_login_shell_env(&stdout).expect("expected parsed env");
        assert_eq!(
            parsed.get(OsStr::new("PATH")),
            Some(&OsString::from("/opt/bin:/usr/bin"))
        );
        assert_eq!(
            parsed.get(OsStr::new("NO_PROXY")),
            Some(&OsString::from("127.0.0.1,localhost"))
        );
        assert_eq!(
            parsed.get(OsStr::new("MULTILINE")),
            Some(&OsString::from("line1\nline2=kept"))
        );
        assert_eq!(parsed.get(OsStr::new("EMPTY")), Some(&OsString::from("")));
        assert!(!parsed.contains_key(OsStr::new("banner")));
    }

    #[test]
    fn falls_back_to_newline_delimited_env_when_nul_mode_fails() {
        let mut stdout = b"banner\n".to_vec();
        stdout.extend_from_slice(ENV_START);
        stdout.extend_from_slice(ENV_NL_START);
        stdout.extend_from_slice(
            b"PATH=/usr/local/bin\nNO_PROXY=127.0.0.1,localhost\nnot a valid key=ignored\nHTTP_PROXY=http://127.0.0.1:7890\n",
        );
        stdout.extend_from_slice(ENV_NL_END);

        let parsed = parse_login_shell_env(&stdout).expect("expected fallback parsed env");
        assert_eq!(
            parsed.get(OsStr::new("PATH")),
            Some(&OsString::from("/usr/local/bin"))
        );
        assert_eq!(
            parsed.get(OsStr::new("NO_PROXY")),
            Some(&OsString::from("127.0.0.1,localhost"))
        );
        assert_eq!(
            parsed.get(OsStr::new("HTTP_PROXY")),
            Some(&OsString::from("http://127.0.0.1:7890"))
        );
        assert!(!parsed.contains_key(OsStr::new("not a valid key")));
    }

    #[test]
    fn inherits_proxy_and_provider_vars_without_clobbering_workbench_or_shell_internals() {
        for key in [
            "NO_PROXY",
            "no_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "OPENAI_API_KEY",
            "ANTHROPIC_BASE_URL",
            "SSL_CERT_FILE",
        ] {
            assert!(
                should_inherit_shell_env(OsStr::new(key)),
                "{key} should be inherited"
            );
        }
        for key in [
            "PATH",
            "HOME",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
            "PWD",
            "SHLVL",
            "_",
            "TERM",
            "NO_COLOR",
            "ZDOTDIR",
            "BASH_FUNC_foo%%",
        ] {
            assert!(
                !should_inherit_shell_env(OsStr::new(key)),
                "{key} should be excluded"
            );
        }
    }

    #[test]
    fn command_preserves_inherited_shell_env_alongside_workbench_isolation() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let bench = Workbench::open(root.path().join("codex"), "codex").unwrap();
        let control = session_directory().unwrap();

        let mut env_vars = BTreeMap::new();
        env_vars.insert(
            OsString::from("NO_PROXY"),
            OsString::from("127.0.0.1,localhost"),
        );
        let cli_env = CliEnvironment {
            agy_shell: None,
            paths: OsString::from("/bin:/usr/bin"),
            env: env_vars,
            complete: true,
        };

        let mut command = cli_env.command("sh").unwrap();
        bench
            .for_task(&mut command, &project, control.path())
            .unwrap();
        let envs: Vec<_> = command.as_std().get_envs().collect();
        assert!(envs.iter().any(|(key, value)| {
            *key == OsStr::new("NO_PROXY") && *value == Some(OsStr::new("127.0.0.1,localhost"))
        }));
        assert!(envs.iter().any(|(key, value)| {
            *key == OsStr::new("CODEX_HOME") && *value == Some(bench.config_dir.as_os_str())
        }));
    }

    #[tokio::test]
    async fn shell_detection_distinguishes_ordinary_commands_from_functions_and_aliases() {
        let shell = Path::new("/bin/sh");
        let root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/bin/echo", root.path().join("agy")).unwrap();
        for (setup, expected) in [
            ("", false),
            (r#"agy() { command agy "$@"; }"#, true),
            ("alias agy='echo example'", true),
        ] {
            let output = Command::new(shell)
                .arg("-c")
                .arg(format!("{setup}\n{}", shell_env_script(shell)))
                .env("PATH", env::join_paths([root.path(), Path::new("/usr/bin")]).unwrap())
                .env_remove("AGENTGROUP_SHELL_AGY")
                .output().await.unwrap();
            let vars = parse_login_shell_env(&output.stdout).unwrap();
            assert_eq!(vars.contains_key(OsStr::new("AGENTGROUP_SHELL_AGY")), expected);
        }
    }

    #[tokio::test]
    async fn agy_shell_passes_model_and_prompt_as_separate_arguments() {
        let environment = CliEnvironment {
            agy_shell: Some("/bin/sh".into()),
            paths: OsString::from("/bin:/usr/bin"),
            env: BTreeMap::new(),
            complete: true,
        };
        let command = environment.command("agy").unwrap();
        let mut args = command.as_std().get_args().skip(1);
        let script = args.next().unwrap().to_str().unwrap();
        let prompt = "'quoted' $(echo text)\nsecond line";
        let output = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!(r#"agy() {{ printf '%s\n' "$@"; }}
{script}"#))
            .args(args)
            .args(["--model", "example/model:high", "--prompt-interactive", prompt])
            .output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, format!("--model\nexample/model:high\n--prompt-interactive\n{prompt}\n").as_bytes());
    }

    #[tokio::test]
    async fn shell_env_script_round_trips_exported_variables() {
        let output = Command::new("/bin/sh")
            .args(["-c", SHELL_ENV_SCRIPT])
            .env("AGENTGROUP_TEST_NO_PROXY", "127.0.0.1,localhost")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(output.status.success());
        let parsed = parse_login_shell_env(&output.stdout).expect("expected parsed env");
        assert_eq!(
            parsed.get(OsStr::new("AGENTGROUP_TEST_NO_PROXY")),
            Some(&OsString::from("127.0.0.1,localhost"))
        );
    }
}
