//! workbuddy's usage (one JSONL page per project) and its delete (a row plus that page).
//!
//! workbuddy is an IDE agent: it does not appear in the session list, but a session of it can still
//! be removed from the manage view - the rows of that view are the ones the user asked to be able to
//! delete, whichever tool wrote them.
//!
//! Two stores, and deleting has to touch both:
//!
//! - `~/.workbuddy/workbuddy.db`, whose `sessions` table is the list the app itself shows. A row is
//!   removed the way the app removes one: `deleted_at` is stamped, because the app reads live rows
//!   only and a hard delete would leave the plugins and the workspace history pointing at a session
//!   that is gone (measured 2026-12-11: 31 rows, 30 of them already carrying a `deleted_at`).
//! - `~/.workbuddy/projects/<project>/<session>.jsonl` (and `.workbuddy-ai` on 5.5), the transcript
//!   the usage reader sums and the app itself replays. Removing the row but leaving the page would
//!   leave a session that still costs tokens in the usage window.
//!
//! Usage is the pages only. The `session_usage` table beside the database holds the account's credit
//! meter (`used`, `size`, `credit_json`), not the per-answer count, so it is not read here.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use super::usage::{OwnedUsageEvent, UsageReadReport};

pub(crate) const TOOL: &str = "workbuddy";

/// Every directory workbuddy keeps project transcripts in.
///
/// 5.5 moved both the sessions and the database to `.workbuddy-ai`, so both spellings are read when
/// they exist; only the directories that exist are returned.
pub(crate) fn usage_roots() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    [".workbuddy/projects", ".workbuddy-ai/projects"]
        .into_iter()
        .map(|name| home.join(name))
        .filter(|path| path.is_dir())
        .collect()
}

/// The database behind those pages, when one is there.
///
/// Both spellings are tried, because the version that moved the pages moved the database with them:
/// a machine can have either. The newest file wins, because that is the one the running app is
/// writing - an old copy left behind by an upgrade must not be the store the delete stamps.
pub(crate) fn default_db_path() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    [".workbuddy/workbuddy.db", ".workbuddy-ai/workbuddy.db"]
        .into_iter()
        .map(|name| home.join(name))
        .filter(|path| path.is_file())
        .max_by_key(|path| {
            std::fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok()
        })
}

/// The transcript roots the delete has to search for one session's page.
///
/// `pub(crate)` rather than private: `delete.rs` needs the same list to hand to `delete_at`, so the
/// two readers of the store agree on where it is.
pub(crate) fn project_roots() -> Vec<PathBuf> {
    usage_roots()
}

/// Every usage event in this store, oldest first.
///
/// Two levels deep: `<project>/<session>.jsonl`. The directory also holds caches and logs at other
/// depths (18,000+ files in `~/.workbuddy`), so the walk stops at the session file instead of
/// scanning the tree. `since_ms` skips what a range leaves out.
pub(crate) fn usage_events_at(
    roots: &[PathBuf],
    since_ms: Option<i64>,
    cache: &mut super::usage_cache::UsageFileCache,
) -> UsageReadReport {
    let mut files = Vec::new();
    for root in roots {
        walk_jsonl(root, 3, &mut files);
    }
    cache.read_jsonl(TOOL, &files, since_ms, |line| {
        // Most lines carry no usage at all (reasoning, tool calls, snapshots), and the usage key is
        // cheap to look for: parsing only the lines that can be an answer keeps a 42 MB project
        // history quick.
        if !line.contains("\"usage\"") {
            return None;
        }
        let value = serde_json::from_str::<serde_json::Value>(line.trim_end()).ok()?;
        let usage = super::usage::workbuddy_usage_of_line(&value)?;
        Some(super::usage_cache::FileEvent {
            key: None,
            event: OwnedUsageEvent {
                at_ms: value
                    .get("timestamp")
                    .and_then(serde_json::Value::as_i64)?,
                tool: TOOL,
                provider: usage.provider,
                model: usage.model,
                tokens: usage.tokens,
            },
        })
    })
}

/// Every `.jsonl` under `dir`, `depth` directories deep.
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
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
}

const BUSY_TIMEOUT: Duration = Duration::from_secs(3);

/// Removes one session: its transcript pages, then the row's tombstone.
///
/// `roots` is passed in rather than read here so a test can delete in a temp directory instead of the
/// real store (the same rule `Stores` follows in `delete.rs`).
///
/// The order matters, because the two stores prove different halves: a page that cannot be removed
/// leaves the row alone (and the failure is reported), while a page that is already gone is not a
/// failure - a session whose transcript the app cleaned up still has a row to remove.
pub(crate) fn delete_at(db: Option<&Path>, roots: &[PathBuf], id: &str) -> Result<(), String> {
    let mut removed_page = false;
    for root in roots {
        for page in session_pages(root, id) {
            std::fs::remove_file(&page)
                .map_err(|error| format!("删除 {} 失败：{error}", page.display()))?;
            removed_page = true;
        }
    }
    let Some(db) = db else {
        return if removed_page {
            Ok(())
        } else {
            Err("找不到 workbuddy 数据库的位置".to_string())
        };
    };
    if !db.is_file() {
        return Err(format!(
            "这台机器上没有 workbuddy 数据库：{}。",
            db.display()
        ));
    }
    let conn = Connection::open(db)
        .map_err(|error| format!("无法打开 workbuddy 数据库 {}：{error}", db.display()))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| format!("设置 workbuddy 数据库超时失败：{error}"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as i64)
        .unwrap_or(0);
    let stamped = conn
        .execute(
            "update sessions set deleted_at = ?2 where id = ?1 and deleted_at is null",
            rusqlite::params![id, now],
        )
        .map_err(|error| format!("删除 workbuddy 会话失败：{error}"))?;
    if stamped == 0 && !removed_page {
        return Err(format!("workbuddy 里找不到会话 {id}"));
    }
    Ok(())
}

/// Whether a live session with this id is still in the store, or a page for it is still on disk.
pub(crate) fn exists_at(db: Option<&Path>, roots: &[PathBuf], id: &str) -> Result<bool, String> {
    if roots.iter().any(|root| !session_pages(root, id).is_empty()) {
        return Ok(true);
    }
    let Some(db) = db else {
        return Ok(false);
    };
    if !db.is_file() {
        return Ok(false);
    }
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| format!("无法只读打开 workbuddy 数据库 {}：{error}", db.display()))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| format!("设置 workbuddy 数据库超时失败：{error}"))?;
    let found: i64 = conn
        .query_row(
            "select count(*) from sessions where id = ?1 and deleted_at is null",
            [id],
            |row| row.get(0),
        )
        .map_err(|error| format!("读取 workbuddy 会话失败：{error}"))?;
    Ok(found > 0)
}

/// Every page of one session, two levels deep (`<project>/<session>.jsonl`).
///
/// Named `<session id>.jsonl`, which is what the app writes; a page under another name is not this
/// session and is left alone.
fn session_pages(root: &Path, id: &str) -> Vec<PathBuf> {
    let mut pages = Vec::new();
    let Ok(projects) = std::fs::read_dir(root) else {
        return pages;
    };
    for project in projects.filter_map(Result::ok) {
        let page = project.path().join(format!("{id}.jsonl"));
        if page.is_file() {
            pages.push(page);
        }
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, body).expect("write");
    }

    fn temp_db() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = dir.path().join("workbuddy.db");
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                title TEXT,
                deleted_at INTEGER
            );",
        )
        .expect("schema");
        (dir, db)
    }

    #[test]
    fn project_transcripts_become_usage_events_two_levels_deep() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("projects");
        write(
            &root.join("proj-a").join("s1.jsonl"),
            &[
                r#"{"type":"session-meta","timestamp":1792588000000}"#,
                r#"{"type":"function_call","timestamp":1792588393537,"providerData":{"requestModelId":"hy3","usage":{"inputTokens":43847,"outputTokens":926,"totalTokens":44773,"inputTokensDetails":[{"cached_tokens":6528}]}}}"#,
            ]
            .join("\n"),
        );
        write(
            &root.join("proj-a").join("nested").join("s2.jsonl"),
            r#"{"type":"function_call","timestamp":1792588400000,"providerData":{"requestModelId":"hy3","usage":{"inputTokens":100,"outputTokens":10,"totalTokens":110}}}"#,
        );

        let report = usage_events_at(&[root], None, &mut Default::default());
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.events.len(), 2, "{:?}", report.events);
        assert_eq!(report.events[0].tokens.total(), 44_773);
        assert_eq!(report.events[0].tokens.cache_read, 6_528);
        assert_eq!(report.events[1].tokens.total(), 110);
        assert_eq!(report.events[0].model.as_deref(), Some("hy3"));
        drop(dir);
    }

    #[test]
    fn a_store_that_is_not_there_has_no_events_and_nothing_to_report() {
        let dir = tempfile::tempdir().expect("temp dir");
        let report = usage_events_at(&[dir.path().join("nope")], None, &mut Default::default());
        assert!(report.events.is_empty());
        assert!(report.failures.is_empty());
    }

    /// Both halves of a workbuddy session live in this tool's own store layout, so both are exercised
    /// against the temp directory: the tombstone the app writes, and the page the app replays.
    #[test]
    fn deleting_stamps_the_row_and_removes_the_page() {
        let (dir, db) = temp_db();
        let root = dir.path().join("projects");
        let page = root.join("proj-a").join("ses_doomed.jsonl");
        write(&page, "{}\n");
        let conn = Connection::open(&db).expect("open");
        conn.execute(
            "INSERT INTO sessions (id, title) VALUES ('ses_doomed', 'doomed')",
            [],
        )
        .expect("insert");

        let roots = [root];
        assert!(exists_at(Some(&db), &roots, "ses_doomed").expect("exists"));
        delete_at(Some(&db), &roots, "ses_doomed").expect("delete");
        assert!(!page.exists());
        assert!(!exists_at(Some(&db), &roots, "ses_doomed").expect("exists"));
        drop(dir);
    }

    /// A session the app already handled has no page left: the delete still has to work, and its
    /// answer is the row's tombstone.
    #[test]
    fn a_session_with_no_page_left_is_still_deleted_by_its_row() {
        let (dir, db) = temp_db();
        let conn = Connection::open(&db).expect("open");
        conn.execute(
            "INSERT INTO sessions (id, title) VALUES ('ses_row_only', 'row only')",
            [],
        )
        .expect("insert");
        delete_at(Some(&db), &[], "ses_row_only").expect("delete");
        assert!(!exists_at(Some(&db), &[], "ses_row_only").expect("exists"));
        drop(dir);
    }

    #[test]
    fn deleting_an_unknown_id_says_so() {
        let (dir, db) = temp_db();
        let error = delete_at(Some(&db), &[], "nope").expect_err("unknown id");
        assert!(error.contains("找不到"), "{error}");
        drop(dir);
    }
}