# AgentGroup

AgentGroup 是一款桌面 AI 群聊应用。每个项目关联一个本机目录，群组成员通过绑定的 CLI 在该目录中处理消息。Rust 后端将项目、成员、群组、消息、草稿和回复队列保存在应用数据目录的 `workspace.sqlite3` 中。

## 功能特性

| 功能 | 使用方式 |
| --- | --- |
| 项目与群组 | 选择本机目录创建项目，在项目下填写需求创建群组。群助手AI 自动生成群名，支持搜索、编辑、删除和群组置顶 |
| AI 成员 | 新增成员，设置名称和角色，绑定 Codex CLI、Claude Code CLI 或 Agy CLI，可选择本机 CLI 提供的模型 |
| 群聊 | 需求先交给策划，按需派发给其他成员，仅已派发的成员进入回复队列。使用 `@成员名称` 可指定回复者和派发任务，提及以标签显示。草稿按群组保存 |
| 回复队列 | 成员加载状态显示在名字下方，支持重试或移除失败任务 |
| CLI 终端 | 在成员聊天气泡中操作 CLI，保留终端颜色、代码和 diff 高亮，支持输入与停止执行。执行失败后停止本次请求的后续任务 |
| 设置 | 切换浅色或深色主题，检测本机 CLI 的安装状态 |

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

1. 打开「AI 成员」，配置默认成员的 CLI，或新增成员。
2. 新建项目，选择要由 CLI 处理的项目目录。
3. 在项目下填写需求创建群组。需求作为首条消息发送，并作为临时群名；群助手AI 完成命名后自动更新群名。可通过编辑群组调整名称和成员。

## 构建

```sh
npm run build
```

当前平台的桌面应用和安装包输出到 `src-tauri/target/release/bundle/`。

## 开发入口

| 路径 | 内容 |
| --- | --- |
| `src/components/chat/` | 项目导航、成员管理和对话界面 |
| `src/lib/workspace.ts` | 桌面 IPC、工作区刷新与草稿保存 |
| `src/components/ui/`、`src/index.css` | 界面组件、Tailwind 入口与主题变量 |
| `src-tauri/src/schema.sql`、`src-tauri/src/database.rs` | SQLite 表结构和工作区读写 |
| `src-tauri/src/replies.rs`、`src-tauri/src/environment.rs` | 回复调度、CLI 执行、环境与模型检测 |
| `src-tauri/tauri.conf.json` | 桌面窗口与打包配置 |
