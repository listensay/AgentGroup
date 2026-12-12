use std::{
    ffi::OsString,
    fs,
    io::{self, BufRead, Read, Write},
    path::{Component, Path, PathBuf},
};

use serde_json::{Value, json};

use crate::database::DbResult;

enum Access {
    Planner,
    Programmer,
    Artist { home: PathBuf, session: PathBuf },
    Tester,
}

// The launcher binds these roots and the member's role before the MCP handshake.
struct ProjectFiles {
    project: PathBuf,
    skills: PathBuf,
    access: Access,
}

impl ProjectFiles {
    fn edit_tool(&self) -> Option<(&'static str, &'static str)> {
        match self.access {
            Access::Programmer => Some(("edit_source", "Edit production source or configuration.")),
            Access::Artist { .. } => {
                Some(("edit_asset", "Edit a text-based visual asset such as SVG."))
            }
            Access::Tester => Some((
                "edit_test",
                "Edit a test, test fixture or test configuration.",
            )),
            Access::Planner => None,
        }
    }

    fn tools(&self) -> Vec<Value> {
        let path = json!({"type":"string","description":"Path relative to the project, or absolute path in the project or member skills directory."});
        let mut tools = vec![
            json!({"name":"list_directory","description":"List files and subdirectories, including the project root (.).","inputSchema":{"type":"object","properties":{"path":path},"required":["path"]}}),
            json!({"name":"read_text","description":"Read UTF-8 source or skill instructions, up to 300 lines starting at the given one-based line.","inputSchema":{"type":"object","properties":{"path":path,"line":{"type":"integer","minimum":1}},"required":["path"]}}),
        ];
        if let Some((name, scope)) = self.edit_tool() {
            tools.push(json!({"name":name,"description":format!("{scope} Replace one exact occurrence. Use an empty before to create a file."),"inputSchema":{"type":"object","properties":{"path":path,"before":{"type":"string"},"after":{"type":"string"}},"required":["path","before","after"]}}));
        }
        if matches!(self.access, Access::Artist { .. }) {
            tools.push(json!({"name":"deliver_asset","description":"Copy a finished visual asset from the artist's workbench or session into the project. Supply its absolute source path and a project-relative destination of the same format.","inputSchema":{"type":"object","properties":{"source":{"type":"string"},"path":path},"required":["source","path"]}}));
        }
        tools
    }

    fn call(&self, name: &str, args: &Value) -> DbResult<String> {
        let string = |key: &str| args[key].as_str().ok_or("缺少文本参数");
        let path = self.project.join(string("path")?);
        if self.edit_tool().is_some_and(|(edit, _)| edit == name) {
            if matches!(self.access, Access::Artist { .. })
                && !matches!(extension(&path).as_str(), "svg" | "gltf")
            {
                return Err("请用 deliver_asset 交付二进制素材".into());
            }
            let target = self.write_target(&path)?;
            return edit_text(&target, string("before")?, string("after")?);
        }
        if name == "deliver_asset"
            && let Access::Artist { home, session } = &self.access
        {
            let source = Path::new(string("source")?).canonicalize()?;
            if !source.is_file()
                || !(source.starts_with(home) || source.starts_with(session))
                || !visual_asset(&source)
                || extension(&source) != extension(&path)
            {
                return Err("请选择当前美术工作台内同格式的素材".into());
            }
            let target = self.write_target(&path)?;
            return publish(&target, fs::File::open(source)?, target.try_exists()?);
        }
        let path = path.canonicalize()?;
        let relative = path
            .strip_prefix(&self.skills)
            .or_else(|_| path.strip_prefix(&self.project))
            .map_err(|_| "路径超出项目和 Bot Skill 目录")?;
        if protected(relative) {
            return Err("路径不属于项目源文件".into());
        }
        match name {
            "list_directory" => {
                let mut names = Vec::new();
                for entry in fs::read_dir(path)? {
                    let entry = entry?;
                    let mut name = entry.file_name().to_string_lossy().into_owned();
                    if protected(Path::new(&name)) {
                        continue;
                    }
                    if entry.file_type()?.is_dir() {
                        name.push('/');
                    }
                    names.push(name);
                }
                names.sort();
                Ok(names.join("\n"))
            }
            "read_text" => {
                if !path.is_file() {
                    return Err("请选择文本文件".into());
                }
                let start = args["line"].as_u64().unwrap_or(1).saturating_sub(1);
                let reader = io::BufReader::new(fs::File::open(path)?);
                let lines = reader
                    .lines()
                    .skip(usize::try_from(start)?)
                    .take(300)
                    .collect::<io::Result<Vec<_>>>()?;
                Ok(lines.join("\n"))
            }
            _ => Err("当前 Bot 没有此工具".into()),
        }
    }

    fn write_target(&self, path: &Path) -> DbResult<PathBuf> {
        let relative = path.strip_prefix(&self.project)?;
        let allowed = match self.access {
            Access::Programmer => {
                !test_file(relative)
                    && !visual_asset(relative)
                    && !matches!(
                        extension(relative).as_str(),
                        "md" | "rst" | "adoc" | "pdf" | "doc" | "docx" | "ppt" | "pptx"
                    )
            }
            Access::Tester => test_file(relative) && !visual_asset(relative),
            Access::Artist { .. } => visual_asset(relative) && !test_file(relative),
            Access::Planner => false,
        };
        if relative.as_os_str().is_empty() || protected(relative) || !allowed {
            return Err("文件不在当前 Bot 的编辑范围内".into());
        }
        let mut target = self.project.clone();
        for component in relative.components() {
            let Component::Normal(part) = component else {
                return Err("项目路径无效".into());
            };
            target.push(part);
            match target.symlink_metadata() {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err("不能通过符号链接修改文件".into());
                }
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => (),
            }
        }
        let parent = target.parent().ok_or("项目路径无效")?;
        fs::create_dir_all(parent)?;
        if !parent.canonicalize()?.starts_with(&self.project) {
            return Err("路径超出项目目录".into());
        }
        Ok(target)
    }
}

fn edit_text(target: &Path, before: &str, after: &str) -> DbResult<String> {
    if !target.try_exists()? {
        if !before.is_empty() {
            return Err("文件不存在".into());
        }
        return publish(target, after.as_bytes(), false);
    }
    if !target.is_file() {
        return Err("请选择文本文件".into());
    }
    let old = fs::read_to_string(target)?;
    if (before.is_empty() && !old.is_empty())
        || (!before.is_empty() && old.matches(before).count() != 1)
    {
        return Err("原文未唯一匹配，请重新读取文件".into());
    }
    publish(target, old.replacen(before, after, 1).as_bytes(), true)
}

fn publish(target: &Path, mut contents: impl Read, replace: bool) -> DbResult<String> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".agentgroup-");
    #[cfg(unix)]
    if !replace {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o666)); // The process umask still applies.
    }
    let mut file = builder.tempfile_in(target.parent().ok_or("项目路径无效")?)?;
    io::copy(&mut contents, &mut file)?;
    if replace {
        file.as_file()
            .set_permissions(target.metadata()?.permissions())?;
        file.persist(target)?;
    } else {
        file.persist_noclobber(target)?;
    }
    Ok("已写入".into())
}

fn protected(path: &Path) -> bool {
    path.components().any(|part| {
        matches!(
            part.as_os_str()
                .to_string_lossy()
                .to_ascii_lowercase()
                .as_str(),
            ".git" | ".claude" | ".codex" | ".gemini" | ".agents"
        )
    })
}

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

fn visual_asset(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "svg"
            | "svgz"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "avif"
            | "ico"
            | "icns"
            | "ai"
            | "psd"
            | "bmp"
            | "tif"
            | "tiff"
            | "sketch"
            | "heic"
            | "blend"
            | "gltf"
            | "glb"
            | "fbx"
    )
}

fn test_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    path.components().any(|part| {
        matches!(
            part.as_os_str()
                .to_string_lossy()
                .to_ascii_lowercase()
                .as_str(),
            "tests"
                | "test"
                | "__tests__"
                | "spec"
                | "specs"
                | "e2e"
                | "cypress"
                | "__snapshots__"
                | "__mocks__"
        )
    }) || matches!(
        name.as_str(),
        "conftest.py" | "pytest.ini" | "tests.rs" | "test.rs"
    ) || name.starts_with("test_")
        || name.starts_with("jest.config.")
        || name.starts_with("vitest.config.")
        || name.starts_with("playwright.config.")
        || name.contains(".test.")
        || name.contains(".spec.")
        || ["_test", "_tests", "_spec", "Test", "Tests", "Spec"]
            .iter()
            .any(|suffix| stem.ends_with(*suffix))
}

pub(crate) fn serve(mut args: impl Iterator<Item = OsString>) -> DbResult<()> {
    let role = args.next().ok_or("缺少 Bot 标识")?;
    let project = PathBuf::from(args.next().ok_or("缺少项目目录")?).canonicalize()?;
    let skills = PathBuf::from(args.next().ok_or("缺少 Skill 目录")?).canonicalize()?;
    let files = ProjectFiles {
        project,
        skills,
        access: match role.to_str() {
            Some("planner") => Access::Planner,
            Some("programmer") => Access::Programmer,
            Some("tester") => Access::Tester,
            Some("artist") => Access::Artist {
                home: PathBuf::from(args.next().ok_or("缺少工作台目录")?).canonicalize()?,
                session: PathBuf::from(args.next().ok_or("缺少会话目录")?).canonicalize()?,
            },
            _ => return Err("Bot 标识无效".into()),
        },
    };
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let request: Value = match serde_json::from_str(&line?) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let Some(id) = request.get("id") else {
            continue;
        };
        let params = &request["params"];
        let result = match request["method"].as_str() {
            Some("initialize") => {
                let version = match params["protocolVersion"].as_str() {
                    Some(v @ ("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25")) => v,
                    _ => "2025-11-25",
                };
                json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"agentgroup_files","version":env!("CARGO_PKG_VERSION")}})
            }
            Some("ping") => json!({}),
            Some("tools/list") => json!({"tools":files.tools()}),
            Some("tools/call") => {
                match files.call(params["name"].as_str().unwrap_or(""), &params["arguments"]) {
                    Ok(text) => json!({"content":[{"type":"text","text":text}]}),
                    Err(error) => {
                        json!({"isError":true,"content":[{"type":"text","text":error.to_string()}]})
                    }
                }
            }
            _ => {
                writeln!(
                    out,
                    "{}",
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})
                )?;
                out.flush()?;
                continue;
            }
        };
        writeln!(out, "{}", json!({"jsonrpc":"2.0","id":id,"result":result}))?;
        out.flush()?;
    }
    Ok(())
}
