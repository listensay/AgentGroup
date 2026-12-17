# AgentGroup

AgentGroup 是一款桌面 AI 群聊应用。每个项目关联一个本机目录，群组中的 Bot 通过绑定的 CLI 在该目录中处理消息。Rust 后端将项目、Bot、群组、消息、草稿和回复队列保存在应用数据目录的 `workspace.sqlite3` 中。

## 功能特性

| 功能 | 使用方式 |
| --- | --- |
| 项目与群组 | 选择本机目录创建项目，在项目下填写需求创建群组，支持绑定主目录、新建或已有 Git Worktree 工作目录。群助手AI 自动生成群名，支持搜索、编辑、删除和群组置顶 |
| Bot管理 | 新增或编辑 Bot，设置头像、名称和职责，绑定 Codex CLI、Claude Code CLI 或 Agy CLI，可选择本机 CLI 提供的模型。内置 100 个头像，默认 Bot 首次使用时随机分配 |
| 群聊 | 需求默认交给策划，使用 `@Bot名称` 可指定回复者，提及以标签显示；支持为兼容的 CLI 切换只读模式。内置和自定义 Bot 可按群内职责相互派发任务，跨轮复用 CLI 会话并自动摘要长对话历史。草稿按群组保存 |
| 回复队列 | 同一请求中待执行的任务按 Bot 去重，支持多轮返工、复核和查看任务详情。同目录支持只读并发，不同 Worktree 可并行执行，区分排队、执行、等待依赖、等待重试、失败和中断状态，保留已完成的回复和终端记录 |
| 任务恢复 | 在侧栏定位中断任务。原 CLI 会话可用时，选择「继续」接续进度，或确认「重新执行」从头处理当前任务。中断的协作支持补充要求后继续 |
| 自动重试 | 可恢复的任务遇到临时网络故障、上游错误或限流时，最多自动重试 3 次。等待期间可立即重试或停止重试，重启应用后保留重试安排 |
| CLI 终端 | 在 Bot 聊天气泡中操作 CLI，保留终端颜色、代码和 diff 高亮，支持输入与停止执行。执行失败后停止本次请求的后续任务 |
| 设置 | 检测本机 CLI 的安装状态，检查软件更新并查看更新记录 |
| 软件更新 | 启动后及每 6 小时检查 GitHub 正式版本，有更新时在设置菜单显示蓝点。选择「更新并重启」后自动下载、校验签名、安装并重启，支持手动检查和查看更新记录 |

## 技术栈

| 模块 | 技术 |
| --- | --- |
| 桌面应用 | Tauri 2、Rust、Tokio |
| 数据存储 | SQLite、rusqlite |
| CLI 终端 | xterm.js、portable-pty |
| 界面 | React、TypeScript、Tailwind CSS 4、shadcn/ui、Radix UI、cmdk、Lucide |
| 构建 | Vite、npm、Cargo |

## 环境要求

- Node.js 22.12+、npm 和 Rust stable。
- 当前平台的桌面开发依赖。macOS 需要 Xcode Command Line Tools，Windows 需要 Microsoft C++ Build Tools 和 WebView2，Linux 需要 WebKitGTK 等系统库。[Tauri 环境配置](https://v2.tauri.app/start/prerequisites/)
- 使用 AI 回复前，安装要绑定的 CLI，并在本机完成其登录或凭据配置。

## 安装与快速开始

```sh
npm ci
npm run dev
```

开发版以 `AgentGroup Dev` 运行，使用独立的数据目录，可与生产版同时运行。

1. 打开「Bot管理」，配置默认 Bot 的 CLI，或新增 Bot。
2. 新建项目，选择要由 CLI 处理的项目目录。
3. 在项目下填写需求创建群组。默认勾选全部可加入的 Bot，输入 `@` 可从已勾选的 Bot 中指定回复者。需求作为首条消息发送，并作为临时群名；群助手AI 完成命名后自动更新群名。可通过编辑群组调整名称和 Bot，或点击群组右侧的「+」添加 Bot。

## 构建

```sh
npm run build
```

当前平台的桌面应用和安装包输出到 `src-tauri/target/release/bundle/`。

## 版本发布

更新记录统一维护在 [`CHANGELOG.md`](CHANGELOG.md)，版本标题格式为 `## [X.Y.Z] - YYYY-MM-DD`，最新版本放在最前。应用内置该文件，支持离线查看历史记录；GitHub Release 说明从对应版本条目提取。

首次发布前，将与 `src-tauri/tauri.conf.json` 中 `plugins.updater.pubkey` 配对的私钥内容存入 GitHub Actions Secret `TAURI_SIGNING_PRIVATE_KEY`，并妥善备份私钥。发布时保留各平台更新包及其同名 `.sig` 文件。尚未集成自动更新的旧版客户端需手动升级一次。

同步更新 `package.json`、`src-tauri/Cargo.toml` 和 `src-tauri/tauri.conf.json` 的版本号及锁文件后，推送对应的 `vX.Y.Z` 标签。GitHub Actions 会构建 macOS（Apple Silicon、Intel）、Windows x64 和 Linux x64 安装包，并创建 Release 草稿。macOS 默认执行本地 ad-hoc 签名并校验包体签名完整性；如在仓库 Secrets 中配置 Apple Developer ID 签名与公证凭据，工作流会自动启用正式签名与公证。检查安装包后发布 Release，应用即可检测新版本，预发布版本不参与检查。

## 开发入口

| 路径 | 内容 |
| --- | --- |
| `src/components/chat/` | 项目导航、Bot管理和对话界面 |
| `src/lib/workspace.ts` | 桌面 IPC、工作区刷新与草稿保存 |
| `src/components/ui/`、`src/index.css` | 界面组件、Tailwind 入口与主题变量 |
| `src-tauri/src/schema.sql`、`src-tauri/src/database/` | SQLite 表结构和工作区读写 |
| `src-tauri/src/replies/`、`src-tauri/src/worktrees.rs`、`src-tauri/src/cli.rs`、`src-tauri/src/environment.rs` | 回复调度、会话恢复、Worktree 管理、CLI 适配、环境与模型检测 |
| `src-tauri/tauri.conf.json` | 桌面窗口与打包配置 |
