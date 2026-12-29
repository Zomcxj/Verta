//! zcode's history: the conversation, turns and context read from its own database.
//!
//! zcode is an opencode fork and keeps opencode's schema: `message` rows whose JSON carries the
//! role, and `part` rows under them holding the content (`text`, `reasoning`, `tool`, `file`,
//! `patch`). The shared `conversation::opencode_page` reader already folds exactly that shape, so
//! this module points it at zcode's database instead of writing a second folder. A store zcode
//! writes that opencode's own reader has never been asked about (`session_v2`, `session_message`,
//! `session_part`) is simply absent here, and the reader's own table checks fall through to the
//! v1 path.
//!
//! Turns are cut one per prompt from the `message` table: the user message opens the turn, and
//! the answers under it are the turn's. The tokens come from zcode's `model_usage` ledger (one row
//! per request, keyed by `parent_user_message_id`) where it has rows for the turn, and from the
//! answers' own `tokens.total` otherwise - the same cut `zcode.rs` already makes for a session.
//! The wall clock is the ledger's (`started_at`, `completed_at`, `first_token_at`) where it has it.
//!
//! Context is the newest assistant message's prompt occupancy - its `input` plus cache reads -
//! which is what the next call has to carry. zcode records no context window here, so `window`
//! stays `None` rather than a guessed number.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension};

use super::chat_service::ContextUsage;
use super::conversation::{ConversationPage, TurnStat, TurnUsage};
use super::panel::SessionPanel;

/// One page of a zcode session, oldest first, on the shared opencode reader.
///
/// The database path is the only thing that differs from opencode's own store; the schema the
/// reader expects (`message`, `part`, `session.revert`) is present in zcode's.
pub(crate) fn page(
    db: &Path,
    session_id: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ConversationPage, String> {
    super::conversation::opencode_page(db, session_id, cursor, limit)
}

/// One image block's bytes as a `data:` URL, from the same reader opencode uses.
pub(crate) fn image(
    db: &Path,
    session_id: &str,
    block_id: &str,
) -> Result<Option<String>, String> {
    super::conversation::opencode_image(db, session_id, block_id)
}

/// The background units a session left running.
///
/// zcode has no `job` table to read: its units are workflow nodes, which the pane has no way to
/// cancel, so an empty panel is the honest answer rather than a row with no control.
pub(crate) fn panel(db: &Path, session_id: &str) -> Result<SessionPanel, String> {
    super::panel::opencode_panel(db, session_id)
}

/// One entry per turn of a zcode session, oldest first.
///
/// A turn is one message the reader typed and every answer under it, the same cut the opencode
/// reader takes from the same `message` table. The tokens are the ledger's (`model_usage`, one
/// row per model call with `computed_total_tokens`) wherever the ledger has rows for that turn,
/// and the answers' own `tokens.total` otherwise - the two agree where they overlap (the same
/// rule `zcode.rs` applies to a whole session), so merging them counts each request once.
/// `active_ms` is the writing window the ledger measured for the turn's calls, left out when no
/// row carries the stamps.
pub(crate) fn turns(db: &Path, session_id: &str) -> Result<Vec<TurnStat>, String> {
    if !db.is_file() {
        return Ok(Vec::new());
    }
    let conn = super::zcode::open_read_only(db)?;
    let ledger = ledger_by_message(&conn, session_id);
    let mut statement = conn
        .prepare(
            "SELECT id, time_created, data FROM message
              WHERE session_id = ?1
              ORDER BY time_created, id",
        )
        .map_err(|error| format!("读取 zcode 回合失败：{error}"))?;
    let rows = statement
        .query_map([session_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|error| format!("读取 zcode 回合失败：{error}"))?;
    // The open turn: the prompt that opened it, the last thing written under it, and the tokens
    // its answers report for themselves until the ledger answers for them instead.
    let mut open: Option<OpenTurn> = None;
    let mut turns = Vec::new();
    for row in rows {
        let (id, at_ms, data) = row.map_err(|error| format!("读取 zcode 回合失败：{error}"))?;
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&data) else {
            continue;
        };
        match value["role"].as_str() {
            Some("user") => {
                if let Some(turn) = open.take() {
                    turns.push(finish_turn(turn, &ledger));
                }
                open = Some(OpenTurn {
                    user_id: Some(id),
                    user_ms: at_ms,
                    last_ms: at_ms,
                    message_tokens: 0,
                    model: None,
                });
            }
            Some("assistant") => {
                let turn = open.get_or_insert(OpenTurn {
                    user_id: None,
                    user_ms: at_ms,
                    last_ms: at_ms,
                    message_tokens: 0,
                    model: None,
                });
                turn.last_ms = at_ms;
                turn.message_tokens += value["tokens"]["total"].as_u64().unwrap_or(0);
                if let Some(model) = value["modelId"]
                    .as_str()
                    .or_else(|| value["model"].as_str())
                {
                    turn.model = Some(model.to_string());
                }
            }
            _ => {}
        }
    }
    if let Some(turn) = open.take() {
        turns.push(finish_turn(turn, &ledger));
    }
    Ok(turns)
}

/// The turn closed into the `TurnStat` the pane reads.
fn finish_turn(
    turn: OpenTurn,
    ledger: &std::collections::HashMap<String, (u64, Option<i64>)>,
) -> TurnStat {
    let (ledger_tokens, active_ms) = turn
        .user_id
        .as_deref()
        .and_then(|id| ledger.get(id).cloned())
        .unwrap_or((0, None));
    let tokens = if ledger_tokens > 0 {
        ledger_tokens
    } else {
        turn.message_tokens
    };
    TurnStat {
        at_ms: turn.last_ms,
        ms: (turn.last_ms - turn.user_ms).max(0),
        active_ms,
        tokens,
        model: turn.model,
        turn_id: turn.user_id,
    }
}

/// The prompt that opened a turn, kept while the turn is being read.
struct OpenTurn {
    user_id: Option<String>,
    user_ms: i64,
    last_ms: i64,
    message_tokens: u64,
    model: Option<String>,
}

/// Each turn's ledger total and writing window, keyed by the prompt that opened it.
///
/// `model_usage` names the prompt a request answers (`parent_user_message_id`) and stamps the
/// first token and the completion of each call; a turn's window is the span its calls took, from
/// the first token of the first call to the completion of the last.
fn ledger_by_message(
    conn: &Connection,
    session_id: &str,
) -> std::collections::HashMap<String, (u64, Option<i64>)> {
    let mut by_turn: std::collections::HashMap<String, (u64, Option<i64>, i64, i64)> =
        Default::default();
    let Ok(mut statement) = conn.prepare(
        "SELECT parent_user_message_id, computed_total_tokens, first_token_at, completed_at
           FROM model_usage
          WHERE session_id = ?1 AND parent_user_message_id IS NOT NULL",
    ) else {
        return Default::default();
    };
    let Ok(rows) = statement.query_map([session_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, Option<i64>>(2)?,
            row.get::<_, Option<i64>>(3)?,
        ))
    }) else {
        return Default::default();
    };
    for (message, tokens, first, done) in rows.flatten() {
        let entry = by_turn.entry(message).or_insert((0, None, i64::MAX, i64::MIN));
        entry.0 += u64::try_from(tokens.unwrap_or(0).max(0)).unwrap_or(0);
        if let Some(first) = first {
            if first < entry.2 {
                entry.2 = first;
            }
        }
        if let Some(done) = done {
            if done > entry.3 {
                entry.3 = done;
            }
        }
    }
    by_turn
        .into_iter()
        .map(|(message, (tokens, _none, first, done))| {
            let active = (first != i64::MAX && done != i64::MIN && done > first)
                .then_some(done - first);
            (message, (tokens, active))
        })
        .collect()
}

/// What the turns after `since_ms` wrote, for the speed of the turn the pane watched.
pub(crate) fn turn_tokens(db: &Path, session_id: &str, since_ms: i64) -> Result<TurnUsage, String> {
    let turns = turns(db, session_id)?;
    let relevant: Vec<&TurnStat> = turns.iter().filter(|turn| turn.at_ms >= since_ms).collect();
    Ok(TurnUsage {
        output: relevant.iter().map(|turn| turn.tokens).sum(),
        model: relevant.last().and_then(|turn| turn.model.clone()),
    })
}

/// The prompt occupancy of the newest assistant message: what it sent, which is its `input` plus
/// the cache reads. zcode keeps no context window here, so the window is left unset.
pub(crate) fn context(db: &Path, session_id: &str) -> Result<ContextUsage, String> {
    let empty = ContextUsage {
        used: 0,
        window: None,
        model: None,
    };
    if !db.is_file() {
        return Ok(empty);
    }
    let conn = super::zcode::open_read_only(db)?;
    let row = conn
        .query_row(
            "SELECT data FROM message
              WHERE session_id = ?1
                AND case when json_valid(data) then json_extract(data, '$.role') end = 'assistant'
              ORDER BY time_created DESC, id DESC
              LIMIT 1",
            [session_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|error| format!("读取 zcode 上下文失败：{error}"))?;
    let Some(data) = row else {
        return Ok(empty);
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&data) else {
        return Ok(empty);
    };
    let tokens = &value["tokens"];
    let input = tokens["input"].as_u64().unwrap_or(0);
    let cache = tokens["cache"]["read"].as_u64().unwrap_or(0);
    Ok(ContextUsage {
        used: input + cache,
        window: None,
        model: value["modelId"]
            .as_str()
            .or_else(|| value["model"].as_str())
            .map(str::to_string),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// The columns this reader touches, matching the real store's shape.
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
                revert TEXT,
                time_deleted INTEGER
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE model_usage (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                parent_user_message_id TEXT,
                started_at INTEGER NOT NULL,
                first_token_at INTEGER,
                completed_at INTEGER,
                computed_total_tokens INTEGER
            );",
        )
        .expect("schema");
        (dir, path)
    }

    #[test]
    fn turns_merge_the_ledger_and_the_message_tokens_and_keep_the_last_answer() {
        let (dir, path) = temp_db();
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(
            "INSERT INTO session (id, title, directory, time_created, time_updated)
               VALUES ('s1', 'title', 'F:/proj', 1, 1);
             INSERT INTO message (id, session_id, time_created, time_updated, data)
               VALUES ('u1', 's1', 1000, 1000, '{\"role\":\"user\"}');
             INSERT INTO message (id, session_id, time_created, time_updated, data)
               VALUES ('a1', 's1', 2000, 2000, '{\"role\":\"assistant\",\"modelId\":\"glm-5.3-flash\",\"tokens\":{\"total\":350}}');
             INSERT INTO model_usage (id, session_id, parent_user_message_id, started_at,
                                      first_token_at, completed_at, computed_total_tokens)
               VALUES ('mu1', 's1', 'u1', 1000, 1500, 2000, 900);",
        )
        .expect("seed");

        let turns = turns(&path, "s1").expect("turns");
        assert_eq!(turns.len(), 1);
        let turn = &turns[0];
        assert_eq!(turn.at_ms, 2000);
        assert_eq!(turn.ms, 1000);
        // The ledger wins where it has rows for the turn, exactly as `zcode.rs` does per session.
        assert_eq!(turn.tokens, 900);
        assert_eq!(turn.active_ms, Some(500));
        assert_eq!(turn.model.as_deref(), Some("glm-5.3-flash"));
        assert_eq!(turn.turn_id.as_deref(), Some("u1"));
        drop(dir);
    }

    #[test]
    fn a_turn_without_ledger_rows_falls_back_to_its_messages() {
        let (dir, path) = temp_db();
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(
            "INSERT INTO message (id, session_id, time_created, time_updated, data)
               VALUES ('u1', 's1', 1000, 1000, '{\"role\":\"user\"}');
             INSERT INTO message (id, session_id, time_created, time_updated, data)
               VALUES ('a1', 's1', 2000, 2000, '{\"role\":\"assistant\",\"modelId\":\"m\",\"tokens\":{\"total\":700}}');",
        )
        .expect("seed");
        let turns = turns(&path, "s1").expect("turns");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].tokens, 700);
        assert_eq!(turns[0].active_ms, None, "no stamps, no window");
        drop(dir);
    }

    #[test]
    fn a_missing_store_is_empty() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert!(turns(&dir.path().join("nope.sqlite"), "s1")
            .expect("missing store")
            .is_empty());
        drop(dir);
    }

    #[test]
    fn context_is_the_newest_answer_prompt_occupancy() {
        let (dir, path) = temp_db();
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(
            "INSERT INTO message (id, session_id, time_created, time_updated, data)
               VALUES ('m1', 's1', 1000, 1000, '{\"role\":\"assistant\",\"modelId\":\"m-a\",\"tokens\":{\"input\":100,\"cache\":{\"read\":20}}}');
             INSERT INTO message (id, session_id, time_created, time_updated, data)
               VALUES ('m2', 's1', 2000, 2000, '{\"role\":\"assistant\",\"modelId\":\"m-b\",\"tokens\":{\"input\":400,\"cache\":{\"read\":33}}}');
             INSERT INTO message (id, session_id, time_created, time_updated, data)
               VALUES ('m3', 's1', 3000, 3000, '{\"role\":\"user\"}');",
        )
        .expect("seed");
        let usage = context(&path, "s1").expect("context");
        assert_eq!(usage.used, 433);
        assert_eq!(usage.window, None);
        assert_eq!(usage.model.as_deref(), Some("m-b"));
        drop(dir);
    }
}
