CREATE TABLE projects (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    path TEXT NOT NULL CHECK (length(trim(path)) > 0),
    collapsed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE agents (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    name TEXT NOT NULL COLLATE NOCASE UNIQUE CHECK (length(trim(name)) > 0),
    role TEXT NOT NULL CHECK (length(trim(role)) > 0),
    cli TEXT NOT NULL DEFAULT 'codex' CHECK (length(trim(cli)) > 0),
    model TEXT,
    avatar INTEGER CHECK (avatar BETWEEN 1 AND 100),
    collapsed INTEGER NOT NULL DEFAULT 1,
    enabled INTEGER NOT NULL DEFAULT 1,
    position INTEGER NOT NULL DEFAULT 0,
    strengths TEXT NOT NULL DEFAULT '[]',
    taboos TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE chat_groups (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    bot_id TEXT REFERENCES agents(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    topic TEXT NOT NULL DEFAULT '',
    draft TEXT NOT NULL DEFAULT '',
    pinned_at INTEGER,
    worktree_path TEXT,
    worktree_branch TEXT,
    worktree_managed INTEGER NOT NULL DEFAULT 0,
    CHECK ((project_id IS NULL) <> (bot_id IS NULL))
);
CREATE INDEX groups_in_project ON chat_groups(project_id);
CREATE INDEX groups_for_bot ON chat_groups(bot_id);
CREATE TABLE group_members (
    group_id TEXT NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    PRIMARY KEY (group_id, agent_id)
);
CREATE TABLE messages (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    group_id TEXT NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
    author_id TEXT REFERENCES agents(id) ON DELETE SET NULL,
    reply_to TEXT REFERENCES messages(id) ON DELETE CASCADE,
    quote_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
    author_name TEXT,
    author_role TEXT,
    author_cli TEXT,
    author_model TEXT,
    author_avatar INTEGER CHECK (author_avatar BETWEEN 1 AND 100),
    text TEXT NOT NULL CHECK (length(trim(text)) > 0),
    at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX messages_in_group ON messages(group_id);
CREATE TABLE message_attachments (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    mime_type TEXT NOT NULL CHECK (length(trim(mime_type)) > 0),
    storage_name TEXT NOT NULL UNIQUE CHECK (length(trim(storage_name)) > 0),
    byte_size INTEGER NOT NULL DEFAULT 0,
    position INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX attachments_in_message ON message_attachments(message_id, position);
CREATE TABLE reply_terminals (
    id INTEGER PRIMARY KEY,
    message_id TEXT NOT NULL UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
    snapshot BLOB NOT NULL,
    byte_size INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE collaborations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    group_id TEXT NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
    request_id TEXT NOT NULL UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
    anchor_message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    coordinator_id TEXT REFERENCES agents(id) ON DELETE SET NULL,
    participants TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'planning' CHECK (status IN ('planning', 'active', 'completed', 'failed', 'cancelled')),
    rework_count INTEGER NOT NULL DEFAULT 0,
    continuation_note TEXT,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX collaborations_in_group ON collaborations(group_id, status);
CREATE TABLE collaboration_tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    collaboration_id INTEGER NOT NULL REFERENCES collaborations(id) ON DELETE CASCADE,
    task_key TEXT NOT NULL,
    agent_id TEXT REFERENCES agents(id) ON DELETE SET NULL,
    agent_name TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    depends_on TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'waiting' CHECK (status IN ('waiting', 'queued', 'running', 'completed', 'failed', 'skipped', 'cancelled')),
    result_message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
    result_summary TEXT,
    error TEXT,
    last_error TEXT,
    attempt INTEGER NOT NULL DEFAULT 0,
    created_by TEXT REFERENCES agents(id) ON DELETE SET NULL,
    position INTEGER NOT NULL DEFAULT 0,
    UNIQUE (collaboration_id, task_key)
);
CREATE INDEX tasks_in_collaboration ON collaboration_tasks(collaboration_id, status, position);
CREATE TABLE reply_jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    group_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    task TEXT,
    status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'running', 'failed')),
    error TEXT,
    session_id TEXT,
    session_dir TEXT,
    session_message_id TEXT,
    retry_count INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER,
    pause_reason TEXT CHECK (pause_reason IN ('interrupted','blocked')),
    collaboration_id INTEGER REFERENCES collaborations(id) ON DELETE CASCADE,
    collaboration_task_id INTEGER REFERENCES collaboration_tasks(id) ON DELETE CASCADE,
    FOREIGN KEY (group_id, agent_id) REFERENCES group_members(group_id, agent_id) ON DELETE CASCADE,
    UNIQUE (message_id, agent_id)
);
CREATE INDEX jobs_in_group ON reply_jobs(group_id, status);
CREATE INDEX jobs_retry_due ON reply_jobs(retry_at) WHERE retry_at IS NOT NULL;
CREATE TABLE group_context_summaries (
    group_id TEXT PRIMARY KEY NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
    summary TEXT NOT NULL DEFAULT '',
    covered_until_rowid INTEGER NOT NULL DEFAULT 0,
    covered_message_count INTEGER NOT NULL DEFAULT 0,
    last_attempted_rowid INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'idle' CHECK (status IN ('idle', 'queued', 'running', 'failed')),
    error TEXT,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE TABLE group_cli_sessions (
    group_id TEXT NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    cli TEXT NOT NULL CHECK (length(trim(cli)) > 0),
    session_id TEXT NOT NULL CHECK (length(trim(session_id)) > 0),
    working_dir TEXT NOT NULL CHECK (length(trim(working_dir)) > 0),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (group_id, agent_id, cli)
);
CREATE INDEX group_cli_sessions_in_group ON group_cli_sessions(group_id);
CREATE TABLE group_naming_jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    group_id TEXT NOT NULL UNIQUE REFERENCES chat_groups(id) ON DELETE CASCADE,
    requirement TEXT NOT NULL CHECK (length(trim(requirement)) > 0),
    status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'running', 'failed')),
    error TEXT
);
CREATE TABLE preferences (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    selected TEXT REFERENCES chat_groups(id) ON DELETE SET NULL,
    dark INTEGER NOT NULL DEFAULT 0,
    imported INTEGER NOT NULL DEFAULT 0
);
INSERT INTO preferences(id) VALUES (1);
PRAGMA user_version = 18;
