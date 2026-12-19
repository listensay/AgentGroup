English | [简体中文](README.zh-CN.md)

# AgentGroup

A desktop group chat app that brings multiple local AI CLIs (Codex, Claude Code, Agy) together to collaborate. Each project maps to a local directory, and bots in a group can read and edit it, dispatch tasks to each other, and work in parallel across separate Git worktrees.

## Screenshots

![Multi-bot collaboration and Git worktree chat](docs/screenshots/collaboration-chat.png)

| Git Diff Review | Live CLI Terminal |
| --- | --- |
| ![Git diff review](docs/screenshots/git-diff-review.png) | ![Live CLI terminal](docs/screenshots/cli-terminal.png) |

![Bot directory](docs/screenshots/bot-directory.png)

## Features

| Feature | Description |
| --- | --- |
| Projects & Groups | Create projects linked to local directories and spin up groups inside them. Bind each group to the main directory or a Git worktree (new or existing), with auto-generated group names, search, edit, pin, and delete |
| Multi-Bot Collaboration | Mention bots with `@name` to direct replies. Built-in and custom bots dispatch tasks to one another by role, reuse CLI sessions, auto-summarize long context, and support multi-round rework and review |
| Queue & Recovery | Read-only tasks run concurrently in the same directory; separate worktrees run in parallel. After a restart, locate interrupted tasks in the sidebar to resume or rerun them |
| Auto Retry | Transient network failures, upstream errors, and rate limits retry automatically up to 3 times, with options to retry immediately or cancel while waiting |
| Live CLI Terminal | Embedded terminal inside chat bubbles with full colors and syntax highlighting, direct stdin input, and one-click stop |
| Git Diff Review | Sidebar lists the current branch and changed files; click any file to open a diff dialog with syntax highlighting, copy diff, open file, and quote into chat |
| Bot Management | Configure bot names, avatars (100 built-in), roles, bound CLIs, and models, with enable/disable toggles |
| Auto Updates | Checks GitHub Releases periodically, downloads, verifies, and installs updates in one click, with a built-in changelog viewer |

## Tech Stack

| Layer | Technologies |
| --- | --- |
| Desktop | Tauri 2, Rust, Tokio |
| Storage | SQLite, rusqlite |
| Terminal | xterm.js, portable-pty |
| Frontend | React, TypeScript, Tailwind CSS 4, shadcn/ui, Radix UI, cmdk, Lucide |
| Build | Vite, npm, Cargo |

## Prerequisites

- Node.js 22.12+, npm, and Rust stable
- Platform Tauri dependencies: Xcode Command Line Tools on macOS, Microsoft C++ Build Tools and WebView2 on Windows, WebKitGTK and related libraries on Linux (see the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/))
- At least one supported CLI installed and signed in locally (Codex CLI, Claude Code CLI, or Agy CLI)

## Development

```sh
npm ci
npm run dev
```

The dev build runs as `AgentGroup Dev` with a separate data directory so it won't interfere with the installed app.

Quick start:

1. Open **Bot Management** and configure the CLI and model for the default bots, or add your own.
2. Create a project pointing to a local repository or folder.
3. Create a group under the project and enter a prompt; it goes to the planner bot by default, or use `@` to mention specific bots.

## Build

```sh
npm run build
```

Installers are written to `src-tauri/target/release/bundle/`.

## License

[MIT](LICENSE)
