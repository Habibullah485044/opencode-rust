use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

/// Message part stored as JSON — keeps us fork/branch-ready like OpenCode's sessions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text {
        text: String,
    },
    /// Model chain-of-thought, persisted for replay but NEVER sent back to
    /// the provider (providers reject reasoning roles in history).
    Reasoning {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_id: String,
        output: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub session_id: String,
    pub role: String, // system | user | assistant | tool
    pub parts: Vec<Part>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub parent_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// The project (folder) this chat works in; `None` = an older chat made
    /// before projects existed (it runs in the folder the app started in).
    #[serde(default)]
    pub project_id: Option<String>,
    /// Shown at the top of the sidebar.
    #[serde(default)]
    pub pinned: bool,
    /// Hidden from the sidebar; still in History.
    #[serde(default)]
    pub archived: bool,
}

/// A project: a folder whose chats run their tools, git snapshots and
/// project instructions (AGENTS.md, skills) inside it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// The folder, as given (shown to the user and used as the working dir).
    pub root: String,
    pub created_at: i64,
}

/// One sidebar row: a chat and whether anything was ever said in it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRow {
    #[serde(flatten)]
    pub session: Session,
    pub has_messages: bool,
}

/// The app's database. Cheap to clone: clones share one connection, so a
/// clone can be moved into `spawn_blocking` (see `Db::run`).
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    /// The project new top-level chats are filed under (the folder the app
    /// started in). Child chats (subagents, forks) take their parent's.
    default_project: Arc<Mutex<Option<String>>>,
}

/// Columns of `sessions` in the order `session_from_row` reads them.
const SESSION_COLS: &str = "id,title,parent_id,created_at,updated_at,project_id,pinned,archived";

fn session_from_row(r: &rusqlite::Row) -> rusqlite::Result<Session> {
    Ok(Session {
        id: r.get(0)?,
        title: r.get(1)?,
        parent_id: r.get(2)?,
        created_at: r.get(3)?,
        updated_at: r.get(4)?,
        project_id: r.get(5)?,
        pinned: r.get::<_, i64>(6)? != 0,
        archived: r.get::<_, i64>(7)? != 0,
    })
}

fn project_from_row(r: &rusqlite::Row) -> rusqlite::Result<Project> {
    Ok(Project { id: r.get(0)?, name: r.get(1)?, root: r.get(2)?, created_at: r.get(3)? })
}

/// Column names of `table` (empty when the table does not exist).
fn columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = stmt.query_map([], |r| r.get::<_, String>(1))?;
    Ok(names.collect::<std::result::Result<_, _>>()?)
}

/// The first tables: chats and their messages.
fn migrate_base(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sessions (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            parent_id TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS messages (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            role TEXT NOT NULL,
            parts TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id, created_at);",
    )?;
    Ok(())
}

/// Usage counts and log, prices, missions.
fn migrate_usage_and_missions(conn: &Connection) -> Result<()> {
    conn.execute_batch(USAGE_SCHEMA)?;
    conn.execute_batch(USAGE_LOG_SCHEMA)?;
    conn.execute_batch(MISSION_SCHEMA)?;
    Ok(())
}

/// The schema steps, in order; `PRAGMA user_version` = how many have run.
/// Databases from before `user_version` was used are at 0 and may already
/// be in any later state, so every step checks before it changes anything
/// (IF NOT EXISTS, column lists). A new step goes at the end, never in
/// between.
const MIGRATIONS: &[fn(&Connection) -> Result<()>] =
    &[migrate_base, migrate_approvals, migrate_usage_and_missions, migrate_missions, migrate_projects];

/// "database is locked"/"busy", which SQLite sometimes returns without
/// waiting for `busy_timeout`.
fn sql_locked(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _)
        if matches!(f.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked))
}

fn is_locked(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<rusqlite::Error>().is_some_and(sql_locked))
}

/// Run `f` again (up to ~1 s) while it fails with "database is locked".
fn retry_locked(mut f: impl FnMut() -> rusqlite::Result<()>) -> Result<()> {
    let mut tries = 0;
    loop {
        match f() {
            Err(e) if tries < 50 && sql_locked(&e) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r => return Ok(r?),
        }
    }
}

/// Bring the schema up to date: the steps `user_version` says are missing,
/// all in one `BEGIN IMMEDIATE` transaction, so two processes opening the
/// same file do not both run an ALTER (the second waits, then sees the
/// new version), and a failed step leaves the database as it was.
fn init_schema(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let done: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    for (i, step) in MIGRATIONS.iter().enumerate().skip(done.max(0) as usize) {
        step(&tx).with_context(|| format!("database schema step {}", i + 1))?;
    }
    if (done.max(0) as usize) < MIGRATIONS.len() {
        tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
    }
    tx.commit()?;
    Ok(())
}

/// Projects table, and the project/pin/archive columns on `sessions`
/// (added in place to databases from older builds).
fn migrate_projects(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS projects (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            root TEXT NOT NULL,
            root_key TEXT NOT NULL UNIQUE,
            created_at INTEGER NOT NULL
        );",
    )?;
    let cols = columns(conn, "sessions")?;
    for (col, def) in
        [("project_id", "TEXT"), ("pinned", "INTEGER NOT NULL DEFAULT 0"), ("archived", "INTEGER NOT NULL DEFAULT 0")]
    {
        if !cols.iter().any(|c| c == col) {
            conn.execute_batch(&format!("ALTER TABLE sessions ADD COLUMN {col} {def};"))?;
        }
    }
    Ok(())
}

/// The clock the database uses, for tests that build on it.
#[cfg(test)]
pub fn now_ms_for_tests() -> i64 {
    now_ms()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn new_id(prefix: &str) -> String {
    use std::hash::{BuildHasher, Hash, Hasher};
    // `RandomState` is seeded randomly per process, so two processes that
    // start in the same instant still get different ids; time plus a counter
    // keeps ids unique inside one process. Ids are unique, not secret.
    static SEED: std::sync::OnceLock<std::collections::hash_map::RandomState> = std::sync::OnceLock::new();
    static CTR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut h = SEED.get_or_init(std::collections::hash_map::RandomState::new).build_hasher();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    nanos.hash(&mut h);
    CTR.fetch_add(1, std::sync::atomic::Ordering::Relaxed).hash(&mut h);
    format!("{prefix}_{:016x}", h.finish())
}

/// Approvals table (S-07): one row per (workspace, tool, pattern).
const APPROVALS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS approvals (
    id TEXT PRIMARY KEY,
    workspace TEXT NOT NULL,
    tool TEXT NOT NULL,
    pattern TEXT NOT NULL,
    scope TEXT NOT NULL,   -- 'once' | 'session'
    created_at INTEGER NOT NULL,
    UNIQUE (workspace, tool, pattern)
);";

/// The `deep` column on `missions` (added in place to databases from
/// older builds, which only have goal/status).
fn migrate_missions(conn: &Connection) -> Result<()> {
    if !columns(conn, "missions")?.iter().any(|c| c == "deep") {
        conn.execute_batch("ALTER TABLE missions ADD COLUMN deep INTEGER NOT NULL DEFAULT 0;")?;
    }
    Ok(())
}

/// Provider token counts, one row per session per UTC day (`/usage`).
/// `session_id` is "" for model calls outside a chat (planning, edits).
/// Missions: one per chat (a new one replaces the old), and its steps in
/// order. A step's `result` is its receipt: what the worker said it did,
/// the files it changed and what the checks said.
const MISSION_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS missions (
    session_id TEXT PRIMARY KEY,
    goal TEXT NOT NULL,
    status TEXT NOT NULL,
    deep INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS mission_steps (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    pos REAL NOT NULL,
    title TEXT NOT NULL,
    status TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    result TEXT NOT NULL DEFAULT '',
    child_id TEXT
);
CREATE INDEX IF NOT EXISTS idx_mission_steps ON mission_steps(session_id, pos);";

/// A chat's mission.
#[derive(Debug, Clone, PartialEq)]
pub struct Mission {
    pub goal: String,
    /// planning, running, paused, done, stopped
    pub status: String,
    /// every step runs as a Deep run (`/mission --deep`); kept so
    /// `/mission resume` carries on the same way the mission started.
    pub deep: bool,
    pub steps: Vec<MissionStep>,
}

/// One step of a mission.
#[derive(Debug, Clone, PartialEq)]
pub struct MissionStep {
    pub id: i64,
    pub title: String,
    /// pending, working, done, failed
    pub status: String,
    pub attempts: i64,
    pub result: String,
    pub child_id: Option<String>,
}

const USAGE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS usage (
    session_id TEXT NOT NULL,
    day INTEGER NOT NULL,
    requests INTEGER NOT NULL DEFAULT 0,
    input INTEGER NOT NULL DEFAULT 0,
    cached INTEGER NOT NULL DEFAULT 0,
    cache_write INTEGER NOT NULL DEFAULT 0,
    output INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (session_id, day)
);";

/// One row per model request, for the usage dashboard: which chat, which
/// model and what for (chat, spec, final check, review…). `input` includes
/// `cached`. Prices are per 1M tokens in the user's currency (US$ by default).
const USAGE_LOG_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS usage_log (
    id INTEGER PRIMARY KEY,
    ts INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    model TEXT NOT NULL,
    purpose TEXT NOT NULL,
    input INTEGER NOT NULL,
    cached INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    output INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS usage_log_ts ON usage_log (ts);
CREATE TABLE IF NOT EXISTS prices (
    model TEXT PRIMARY KEY,
    input REAL NOT NULL,
    cached REAL NOT NULL,
    output REAL NOT NULL
);";

/// One model request from the log.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageEntry {
    pub ts: i64,
    pub session_id: String,
    pub model: String,
    pub purpose: String,
    pub input: u64,
    pub cached: u64,
    pub cache_write: u64,
    pub output: u64,
}

/// Price of a model per 1M tokens: fresh input, cached input, output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub input: f64,
    pub cached: f64,
    pub output: f64,
}

/// Summed token counts (`/usage`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageTotals {
    pub requests: u64,
    pub input: u64,
    pub cached: u64,
    pub cache_write: u64,
    pub output: u64,
}

/// Bring the approvals table to the S-07 layout. A table from an older
/// build has no `workspace` column: it is renamed to `approvals_unscoped`
/// and never read again, so approvals saved before this change no longer
/// apply anywhere (the user is simply asked again).
fn migrate_approvals(conn: &Connection) -> Result<()> {
    let has_workspace_column = {
        let names = columns(conn, "approvals")?;
        // No rows means the table does not exist yet.
        names.is_empty() || names.iter().any(|n| n == "workspace")
    };
    if !has_workspace_column {
        conn.execute_batch(
            "DROP TABLE IF EXISTS approvals_unscoped;
             ALTER TABLE approvals RENAME TO approvals_unscoped;",
        )?;
    }
    conn.execute_batch(APPROVALS_SCHEMA)?;
    Ok(())
}

/// The key "always allow" approvals are stored under: the workspace's
/// canonical path (symlinks and `..` resolved; lower-case on Windows), so
/// two spellings of one folder share their approvals.
pub fn workspace_key(workspace: &Path) -> String {
    let p = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let s = p.to_string_lossy().into_owned();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let mut conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        // Another process (a second window, the CLI) may hold the write
        // lock for a moment: wait for it instead of failing at once.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Switching a new file to WAL can fail at once with "database is
        // locked" while another process does the same (SQLite skips the
        // busy handler there to avoid a deadlock): retry for a while.
        retry_locked(|| conn.pragma_update(None, "journal_mode", "WAL"))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // SQLite ignores REFERENCES / ON DELETE CASCADE unless this is on.
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut tries = 0;
        loop {
            match init_schema(&mut conn) {
                Err(e) if tries < 50 && is_locked(&e) => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                r => break r.with_context(|| format!("updating {}", path.display()))?,
            }
        }
        Ok(Self::from_conn(conn))
    }

    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory()?;
        // Same rules and schema as the file database.
        conn.pragma_update(None, "foreign_keys", "ON")?;
        init_schema(&mut conn)?;
        Ok(Self::from_conn(conn))
    }

    fn from_conn(conn: Connection) -> Self {
        Self { conn: Arc::new(Mutex::new(conn)), default_project: Arc::new(Mutex::new(None)) }
    }

    /// The connection. A panic while another thread held it does not make
    /// every later call panic too: SQLite rolled back whatever was open.
    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run `f` on a blocking thread with a clone of this database, for
    /// async code: SQLite calls block, and on a tokio worker they hold up
    /// every other task on it.
    pub async fn run<T: Send + 'static>(&self, f: impl FnOnce(&Db) -> Result<T> + Send + 'static) -> Result<T> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || f(&db)).await.context("database task failed")?
    }

    /// A new chat. A child chat (subagent) joins its parent's project; a
    /// top-level chat joins the default project (see `set_default_project`).
    pub fn create_session(&self, title: &str, parent_id: Option<&str>) -> Result<Session> {
        let project = match parent_id {
            Some(p) => self.get_session(p)?.and_then(|s| s.project_id),
            None => self.default_project.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        };
        self.create_session_in(title, parent_id, project.as_deref())
    }

    /// A new chat in a given project (`None` = no project).
    pub fn create_session_in(&self, title: &str, parent_id: Option<&str>, project_id: Option<&str>) -> Result<Session> {
        let now = now_ms();
        let s = Session {
            id: new_id("ses"),
            title: title.to_string(),
            parent_id: parent_id.map(str::to_string),
            created_at: now,
            updated_at: now,
            project_id: project_id.map(str::to_string),
            pinned: false,
            archived: false,
        };
        self.conn().execute(
            "INSERT INTO sessions (id, title, parent_id, created_at, updated_at, project_id)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![s.id, s.title, s.parent_id, s.created_at, s.updated_at, s.project_id],
        )?;
        Ok(s)
    }

    pub fn list_sessions(&self) -> Result<Vec<Session>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!("SELECT {SESSION_COLS} FROM sessions ORDER BY updated_at DESC"))?;
        let rows = stmt.query_map([], session_from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Every chat with whether it has any message (empty chats are hidden
    /// in the sidebar), newest first.
    pub fn list_session_rows(&self) -> Result<Vec<SessionRow>> {
        let conn = self.conn();
        let cols: Vec<String> = SESSION_COLS.split(',').map(|c| format!("s.{c}")).collect();
        let mut stmt = conn.prepare(&format!(
            "SELECT {}, EXISTS(SELECT 1 FROM messages m WHERE m.session_id = s.id)
             FROM sessions s ORDER BY s.updated_at DESC",
            cols.join(",")
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok(SessionRow { session: session_from_row(r)?, has_messages: r.get::<_, i64>(8)? != 0 })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// File new top-level chats under this project from now on.
    pub fn set_default_project(&self, project_id: Option<&str>) {
        *self.default_project.lock().unwrap_or_else(|e| e.into_inner()) = project_id.map(str::to_string);
    }

    /// The project for folder `root` (matched by its canonical path),
    /// created and named after the folder when it is new.
    pub fn upsert_project(&self, root: &Path) -> Result<Project> {
        let key = workspace_key(root);
        let conn = self.conn();
        let found = conn
            .query_row("SELECT id,name,root,created_at FROM projects WHERE root_key=?1", params![key], project_from_row)
            .optional()?;
        if let Some(p) = found {
            return Ok(p);
        }
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| root.display().to_string());
        let p = Project { id: new_id("prj"), name, root: root.display().to_string(), created_at: now_ms() };
        conn.execute(
            "INSERT INTO projects (id, name, root, root_key, created_at) VALUES (?1,?2,?3,?4,?5)",
            params![p.id, p.name, p.root, key, p.created_at],
        )?;
        Ok(p)
    }

    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT id,name,root,created_at FROM projects ORDER BY lower(name)")?;
        let rows = stmt.query_map([], project_from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn get_project(&self, id: &str) -> Result<Option<Project>> {
        let conn = self.conn();
        Ok(conn
            .query_row("SELECT id,name,root,created_at FROM projects WHERE id=?1", params![id], project_from_row)
            .optional()?)
    }

    /// Take a project off the list. Its chats stay, without a project.
    pub fn remove_project(&self, id: &str) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("UPDATE sessions SET project_id=NULL WHERE project_id=?1", params![id])?;
        tx.execute("DELETE FROM projects WHERE id=?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_session_project(&self, id: &str, project_id: Option<&str>) -> Result<()> {
        self.conn().execute("UPDATE sessions SET project_id=?2 WHERE id=?1", params![id, project_id])?;
        Ok(())
    }

    /// File every top-level chat that has no project under `project_id`
    /// (chats made before projects existed). Returns how many moved.
    pub fn adopt_unfiled_sessions(&self, project_id: &str) -> Result<usize> {
        Ok(self.conn().execute(
            "UPDATE sessions SET project_id=?1 WHERE project_id IS NULL AND parent_id IS NULL",
            params![project_id],
        )?)
    }

    pub fn set_session_pinned(&self, id: &str, pinned: bool) -> Result<()> {
        self.conn().execute("UPDATE sessions SET pinned=?2 WHERE id=?1", params![id, pinned as i64])?;
        Ok(())
    }

    /// Archiving also unpins: an archived chat lives only in History.
    pub fn set_session_archived(&self, id: &str, archived: bool) -> Result<()> {
        let sql = if archived {
            "UPDATE sessions SET archived=1, pinned=0 WHERE id=?1"
        } else {
            "UPDATE sessions SET archived=0 WHERE id=?1"
        };
        self.conn().execute(sql, params![id])?;
        Ok(())
    }

    /// Rename a session (the GUI titles chats after their first message).
    pub fn set_session_title(&self, id: &str, title: &str) -> Result<()> {
        self.conn().execute("UPDATE sessions SET title=?2, updated_at=?3 WHERE id=?1", params![id, title, now_ms()])?;
        Ok(())
    }

    /// Start a mission in chat `session_id` with these steps (replaces any
    /// earlier mission of the chat).
    pub fn mission_start(&self, session_id: &str, goal: &str, steps: &[String], deep: bool) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let now = now_ms();
        let deep = deep as i64;
        tx.execute("DELETE FROM mission_steps WHERE session_id=?1", params![session_id])?;
        tx.execute(
            "INSERT INTO missions (session_id, goal, status, deep, created_at, updated_at) VALUES (?1, ?2, 'running', ?4, ?3, ?3)
             ON CONFLICT (session_id) DO UPDATE SET goal=?2, status='running', deep=?4, created_at=?3, updated_at=?3",
            params![session_id, goal, now, deep],
        )?;
        for (i, t) in steps.iter().enumerate() {
            tx.execute(
                "INSERT INTO mission_steps (session_id, pos, title, status) VALUES (?1, ?2, ?3, 'pending')",
                params![session_id, i as f64 + 1.0, t],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The chat's mission with its steps in order, if it has one.
    pub fn mission(&self, session_id: &str) -> Result<Option<Mission>> {
        let conn = self.conn();
        let head = conn
            .query_row("SELECT goal, status, deep FROM missions WHERE session_id=?1", params![session_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })
            .optional()?;
        let Some((goal, status, deep)) = head else { return Ok(None) };
        let mut stmt = conn.prepare(
            "SELECT id, title, status, attempts, result, child_id FROM mission_steps WHERE session_id=?1 ORDER BY pos, id",
        )?;
        let steps = stmt
            .query_map(params![session_id], |r| {
                Ok(MissionStep {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    status: r.get(2)?,
                    attempts: r.get(3)?,
                    result: r.get(4)?,
                    child_id: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(Mission { goal, status, deep: deep != 0, steps }))
    }

    pub fn mission_set_status(&self, session_id: &str, status: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE missions SET status=?2, updated_at=?3 WHERE session_id=?1",
            params![session_id, status, now_ms()],
        )?;
        Ok(())
    }

    /// Save a step's state and receipt.
    pub fn mission_step_update(
        &self,
        id: i64,
        status: &str,
        attempts: i64,
        result: &str,
        child_id: Option<&str>,
    ) -> Result<()> {
        self.conn().execute(
            "UPDATE mission_steps SET status=?2, attempts=?3, result=?4, child_id=COALESCE(?5, child_id) WHERE id=?1",
            params![id, status, attempts, result, child_id],
        )?;
        Ok(())
    }

    /// Insert a new pending step right after step `after`.
    pub fn mission_step_insert_after(&self, session_id: &str, after: i64, title: &str) -> Result<()> {
        let conn = self.conn();
        let pos: f64 = conn.query_row("SELECT pos FROM mission_steps WHERE id=?1", params![after], |r| r.get(0))?;
        let next: Option<f64> = conn
            .query_row(
                "SELECT MIN(pos) FROM mission_steps WHERE session_id=?1 AND pos > ?2",
                params![session_id, pos],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let new_pos = next.map_or(pos + 1.0, |n| (pos + n) / 2.0);
        conn.execute(
            "INSERT INTO mission_steps (session_id, pos, title, status) VALUES (?1, ?2, ?3, 'pending')",
            params![session_id, new_pos, title],
        )?;
        Ok(())
    }

    /// Add one reply's token counts to today's row for `session_id`.
    pub fn add_usage(&self, session_id: &str, u: &crate::provider::Usage) -> Result<()> {
        let day = now_ms() / 86_400_000;
        self.conn().execute(
            "INSERT INTO usage (session_id, day, requests, input, cached, cache_write, output)
             VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6)
             ON CONFLICT (session_id, day) DO UPDATE SET
               requests = requests + 1, input = input + ?3, cached = cached + ?4,
               cache_write = cache_write + ?5, output = output + ?6",
            params![session_id, day, u.input as i64, u.cached as i64, u.cache_write as i64, u.output as i64],
        )?;
        Ok(())
    }

    /// Record one model request: the daily totals and the detailed log.
    pub fn add_usage_entry(
        &self,
        session_id: &str,
        model: &str,
        purpose: &str,
        u: &crate::provider::Usage,
    ) -> Result<()> {
        self.add_usage(session_id, u)?;
        self.conn().execute(
            "INSERT INTO usage_log (ts, session_id, model, purpose, input, cached, cache_write, output)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                now_ms(),
                session_id,
                model,
                purpose,
                u.input as i64,
                u.cached as i64,
                u.cache_write as i64,
                u.output as i64
            ],
        )?;
        Ok(())
    }

    /// Logged requests since `from_ms` (epoch ms), oldest first.
    pub fn usage_log(&self, from_ms: i64) -> Result<Vec<UsageEntry>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT ts, session_id, model, purpose, input, cached, cache_write, output
             FROM usage_log WHERE ts >= ?1 ORDER BY ts, id",
        )?;
        let rows = stmt.query_map(params![from_ms], |r| {
            Ok(UsageEntry {
                ts: r.get(0)?,
                session_id: r.get(1)?,
                model: r.get(2)?,
                purpose: r.get(3)?,
                input: r.get::<_, i64>(4)? as u64,
                cached: r.get::<_, i64>(5)? as u64,
                cache_write: r.get::<_, i64>(6)? as u64,
                output: r.get::<_, i64>(7)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Every model's price (per 1M tokens), by model name.
    pub fn prices(&self) -> Result<std::collections::HashMap<String, Price>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT model, input, cached, output FROM prices")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, Price { input: r.get(1)?, cached: r.get(2)?, output: r.get(3)? }))
        })?;
        Ok(rows.collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?)
    }

    pub fn set_price(&self, model: &str, p: Price) -> Result<()> {
        self.conn().execute(
            "INSERT INTO prices (model, input, cached, output) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (model) DO UPDATE SET input = ?2, cached = ?3, output = ?4",
            params![model, p.input, p.cached, p.output],
        )?;
        Ok(())
    }

    /// Summed usage. `session`: one session or all; `days`: only the last
    /// N UTC days (today included) or all time.
    pub fn usage_totals(&self, session: Option<&str>, days: Option<i64>) -> Result<UsageTotals> {
        let from = days.map(|d| now_ms() / 86_400_000 - (d - 1)).unwrap_or(i64::MIN);
        let conn = self.conn();
        let t = conn.query_row(
            "SELECT COALESCE(SUM(requests),0), COALESCE(SUM(input),0), COALESCE(SUM(cached),0),
                    COALESCE(SUM(cache_write),0), COALESCE(SUM(output),0)
             FROM usage WHERE day >= ?1 AND (?2 IS NULL OR session_id = ?2)",
            params![from, session],
            |r| {
                Ok(UsageTotals {
                    requests: r.get::<_, i64>(0)? as u64,
                    input: r.get::<_, i64>(1)? as u64,
                    cached: r.get::<_, i64>(2)? as u64,
                    cache_write: r.get::<_, i64>(3)? as u64,
                    output: r.get::<_, i64>(4)? as u64,
                })
            },
        )?;
        Ok(t)
    }

    /// New (F-12): delete a session, its messages and its mission in one
    /// transaction (missions have no foreign key, so nothing cascades).
    /// False when the id is unknown.
    pub fn delete_session(&self, id: &str) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM messages WHERE session_id=?1", params![id])?;
        tx.execute("DELETE FROM mission_steps WHERE session_id=?1", params![id])?;
        tx.execute("DELETE FROM missions WHERE session_id=?1", params![id])?;
        let n = tx.execute("DELETE FROM sessions WHERE id=?1", params![id])?;
        tx.commit()?;
        Ok(n > 0)
    }

    pub fn get_session(&self, id: &str) -> Result<Option<Session>> {
        let conn = self.conn();
        let s = conn
            .query_row(&format!("SELECT {SESSION_COLS} FROM sessions WHERE id=?1"), params![id], session_from_row)
            .optional()?;
        Ok(s)
    }

    /// T-151: chat `id` and the chats above it, as (chat, its parent), from
    /// `id` upwards, at most `max` rows, in one query. Empty for an
    /// unknown chat; a parent that is not saved ends the chain.
    pub fn parent_chain(&self, id: &str, max: usize) -> Result<Vec<(String, Option<String>)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "WITH RECURSIVE chain(id, parent_id, depth) AS (
                 SELECT id, parent_id, 1 FROM sessions WHERE id=?1
                 UNION ALL
                 SELECT s.id, s.parent_id, c.depth + 1 FROM sessions s JOIN chain c ON s.id = c.parent_id
                 WHERE c.depth < ?2
             )
             SELECT id, parent_id FROM chain ORDER BY depth",
        )?;
        let rows = stmt.query_map(params![id, max as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn add_message(&self, session_id: &str, role: &str, parts: &[Part]) -> Result<Message> {
        self.insert_message(session_id, role, parts, now_ms())
    }

    /// Insert with an explicit timestamp (used by fork/compaction to preserve order).
    fn insert_message(&self, session_id: &str, role: &str, parts: &[Part], created_at: i64) -> Result<Message> {
        let m = Message {
            id: new_id("msg"),
            session_id: session_id.to_string(),
            role: role.to_string(),
            parts: parts.to_vec(),
            created_at,
        };
        let mut m = m;
        let mut conn = self.conn();
        let json = serde_json::to_string(&m.parts)?;
        // The message and the session's timestamp change together or not at all.
        // IMMEDIATE: this reads before it writes, and a read transaction
        // that must turn into a write while another connection (TodoStore,
        // a second window) wrote meanwhile fails at once with "locked",
        // without waiting on busy_timeout.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Messages are read back ordered by `created_at`: a clock that steps
        // back must not put a tool result before its call. Each message is
        // at least 1 ms after the chat's newest one.
        let last: Option<i64> =
            tx.query_row("SELECT MAX(created_at) FROM messages WHERE session_id=?1", params![m.session_id], |r| {
                r.get(0)
            })?;
        if let Some(last) = last {
            m.created_at = m.created_at.max(last.saturating_add(1));
        }
        tx.execute(
            "INSERT INTO messages (id, session_id, role, parts, created_at) VALUES (?1,?2,?3,?4,?5)",
            params![m.id, m.session_id, m.role, json, m.created_at],
        )?;
        tx.execute(
            "UPDATE sessions SET updated_at=?1 WHERE id=?2",
            params![std::cmp::max(m.created_at, now_ms()), session_id],
        )?;
        tx.commit()?;
        Ok(m)
    }

    /// Fork/branch: copy every message of `id` into a new child session.
    pub fn fork_session(&self, id: &str, title: &str) -> Result<Session> {
        let parent = self.get_session(id)?.with_context(|| format!("no session `{id}`"))?;
        let msgs = self.messages(&parent.id)?;
        let now = now_ms();
        let new = Session {
            id: new_id("ses"),
            title: title.to_string(),
            parent_id: Some(parent.id.clone()),
            created_at: now,
            updated_at: now,
            project_id: parent.project_id.clone(),
            pinned: false,
            archived: false,
        };
        // One transaction: a failed fork leaves no half-copied session.
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO sessions (id, title, parent_id, created_at, updated_at, project_id)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![new.id, new.title, new.parent_id, new.created_at, new.updated_at, new.project_id],
        )?;
        {
            let mut ins =
                tx.prepare("INSERT INTO messages (id, session_id, role, parts, created_at) VALUES (?1,?2,?3,?4,?5)")?;
            for m in &msgs {
                let json = serde_json::to_string(&m.parts)?;
                ins.execute(params![new_id("msg"), new.id, m.role, json, m.created_at])?;
            }
        }
        tx.commit()?;
        Ok(new)
    }

    /// Compaction: delete every message not in `kept_ids` and insert
    /// `summary` as a system message positioned where the removed history
    /// began (timestamp minus 1ms so ordering survives).
    /// Compaction: delete exactly the messages in `summarized_ids` and insert
    /// `summary` as one system message just before the oldest of them
    /// (timestamp minus 1 ms, so it sorts first). Everything happens in one
    /// transaction. Messages that arrived while the summary was being
    /// written are not in `summarized_ids`, so they are kept.
    pub fn replace_with_summary(&self, session_id: &str, summarized_ids: &[String], summary: &str) -> Result<()> {
        let mut conn = self.conn();
        // IMMEDIATE: reads before it writes (see `insert_message`).
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut first_at: Option<i64> = None;
        {
            let mut find = tx.prepare("SELECT created_at FROM messages WHERE id=?1 AND session_id=?2")?;
            let mut del = tx.prepare("DELETE FROM messages WHERE id=?1 AND session_id=?2")?;
            for id in summarized_ids {
                let at: Option<i64> = find.query_row(params![id, session_id], |r| r.get(0)).optional()?;
                if let Some(at) = at {
                    first_at = Some(first_at.map_or(at, |f| f.min(at)));
                    del.execute(params![id, session_id])?;
                }
            }
        }
        let Some(first_at) = first_at else {
            // Nothing left to replace (another compaction ran): change nothing.
            anyhow::bail!("the messages to compact no longer exist — nothing changed");
        };
        let parts = serde_json::to_string(&[Part::Text { text: summary.to_string() }])?;
        tx.execute(
            "INSERT INTO messages (id, session_id, role, parts, created_at) VALUES (?1,?2,'system',?3,?4)",
            params![new_id("msg"), session_id, parts, first_at.saturating_sub(1)],
        )?;
        tx.execute("UPDATE sessions SET updated_at=?1 WHERE id=?2", params![now_ms(), session_id])?;
        tx.commit()?;
        Ok(())
    }

    /// Delete message `from_id` and every later message of the chat (rewind).
    /// Returns how many went.
    pub fn delete_messages_from(&self, session_id: &str, from_id: &str) -> Result<usize> {
        let conn = self.conn();
        let (t, row): (i64, i64) = conn.query_row(
            "SELECT created_at, rowid FROM messages WHERE id=?1 AND session_id=?2",
            params![from_id, session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let n = conn.execute(
            "DELETE FROM messages WHERE session_id=?1 AND (created_at > ?2 OR (created_at = ?2 AND rowid >= ?3))",
            params![session_id, t, row],
        )?;
        Ok(n)
    }

    pub fn messages(&self, session_id: &str) -> Result<Vec<Message>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, role, parts, created_at FROM messages WHERE session_id=?1 ORDER BY created_at, rowid",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            let id: String = r.get(0)?;
            let role: String = r.get(1)?;
            let parts_json: String = r.get(2)?;
            let created_at: i64 = r.get(3)?;
            Ok((id, role, parts_json, created_at))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, role, parts_json, created_at) = row?;
            // A row we cannot read is shown, never silently emptied.
            let parts: Vec<Part> = serde_json::from_str(&parts_json)
                .unwrap_or_else(|e| vec![Part::Text { text: format!("[unreadable message parts: {e}]") }]);
            out.push(Message { id, session_id: session_id.to_string(), role, parts, created_at });
        }
        Ok(out)
    }

    /// Remember an "always allow" answer for one workspace. `workspace` is
    /// [`workspace_key`] of the workspace. Saving the same approval twice
    /// keeps one row (UNIQUE constraint + INSERT OR IGNORE).
    pub fn add_approval(&self, workspace: &str, tool: &str, pattern: &str, scope: &str) -> Result<()> {
        self.conn().execute(
            "INSERT OR IGNORE INTO approvals (id, workspace, tool, pattern, scope, created_at) \
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![new_id("apr"), workspace, tool, pattern, scope, now_ms()],
        )?;
        Ok(())
    }

    /// True when this workspace has an "always allow" for (tool, pattern).
    /// Approvals saved for other workspaces never count.
    pub fn has_approval(&self, workspace: &str, tool: &str, pattern: &str) -> Result<bool> {
        #[cfg(test)]
        APPROVAL_QUERIES.with(|n| n.set(n.get() + 1));
        let conn = self.conn();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM approvals WHERE workspace=?1 AND tool=?2 AND pattern=?3",
            params![workspace, tool, pattern],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// The workspace's "always allow" answers, oldest first (the numbers
    /// `/permissions` shows and `/permissions revoke <n>` takes).
    pub fn list_approvals(&self, workspace: &str) -> Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT tool, pattern FROM approvals WHERE workspace=?1 ORDER BY created_at, rowid")?;
        let rows = stmt.query_map(params![workspace], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Take one "always allow" back. False when it was not saved.
    pub fn remove_approval(&self, workspace: &str, tool: &str, pattern: &str) -> Result<bool> {
        let n = self.conn().execute(
            "DELETE FROM approvals WHERE workspace=?1 AND tool=?2 AND pattern=?3",
            params![workspace, tool, pattern],
        )?;
        Ok(n > 0)
    }

    /// Take back every "always allow" of one workspace; how many there were.
    pub fn clear_approvals(&self, workspace: &str) -> Result<usize> {
        Ok(self.conn().execute("DELETE FROM approvals WHERE workspace=?1", params![workspace])?)
    }

    /// T-146: every "always allow" (tool, pattern) of one workspace, for a
    /// permission check that matches several pairs with one query.
    pub fn approvals(&self, workspace: &str) -> Result<std::collections::HashSet<(String, String)>> {
        #[cfg(test)]
        APPROVAL_QUERIES.with(|n| n.set(n.get() + 1));
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT tool, pattern FROM approvals WHERE workspace=?1")?;
        let rows = stmt.query_map(params![workspace], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}

#[cfg(test)]
thread_local! {
    /// Approval queries on this thread (T-146 tests count them).
    pub static APPROVAL_QUERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod mission_tests {
    use super::*;

    #[test]
    fn missions_keep_steps_in_order_and_take_inserted_steps() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("m", None).unwrap();
        assert!(db.mission(&s.id).unwrap().is_none());
        db.mission_start(&s.id, "ship it", &["one".into(), "two".into()], false).unwrap();
        let m = db.mission(&s.id).unwrap().unwrap();
        assert_eq!((m.goal.as_str(), m.status.as_str()), ("ship it", "running"));
        assert!(!m.deep, "a plain mission is not deep");
        let first = m.steps[0].id;
        db.mission_step_insert_after(&s.id, first, "one and a half").unwrap();
        db.mission_step_update(first, "done", 1, "did one", Some("child1")).unwrap();
        let m = db.mission(&s.id).unwrap().unwrap();
        let titles: Vec<&str> = m.steps.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["one", "one and a half", "two"]);
        assert_eq!((m.steps[0].status.as_str(), m.steps[0].result.as_str()), ("done", "did one"));
        assert_eq!(m.steps[0].child_id.as_deref(), Some("child1"));
        let last = m.steps[2].id;
        db.mission_step_insert_after(&s.id, last, "four").unwrap();
        assert_eq!(db.mission(&s.id).unwrap().unwrap().steps[3].title, "four");
        db.mission_set_status(&s.id, "paused").unwrap();
        assert_eq!(db.mission(&s.id).unwrap().unwrap().status, "paused");
        // A new mission replaces the old one.
        db.mission_start(&s.id, "again", &["x".into()], true).unwrap();
        let m = db.mission(&s.id).unwrap().unwrap();
        assert_eq!(m.steps.len(), 1);
        assert!(m.deep, "the deep flag is kept so resume carries it on");
    }

    /// Deleting a chat takes its mission and steps with it.
    #[test]
    fn deleting_a_session_deletes_its_mission() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("m", None).unwrap();
        let other = db.create_session("keep", None).unwrap();
        db.mission_start(&s.id, "goal", &["a".into(), "b".into()], false).unwrap();
        db.mission_start(&other.id, "other", &["c".into()], false).unwrap();
        assert!(db.delete_session(&s.id).unwrap());
        assert!(db.mission(&s.id).unwrap().is_none());
        let steps: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM mission_steps WHERE session_id=?1", params![s.id], |r| r.get(0))
            .unwrap();
        assert_eq!(steps, 0);
        assert_eq!(db.mission(&other.id).unwrap().unwrap().steps.len(), 1, "other chats keep theirs");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Projects: one row per folder, new chats go to the default project,
    /// children follow their parent, and pin/archive/move/remove work.
    #[test]
    fn projects_and_chat_organization() {
        let db = Db::open_in_memory().unwrap();
        let dir = std::env::temp_dir();
        let p = db.upsert_project(&dir).unwrap();
        assert_eq!(db.upsert_project(&dir).unwrap(), p, "the same folder is one project");
        assert!(db.create_session("loose", None).unwrap().project_id.is_none(), "no default yet");
        db.set_default_project(Some(&p.id));
        let top = db.create_session("top", None).unwrap();
        assert_eq!(top.project_id.as_deref(), Some(p.id.as_str()));
        let child = db.create_session("sub:worker", Some(&top.id)).unwrap();
        assert_eq!(child.project_id, top.project_id, "a subagent works in its parent's project");

        db.add_message(&top.id, "user", &[Part::Text { text: "hi".into() }]).unwrap();
        let rows = db.list_session_rows().unwrap();
        let row = |id: &str| rows.iter().find(|r| r.session.id == id).unwrap().clone();
        assert!(row(&top.id).has_messages && !row(&child.id).has_messages);

        db.set_session_pinned(&top.id, true).unwrap();
        assert!(db.get_session(&top.id).unwrap().unwrap().pinned);
        db.set_session_archived(&top.id, true).unwrap();
        let s = db.get_session(&top.id).unwrap().unwrap();
        assert!(s.archived && !s.pinned, "archiving also unpins");
        db.set_session_project(&top.id, None).unwrap();
        assert!(db.get_session(&top.id).unwrap().unwrap().project_id.is_none());

        let loose = db.create_session_in("loose 2", None, None).unwrap();
        assert!(db.adopt_unfiled_sessions(&p.id).unwrap() >= 2, "both unfiled top-level chats move");
        assert_eq!(db.get_session(&loose.id).unwrap().unwrap().project_id.as_deref(), Some(p.id.as_str()));

        db.remove_project(&p.id).unwrap();
        assert!(db.list_projects().unwrap().is_empty());
        assert!(db.get_session(&child.id).unwrap().unwrap().project_id.is_none(), "chats stay, unfiled");
    }

    /// A database from before the mission `deep` flag gets the column in
    /// place and keeps its missions (old missions resume as non-deep).
    #[test]
    fn old_database_gets_mission_deep_column() {
        let path = std::env::temp_dir().join(format!("ocrs-old-mission-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE missions (session_id TEXT PRIMARY KEY, goal TEXT NOT NULL,
                   status TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 INSERT INTO missions VALUES ('ses_old', 'old goal', 'paused', 1, 2);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let m = db.mission("ses_old").unwrap().unwrap();
        assert_eq!((m.goal.as_str(), m.status.as_str()), ("old goal", "paused"));
        assert!(!m.deep, "old missions resume as non-deep");
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// A database from before projects gets the new columns in place and
    /// keeps its chats.
    #[test]
    fn old_database_gets_project_columns() {
        let path = std::env::temp_dir().join(format!("ocrs-old-db-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL, parent_id TEXT,
                   created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 INSERT INTO sessions VALUES ('ses_old', 'old chat', NULL, 1, 2);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let s = db.get_session("ses_old").unwrap().unwrap();
        assert_eq!(s.title, "old chat");
        assert!(s.project_id.is_none() && !s.pinned && !s.archived);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn session_roundtrip() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("hello", None).unwrap();
        db.add_message(&s.id, "user", &[Part::Text { text: "hi".into() }]).unwrap();
        db.add_message(
            &s.id,
            "assistant",
            &[Part::ToolCall { id: "t1".into(), name: "bash".into(), input: serde_json::json!({"cmd":"ls"}) }],
        )
        .unwrap();
        let msgs = db.messages(&s.id).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        match &msgs[1].parts[0] {
            Part::ToolCall { name, .. } => assert_eq!(name, "bash"),
            _ => panic!("wrong part"),
        }
    }

    #[test]
    fn fork_copies_history_into_child_session() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("orig", None).unwrap();
        db.add_message(&s.id, "user", &[Part::Text { text: "hi".into() }]).unwrap();
        db.add_message(
            &s.id,
            "assistant",
            &[Part::ToolCall { id: "t1".into(), name: "bash".into(), input: serde_json::json!({"command":"ls"}) }],
        )
        .unwrap();
        db.add_message(
            &s.id,
            "tool",
            &[Part::ToolResult { tool_id: "t1".into(), output: "out".into(), is_error: false }],
        )
        .unwrap();

        let fork = db.fork_session(&s.id, "fork").unwrap();
        assert_ne!(fork.id, s.id);
        assert_eq!(fork.parent_id.as_deref(), Some(s.id.as_str()));
        let copy = db.messages(&fork.id).unwrap();
        assert_eq!(copy.len(), 3);
        assert_eq!(copy[0].role, "user");
        assert_eq!(copy[1].role, "assistant");
        assert_eq!(copy[2].role, "tool");
        // Order preserved (equal timestamps fall back to insertion order).
        assert!(copy[0].created_at <= copy[1].created_at);
        // Parent untouched.
        assert_eq!(db.messages(&s.id).unwrap().len(), 3);
        // Fork of a missing session fails.
        assert!(db.fork_session("ses_nope", "x").is_err());
    }

    #[test]
    fn compaction_keeps_tail_and_prepends_summary() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("c", None).unwrap();
        for i in 0..6 {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            db.add_message(&s.id, role, &[Part::Text { text: format!("m{i}") }]).unwrap();
        }
        let all = db.messages(&s.id).unwrap();
        let kept: Vec<String> = all[4..].iter().map(|m| m.id.clone()).collect();
        let summarized: Vec<String> = all[..4].iter().map(|m| m.id.clone()).collect();
        db.replace_with_summary(&s.id, &summarized, "[compacted] summary here").unwrap();

        let after = db.messages(&s.id).unwrap();
        assert_eq!(after.len(), 3);
        assert_eq!(after[0].role, "system");
        assert!(matches!(&after[0].parts[0], Part::Text { text } if text.contains("summary here")));
        // Summary sorts strictly before the kept tail.
        assert!(after[0].created_at < after[1].created_at);
        assert_eq!(after[1].id, kept[0]);
        assert_eq!(after[2].id, kept[1]);
        // Kept messages still readable in full.
        let tail = db.messages(&s.id).unwrap();
        assert!(matches!(&tail[1].parts[0], Part::Text { text } if text == "m4"));
    }

    #[test]
    fn set_session_title_renames_and_reorders() {
        let db = Db::open_in_memory().unwrap();
        let a = db.create_session("first", None).unwrap();
        let b = db.create_session("second", None).unwrap();
        db.set_session_title(&a.id, "renamed").unwrap();
        assert_eq!(db.get_session(&a.id).unwrap().unwrap().title, "renamed");
        // Renaming bumps updated_at, so the renamed chat sorts first.
        let list = db.list_sessions().unwrap();
        assert_eq!(list[0].id, a.id);
        assert_eq!(list[1].id, b.id);
        // Unknown ids are a no-op, not an error.
        db.set_session_title("ses_nope", "x").unwrap();
    }

    #[test]
    fn approvals_and_listing() {
        let db = Db::open_in_memory().unwrap();
        db.create_session("a", None).unwrap();
        db.create_session("b", None).unwrap();
        assert_eq!(db.list_sessions().unwrap().len(), 2);
        db.add_approval("/ws/one", "bash", "git status", "session").unwrap();
        assert!(db.has_approval("/ws/one", "bash", "git status").unwrap());
        assert!(!db.has_approval("/ws/one", "bash", "rm -rf /").unwrap());
    }

    #[test]
    fn approvals_are_scoped_to_one_workspace() {
        let db = Db::open_in_memory().unwrap();
        db.add_approval("/ws/one", "write", "notes.txt", "session").unwrap();
        assert!(db.has_approval("/ws/one", "write", "notes.txt").unwrap());
        assert!(
            !db.has_approval("/ws/two", "write", "notes.txt").unwrap(),
            "another workspace must not inherit the approval"
        );
    }

    #[test]
    fn duplicate_approvals_keep_one_row() {
        let db = Db::open_in_memory().unwrap();
        for _ in 0..3 {
            db.add_approval("/ws/one", "bash", "cargo test", "session").unwrap();
        }
        let n: i64 = db.conn.lock().unwrap().query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn approvals_can_be_listed_and_taken_back_per_workspace() {
        let db = Db::open_in_memory().unwrap();
        db.add_approval("/ws/one", "bash", "git status", "session").unwrap();
        db.add_approval("/ws/one", "write", "notes.txt", "session").unwrap();
        db.add_approval("/ws/two", "bash", "git status", "session").unwrap();
        let list = db.list_approvals("/ws/one").unwrap();
        assert_eq!(list, [("bash".into(), "git status".into()), ("write".into(), "notes.txt".into())]);
        assert!(db.remove_approval("/ws/one", "bash", "git status").unwrap());
        assert!(!db.remove_approval("/ws/one", "bash", "git status").unwrap(), "already gone");
        assert!(!db.has_approval("/ws/one", "bash", "git status").unwrap());
        assert!(db.has_approval("/ws/two", "bash", "git status").unwrap(), "the other folder keeps its own");
        assert_eq!(db.clear_approvals("/ws/one").unwrap(), 1);
        assert!(db.list_approvals("/ws/one").unwrap().is_empty());
        assert_eq!(db.list_approvals("/ws/two").unwrap().len(), 1);
    }

    #[test]
    fn old_unscoped_approvals_stop_applying() {
        let path = std::env::temp_dir().join(format!("ocrs-approvals-{}-{}.db", std::process::id(), now_ms()));
        {
            // A database written by the previous version (no workspace column).
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE approvals (id TEXT PRIMARY KEY, tool TEXT NOT NULL, \
                 pattern TEXT NOT NULL, scope TEXT NOT NULL, created_at INTEGER NOT NULL);
                 INSERT INTO approvals VALUES ('apr_1', 'bash', 'ls', 'session', 0);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert!(!db.has_approval("/any", "bash", "ls").unwrap(), "old grant is not used");
        db.add_approval("/any", "bash", "ls", "session").unwrap();
        assert!(db.has_approval("/any", "bash", "ls").unwrap());
        drop(db);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn compaction_keeps_messages_that_arrive_meanwhile() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("c", None).unwrap();
        for i in 0..4 {
            db.add_message(&s.id, "user", &[Part::Text { text: format!("m{i}") }]).unwrap();
        }
        let summarized: Vec<String> = db.messages(&s.id).unwrap()[..2].iter().map(|m| m.id.clone()).collect();
        // A new message lands while the summary is being written.
        db.add_message(&s.id, "user", &[Part::Text { text: "late".into() }]).unwrap();
        db.replace_with_summary(&s.id, &summarized, "[context compacted] s").unwrap();
        let texts: Vec<String> = db
            .messages(&s.id)
            .unwrap()
            .iter()
            .map(|m| match &m.parts[0] {
                Part::Text { text } => text.clone(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(texts, ["[context compacted] s", "m2", "m3", "late"]);
    }

    #[test]
    fn compaction_of_vanished_messages_changes_nothing() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("c", None).unwrap();
        db.add_message(&s.id, "user", &[Part::Text { text: "hi".into() }]).unwrap();
        assert!(db.replace_with_summary(&s.id, &["msg_gone".to_string()], "x").is_err());
        assert_eq!(db.messages(&s.id).unwrap().len(), 1);
    }

    #[test]
    fn workspace_key_is_the_same_for_two_spellings() {
        let dir = std::env::temp_dir();
        assert_eq!(workspace_key(&dir), workspace_key(&dir.join(".")));
    }

    #[test]
    fn messages_need_an_existing_session() {
        let db = Db::open_in_memory().unwrap();
        let err = db.add_message("ses_missing", "user", &[Part::Text { text: "hi".into() }]);
        assert!(err.is_err(), "foreign keys are enforced");
    }

    #[test]
    fn unreadable_parts_are_shown_not_dropped() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("c", None).unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO messages (id, session_id, role, parts, created_at) VALUES ('m1', ?1, 'user', 'not json', 1)",
                params![s.id],
            )
            .unwrap();
        let msgs = db.messages(&s.id).unwrap();
        assert!(
            matches!(&msgs[0].parts[0], Part::Text { text } if text.starts_with("[unreadable")),
            "{:?}",
            msgs[0].parts
        );
    }

    #[test]
    fn in_memory_schema_matches_the_file_schema() {
        let path = std::env::temp_dir().join(format!("ocrs-schema-{}-{}.db", std::process::id(), now_ms()));
        let file = Db::open(&path).unwrap();
        let mem = Db::open_in_memory().unwrap();
        let sql = |db: &Db| -> String {
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT sql FROM sqlite_master WHERE name='messages'", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(sql(&file), sql(&mem));
        drop(file);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn ids_are_unique_and_well_formed() {
        let ids: std::collections::HashSet<String> = (0..10_000).map(|_| new_id("ses")).collect();
        assert_eq!(ids.len(), 10_000);
        let one = new_id("msg");
        assert!(one.starts_with("msg_") && one.len() == 20, "{one}");
    }
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    fn version(db: &Db) -> i64 {
        db.conn().pragma_query_value(None, "user_version", |r| r.get(0)).unwrap()
    }

    fn temp_db(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("ocrs-{tag}-{}-{}.db", std::process::id(), now_ms()))
    }

    fn remove(path: &std::path::Path) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    /// A database from before `user_version` (version 0, but already with
    /// some later columns) is brought up to date without errors, and opening
    /// it again runs nothing twice.
    #[test]
    fn versioned_migrations_take_any_older_database() {
        let path = temp_db("migrate");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL, parent_id TEXT,
                    created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, pinned INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE missions (session_id TEXT PRIMARY KEY, goal TEXT NOT NULL, status TEXT NOT NULL,
                    created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 INSERT INTO sessions VALUES ('s1','old',NULL,1,1,1);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(version(&db), MIGRATIONS.len() as i64);
        let s = db.get_session("s1").unwrap().unwrap();
        assert!(s.pinned && !s.archived && s.project_id.is_none(), "old row kept, new columns added");
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(version(&db), MIGRATIONS.len() as i64);
        assert_eq!(version(&Db::open_in_memory().unwrap()), MIGRATIONS.len() as i64);
        drop(db);
        remove(&path);
    }

    /// Two connections opening one new file at once both succeed: the
    /// schema steps run once, inside BEGIN IMMEDIATE.
    #[test]
    fn two_processes_opening_at_once_do_not_race_on_alter() {
        let path = temp_db("race");
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || Db::open(&path).map(|_| ()))
            })
            .collect();
        for h in handles {
            h.join().unwrap().unwrap();
        }
        remove(&path);
    }

    /// A clock that steps back does not reorder a chat: each new message
    /// sorts after the newest one.
    #[test]
    fn a_clock_stepping_back_keeps_message_order() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("c", None).unwrap();
        let t = now_ms();
        db.insert_message(&s.id, "assistant", &[Part::Text { text: "call".into() }], t).unwrap();
        // The clock went back 10 s before the tool result was saved.
        db.insert_message(&s.id, "tool", &[Part::Text { text: "result".into() }], t - 10_000).unwrap();
        let roles: Vec<String> = db.messages(&s.id).unwrap().into_iter().map(|m| m.role).collect();
        assert_eq!(roles, ["assistant", "tool"]);
        let msgs = db.messages(&s.id).unwrap();
        assert!(msgs[1].created_at > msgs[0].created_at);
        // Compaction's summary still goes before what it replaced.
        db.replace_with_summary(&s.id, &[msgs[0].id.clone()], "sum").unwrap();
        let after = db.messages(&s.id).unwrap();
        assert_eq!((after[0].role.as_str(), after[1].role.as_str()), ("system", "tool"));
    }

    /// A panic while the connection was held does not break the database
    /// for every later caller.
    #[test]
    fn a_poisoned_lock_does_not_break_later_calls() {
        let db = Db::open_in_memory().unwrap();
        let db2 = db.clone();
        let _ = std::thread::spawn(move || {
            let _held = db2.conn();
            panic!("boom");
        })
        .join();
        assert!(db.conn.is_poisoned());
        db.create_session("still works", None).unwrap();
    }

    /// Rewind removes the message and everything after it; two messages
    /// with the same `created_at` are ordered by rowid, and an id from
    /// another chat is an error that deletes nothing.
    #[test]
    fn delete_messages_from_breaks_time_ties_by_rowid() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("r", None).unwrap();
        let other = db.create_session("o", None).unwrap();
        let text = |t: &str| vec![Part::Text { text: t.into() }];
        let a = db.add_message(&s.id, "user", &text("a")).unwrap();
        let b = db.add_message(&s.id, "assistant", &text("b")).unwrap();
        let c = db.add_message(&s.id, "user", &text("c")).unwrap();
        let o = db.add_message(&other.id, "user", &text("o")).unwrap();
        // insert_message keeps times apart; force the tie by hand.
        db.conn()
            .execute("UPDATE messages SET created_at=?1 WHERE id IN (?2, ?3)", params![b.created_at, b.id, c.id])
            .unwrap();
        assert!(db.delete_messages_from(&s.id, &o.id).is_err(), "an id from another chat");
        assert_eq!(db.messages(&s.id).unwrap().len(), 3);
        // `c` shares b's time but came later: only it goes.
        assert_eq!(db.delete_messages_from(&s.id, &c.id).unwrap(), 1);
        let ids: Vec<String> = db.messages(&s.id).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, [a.id.clone(), b.id.clone()]);
        assert_eq!(db.delete_messages_from(&s.id, &b.id).unwrap(), 1);
        assert_eq!(db.messages(&s.id).unwrap().len(), 1);
        assert_eq!(db.messages(&other.id).unwrap().len(), 1, "the other chat is untouched");
    }

    /// `usage_totals` filters by chat and by the last N days.
    #[test]
    fn usage_totals_filter_by_session_and_days() {
        let db = Db::open_in_memory().unwrap();
        let today = now_ms() / 86_400_000;
        let put = |sid: &str, day: i64, input: i64| {
            db.conn()
                .execute(
                    "INSERT INTO usage (session_id, day, requests, input, cached, cache_write, output)
                     VALUES (?1, ?2, 1, ?3, 0, 0, 0)",
                    params![sid, day, input],
                )
                .unwrap();
        };
        put("s1", today, 10);
        put("s1", today - 6, 20);
        put("s1", today - 8, 40);
        put("s2", today, 100);
        assert_eq!(db.usage_totals(None, None).unwrap().input, 170);
        assert_eq!(db.usage_totals(Some("s1"), None).unwrap().input, 70);
        let week = db.usage_totals(Some("s1"), Some(7)).unwrap();
        assert_eq!((week.requests, week.input), (2, 30), "8 days ago is outside 7 days");
        assert_eq!(db.usage_totals(None, Some(1)).unwrap().input, 110);
        assert_eq!(db.usage_totals(Some("nobody"), None).unwrap().requests, 0);
    }

    #[tokio::test]
    async fn run_moves_a_call_off_the_async_thread() {
        let db = Db::open_in_memory().unwrap();
        let s = db.create_session("c", None).unwrap();
        let id = s.id.clone();
        let n = db.run(move |db| Ok(db.messages(&id)?.len())).await.unwrap();
        assert_eq!(n, 0);
    }
}
