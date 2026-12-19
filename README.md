# AgentGroup

把本机多个 AI CLI（Codex、Claude Code、Agy）放进同一个桌面群聊里协作。每个项目绑定一个本机目录，群组内的 Bot 可以直接读写该目录、互相派发任务、在独立 Git Worktree 中并行干活。

## 界面预览

![多 Bot 协作与 Worktree 群聊](docs/screenshots/collaboration-chat.png)

| Git 变更评审 | CLI 实时终端 |
| --- | --- |
| ![Git 变更评审](docs/screenshots/git-diff-review.png) | ![CLI 实时终端](docs/screenshots/cli-terminal.png) |

![Bot管理](docs/screenshots/bot-directory.png)

## 功能特性

| 功能 | 说明 |
| --- | --- |
| 项目与群组 | 关联本机目录创建项目，在项目下建群。支持绑定主目录或 Git Worktree（新建/已有），自动生成群名，支持搜索、编辑、置顶和删除 |
| 多 Bot 协作 | 用 `@Bot名称` 指定回复者，内置和自定义 Bot 可按职责互相派发任务、复用 CLI 会话、自动压缩长上下文，支持多轮返工与复核 |
| 回复队列与恢复 | 同目录支持只读并发，不同 Worktree 可并行执行。应用重启后可在侧栏定位中断任务，选择「继续」或「重新执行」 |
| 自动重试 | 临时网络故障、上游错误或限流时自动重试最多 3 次，等待期间可手动立即重试或停止 |
| CLI 实时终端 | 聊天气泡内嵌终端，保留颜色和代码高亮，支持直接输入和随时终止 |
| Git 变更评审 | 右侧栏展示当前分支与改动文件，点击打开 Diff 弹窗，支持语法高亮、复制 Diff、打开文件和引用到对话 |
| Bot管理 | 配置 Bot 名称、头像（内置 100 个）、职责、绑定的 CLI 及对应模型，支持启用/停用 |
| 自动更新 | 定期检查 GitHub Release 正式版，支持一键下载、校验并重启安装，内置更新记录 |

## 技术栈

| 模块 | 技术 |
| --- | --- |
| 桌面框架 | Tauri 2、Rust、Tokio |
| 数据存储 | SQLite、rusqlite |
| CLI 终端 | xterm.js、portable-pty |
| 前端界面 | React、TypeScript、Tailwind CSS 4、shadcn/ui、Radix UI、cmdk、Lucide |
| 构建工具 | Vite、npm、Cargo |

## 环境要求

- Node.js 22.12+、npm、Rust stable
- 对应平台的 Tauri 依赖：macOS 需 Xcode Command Line Tools，Windows 需 Microsoft C++ Build Tools 和 WebView2，Linux 需 WebKitGTK 等库（见 [Tauri 文档](https://v2.tauri.app/start/prerequisites/)）
- 至少安装并登录一个要绑定的 CLI（Codex CLI、Claude Code CLI 或 Agy CLI）

## 本地运行

```sh
npm ci
npm run dev
```

开发版以 `AgentGroup Dev` 运行，使用独立数据目录，不影响正式版。

上手步骤：

1. 进入「Bot管理」，确认或配置默认 Bot 的 CLI 与模型，按需新增 Bot。
2. 新建项目，选择本机代码目录。
3. 在项目下建群并输入需求；默认交给策划拆解，也可以直接 `@` 指定 Bot。

## 构建

```sh
npm run build
```

安装包输出到 `src-tauri/target/release/bundle/`。

## 发布说明

- 更新记录写在 [`CHANGELOG.md`](CHANGELOG.md)，格式为 `## [X.Y.Z] - YYYY-MM-DD`，最新版本放最前。
- 同步更新 `package.json`、`src-tauri/Cargo.toml`、`src-tauri/tauri.conf.json` 及锁文件版本号后，推送 `vX.Y.Z` 标签即可触发 GitHub Actions 构建 macOS、Windows x64 和 Linux x64 安装包（生成 Release 草稿）。
- 首次发布前，将与 `src-tauri/tauri.conf.json` 中 `plugins.updater.pubkey` 配对的私钥存入 GitHub Actions Secret `TAURI_SIGNING_PRIVATE_KEY`。macOS 默认 ad-hoc 签名；配置 Apple Developer ID 凭据后自动启用正式签名与公证。

## 目录结构

| 路径 | 说明 |
| --- | --- |
| `src/components/chat/` | 侧栏、对话区、Bot管理、协作进度与 Git 变更面板 |
| `src/lib/workspace.ts` | Tauri IPC、工作区状态与草稿同步 |
| `src/components/ui/`、`src/index.css` | 基础组件与主题样式 |
| `src-tauri/src/schema.sql`、`src-tauri/src/database/` | SQLite（`workspace.sqlite3`）表结构与读写 |
| `src-tauri/src/replies/`、`src-tauri/src/worktrees.rs` | 任务调度、会话恢复与 Git Worktree 管理 |
| `src-tauri/src/cli.rs`、`src-tauri/src/environment.rs` | CLI 适配、环境与模型检测 |
| `src-tauri/tauri.conf.json` | 窗口、权限与打包配置 |
