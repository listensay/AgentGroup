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
    cli TEXT NOT NULL CHECK (cli IN ('codex', 'claude', 'agy')),
    model TEXT,
    avatar INTEGER CHECK (avatar BETWEEN 1 AND 100)
);
CREATE TABLE chat_groups (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    topic TEXT NOT NULL DEFAULT '',
    draft TEXT NOT NULL DEFAULT '',
    pinned_at INTEGER
);
CREATE INDEX groups_in_project ON chat_groups(project_id);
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
    author_name TEXT,
    author_role TEXT,
    author_cli TEXT,
    author_model TEXT,
    author_avatar INTEGER CHECK (author_avatar BETWEEN 1 AND 100),
    text TEXT NOT NULL CHECK (length(trim(text)) > 0),
    at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX messages_in_group ON messages(group_id);
CREATE TABLE reply_terminals (
    id INTEGER PRIMARY KEY,
    message_id TEXT NOT NULL UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
    snapshot TEXT NOT NULL
);
CREATE TABLE reply_jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    group_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    task TEXT,
    status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'running', 'failed')),
    error TEXT,
    session_id TEXT,
    FOREIGN KEY (group_id, agent_id) REFERENCES group_members(group_id, agent_id) ON DELETE CASCADE,
    UNIQUE (message_id, agent_id)
);
CREATE INDEX jobs_in_group ON reply_jobs(group_id, status);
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
PRAGMA user_version = 7;
