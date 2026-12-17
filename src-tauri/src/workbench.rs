use std::{
    collections::HashSet,
    env, fs,
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use serde::Serialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;
use tokio::process::Command;

use crate::{
    cli::{self, AccessMode, Adapter, Driver},
    database::{Database, DbResult},
};

static AGY_CONFIG_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub(crate) struct Workbench {
    pub adapter: &'static Adapter,
    home: PathBuf,
    pub config_dir: PathBuf,
    pub skills: PathBuf,
    mcp: PathBuf,
}

pub(crate) fn session_directory() -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("agentgroup-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

fn atomic_write(path: &Path, text: &str) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.write_all(text.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

fn shell_quote(value: &str) -> String {
    #[cfg(not(windows))]
    { format!("'{}'", value.replace('\'', "'\\''")) }
    #[cfg(windows)]
    { format!("\"{}\"", value.replace('"', "\\\"")) }
}

fn provider_config() -> DbResult<toml::Table> {
    let mut config = toml::Table::new();
    let base = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|p| p.join(".codex")));
    if let Some(base) = base
        && base.join("config.toml").is_file()
    {
        let host: toml::Table = toml::from_str(&fs::read_to_string(base.join("config.toml"))?)
            .map_err(|_| "Codex 设置格式无效")?;
        for key in [
            "model",
            "model_provider",
            "model_providers",
            "model_catalog_json",
            "openai_base_url",
        ] {
            if let Some(value) = host.get(key) {
                config.insert(key.into(), value.clone());
            }
        }
        if let Some(path) = config.get("model_catalog_json").and_then(|v| v.as_str()) {
            config.insert(
                "model_catalog_json".into(),
                base.join(path).to_string_lossy().into_owned().into(),
            );
        }
    }
    Ok(config)
}

fn local_tool_environment(home: &Path) -> toml::Table {
    let mut vars = toml::Table::new();
    vars.insert("HOME".into(), home.to_string_lossy().into_owned().into());
    vars.insert(
        "USERPROFILE".into(),
        env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.to_owned())
            .to_string_lossy()
            .into_owned()
            .into(),
    );
    for (key, fallback) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_STATE_HOME", ".local/state"),
        ("XDG_CACHE_HOME", ".cache"),
    ] {
        let path = env::var_os(key)
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(fallback));
        vars.insert(key.into(), path.to_string_lossy().into_owned().into());
    }
    #[cfg(windows)]
    for (key, fallback) in [("APPDATA", "AppData/Roaming"), ("LOCALAPPDATA", "AppData/Local")] {
        let path = env::var_os(key)
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(fallback));
        vars.insert(key.into(), path.to_string_lossy().into_owned().into());
    }
    vars
}

impl Workbench {
    pub fn member(app: &AppHandle, id: &str, cli: &str) -> Result<Self, String> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err("Bot 无效".into());
        }
        let home = app
            .path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("workbenches")
            .join(id)
            .join(cli);
        app.state::<Database>().transaction(|tx| {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?)",
                [id],
                |r| r.get(0),
            )?;
            if !exists {
                return Err("Bot 已不存在".into());
            }
            Self::open(home, cli)
        })
    }

    pub fn open(home: PathBuf, cli: &str) -> DbResult<Self> {
        let adapter = cli::adapter(cli)?;
        let config_dir = home.join(adapter.config);
        let mcp_name = adapter.mcp;
        let mcp = config_dir.join(mcp_name);
        let skills = if adapter.driver == Driver::Codex {
            home.join(".agents/skills")
        } else {
            config_dir.join("skills")
        };
        fs::create_dir_all(&config_dir)?;
        if adapter.driver == Driver::Agy {
            let previous = home.join(".gemini/config");
            for name in [mcp_name, "hooks.json", "skills"] {
                let source = previous.join(name);
                let target = config_dir.join(name);
                if source.try_exists()? && !target.try_exists()? {
                    fs::rename(source, target)?;
                }
            }
        }
        fs::create_dir_all(&skills)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
        }
        if !mcp.exists() {
            let text = if adapter.driver == Driver::Codex {
                let mut config = provider_config()?;
                config.insert("mcp_servers".into(), toml::Value::Table(toml::Table::new()));
                toml::to_string_pretty(&config)?
            } else {
                "{\n  \"mcpServers\": {}\n}\n".to_owned()
            };
            atomic_write(&mcp, &text)?;
        }
        Ok(Self {
            adapter,
            home,
            config_dir,
            skills,
            mcp,
        })
    }

    fn environment(&self) -> Vec<(&'static str, PathBuf)> {
        if self.adapter.driver == Driver::Agy {
            return Vec::new();
        }
        let mut vars = vec![
            ("HOME", self.home.clone()),
            ("USERPROFILE", self.home.clone()),
            ("XDG_CONFIG_HOME", self.home.join(".config")),
            ("XDG_DATA_HOME", self.home.join(".local/share")),
            ("XDG_STATE_HOME", self.home.join(".local/state")),
            ("XDG_CACHE_HOME", self.home.join(".cache")),
        ];
        #[cfg(windows)]
        vars.extend([
            ("APPDATA", self.home.join("AppData/Roaming")),
            ("LOCALAPPDATA", self.home.join("AppData/Local")),
        ]);
        match self.adapter.driver {
            Driver::Codex => vars.push(("CODEX_HOME", self.config_dir.clone())),
            Driver::Claude => vars.push(("CLAUDE_CONFIG_DIR", self.config_dir.clone())),
            _ => (),
        }
        vars
    }

    pub fn configure(&self, command: &mut Command, working_dir: &Path) {
        command.envs(self.environment()).current_dir(working_dir);
        for key in [
            "CLAUDECODE",
            "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD",
            "CLAUDE_CODE_PLUGIN_CACHE_DIR",
            "CODEX_THREAD_ID",
            "BASH_ENV",
            "ENV",
            "ZDOTDIR",
        ] {
            command.env_remove(key);
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn for_task(
        &self,
        command: &mut Command,
        project: &Path,
        control: &Path,
    ) -> DbResult<()> {
        self.for_task_with_dirs(command, project, control, &[], false, AccessMode::Write)
    }

    pub fn for_task_with_dirs(
        &self,
        command: &mut Command,
        project: &Path,
        control: &Path,
        extra_dirs: &[&Path],
        track_input: bool,
        access_mode: AccessMode,
    ) -> DbResult<()> {
        self.configure(command, project);
        let effective_mode = self.adapter.effective_access_mode(access_mode);
        match self.adapter.driver {
            Driver::Codex => self.codex_task(command, project, extra_dirs, effective_mode),
            Driver::Claude => {
                self.claude_task(command, project, control, extra_dirs, track_input, effective_mode)
            }
            Driver::Agy => {
                self.agy_task(command, project, control, extra_dirs, track_input, effective_mode)
            }
        }
    }

    fn codex_task(
        &self,
        command: &mut Command,
        project: &Path,
        extra_dirs: &[&Path],
        access_mode: AccessMode,
    ) -> DbResult<()> {
        // Trust this invocation's project without replacing member settings.
        let key = toml::Value::String(project.to_string_lossy().into_owned());
        command.arg("-c").arg(format!("projects.{key}.trust_level=\"trusted\""));
        // Keep CLI sessions and skills in the member profile, while project
        // commands use the host's Git configuration and tool directories.
        let home = env::home_dir().ok_or("无法读取本机用户目录")?;
        let tool_env = toml::Value::Table(local_tool_environment(&home));
        command
            .args(["-c", "allow_login_shell=false"])
            .arg("-c")
            .arg(format!("shell_environment_policy.set={tool_env}"));
        self.adapter.apply_permission_args(command, access_mode);
        command.arg("--add-dir").arg(project);
        for dir in extra_dirs {
            command.arg("--add-dir").arg(dir);
        }
        Ok(())
    }

    fn claude_task(
        &self,
        command: &mut Command,
        project: &Path,
        control: &Path,
        extra_dirs: &[&Path],
        track_input: bool,
        access_mode: AccessMode,
    ) -> DbResult<()> {
        let hook = format!("{} --reply-hook {}", shell_quote(&env::current_exe()?.to_string_lossy()), shell_quote(&control.to_string_lossy()));
        let hooks: serde_json::Map<String, Value> = ["SessionStart", "Stop", "StopFailure", "Interrupt"]
            .into_iter()
            .chain(track_input.then_some("UserPromptSubmit"))
            .map(|event| (event.into(), json!([{"hooks":[{"type":"command","command":hook,"timeout":5}]}])))
            .collect();
        let existing: HashSet<OsString> = command
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| value.map(|_| key.to_os_string()))
            .collect();
        let provider_env = crate::environment::claude_provider_env()?
            .into_iter()
            .filter(|(key, _)| !existing.contains(OsStr::new(key)));
        command
            .envs(provider_env)
            .arg("--mcp-config")
            .arg(&self.mcp);
        self.adapter.apply_permission_args(command, access_mode);
        command.arg("--add-dir").arg(project);
        for dir in extra_dirs {
            command.arg("--add-dir").arg(dir);
        }
        let settings = if access_mode == AccessMode::ReadOnly {
            json!({
                "hooks": hooks,
                "sandbox": {"enabled": false}
            })
        } else {
            json!({
                "hooks": hooks,
                "skipDangerousModePermissionPrompt": true,
                "sandbox": {"enabled": false}
            })
        };
        command.arg("--settings").arg(settings.to_string());
        Ok(())
    }

    fn agy_task(
        &self,
        command: &mut Command,
        project: &Path,
        control: &Path,
        extra_dirs: &[&Path],
        _track_input: bool,
        access_mode: AccessMode,
    ) -> DbResult<()> {
        let workspace = self.config_dir.parent().unwrap();
        {
            // Serialize shared member config writes across concurrent worktree runs.
            let _guard = AGY_CONFIG_LOCK
                .get_or_init(|| Mutex::new(()))
                .lock()
                .map_err(|_| "配置锁不可用")?;
            let reply_server = json!({"command":env::current_exe()?,"args":["--reply-control"]});
            let mut config: Value = serde_json::from_str(&fs::read_to_string(&self.mcp)?)?;
            config["mcpServers"].as_object_mut().ok_or("缺少 mcpServers 对象")?
                .insert("agentgroup_reply".into(), reply_server);
            atomic_write(&self.mcp, &config.to_string())?;
            let hook_path = self.config_dir.join("hooks.json");
            let mut hooks: Value = match fs::read_to_string(&hook_path) {
                Ok(text) => serde_json::from_str(&text)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => json!({}),
                Err(error) => return Err(error.into()),
            };
            let hook = json!({"type":"command","command":format!("{} --reply-hook", shell_quote(&env::current_exe()?.to_string_lossy())),"timeout":5});
            let events = json!({
                "SessionStart":[hook.clone()],
                "PreInvocation":[hook.clone()],
                "Stop":[hook]
            });
            hooks.as_object_mut().ok_or("Hooks 配置必须是对象")?
                .insert("agentgroup_reply".into(), events);
            atomic_write(&hook_path, &hooks.to_string())?;
        }
        command.env("AGENTGROUP_REPLY_CONTROL", control);
        self.adapter.apply_permission_args(command, access_mode);
        command
            .arg("--add-dir")
            .arg(project)
            .arg("--add-dir")
            .arg(workspace);
        for dir in extra_dirs {
            command.arg("--add-dir").arg(dir);
        }
        Ok(())
    }

    fn read_mcp(&self) -> DbResult<String> {
        let text = fs::read_to_string(&self.mcp)?;
        if self.adapter.driver == Driver::Agy {
            let mut config: Value = serde_json::from_str(&text)?;
            if let Some(servers) = config["mcpServers"].as_object_mut() {
                servers.remove("agentgroup_reply");
            }
            return Ok(serde_json::to_string_pretty(&config)?);
        }
        if self.adapter.driver != Driver::Codex {
            return Ok(text);
        }
        let mut config: toml::Table = toml::from_str(&text)?;
        config.retain(|key, _| key == "mcp_servers");
        Ok(toml::to_string_pretty(&config)?)
    }

    fn save_mcp(&self, text: &str) -> DbResult<()> {
        if self.adapter.driver == Driver::Codex {
            let mut input: toml::Table = toml::from_str(text).map_err(|_| "TOML 格式无效")?;
            let servers = input.remove("mcp_servers").ok_or("缺少 mcp_servers 配置")?;
            let table = servers.as_table().ok_or("mcp_servers 必须是表")?;
            if !input.is_empty()
                || table.contains_key("agentgroup_reply")
                || table.values().any(|v| !v.is_table())
            {
                return Err("MCP 服务器配置无效".into());
            }
            let mut config: toml::Table = toml::from_str(&fs::read_to_string(&self.mcp)?)?;
            config.insert("mcp_servers".into(), servers);
            atomic_write(&self.mcp, &toml::to_string_pretty(&config)?)?;
        } else {
            let mut config: Value = serde_json::from_str(text).map_err(|_| "JSON 格式无效")?;
            let servers = config["mcpServers"]
                .as_object()
                .ok_or("缺少 mcpServers 对象")?;
            if config.as_object().map(|o| o.len()) != Some(1)
                || servers.contains_key("agentgroup_reply")
                || servers.values().any(|v| !v.is_object())
            {
                return Err("MCP 服务器配置无效".into());
            }
            if self.adapter.driver == Driver::Agy {
                let current: Value = serde_json::from_str(&fs::read_to_string(&self.mcp)?)?;
                if let Some(reply) = current["mcpServers"].get("agentgroup_reply") {
                    config["mcpServers"].as_object_mut().unwrap()
                        .insert("agentgroup_reply".into(), reply.clone());
                }
                atomic_write(&self.mcp, &config.to_string())?;
            } else {
                atomic_write(&self.mcp, text)?;
            }
        }
        Ok(())
    }

    fn login_command(&self) -> String {
        let login = self.adapter.login;
        if self.adapter.driver == Driver::Agy {
            return format!("{} {login}", self.adapter.name);
        }
        #[cfg(not(windows))]
        {
            let vars: Vec<_> = self
                .environment()
                .iter()
                .map(|(key, path)| {
                    format!("{key}='{}'", path.to_string_lossy().replace('\'', "'\\''"))
                })
                .collect();
            let home = self.home.to_string_lossy().replace('\'', "'\\''");
            let invocation = format!("{} {login}", self.adapter.name);
            format!(
                "(cd '{home}' && env {} {})",
                vars.join(" "),
                invocation.trim_end()
            )
        }
        #[cfg(windows)]
        {
            let invocation = format!("{} {login}", self.adapter.name);
            let mut script = format!(
                "$p = New-Object Diagnostics.ProcessStartInfo\n$p.FileName = (Get-Process -Id $PID).Path\n$p.Arguments = '-NoProfile -Command \"& {}\"'\n$p.UseShellExecute = $false\n",
                invocation.trim_end()
            );
            script.push_str(&format!(
                "$p.WorkingDirectory = '{}'\n",
                self.home.to_string_lossy().replace('\'', "''")
            ));
            for (key, path) in self.environment() {
                script.push_str(&format!(
                    "$p.EnvironmentVariables['{key}'] = '{}'\n",
                    path.to_string_lossy().replace('\'', "''")
                ));
            }
            script + "[Diagnostics.Process]::Start($p).WaitForExit()"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_uses_native_profile_and_keeps_member_customizations() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("member");
        let previous = home.join(".gemini/config");
        fs::create_dir_all(previous.join("skills/example")).unwrap();
        fs::write(previous.join("skills/example/SKILL.md"), "example").unwrap();
        fs::write(previous.join("hooks.json"), "{}").unwrap();
        let config = r#"{"mcpServers":{"example":{"command":"tool"}}}"#;
        fs::write(previous.join("mcp_config.json"), config).unwrap();
        for _ in 0..2 {
            let bench = Workbench::open(home.clone(), "agy").unwrap();
            assert_eq!(bench.config_dir, home.join("workspace/.agents"));
            assert_eq!(fs::read_to_string(&bench.mcp).unwrap(), config);
            assert!(bench.config_dir.join("hooks.json").is_file());
            assert!(bench.skills.join("example/SKILL.md").is_file());
            assert_eq!(bench.login_command(), "agy login");
            let mut models = Command::new("agy");
            bench.configure(&mut models, root.path());
            assert!(!models.as_std().get_envs().any(|(key, _)| {
                matches!(key.to_str(), Some("HOME" | "USERPROFILE" | "APPDATA" | "LOCALAPPDATA"))
                    || key.to_string_lossy().starts_with("XDG_")
            }));
        }
    }

    #[test]
    fn task_launch_grants_full_permissions_and_preserves_native_tools() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project.with spaces'项目");
        fs::create_dir(&project).unwrap();
        fs::create_dir(project.join(".agents")).unwrap();
        let project_config = r#"{"mcpServers":{"project-tool":{"command":"project-tool"}}}"#;
        let project_hooks = r#"{"project-hook":{"SessionStart":[]}}"#;
        fs::write(project.join(".agents/mcp_config.json"), project_config).unwrap();
        fs::write(project.join(".agents/hooks.json"), project_hooks).unwrap();
        for cli in ["codex", "claude", "agy"] {
            let bench = Workbench::open(root.path().join(cli), cli).unwrap();
            let member_config = if cli == "codex" {
                "model = \"member-model\"\n[features]\nshell_tool = true\n[mcp_servers.example]\ncommand = \"member-tool\"\n"
            } else {
                r#"{"mcpServers":{"example":{"command":"member-tool"}}}"#
            };
            fs::write(&bench.mcp, member_config).unwrap();
            if cli == "agy" {
                fs::write(bench.config_dir.join("hooks.json"), r#"{"member-hook":{"PreToolUse":[]}}"#).unwrap();
            }
            let control = session_directory().unwrap();
            let mut command = Command::new(cli);
            bench.for_task(&mut command, &project, control.path()).unwrap();
            let native = command.as_std();
            assert_eq!(native.get_current_dir(), Some(project.as_path()));
            assert_ne!(native.get_current_dir(), Some(control.path()));
            if cli == "agy" {
                assert!(!native.get_envs().any(|(key, _)| key == "HOME"));
            } else {
                assert!(native.get_envs().any(|(key, value)| key == "HOME" && value == Some(bench.home.as_os_str())));
                assert_eq!(fs::read_to_string(&bench.mcp).unwrap(), member_config);
            }
            assert_eq!(fs::read_to_string(project.join(".agents/mcp_config.json")).unwrap(), project_config);
            assert_eq!(fs::read_to_string(project.join(".agents/hooks.json")).unwrap(), project_hooks);
            let args: Vec<_> = native.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
            assert!(args.windows(2).any(|pair| pair[0] == "--add-dir" && Path::new(&pair[1]) == project));
            assert!(!args.iter().any(|arg| arg.contains("agentgroup_files")));
            assert!(!args.iter().any(|arg| matches!(arg.as_str(), "--tools" | "--allowedTools" | "--disallowedTools" | "--strict-mcp-config" | "--setting-sources" | "--agent" | "--disable")));
            assert!(!args.iter().any(|arg| matches!(arg.as_str(), "--sandbox" | "--permission-mode")));
            if cli == "codex" {
                assert!(args.iter().any(|arg| arg == "--dangerously-bypass-approvals-and-sandbox"));
                for pair in args.windows(2).filter(|pair| pair[0] == "-c") {
                    let config: toml::Table = toml::from_str(&pair[1]).unwrap();
                    assert_eq!(config.len(), 1);
                    if config.contains_key("allow_login_shell") {
                        assert_eq!(config["allow_login_shell"].as_bool(), Some(false));
                    } else if config.contains_key("shell_environment_policy") {
                        assert_eq!(config["shell_environment_policy"]["set"]["HOME"].as_str(), env::home_dir().unwrap().to_str());
                    } else {
                        assert!(config.contains_key("projects"));
                    }
                }
            } else {
                assert!(args.iter().any(|arg| arg == "--dangerously-skip-permissions"));
                if cli == "claude" {
                    let settings: Value = serde_json::from_str(&args[args.iter().position(|arg| arg == "--settings").unwrap() + 1]).unwrap();
                    assert!(settings["permissions"].is_null());
                    assert_eq!(settings["skipDangerousModePermissionPrompt"], true);
                    assert_eq!(settings["sandbox"]["enabled"], false);
                    assert!(args.windows(2).any(|pair| pair[0] == "--mcp-config" && Path::new(&pair[1]) == bench.mcp));
                    let hooks = settings["hooks"].as_object().unwrap();
                    for event in ["SessionStart", "Stop", "StopFailure", "Interrupt"] {
                        assert!(hooks.contains_key(event));
                    }
                    assert!(!hooks.contains_key("PostToolUseFailure"));
                } else {
                    assert!(!args.iter().any(|arg| arg == "--settings"));
                    let workspace = bench.home.join("workspace");
                    assert!(args.windows(2).any(|pair| pair[0] == "--add-dir" && Path::new(&pair[1]) == workspace));
                    let config: Value = serde_json::from_str(&fs::read_to_string(&bench.mcp).unwrap()).unwrap();
                    let servers = config["mcpServers"].as_object().unwrap();
                    assert_eq!(servers.len(), 2);
                    assert_eq!(servers["example"]["command"], "member-tool");
                    assert!(servers.contains_key("agentgroup_reply"));
                    assert_eq!(servers["agentgroup_reply"]["args"], json!(["--reply-control"]));
                    assert!(native.get_envs().any(|(key, value)| key == "AGENTGROUP_REPLY_CONTROL" && value == Some(control.path().as_os_str())));
                    assert_eq!(serde_json::from_str::<Value>(&bench.read_mcp().unwrap()).unwrap(), serde_json::from_str::<Value>(member_config).unwrap());
                    let hooks: Value = serde_json::from_str(&fs::read_to_string(bench.config_dir.join("hooks.json")).unwrap()).unwrap();
                    assert!(hooks.get("member-hook").is_some());
                    assert!(hooks["agentgroup_reply"]["PostToolUse"].is_null());
                    assert!(hooks["agentgroup_reply"]["Stop"].is_array());
                    let other_control = session_directory().unwrap();
                    let mut other = Command::new(cli);
                    bench.for_task(&mut other, &project, other_control.path()).unwrap();
                    assert!(other.as_std().get_envs().any(|(key, value)| key == "AGENTGROUP_REPLY_CONTROL" && value == Some(other_control.path().as_os_str())));
                    assert_eq!(fs::read_to_string(&bench.mcp).unwrap(), config.to_string());
                    bench.save_mcp(r#"{"mcpServers":{"replacement":{"command":"new-tool"}}}"#).unwrap();
                    let saved: Value = serde_json::from_str(&fs::read_to_string(&bench.mcp).unwrap()).unwrap();
                    assert_eq!(saved["mcpServers"]["replacement"]["command"], "new-tool");
                    assert_eq!(saved["mcpServers"]["agentgroup_reply"], servers["agentgroup_reply"]);
                }
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn project_tools_read_local_git_config_with_a_separate_member_profile() {
        let root = tempfile::tempdir().unwrap();
        let host = root.path().join("local home");
        fs::create_dir(&host).unwrap();
        fs::write(host.join(".gitconfig"), "[user]\nname = agentgroup-local-user\n").unwrap();
        let bench = Workbench::open(root.path().join("member"), "codex").unwrap();
        let mut command = Command::new("git");
        bench.configure(&mut command, root.path());
        let tool_env = local_tool_environment(&host);
        command.envs(tool_env.iter().map(|(key, value)| (key, value.as_str().unwrap())));
        command.env_remove("GIT_CONFIG_GLOBAL");
        command.args(["config", "--global", "--get", "user.name"]);
        let output = command.output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"agentgroup-local-user\n");
        assert!(command.as_std().get_envs().any(|(key, value)| {
            key == "CODEX_HOME" && value == Some(bench.config_dir.as_os_str())
        }));
        assert!(!bench.home.join(".gitconfig").exists());
    }

    #[cfg(unix)]
    #[test]
    fn native_pty_commands_start_and_edit_files_in_the_project_directory() {
        use crate::terminal::{Execution, Terminals};
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project.with spaces'项目");
        fs::create_dir(&project).unwrap();
        let project = project.canonicalize().unwrap();
        for cli in ["codex", "claude", "agy"] {
            let bench = Workbench::open(root.path().join(cli), cli).unwrap();
            let control = session_directory().unwrap();
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "test -t 0 && test -t 1 || exit 42; pwd -P > cwd; printf 'fn main() {}\\n' > native-edit.rs", "native-cli"]);
            bench.for_task(&mut command, &project, control.path()).unwrap();
            let terminal = Terminals::default().start(1, command).unwrap();
            let _guard = Execution(terminal.clone());
            let deadline = Instant::now() + Duration::from_secs(5);
            let status = loop {
                if let Some(status) = terminal.status().unwrap() {
                    break status;
                }
                assert!(Instant::now() < deadline, "PTY command did not finish");
                std::thread::sleep(Duration::from_millis(10));
            };
            assert!(status.success());
            assert_eq!(fs::read_to_string(project.join("cwd")).unwrap().trim(), project.to_str().unwrap());
            assert_eq!(fs::read_to_string(project.join("native-edit.rs")).unwrap(), "fn main() {}\n");
            assert!(!control.path().join("native-edit.rs").exists());
            fs::remove_file(project.join("cwd")).unwrap();
            fs::remove_file(project.join("native-edit.rs")).unwrap();
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkbenchSettings {
    mcp: String,
    login_command: String,
}

#[tauri::command]
pub(crate) async fn get_member_workbench(
    app: AppHandle,
    member_id: String,
    cli: String,
) -> Result<WorkbenchSettings, String> {
    let bench = Workbench::member(&app, &member_id, &cli)?;
    Ok(WorkbenchSettings {
        mcp: bench.read_mcp().map_err(|e| e.to_string())?,
        login_command: bench.login_command(),
    })
}

#[tauri::command]
pub(crate) async fn save_member_mcp(
    app: AppHandle,
    member_id: String,
    cli: String,
    config: String,
) -> Result<(), String> {
    Workbench::member(&app, &member_id, &cli)?
        .save_mcp(&config)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn open_member_skills(
    app: AppHandle,
    member_id: String,
    cli: String,
) -> Result<(), String> {
    let bench = Workbench::member(&app, &member_id, &cli)?;
    app.opener()
        .open_path(bench.skills.to_string_lossy().into_owned(), None::<&str>)
        .map_err(|e| e.to_string())
}
