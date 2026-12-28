//! zcode's store: the session list, delete and usage, from one database.
//!
//! Everything zcode records lives in `~/.zcode/cli/db/db.sqlite`, whichever build writes it: the
//! Electron app drives a bundled agent that writes this file, so there is no separate "CLI install"
//! to find and no second store to look in.
//!
//! Two tables answer the list. `session` is the list itself - one row per conversation, with the
//! directory it ran in, its title, its parent when it is a subagent, and `time_deleted` for the rows
//! zcode has already removed. `message` keeps opencode's old shape (the role, the model and the
//! usage inside the row's JSON), which is what turns and tokens are counted from: a user message is
//! one turn, and an assistant message carries the tokens.
//!
//! Usage reads `model_usage` first, because that is zcode's own per-request ledger: one row per
//! model call, carrying the provider, the model and the four token classes under their own names.
//! It only starts part-way through this machine's history (2026-10-04, against messages from
//! 2026-09-16), so the messages are read as well and the two are merged - the ledger for the requests
//! it has, the messages for everything before it. The two agree exactly where they overlap (measured
//! 2026-12-11: 84,310,899 tokens for `sess_1628b25d…` either way), so merging them counts each request
//! once.
//!
//! Deletion is the row's own tombstone (`time_deleted`), set the way zcode sets it, and the proof is
//! a re-read: the list asks for live rows only, so a session that comes back still carrying its
//! tombstone is not gone. The children go with the parent, because a subagent's row is keyed to the
//! session that spawned it and zcode itself removes them together.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use super::stats::SessionStats;
use super::types::{AgentSession, AgentSessionsPayload};

pub(crate) const TOOL: &str = "zcode";

const MAX_ROWS: usize = 200;
const BUSY_TIMEOUT: Duration = Duration::from_secs(3);
/// Tokens assumed per turn when zcode pruned the messages but the usage ledger still knows what was
/// spent: one turn uses at least a whole context window, so the estimate is a floor rather than a
/// guess (the same rule opencode's list uses).
const TOKENS_PER_TURN: u64 = 200_000;

/// zcode keeps everything in one database under its own home directory.
pub(crate) fn default_db_path() -> Option<PathBuf> {
    Some(dirs::home_dir()?.join(".zcode/cli/db/db.sqlite"))
}

pub(crate) fn list() -> Result<AgentSessionsPayload, String> {
    let path = default_db_path().ok_or("找不到用户主目录，无法定位 zcode 数据库")?;
    list_at(&path)
}

/// Every live session, newest first.
///
/// A store that is not there is a tool with nothing to show. A store that cannot be read is an
/// error to report, not an empty list.
pub(crate) fn list_at(path: &Path) -> Result<AgentSessionsPayload, String> {
    if !path.is_file() {
        return Ok(AgentSessionsPayload::default());
    }
    let conn = open_read_only(path)?;
    // Turns and the last conversation time come from the message table, which is where the
    // conversation actually is; `time_updated` moves for bookkeeping too (a rename, a status
    // change), so a row whose last message is older says so rather than claiming a talk that did
    // not happen.
    //
    // Tokens come from two places, and which one is used is decided per session: `model_usage` is
    // zcode's per-request ledger and is exact, but it only starts part-way through this machine's
    // history (2026-10-04, against messages from 2026-09-16), so a session the ledger does not
    // cover falls back to the tokens on its messages. Reading only one of the two would either
    // undercount days nobody recorded or double-count days both did.
    let sql = "
        select s.id, s.parent_id, s.title, s.directory, s.time_updated,
               (select count(*) from message m
                 where m.session_id = s.id
                   and case when json_valid(m.data)
                            then json_extract(m.data, '$.role') end = 'user') as turns,
               (select max(m.time_created) from message m where m.session_id = s.id) as last_at,
               (select sum(mu.computed_total_tokens) from model_usage mu
                 where mu.session_id = s.id) as ledger_tokens,
               (select sum(
                          case when json_valid(m.data) and json_extract(m.data, '$.tokens.total') is not null
                               then json_extract(m.data, '$.tokens.total') else 0 end)
                  from message m where m.session_id = s.id) as message_tokens
          from session s
         where s.time_deleted is null
         order by s.time_updated desc
         limit ?1";
    let mut statement = conn
        .prepare(sql)
        .map_err(|e| format!("读取 zcode 会话失败：{e}"))?;
    let rows = statement
        .query_map([MAX_ROWS as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<i64>>(5)?,
                row.get::<_, Option<i64>>(6)?,
                row.get::<_, Option<i64>>(7)?,
                row.get::<_, Option<i64>>(8)?,
            ))
        })
        .map_err(|e| format!("读取 zcode 会话失败：{e}"))?;

    let mut sessions = Vec::new();
    let mut warnings = Vec::new();
    for row in rows {
        match row {
            Ok((id, parent_id, title, directory, updated_at, turns, last_at, ledger, messages)) => {
                let cwd = directory.unwrap_or_default();
                let title = title
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| directory_name(&cwd));
                let turns = turns.and_then(|count| u32::try_from(count).ok());
                sessions.push(AgentSession {
                    tool: TOOL.to_string(),
                    id,
                    title,
                    cwd,
                    updated_at_ms: updated_at,
                    parent_id,
                    stats: SessionStats {
                        turns: turns.or_else(|| estimate_turns(ledger, messages)),
                        tokens: tokens_of(ledger, messages),
                        last_at_ms: last_at.or(Some(updated_at)),
                    },
                });
            }
            Err(error) => warnings.push(format!("跳过一行无法解析的 zcode 会话：{error}")),
        }
    }
    Ok(AgentSessionsPayload { sessions, warnings })
}

/// The tokens a session used: the ledger's own sum when it covers the session, the messages'
/// otherwise.
///
/// `0` is a real answer from both (a session opened and never answered), so only a `NULL` - this
/// store has no row at all - falls through.
fn tokens_of(ledger: Option<i64>, messages: Option<i64>) -> Option<u64> {
    match (ledger, messages) {
        (Some(ledger), _) if ledger > 0 => u64::try_from(ledger).ok(),
        (_, Some(messages)) => u64::try_from(messages).ok(),
        (Some(ledger), None) => u64::try_from(ledger).ok(),
        (None, None) => None,
    }
}

/// Turns, for a session whose messages were pruned: what the tokens add up to, at one context window
/// per turn. Never `0` when there are tokens, because a session that spent them did something.
fn estimate_turns(ledger: Option<i64>, messages: Option<i64>) -> Option<u32> {
    let tokens = tokens_of(ledger, messages)?;
    if tokens == 0 {
        return None;
    }
    let turns = tokens.div_ceil(TOKENS_PER_TURN).max(1);
    u32::try_from(turns).ok()
}

fn directory_name(directory: &str) -> String {
    let trimmed = directory.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// Read-only and with a busy timeout, because zcode writes this database while it runs.
pub(crate) fn open_read_only(path: &Path) -> Result<Connection, String> {
    let conn =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| {
            format!(
                "无法只读打开 zcode 数据库 {}：{e}。若 zcode 正在写入，请稍后重试。",
                path.display()
            )
        })?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|e| format!("设置 zcode 数据库超时失败：{e}"))?;
    Ok(conn)
}

/// Whether a live session with this id is still in the store.
pub(crate) fn exists_at(path: &Path, id: &str) -> Result<bool, String> {
    let conn = open_read_only(path)?;
    let found: i64 = conn
        .query_row(
            "select count(*) from session where id = ?1 and time_deleted is null",
            [id],
            |row| row.get(0),
        )
        .map_err(|e| format!("读取 zcode 会话失败：{e}"))?;
    Ok(found > 0)
}

/// Removes a session the way zcode removes one: the row's tombstone, and the same stamp on every
/// subagent filed under it.
///
/// The tombstone rather than a `delete` statement, because that is what the store itself writes and
/// a hard delete would leave the label, the usage ledger and the artifacts pointing at a row that is
/// gone. The subtree is walked in SQL through a recursive CTE so a grandchild is stamped too.
pub(crate) fn delete_at(path: &Path, id: &str) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!("这台机器上没有 zcode 数据库：{}。", path.display()));
    }
    let conn = Connection::open(path)
        .map_err(|e| format!("无法打开 zcode 数据库 {}：{e}", path.display()))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|e| format!("设置 zcode 数据库超时失败：{e}"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as i64)
        .unwrap_or(0);
    let removed = conn
        .execute(
            "with recursive subtree(id) as (
                 select id from session where id = ?1
                 union all
                 select s.id from session s join subtree on s.parent_id = subtree.id
             )
             update session
                set time_deleted = ?2
              where id in (select id from subtree)
                and time_deleted is null",
            rusqlite::params![id, now],
        )
        .map_err(|e| format!("删除 zcode 会话失败：{e}"))?;
    if removed == 0 {
        return Err(format!("zcode 里找不到会话 {id}"));
    }
    Ok(())
}

/// Every usage event in this store, oldest first.
///
/// Two passes, because the store keeps two records of what was spent and each covers a stretch the
/// other does not (see the module note). A store without either table is an older zcode: no events,
/// and nothing to report about it. A store that cannot be opened or queried is a failure, not an
/// empty window.
pub(crate) fn usage_events_at(path: &Path, since_ms: Option<i64>) -> super::usage::UsageReadReport {
    let mut report = super::usage::UsageReadReport::default();
    if !path.is_file() {
        return report;
    }
    let conn = match open_read_only(path) {
        Ok(conn) => conn,
        Err(error) => {
            report.failures.push(error);
            return report;
        }
    };
    ledger_events(&conn, since_ms, &mut report);
    message_events(&conn, since_ms, &mut report);
    // One request must not be counted twice: on this machine the ledger agrees with the messages
    // exactly where both cover a session, so an event that both passes produced is kept once. The
    // key is what the request itself is: when it happened, to the millisecond, plus the model.
    report.events.sort_by_key(|event| event.at_ms);
    report.events.dedup_by(|later, earlier| {
        later.at_ms == earlier.at_ms
            && later.provider == earlier.provider
            && later.model == earlier.model
            && later.tokens == earlier.tokens
    });
    report
}

/// The per-request ledger: `model_usage`, one row per model call.
///
/// The accounting is OpenAI's, the same shape the messages carry: `input_tokens` already contains
/// the cached part, so `reclassify` moves the cache into its own class first - adding the columns as
/// they stand would count those tokens twice. Measured on a real row: 273,641 input + 99 output =
/// 273,740 total, with 273,088 of that input served from cache.
fn ledger_events(
    conn: &Connection,
    since_ms: Option<i64>,
    report: &mut super::usage::UsageReadReport,
) {
    let mut statement = match conn.prepare(
        r"select started_at, provider_id, model_id, input_tokens, output_tokens,
                 reasoning_tokens, cache_creation_input_tokens, cache_read_input_tokens,
                 computed_total_tokens
          from model_usage
          where (?1 is null or started_at >= ?1)",
    ) {
        Ok(statement) => statement,
        Err(error) => {
            // An older zcode without the ledger is not a failure: the messages still answer.
            if !error.to_string().contains("no such table") {
                report
                    .failures
                    .push(format!("无法查询 zcode 用量账本：{error}"));
            }
            return;
        }
    };
    let rows = statement.query_map(rusqlite::params![since_ms], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<i64>>(3)?,
            row.get::<_, Option<i64>>(4)?,
            row.get::<_, Option<i64>>(5)?,
            row.get::<_, Option<i64>>(6)?,
            row.get::<_, Option<i64>>(7)?,
            row.get::<_, Option<i64>>(8)?,
        ))
    });
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            report
                .failures
                .push(format!("无法读取 zcode 用量账本：{error}"));
            return;
        }
    };
    for row in rows {
        let Ok((at_ms, provider, model, input, output, reasoning, cache_write, cache_read, total)) =
            row
        else {
            continue;
        };
        if at_ms <= 0 {
            continue;
        }
        let tokens = super::usage::reclassify_with_reasoning(
            input.unwrap_or(0).max(0) as u64,
            output.unwrap_or(0).max(0) as u64,
            reasoning.unwrap_or(0).max(0) as u64,
            cache_read.unwrap_or(0).max(0) as u64,
            cache_write.unwrap_or(0).max(0) as u64,
            total.and_then(|value| u64::try_from(value).ok()),
        );
        if tokens.total() == 0 {
            continue;
        }
        report.events.push(super::usage::OwnedUsageEvent {
            at_ms,
            tool: TOOL,
            provider: provider.filter(|value| !value.is_empty()),
            model: model.filter(|value| !value.is_empty()),
            tokens,
        });
    }
}

/// The messages: opencode's old row shape, with the usage inside the row's JSON.
///
/// The role and the tokens live inside the JSON, so both filters are `json_extract` with a
/// `json_valid` guard in a `CASE` (SQLite does not promise `AND` term order, and one malformed row
/// would otherwise fail the whole query).
fn message_events(
    conn: &Connection,
    since_ms: Option<i64>,
    report: &mut super::usage::UsageReadReport,
) {
    let mut statement = match conn.prepare(
        r"select time_created, data
          from message
          where (?1 is null or time_created >= ?1)
            and case when json_valid(data) then json_extract(data, '$.role') end = 'assistant'
            and case when json_valid(data) then json_extract(data, '$.tokens') end is not null",
    ) {
        Ok(statement) => statement,
        Err(error) => {
            if !error.to_string().contains("no such table") {
                report
                    .failures
                    .push(format!("无法查询 zcode 消息：{error}"));
            }
            return;
        }
    };
    let rows = match statement.query_map(rusqlite::params![since_ms], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
    }) {
        Ok(rows) => rows,
        Err(error) => {
            report
                .failures
                .push(format!("无法读取 zcode 消息：{error}"));
            return;
        }
    };
    for row in rows {
        let Ok((at_ms, Some(data))) = row else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<serde_json::Value>(&data) else {
            continue;
        };
        let Some(usage) = super::usage::zcode_usage_of_message(&data) else {
            continue;
        };
        report.events.push(super::usage::OwnedUsageEvent {
            at_ms,
            tool: TOOL,
            provider: usage.provider,
            model: usage.model,
            tokens: usage.tokens,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The columns this reader touches, in the shape the real store has (an extra column or two is
    /// fine, a missing one is not).
    fn temp_db() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("db.sqlite");
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(
            "CREATE TABLE session (
                id TEXT PRIMARY KEY,
                parent_id TEXT,
                title TEXT,
                directory TEXT,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                time_deleted INTEGER
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT
            );
            CREATE TABLE model_usage (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                started_at INTEGER NOT NULL,
                provider_id TEXT,
                model_id TEXT,
                input_tokens INTEGER,
                output_tokens INTEGER,
                reasoning_tokens INTEGER,
                cache_creation_input_tokens INTEGER,
                cache_read_input_tokens INTEGER,
                computed_total_tokens INTEGER
            );",
        )
        .expect("schema");
        (dir, path)
    }

    fn insert_session(path: &Path, id: &str, parent: Option<&str>, updated: i64) {
        let conn = Connection::open(path).expect("open");
        conn.execute(
            "INSERT INTO session (id, parent_id, title, directory, time_created, time_updated)
             VALUES (?1, ?2, 'title', 'F:/proj', ?3, ?3)",
            rusqlite::params![id, parent, updated],
        )
        .expect("insert session");
    }

    fn insert_message(path: &Path, id: &str, session: &str, at: i64, data: &str) {
        let conn = Connection::open(path).expect("open");
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, time_updated, data)
             VALUES (?1, ?2, ?3, ?3, ?4)",
            rusqlite::params![id, session, at, data],
        )
        .expect("insert message");
    }

    #[test]
    fn a_live_session_carries_its_turns_and_tokens_from_the_messages() {
        let (dir, path) = temp_db();
        insert_session(&path, "sess_a", None, 1_796_220_782_565);
        insert_message(
            &path,
            "m1",
            "sess_a",
            1_796_220_600_000,
            r#"{"role":"user","content":"hi"}"#,
        );
        insert_message(
            &path,
            "m2",
            "sess_a",
            1_796_220_780_000,
            r#"{"role":"assistant","tokens":{"total":500,"input":400,"output":100}}"#,
        );

        let payload = list_at(&path).expect("list");
        assert_eq!(payload.sessions.len(), 1, "{:?}", payload.warnings);
        let session = &payload.sessions[0];
        assert_eq!(session.tool, "zcode");
        assert_eq!(session.id, "sess_a");
        assert_eq!(session.cwd, "F:/proj");
        assert_eq!(session.stats.turns, Some(1));
        assert_eq!(session.stats.tokens, Some(500));
        // The message is newer than the row, so it is what "last talked" says.
        assert_eq!(session.stats.last_at_ms, Some(1_796_220_780_000));
        drop(dir);
    }

    /// The ledger only starts part-way through the history: a session it covers gives the exact
    /// sum, and one it does not falls back to the messages rather than reading as zero.
    #[test]
    fn the_usage_ledger_wins_where_it_has_rows_and_the_messages_where_it_does_not() {
        let (dir, path) = temp_db();
        insert_session(&path, "covered", None, 1_796_220_782_565);
        insert_message(
            &path,
            "m1",
            "covered",
            1_796_220_600_000,
            r#"{"role":"assistant","tokens":{"total":500}}"#,
        );
        let conn = Connection::open(&path).expect("open");
        conn.execute(
            "INSERT INTO model_usage (id, session_id, started_at, provider_id, model_id, computed_total_tokens)
             VALUES ('u1', 'covered', 1796220000000, 'workbuddy', 'glm-5.3-flash', 900)",
            [],
        )
        .expect("insert usage");

        insert_session(&path, "old", None, 1_790_000_000_000);
        insert_message(
            &path,
            "m2",
            "old",
            1_790_000_000_000,
            r#"{"role":"assistant","tokens":{"total":700}}"#,
        );

        let payload = list_at(&path).expect("list");
        let by_id = |id: &str| {
            payload
                .sessions
                .iter()
                .find(|session| session.id == id)
                .expect("row")
                .clone()
        };
        assert_eq!(by_id("covered").stats.tokens, Some(900));
        assert_eq!(by_id("old").stats.tokens, Some(700));
        drop(dir);
    }

    #[test]
    fn a_deleted_session_is_not_listed_and_a_missing_store_is_not_an_error() {
        let (dir, path) = temp_db();
        insert_session(&path, "sess_a", None, 1_796_220_782_565);
        let conn = Connection::open(&path).expect("open");
        conn.execute(
            "UPDATE session SET time_deleted = time_updated WHERE id = 'sess_a'",
            [],
        )
        .expect("tombstone");
        assert!(list_at(&path).expect("list").sessions.is_empty());
        assert!(list_at(&dir.path().join("nope.sqlite"))
            .expect("missing store")
            .sessions
            .is_empty());
        drop(dir);
    }

    #[test]
    fn deleting_stamps_the_session_and_the_subagents_filed_under_it() {
        let (dir, path) = temp_db();
        insert_session(&path, "parent", None, 1_796_220_782_565);
        insert_session(&path, "child", Some("parent"), 1_796_220_782_000);
        insert_session(&path, "grandchild", Some("child"), 1_796_220_781_000);
        insert_session(&path, "other", None, 1_796_220_780_000);

        assert!(exists_at(&path, "parent").expect("exists"));
        delete_at(&path, "parent").expect("delete");
        assert!(!exists_at(&path, "parent").expect("exists"));
        assert!(!exists_at(&path, "child").expect("exists"));
        assert!(!exists_at(&path, "grandchild").expect("exists"));
        assert!(exists_at(&path, "other").expect("exists"));
        drop(dir);
    }

    #[test]
    fn deleting_an_unknown_id_says_so() {
        let (dir, path) = temp_db();
        let error = delete_at(&path, "nope").expect_err("unknown id");
        assert!(error.contains("找不到"), "{error}");
        drop(dir);
    }

    #[test]
    fn the_ledger_carries_the_classes_and_moves_the_cached_prompt_out_of_input() {
        let (dir, path) = temp_db();
        let conn = Connection::open(&path).expect("open");
        conn.execute(
            "INSERT INTO model_usage (id, session_id, started_at, provider_id, model_id,
                 input_tokens, output_tokens, reasoning_tokens, cache_creation_input_tokens,
                 cache_read_input_tokens, computed_total_tokens)
             VALUES ('u1', 'sess_a', 1796220774732, 'workbuddy', 'glm-5.3-flash',
                 273641, 99, 0, 0, 273088, 273740)",
            [],
        )
        .expect("insert");
        let report = usage_events_at(&path, None);
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.events.len(), 1);
        let event = &report.events[0];
        assert_eq!(event.tool, "zcode");
        assert_eq!(event.at_ms, 1_796_220_774_732);
        assert_eq!(event.tokens.input, 273_641 - 273_088);
        assert_eq!(event.tokens.cache_read, 273_088);
        assert_eq!(event.tokens.output, 99);
        assert_eq!(event.tokens.total(), 273_740);
        assert_eq!(event.provider.as_deref(), Some("workbuddy"));
        assert_eq!(event.model.as_deref(), Some("glm-5.3-flash"));
        drop(dir);
    }

    /// The ledger only covers the tail of the history: a request that predates it is still counted
    /// from its message, and one both records is counted once.
    #[test]
    fn the_ledger_and_the_messages_are_merged_without_counting_a_request_twice() {
        let (dir, path) = temp_db();
        insert_message(
            &path,
            "m1",
            "sess_a",
            1_790_000_000_000,
            r#"{"role":"assistant","modelId":"GLM-5.3-Flash","providerId":"account:bigmodel","tokens":{"total":480937,"input":477824,"output":3113,"cache":{"read":477056,"write":0}}}"#,
        );
        insert_message(
            &path,
            "m2",
            "sess_a",
            1_796_220_774_732,
            r#"{"role":"assistant","modelId":"glm-5.3-flash","providerId":"workbuddy","tokens":{"total":273740,"input":273641,"output":99,"cache":{"read":273088,"write":0}}}"#,
        );
        let conn = Connection::open(&path).expect("open");
        conn.execute(
            "INSERT INTO model_usage (id, session_id, started_at, provider_id, model_id,
                 input_tokens, output_tokens, reasoning_tokens, cache_creation_input_tokens,
                 cache_read_input_tokens, computed_total_tokens)
             VALUES ('u1', 'sess_a', 1796220774732, 'workbuddy', 'glm-5.3-flash',
                 273641, 99, 0, 0, 273088, 273740)",
            [],
        )
        .expect("insert");

        let report = usage_events_at(&path, None);
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.events.len(), 2, "{:?}", report.events);
        assert_eq!(report.events[0].tokens.total(), 480_937);
        assert_eq!(report.events[1].tokens.total(), 273_740);

        // The same read with a range start keeps only what is inside it.
        let ranged = usage_events_at(&path, Some(1_796_220_774_732));
        assert_eq!(ranged.events.len(), 1);
        drop(dir);
    }

    #[test]
    fn a_store_without_the_usage_tables_is_an_older_zcode_not_a_failure() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("db.sqlite");
        Connection::open(&path).expect("open");
        let report = usage_events_at(&path, None);
        assert!(report.events.is_empty());
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        drop(dir);
    }
}
