//! codex CLI's store: the session list, delete and usage.
//!
//! codex keeps three things apart, and each is read where it actually lives:
//!
//! - **The list** is `~/.codex/state_<n>.sqlite`, table `threads`: one row per conversation with its
//!   working directory, its name, when it last moved, and the tokens codex itself says it spent
//!   (`tokens_used`). `<n>` is codex's schema generation - 5 on this machine - so the newest
//!   `state_*.sqlite` is the store and a hard-coded name would break on the next upgrade.
//! - **Turns and the last reply** are `~/.codex/thread_history_<n>.sqlite`, table `thread_turns`: one
//!   row per turn, with `started_at` / `completed_at` in seconds. That file is a projection codex
//!   builds from the rollout, so it can be empty (or absent) on a fresh install; the list then says
//!   "unknown" rather than zero.
//! - **Usage** is the rollout itself, `~/.codex/sessions/<year>/<month>/<day>/rollout-*.jsonl`. Each
//!   model call appends a `token_usage_record` line carrying the response's `usage` and the model
//!   that answered, which is the only per-request record there is: `threads.tokens_used` is a
//!   running total per thread and cannot say which day a token belongs to.
//!
//! Deletion edits those stores itself - the thread row, every row that names it, the turn history
//! and the rollout - the way opencode's delete does. It used to run `codex delete <id>`, which fails
//! on a machine whose only codex is the desktop app: there is no `codex` on `PATH` to run.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use super::stats::{iso_ms, SessionStats};
use super::types::{AgentSession, AgentSessionsPayload};

pub(crate) const TOOL: &str = "codex";

const MAX_ROWS: usize = 200;
const BUSY_TIMEOUT: Duration = Duration::from_secs(3);

/// The newest `state_<n>.sqlite` in codex's home.
///
/// The number is a schema generation, not a file revision: codex writes `state_5.sqlite` on the
/// builds that have it and `state_4.sqlite` on the one before. A name pinned in this file would stop
/// reading the day codex bumps the number, so the highest one on disk wins.
fn newest_store(home: &Path, stem: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(home).ok()?;
    let mut best: Option<(u32, PathBuf)> = None;
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let name = name.to_str()?;
        let Some(rest) = name.strip_prefix(stem) else {
            continue;
        };
        let Some(number) = rest.strip_suffix(".sqlite") else {
            continue;
        };
        let Ok(number) = number.parse::<u32>() else {
            continue;
        };
        if number > best.as_ref().map_or(0, |(seen, _)| *seen) {
            best = Some((number, entry.path()));
        }
    }
    best.map(|(_, path)| path)
}

/// codex's home directory, `CODEX_HOME` when that is set.
pub(crate) fn codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
}

/// The thread database, when one is there.
pub(crate) fn default_db_path() -> Option<PathBuf> {
    newest_store(&codex_home()?, "state_")
}

/// The rollout directory every session's transcript lives under.
fn sessions_root() -> Option<PathBuf> {
    Some(codex_home()?.join("sessions"))
}

pub(crate) fn list() -> Result<AgentSessionsPayload, String> {
    list_with(codex_home())
}

/// The list for one codex home.
///
/// A machine that never installed codex has no `~/.codex` and no `state_*.sqlite`, and that is a
/// tool with nothing to show rather than a failure of the panel - the same decision `claude::list_at`
/// and `pi::list_at` record. This used to be an error, and every start of such a machine showed
/// "找不到 codex 的会话数据库（~/.codex/state_*.sqlite）" over the session list.
fn list_with(home: Option<PathBuf>) -> Result<AgentSessionsPayload, String> {
    let Some(home) = home else {
        return Ok(AgentSessionsPayload::default());
    };
    let Some(db) = newest_store(&home, "state_") else {
        return Ok(AgentSessionsPayload::default());
    };
    list_at(&db, Some(&home))
}

/// The live threads, newest first, joined with the turn history when codex has built one.
///
/// `home` is passed in so a test can point the turn-history read at a temp directory; the thread
/// database itself is the path the list was given.
pub(crate) fn list_at(db: &Path, home: Option<&Path>) -> Result<AgentSessionsPayload, String> {
    if !db.is_file() {
        return Ok(AgentSessionsPayload::default());
    }
    let conn = open_read_only(db)?;
    // The parent of a spawned thread lives in a table of its own (`thread_spawn_edges`), and codex
    // also files an "attached" thread under the one it was attached to; both are the session list's
    // "belongs to", so the spawn edge wins and the attached id is the fallback.
    let sql = "
        select t.id,
               coalesce(nullif(trim(t.name), ''), nullif(trim(t.title), ''), t.first_user_message, t.id),
               t.cwd,
               coalesce(t.updated_at_ms, t.updated_at * 1000, 0),
               t.tokens_used,
               (select e.parent_thread_id from thread_spawn_edges e
                 where e.child_thread_id = t.id limit 1),
               t.attached_thread_parent_id
          from threads t
         where coalesce(t.archived, 0) = 0
         order by coalesce(t.updated_at_ms, t.updated_at * 1000, 0) desc
         limit ?1";
    let mut statement = conn
        .prepare(sql)
        .map_err(|e| format!("读取 codex 会话失败：{e}"))?;
    let rows = statement
        .query_map([MAX_ROWS as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })
        .map_err(|e| format!("读取 codex 会话失败：{e}"))?;

    let history = home
        .and_then(|home| newest_store(home, "thread_history_"))
        .and_then(|path| open_read_only(&path).ok());

    let mut sessions = Vec::new();
    let mut warnings = Vec::new();
    for row in rows {
        match row {
            Ok((id, title, cwd, updated_at, tokens_used, spawn_parent, attached_parent)) => {
                let cwd = cwd
                    .map(|value| strip_windows_prefix(&value))
                    .unwrap_or_default();
                let title = title
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| directory_name(&cwd, &id));
                let (turns, last_at) = match &history {
                    Some(history) => turns_of(history, &id),
                    None => (None, None),
                };
                sessions.push(AgentSession {
                    tool: TOOL.to_string(),
                    id,
                    title,
                    cwd,
                    updated_at_ms: updated_at,
                    parent_id: spawn_parent.or(attached_parent),
                    stats: SessionStats {
                        turns,
                        tokens: tokens_used.and_then(|value| u64::try_from(value).ok()),
                        last_at_ms: last_at.or(Some(updated_at)),
                    },
                });
            }
            Err(error) => warnings.push(format!("跳过一行无法解析的 codex 会话：{error}")),
        }
    }
    Ok(AgentSessionsPayload { sessions, warnings })
}

/// One thread's turns and last reply, from the history projection.
///
/// `started_at` / `completed_at` are seconds in that table (measured on a real row: 1,796,997,618 for
/// an instant inside 2026-12-11), so they are scaled to the milliseconds everything else here uses.
/// A projection that has no turns yet answers `(None, None)` rather than zero.
fn turns_of(history: &Connection, id: &str) -> (Option<u32>, Option<i64>) {
    let row = history.query_row(
        "select count(*), max(coalesce(completed_at, started_at)) from thread_turns where thread_id = ?1",
        [id],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
    );
    match row {
        Ok((count, last)) => (
            u32::try_from(count).ok().filter(|count| *count > 0),
            last.and_then(|seconds| (seconds > 0).then_some(seconds * 1000)),
        ),
        Err(_) => (None, None),
    }
}

/// A Windows long-path prefix is an internal spelling, not a directory anyone can open.
///
/// Measured on a real row: `cwd` was `\\?\F:\VibeCoding_workspace\Verta-zcode`. The terminal and the
/// project list want `F:\VibeCoding_workspace\Verta-zcode`, and an unexploded prefix shows up in the
/// UI as a path that does not exist.
pub(crate) fn strip_windows_prefix(path: &str) -> String {
    path.strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\\.\"))
        .unwrap_or(path)
        .to_string()
}

fn directory_name(directory: &str, fallback: &str) -> String {
    let trimmed = directory.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

/// Read-only and with a busy timeout, because codex writes this database while it runs.
pub(crate) fn open_read_only(path: &Path) -> Result<Connection, String> {
    let conn =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| {
            format!(
                "无法只读打开 codex 数据库 {}：{e}。若 codex 正在写入，请稍后重试。",
                path.display()
            )
        })?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|e| format!("设置 codex 数据库超时失败：{e}"))?;
    Ok(conn)
}

/// Whether a thread with this id is still in the database, archived or not.
pub(crate) fn exists_at(db: &Path, id: &str) -> Result<bool, String> {
    if !db.is_file() {
        return Ok(false);
    }
    let conn = open_read_only(db)?;
    let found: i64 = conn
        .query_row("select count(*) from threads where id = ?1", [id], |row| {
            row.get(0)
        })
        .map_err(|e| format!("读取 codex 会话失败：{e}"))?;
    Ok(found > 0)
}

/// The columns a table can name a thread in.
///
/// Which tables hold a thread's rows is read from the store rather than listed here: the schema
/// generation is in the file name (`state_5`, `state_6` ...) and it grows, so a table added later
/// would otherwise be left holding rows for a thread that no longer exists. `session_id` is the
/// same thing under codex's other name for it (`session_model_ids`, measured).
const THREAD_COLUMNS: &[&str] = &["thread_id", "child_thread_id", "parent_thread_id", "session_id"];

/// How long a delete waits for codex to release the database before giving up.
const DELETE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Deletes a thread from codex's own stores: the row, every row that names it, the turn history,
/// the turn metadata and the rollout.
///
/// This used to run `codex delete <id>`. On a machine whose only codex is the desktop app there is
/// no `codex` on `PATH`, so `cmd /C codex delete ...` failed at the shell and the session could not
/// be deleted at all - the hole opencode had, and the reason opencode's delete now edits the store
/// itself. This does the same, in the order the store is laid out: codex keeps one database per
/// domain beside the state one (`goals_1`, `memories_1`, `queue_1`, `logs_2`, `thread_history_1`,
/// `turn_metadata_1` ...), each in its own transaction, and the row that decides whether the delete
/// worked - `threads` in `state_<n>.sqlite` - is written last. The id is bound as a query parameter
/// everywhere, never interpolated into a statement.
pub(crate) fn delete_at(db: &Path, id: &str) -> Result<(), String> {
    if !db.is_file() {
        return Err(format!(
            "找不到 codex 数据库 {}：会话 {id} 无法删除",
            db.display()
        ));
    }
    let conn = Connection::open(db).map_err(|e| {
        format!(
            "无法打开 codex 数据库 {}：{e}。若 codex 正在写入，请稍后重试。",
            db.display()
        )
    })?;
    conn.busy_timeout(DELETE_BUSY_TIMEOUT)
        .map_err(|e| format!("设置 codex 数据库超时失败：{e}"))?;
    let exists: i64 = conn
        .query_row("select count(*) from threads where id = ?1", [id], |row| {
            row.get(0)
        })
        .map_err(|e| format!("读取 codex 会话失败：{e}"))?;
    if exists == 0 {
        return Err(format!("codex 里找不到会话 {id}"));
    }
    // Read before the row goes: this is the only place that says where the rollout really is.
    let rollout = rollout_path_of(&conn, id);

    if let Some(home) = db.parent() {
        sweep_siblings(home, db, id);
    }

    let transaction = conn
        .unchecked_transaction()
        .map_err(|e| format!("无法开始 codex 删除事务：{e}"))?;
    delete_rows(&transaction, id)?;
    transaction
        .commit()
        .map_err(|e| format!("提交 codex 删除事务失败：{e}"))?;
    // Only after the commit: a rolled-back transaction must leave the store exactly as it was.
    delete_rollout(db.parent(), rollout.as_deref(), id);
    Ok(())
}

/// The rollout file the thread row records, when the store has that column and the row a value.
fn rollout_path_of(conn: &Connection, id: &str) -> Option<PathBuf> {
    if !table_columns(conn, "threads")
        .ok()?
        .iter()
        .any(|name| name == "rollout_path")
    {
        return None;
    }
    let path: Option<String> = conn
        .query_row(
            "select rollout_path from threads where id = ?1",
            [id],
            |row| row.get(0),
        )
        .ok()?;
    path.map(|value| PathBuf::from(value.trim_start_matches(r"\\?\")))
        .filter(|path| !path.as_os_str().is_empty())
}

/// Every other database in codex's home, cleaned in its own transaction.
///
/// One that cannot be cleaned is reported and the delete still stands: the thread row is what the
/// caller re-reads, and it is gone either way.
fn sweep_siblings(home: &Path, skip: &Path, id: &str) {
    let Ok(entries) = std::fs::read_dir(home) else {
        return;
    };
    let skip = std::fs::canonicalize(skip).unwrap_or_else(|_| skip.to_path_buf());
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("sqlite") {
            continue;
        }
        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if canonical == skip {
            continue;
        }
        if let Err(error) = delete_in(&path, id) {
            log::warn!("could not clean codex store {}: {error}", path.display());
        }
    }
}

/// Deletes every row one database holds for this thread, in one transaction.
fn delete_in(path: &Path, id: &str) -> Result<(), String> {
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    conn.busy_timeout(DELETE_BUSY_TIMEOUT)
        .map_err(|e| e.to_string())?;
    let transaction = conn
        .unchecked_transaction()
        .map_err(|e| e.to_string())?;
    delete_rows(&transaction, id)?;
    transaction.commit().map_err(|e| e.to_string())
}

/// Every row in one database that belongs to this thread.
///
/// The thread row itself is keyed by `id`; every other table names a thread in a column of its own,
/// and a table whose own `id` happens to hold the same text is another thing entirely. The thread
/// row goes last, once everything that named it has been cleaned.
fn delete_rows(conn: &Connection, id: &str) -> Result<(), String> {
    let tables = table_names(conn)?;
    for table in &tables {
        let columns = table_columns(conn, table)?;
        // `turn_metadata_<n>.sqlite` names the thread in a column called `rollout` (measured: the
        // thread id, not a path), and its `facts` hang off a turn rather than a thread, so they are
        // found through the turn row before it goes.
        if columns.iter().any(|name| name == "rollout") && columns.iter().any(|name| name == "id")
        {
            delete_facts_of(conn, &tables, table, id)?;
            conn.execute(&format!("DELETE FROM {table} WHERE rollout = ?1"), [id])
                .map_err(|e| format!("删除 codex 回合失败（{table}）：{e}"))?;
            continue;
        }
        for column in columns
            .iter()
            .filter(|column| THREAD_COLUMNS.contains(&column.as_str()))
        {
            conn.execute(
                &format!("DELETE FROM {table} WHERE {column} = ?1"),
                [id],
            )
            .map_err(|e| format!("删除 codex 会话失败（{table}.{column}）：{e}"))?;
        }
        // A pointer is not ownership: a thread attached to this one keeps its row, it just stops
        // naming a thread that is gone (the same rule opencode's delete follows).
        if columns.iter().any(|name| name == "attached_thread_parent_id") {
            conn.execute(
                &format!(
                    "UPDATE {table} SET attached_thread_parent_id = NULL
                      WHERE attached_thread_parent_id = ?1"
                ),
                [id],
            )
            .map_err(|e| format!("清除 codex 挂接指针失败（{table}）：{e}"))?;
        }
    }
    if tables.iter().any(|table| table == "threads") {
        conn.execute("DELETE FROM threads WHERE id = ?1", [id])
            .map_err(|e| format!("删除 codex 会话失败（threads）：{e}"))?;
    }
    Ok(())
}

/// The `facts` of the turns about to be deleted, in a database that has them.
fn delete_facts_of(
    conn: &Connection,
    tables: &[String],
    turns: &str,
    id: &str,
) -> Result<(), String> {
    if !tables.iter().any(|table| table == "facts") {
        return Ok(());
    }
    if !table_columns(conn, "facts")?
        .iter()
        .any(|name| name == "turn")
    {
        return Ok(());
    }
    conn.execute(
        &format!("DELETE FROM facts WHERE turn IN (SELECT id FROM {turns} WHERE rollout = ?1)"),
        [id],
    )
    .map_err(|e| format!("删除 codex 回合记录失败：{e}"))?;
    Ok(())
}

fn table_names(conn: &Connection) -> Result<Vec<String>, String> {
    let mut statement = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .map_err(|e| format!("读取 codex 数据库结构失败：{e}"))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| format!("读取 codex 数据库结构失败：{e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("读取 codex 数据库结构失败：{e}"))
}

/// A table's columns, read from the store rather than assumed. A table that is not there answers
/// with no columns, which is what makes an older or newer schema generation safe to walk.
fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>, String> {
    let mut statement = conn
        .prepare("SELECT name FROM pragma_table_info(?1)")
        .map_err(|e| format!("读取 codex 表结构失败：{e}"))?;
    let rows = statement
        .query_map([table], |row| row.get::<_, String>(0))
        .map_err(|e| format!("读取 codex 表结构失败：{e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("读取 codex 表结构失败：{e}"))
}

/// The rollout file: the path the thread row recorded when it is there, and the file whose name
/// carries the id when it is not (a store whose `threads` has no `rollout_path` column).
///
/// Matched by the id at the end of its name and not by reading it, so a rollout that cannot be
/// matched is left alone rather than guessed at. Removal happens after the commit, and one that is
/// already gone is not an error.
fn delete_rollout(home: Option<&Path>, recorded: Option<&Path>, id: &str) {
    if let Some(path) = recorded {
        remove_rollout(path);
    }
    let Some(home) = home else {
        return;
    };
    let mut files = Vec::new();
    walk_jsonl(&home.join("sessions"), 6, &mut files);
    let suffix = format!("-{id}");
    for path in files {
        let named = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".jsonl"))
            .is_some_and(|stem| stem.ends_with(&suffix));
        if named {
            remove_rollout(&path);
        }
    }
}

fn remove_rollout(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => log::warn!("could not remove codex rollout {}: {error}", path.display()),
    }
}

/// Every usage event in these rollouts, oldest first.
///
/// One event per `token_usage_record` line: codex writes one per model call with the response's
/// `usage` and the model that answered. `since_ms` skips what a range leaves out; files are read
/// whole because a rollout is a plain append-only JSONL and the cache resumes from the last complete
/// line it consumed.
pub(crate) fn usage_events_at(
    root: &Path,
    since_ms: Option<i64>,
    cache: &mut super::usage_cache::UsageFileCache,
) -> super::usage::UsageReadReport {
    if !root.is_dir() {
        return super::usage::UsageReadReport::default();
    }
    let mut files = Vec::new();
    walk_jsonl(root, 6, &mut files);
    cache.read_jsonl(TOOL, &files, since_ms, |line| {
        // Almost every line is a message or a tool call (44 of them against 7 usage records in one
        // real rollout), so the cheap check runs first.
        if !line.contains("token_usage_record") {
            return None;
        }
        let value = serde_json::from_str::<serde_json::Value>(line.trim_end()).ok()?;
        // The record's kind is the line's own `type`; the payload carries the usage.
        if value.get("type").and_then(serde_json::Value::as_str) != Some("token_usage_record") {
            return None;
        }
        let payload = value.get("payload")?;
        let usage = super::usage::codex_usage_of_record(payload)?;
        Some(super::usage_cache::FileEvent {
            // One model call is one response: a record repeated for the same response is the same
            // tokens, not a second call.
            key: payload
                .get("response_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            event: super::usage::OwnedUsageEvent {
                at_ms: value
                    .get("timestamp")
                    .and_then(serde_json::Value::as_str)
                    .and_then(iso_ms)?,
                tool: TOOL,
                provider: super::usage::text_of(payload.get("model_provider_id")),
                model: super::usage::text_of(payload.get("model")),
                tokens: usage,
            },
        })
    })
}

/// Every `.jsonl` under `dir`, `depth` directories deep.
///
/// The rollouts are `<home>/sessions/<year>/<month>/<day>/rollout-*.jsonl`, so the walk goes four
/// levels down; `depth` is given room for one more so a future layout does not silently read nothing.
fn walk_jsonl(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                walk_jsonl(&path, depth - 1, out);
            }
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-"))
        {
            out.push(path);
        }
    }
}

/// The usage directory, for the settings that need it.
pub(crate) fn usage_root() -> Option<PathBuf> {
    sessions_root()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, body).expect("write");
    }

    /// The two tables the list reads, in the shape the real store has.
    fn state_db(home: &Path) -> PathBuf {
        let path = home.join("state_5.sqlite");
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY,
                title TEXT,
                name TEXT,
                cwd TEXT,
                updated_at INTEGER,
                updated_at_ms INTEGER,
                tokens_used INTEGER,
                archived INTEGER,
                first_user_message TEXT,
                attached_thread_parent_id TEXT
            );
            CREATE TABLE thread_spawn_edges (
                parent_thread_id TEXT,
                child_thread_id TEXT,
                status TEXT
            );",
        )
        .expect("schema");
        path
    }

    fn history_db(home: &Path) -> PathBuf {
        let path = home.join("thread_history_1.sqlite");
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(
            "CREATE TABLE thread_turns (
                thread_id TEXT,
                turn_id TEXT,
                started_at INTEGER,
                completed_at INTEGER
            );",
        )
        .expect("schema");
        path
    }

    #[test]
    fn a_thread_becomes_a_list_row_with_its_turns_and_last_reply() {
        let home = temp_home();
        let db = state_db(home.path());
        let history = history_db(home.path());
        let conn = Connection::open(&db).expect("open");
        conn.execute(
            "INSERT INTO threads (id, title, name, cwd, updated_at, updated_at_ms, tokens_used, archived, attached_thread_parent_id)
             VALUES ('thread-a', 'Reply with exactly: OK', 'codex test', '\\\\?\\F:\\proj', 1796997734, 1796997734195, 38742, 0, NULL)",
            [],
        )
        .expect("insert");
        let hconn = Connection::open(&history).expect("open");
        hconn
            .execute(
                "INSERT INTO thread_turns (thread_id, turn_id, started_at, completed_at)
             VALUES ('thread-a', 't1', 1796997618, 1796997620)",
                [],
            )
            .expect("insert turn");

        let payload = list_at(&db, Some(home.path())).expect("list");
        assert_eq!(payload.sessions.len(), 1, "{:?}", payload.warnings);
        let session = &payload.sessions[0];
        assert_eq!(session.tool, "codex");
        assert_eq!(session.id, "thread-a");
        // The name the user gave wins over the first message, as every other tool's list does.
        assert_eq!(session.title, "codex test");
        // The long-path prefix is codex's internal spelling, not a directory.
        assert_eq!(session.cwd, "F:\\proj");
        assert_eq!(session.stats.turns, Some(1));
        assert_eq!(session.stats.tokens, Some(38_742));
        // Seconds in the history table, milliseconds everywhere else.
        assert_eq!(session.stats.last_at_ms, Some(1_796_997_620_000));
        drop(home);
    }

    /// A thread codex archived is not one of the sessions still on offer, and a store that is not
    /// there is a tool with nothing to show rather than an error.
    #[test]
    fn archived_threads_are_not_listed() {
        let home = temp_home();
        let db = state_db(home.path());
        let conn = Connection::open(&db).expect("open");
        conn.execute(
            "INSERT INTO threads (id, title, cwd, updated_at_ms, archived)
             VALUES ('thread-a', 'done', 'F:/proj', 1, 1)",
            [],
        )
        .expect("insert");
        assert!(list_at(&db, Some(home.path()))
            .expect("list")
            .sessions
            .is_empty());
        assert!(
            list_at(&home.path().join("state_9.sqlite"), Some(home.path()))
                .expect("missing store")
                .sessions
                .is_empty()
        );
        drop(home);
    }

    /// A machine without codex has no store at all, and that must read as "nothing to show" rather
    /// than as an error over the session list: the panel joins every source's failure into one
    /// warning, so a machine that never installed codex was greeted with "找不到 codex 的会话数据库".
    #[test]
    fn a_machine_without_codex_lists_nothing_instead_of_failing() {
        let home = temp_home();
        let missing = list_with(Some(home.path().join("nope"))).expect("no home is not an error");
        assert!(missing.sessions.is_empty());
        assert!(missing.warnings.is_empty());
        // The directory is there, codex has simply never written a store into it yet.
        let empty = list_with(Some(home.path().to_path_buf())).expect("no store is not an error");
        assert!(empty.sessions.is_empty());
        assert!(empty.warnings.is_empty());
        // No home directory to look in at all (a machine with no profile): the same answer.
        assert!(list_with(None).expect("no profile is not an error").sessions.is_empty());
        drop(home);
    }

    #[test]
    fn a_spawned_thread_names_the_thread_that_spawned_it() {
        let home = temp_home();
        let db = state_db(home.path());
        let conn = Connection::open(&db).expect("open");
        conn.execute(
            "INSERT INTO threads (id, title, cwd, updated_at_ms) VALUES ('child', 'chore', 'F:/proj', 2)",
            [],
        )
        .expect("insert child");
        conn.execute(
            "INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id, status)
             VALUES ('parent', 'child', 'open')",
            [],
        )
        .expect("insert edge");
        let payload = list_at(&db, Some(home.path())).expect("list");
        assert_eq!(
            payload.sessions[0].parent_id.as_deref(),
            Some("parent"),
            "{:?}",
            payload.sessions
        );
        drop(home);
    }

    /// The newest schema generation is the store: a stale copy left by an upgrade must not be read.
    #[test]
    fn the_highest_state_generation_is_the_one_read() {
        let home = temp_home();
        for name in ["state_4.sqlite", "state_5.sqlite", "state_5.sqlite-wal"] {
            std::fs::write(home.path().join(name), b"").expect("write");
        }
        let found = newest_store(home.path(), "state_").expect("a store");
        assert_eq!(
            found.file_name().and_then(|n| n.to_str()),
            Some("state_5.sqlite")
        );
        drop(home);
    }

    #[test]
    fn one_model_call_becomes_one_usage_event_with_the_documented_classes() {
        let home = temp_home();
        let root = home.path().join("sessions");
        let rollout = root
            .join("2026/12/11")
            .join("rollout-2026-12-11T22-00-17-01a26567-973b-7b91-8c89-56e6a63b5bbd.jsonl");
        write(
            &rollout,
            &[
                r#"{"timestamp":"2026-12-11T14:00:18.983Z","ordinal":0,"type":"session_meta","payload":{"session_id":"s1"}}"#,
                r#"{"timestamp":"2026-12-11T14:32:27.051Z","ordinal":28,"type":"token_usage_record","payload":{"thread_id":"s1","response_id":"as-cu1mr0h843","model":"deepseek-v4.1-flash","usage":{"input_tokens":7239,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":864,"reasoning_output_tokens":423,"total_tokens":8103}}}"#,
                // The same response recorded again: the same tokens, not a second call.
                r#"{"timestamp":"2026-12-11T14:32:27.051Z","ordinal":29,"type":"token_usage_record","payload":{"thread_id":"s1","response_id":"as-cu1mr0h843","model":"deepseek-v4.1-flash","usage":{"input_tokens":7239,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":864,"reasoning_output_tokens":423,"total_tokens":8103}}}"#,
            ]
            .join("\n"),
        );

        let report = usage_events_at(&root, None, &mut Default::default());
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.events.len(), 1, "{:?}", report.events);
        let event = &report.events[0];
        assert_eq!(event.tool, "codex");
        assert_eq!(event.at_ms, 1_796_999_547_051);
        assert_eq!(event.model.as_deref(), Some("deepseek-v4.1-flash"));
        // prompt 7,239 (no cached part) + 864 output + 423 reasoning: the provider's own `total_tokens`
        // of 8,103 leaves reasoning out, and those tokens were still spent.
        assert_eq!(event.tokens.input, 7_239);
        assert_eq!(event.tokens.output, 864);
        assert_eq!(event.tokens.reasoning, 423);
        assert_eq!(event.tokens.total(), 8_526);

        let ranged = usage_events_at(&root, Some(1_796_999_547_051), &mut Default::default());
        assert_eq!(ranged.events.len(), 1);
        let later = usage_events_at(&root, Some(1_796_999_547_052), &mut Default::default());
        assert!(later.events.is_empty());
        drop(home);
    }

    #[test]
    fn a_store_that_is_not_there_has_no_events_and_nothing_to_report() {
        let home = temp_home();
        let report = usage_events_at(&home.path().join("nope"), None, &mut Default::default());
        assert!(report.events.is_empty());
        assert!(report.failures.is_empty());
        drop(home);
    }

    #[test]
    fn only_rollout_files_are_read() {
        let home = temp_home();
        let root = home.path().join("sessions/2026/12/11");
        write(&root.join("index.jsonl"), "{}\n");
        let mut files = Vec::new();
        walk_jsonl(&home.path().join("sessions"), 6, &mut files);
        assert!(files.is_empty(), "{:?}", files);
        drop(home);
    }

    /// A thread the person deletes is gone from every store it was in - the row, the edges naming
    /// it, the turn history and the rollout - with no `codex` command anywhere in the way.
    #[test]
    fn deleting_a_thread_removes_its_row_its_history_and_its_rollout() {
        let home = temp_home();
        let db = state_db(home.path());
        let history = history_db(home.path());
        let sessions = home.path().join("sessions/2026/12/11");
        let doomed = sessions.join("rollout-2026-12-11T22-00-17-thread-a.jsonl");
        let kept = sessions.join("rollout-2026-12-11T22-00-17-thread-b.jsonl");
        write(&doomed, "{}\n");
        write(&kept, "{}\n");
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch(
            "INSERT INTO threads (id, title, cwd, updated_at_ms) VALUES ('thread-a', 'a', 'F:/proj', 1);
             INSERT INTO threads (id, title, cwd, updated_at_ms) VALUES ('thread-b', 'b', 'F:/proj', 2);
             INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id, status)
                 VALUES ('thread-a', 'thread-c', 'open');
             INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id, status)
                 VALUES ('thread-b', 'thread-d', 'open');",
        )
        .expect("rows");
        let hconn = Connection::open(&history).expect("open");
        hconn
            .execute_batch(
                "INSERT INTO thread_turns (thread_id, turn_id, started_at, completed_at)
                     VALUES ('thread-a', 't1', 1, 2);
                 INSERT INTO thread_turns (thread_id, turn_id, started_at, completed_at)
                     VALUES ('thread-b', 't2', 1, 2);",
            )
            .expect("turns");

        delete_at(&db, "thread-a").expect("delete");

        // The same re-read the command layer does: only a store that no longer has the row counts.
        assert!(!exists_at(&db, "thread-a").expect("exists"));
        assert!(exists_at(&db, "thread-b").expect("exists"));
        let edges: i64 = conn
            .query_row(
                "select count(*) from thread_spawn_edges where parent_thread_id = 'thread-a'
                    or child_thread_id = 'thread-a'",
                [],
                |row| row.get(0),
            )
            .expect("edges");
        assert_eq!(edges, 0);
        // Another thread's edge is none of this delete's business.
        let kept_edges: i64 = conn
            .query_row("select count(*) from thread_spawn_edges", [], |row| row.get(0))
            .expect("edges");
        assert_eq!(kept_edges, 1);
        let turns: i64 = hconn
            .query_row(
                "select count(*) from thread_turns where thread_id = 'thread-a'",
                [],
                |row| row.get(0),
            )
            .expect("turns");
        assert_eq!(turns, 0);
        let kept_turns: i64 = hconn
            .query_row("select count(*) from thread_turns", [], |row| row.get(0))
            .expect("turns");
        assert_eq!(kept_turns, 1);
        assert!(!doomed.exists());
        assert!(kept.exists());
        drop(home);
    }

    /// The schema's generation is in the file name and it grows, so the tables are read from the
    /// store rather than listed here: one this build has never heard of still loses its rows.
    #[test]
    fn a_table_this_build_does_not_know_about_is_cleaned_too() {
        let home = temp_home();
        let db = state_db(home.path());
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch(
            "CREATE TABLE thread_goals (thread_id TEXT, goal TEXT);
             CREATE TABLE notes (id TEXT PRIMARY KEY, body TEXT);
             INSERT INTO threads (id, title, cwd, updated_at_ms) VALUES ('thread-a', 'a', 'F:/proj', 1);
             INSERT INTO threads (id, title, cwd, updated_at_ms) VALUES ('thread-b', 'b', 'F:/proj', 2);
             INSERT INTO thread_goals (thread_id, goal) VALUES ('thread-a', 'ship it');
             INSERT INTO thread_goals (thread_id, goal) VALUES ('thread-b', 'keep this');
             INSERT INTO notes (id, body)
                 VALUES ('thread-a', 'a note that happens to carry the same text');",
        )
        .expect("rows");

        delete_at(&db, "thread-a").expect("delete");

        let goals: i64 = conn
            .query_row(
                "select count(*) from thread_goals where thread_id = 'thread-a'",
                [],
                |row| row.get(0),
            )
            .expect("goals");
        assert_eq!(goals, 0);
        let kept: i64 = conn
            .query_row("select count(*) from thread_goals", [], |row| row.get(0))
            .expect("goals");
        assert_eq!(kept, 1);
        // A table whose own `id` happens to hold the same text is another thing entirely.
        let notes: i64 = conn
            .query_row("select count(*) from notes where id = 'thread-a'", [], |row| row.get(0))
            .expect("notes");
        assert_eq!(notes, 1);
        drop(home);
    }

    /// A pointer is not ownership: a thread attached to the deleted one keeps its row and stops
    /// naming a thread that is gone.
    #[test]
    fn a_surviving_thread_stops_naming_the_deleted_one() {
        let home = temp_home();
        let db = state_db(home.path());
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch(
            "INSERT INTO threads (id, title, cwd, updated_at_ms) VALUES ('parent', 'p', 'F:/proj', 1);
             INSERT INTO threads (id, title, cwd, updated_at_ms, attached_thread_parent_id)
                 VALUES ('child', 'c', 'F:/proj', 2, 'parent');",
        )
        .expect("rows");

        delete_at(&db, "parent").expect("delete");

        let parent: Option<String> = conn
            .query_row(
                "select attached_thread_parent_id from threads where id = 'child'",
                [],
                |row| row.get(0),
            )
            .expect("child row");
        assert_eq!(parent, None);
        drop(home);
    }

    /// codex keeps one database per domain beside the state one, and each holds rows naming the
    /// thread: a sibling is cleaned too, and `turn_metadata`'s facts are found through their turn.
    #[test]
    fn a_sibling_database_loses_its_rows_too() {
        let home = temp_home();
        let db = state_db(home.path());
        let conn = Connection::open(&db).expect("open");
        conn.execute(
            "INSERT INTO threads (id, title, cwd, updated_at_ms) VALUES ('thread-a', 'a', 'F:/proj', 1)",
            [],
        )
        .expect("row");
        let goals = home.path().join("goals_1.sqlite");
        let gconn = Connection::open(&goals).expect("open");
        gconn
            .execute_batch(
                "CREATE TABLE thread_goals (thread_id TEXT, goal_id TEXT, objective TEXT);
                 INSERT INTO thread_goals (thread_id, goal_id, objective) VALUES ('thread-a', 'g1', 'a');
                 INSERT INTO thread_goals (thread_id, goal_id, objective) VALUES ('thread-b', 'g2', 'b');",
            )
            .expect("goals");
        let turns = home.path().join("turn_metadata_1.sqlite");
        let tconn = Connection::open(&turns).expect("open");
        tconn
            .execute_batch(
                "CREATE TABLE turns (id TEXT PRIMARY KEY, rollout TEXT, turn_id TEXT);
                 CREATE TABLE facts (turn TEXT, ordinal INTEGER, payload TEXT);
                 INSERT INTO turns (id, rollout, turn_id) VALUES ('1', 'thread-a', 'ta1');
                 INSERT INTO turns (id, rollout, turn_id) VALUES ('2', 'thread-b', 'tb1');
                 INSERT INTO facts (turn, ordinal, payload) VALUES ('1', 0, 'gone');
                 INSERT INTO facts (turn, ordinal, payload) VALUES ('2', 0, 'kept');",
            )
            .expect("turns");

        delete_at(&db, "thread-a").expect("delete");

        let goals_left: i64 = gconn
            .query_row("select count(*) from thread_goals", [], |row| row.get(0))
            .expect("goals");
        assert_eq!(goals_left, 1);
        let turns_left: i64 = tconn
            .query_row("select count(*) from turns", [], |row| row.get(0))
            .expect("turns");
        assert_eq!(turns_left, 1);
        // The fact hangs off a turn, not a thread: it is found through the turn row.
        let facts_left: i64 = tconn
            .query_row("select count(*) from facts", [], |row| row.get(0))
            .expect("facts");
        assert_eq!(facts_left, 1);
        drop(home);
    }

    /// The rollout path is recorded on the thread row, so the file goes by that path - and a
    /// rollout whose name carries the id is found even when the row does not say where it is.
    #[test]
    fn the_rollout_goes_by_the_path_on_the_thread_row() {
        let home = temp_home();
        let db = home.path().join("state_5.sqlite");
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, cwd TEXT, updated_at_ms INTEGER);
             INSERT INTO threads (id, rollout_path, cwd, updated_at_ms)
                 VALUES ('thread-a', 'ROLLOUT_A', 'F:/proj', 1);",
        )
        .expect("schema");
        // A rollout that was moved and renamed: only the row knows where it is.
        let moved = home.path().join("moved/rollout-renamed.jsonl");
        write(&moved, "{}\n");
        // A thread whose row says nothing: the name is all there is.
        conn.execute(
            "INSERT INTO threads (id, rollout_path, cwd, updated_at_ms)
             VALUES ('thread-b', NULL, 'F:/proj', 2)",
            [],
        )
        .expect("row");
        let named = home
            .path()
            .join("sessions/2026/12/11/rollout-2026-12-11T22-00-17-thread-b.jsonl");
        write(&named, "{}\n");
        let other = home
            .path()
            .join("sessions/2026/12/11/rollout-2026-12-11T22-00-17-thread-c.jsonl");
        write(&other, "{}\n");
        conn.execute(
            "UPDATE threads SET rollout_path = ?1 WHERE id = 'thread-a'",
            [moved.to_string_lossy().to_string()],
        )
        .expect("record path");

        delete_at(&db, "thread-a").expect("delete");
        assert!(!moved.exists());
        assert!(named.exists());
        delete_at(&db, "thread-b").expect("delete");
        assert!(!named.exists());
        assert!(other.exists());
        drop(home);
    }

    /// `session_model_ids` names the thread in `session_id`; it is one of the columns a delete has
    /// to know about.
    #[test]
    fn a_session_column_names_the_thread_as_well() {
        let home = temp_home();
        let db = state_db(home.path());
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch(
            "CREATE TABLE session_model_ids (session_id TEXT, kind TEXT, external_key TEXT);
             INSERT INTO threads (id, title, cwd, updated_at_ms) VALUES ('thread-a', 'a', 'F:/proj', 1);
             INSERT INTO session_model_ids (session_id, kind, external_key) VALUES ('thread-a', 'k', 'e1');
             INSERT INTO session_model_ids (session_id, kind, external_key) VALUES ('thread-b', 'k', 'e2');",
        )
        .expect("rows");

        delete_at(&db, "thread-a").expect("delete");

        let left: i64 = conn
            .query_row("select count(*) from session_model_ids", [], |row| row.get(0))
            .expect("rows");
        assert_eq!(left, 1);
        drop(home);
    }

    /// An id the store does not have fails, and the store is left exactly as it was.
    #[test]
    fn deleting_an_unknown_id_changes_nothing() {
        let home = temp_home();
        let db = state_db(home.path());
        let rollout = home
            .path()
            .join("sessions/2026/12/11/rollout-2026-12-11T22-00-17-thread-a.jsonl");
        write(&rollout, "{}\n");
        let conn = Connection::open(&db).expect("open");
        conn.execute(
            "INSERT INTO threads (id, title, cwd, updated_at_ms) VALUES ('thread-a', 'a', 'F:/proj', 1)",
            [],
        )
        .expect("row");

        let error = delete_at(&db, "nope").expect_err("an unknown id is not a success");
        assert!(error.contains("找不到"), "{error}");
        assert!(exists_at(&db, "thread-a").expect("exists"));
        assert!(rollout.exists());
        drop(home);
    }

    #[test]
    fn a_missing_store_is_an_error() {
        let home = temp_home();
        let error = delete_at(&home.path().join("state_9.sqlite"), "thread-a")
            .expect_err("a store that is not there cannot delete anything");
        assert!(error.contains("找不到 codex 数据库"), "{error}");
        drop(home);
    }

    /// The turn history and the rollouts are optional: a fresh install has neither, and the delete
    /// still has to go through.
    #[test]
    fn the_history_and_the_rollouts_are_optional() {
        let home = temp_home();
        let db = state_db(home.path());
        let conn = Connection::open(&db).expect("open");
        conn.execute(
            "INSERT INTO threads (id, title, cwd, updated_at_ms) VALUES ('thread-a', 'a', 'F:/proj', 1)",
            [],
        )
        .expect("row");

        delete_at(&db, "thread-a").expect("delete");
        assert!(!exists_at(&db, "thread-a").expect("exists"));
        drop(home);
    }

    /// Deleting a real thread from this machine's own codex store.
    ///
    /// Ignored, and it needs the id: the suite never touches anyone's sessions on its own. Run with
    /// `VERTA_CODEX_LIVE_ID=<thread id> cargo test --lib -- --ignored codex_live_delete`.
    ///
    /// Measured against codex-cli 0.180.0: what this removes is what `codex delete --force <id>`
    /// removes - the `threads` and `thread_read_receipts` rows, the three `thread_history` tables,
    /// `turns` and `facts` in `turn_metadata`, and the rollout file - no table in any of codex's
    /// databases still names the id, and codex resumes the threads that were left alone.
    #[test]
    #[ignore]
    fn codex_live_delete() {
        let id = std::env::var("VERTA_CODEX_LIVE_ID").expect("VERTA_CODEX_LIVE_ID");
        let db = default_db_path().expect("a codex store on this machine");
        delete_at(&db, &id).expect("delete");
        assert!(!exists_at(&db, &id).expect("exists"));
    }
}
