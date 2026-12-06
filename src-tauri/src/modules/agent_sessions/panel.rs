//! What a session is running beside its conversation: the model it is set to, and the work that
//! outlived the message that started it.
//!
//! A background shell and a subagent both keep running after the tool call that began them has
//! finished, so the transcript cannot show them: its last block already says `completed`. They are
//! recorded separately - opencode writes a `job` row per background unit and a `session.model` on
//! the session itself - and this module reads both, read-only, from the store that is already on
//! disk. Nothing here needs the service: a pane opened on a stopped service still knows which model
//! the session used and what it left running.

use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

/// More than this many jobs is not a panel, it is a log: the newest ones are what is running.
const MAX_JOBS: usize = 12;

/// One unit of work the session started and has not finished.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelJob {
    /// The store's own id for the unit (`sh_...` for a shell, the message id for an agent).
    pub id: String,
    /// "shell" | "agent" | whatever else the store calls it.
    pub kind: String,
    /// What it is doing: the command line for a shell, the session title for a subagent.
    pub title: String,
    pub status: String,
    pub since_ms: i64,
    /// The child session a subagent runs as, when the store names one.
    pub child_session_id: Option<String>,
}

/// The model a session is set to, and what it has running.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPanel {
    pub model: Option<String>,
    pub provider: Option<String>,
    /// How much thinking the model is asked for; opencode calls it `variant`.
    pub effort: Option<String>,
    pub jobs: Vec<PanelJob>,
}

/// The model and the running jobs of one opencode session.
pub fn opencode_panel(store: &Path, session_id: &str) -> Result<SessionPanel, String> {
    let conn = Connection::open_with_flags(store, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| format!("cannot open the opencode store: {error}"))?;
    let mut panel = SessionPanel::default();
    if let Some(model) = session_model(&conn, session_id)? {
        panel.model = model.0;
        panel.provider = model.1;
        panel.effort = model.2;
    }
    panel.jobs = running_jobs(&conn, session_id)?;
    Ok(panel)
}

/// Model choice kept on a session row: (model id, provider id, effort/variant).
type ModelChoice = (Option<String>, Option<String>, Option<String>);

/// The session's own model choice, read from its row.
///
/// The row keeps it as JSON, and it is the same JSON the assistant messages carry per message: the
/// session's copy is what the next call will use, which is what the pane is asking about.
///
/// Two tables hold sessions, and which one a session is in depends on when it was written:
/// `session_v2` is what opencode writes today (38 of 48 sessions on this machine) and `session` is
/// the older one. Reading only the older table reported no model for every session made since the
/// change - measured on a live session whose `session_v2` row carried
/// `{"id":"deepseek-v4.1-flash","providerID":"workbuddy","variant":"max"}` while `session` had no
/// row for it at all.
fn session_model(
    conn: &Connection,
    session_id: &str,
) -> Result<Option<ModelChoice>, String> {
    let raw = model_column(conn, "session_v2", session_id)?
        .or(model_column(conn, "session", session_id)?);
    let Some(raw) = raw else {
        return Ok(None);
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Ok(None);
    };
    let text = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .filter(|part| !part.is_empty())
            .map(str::to_string)
    };
    Ok(Some((text("id"), text("providerID"), text("variant"))))
}

/// The `model` column of one session row, from the table that has it.
fn model_column(
    conn: &Connection,
    table: &str,
    session_id: &str,
) -> Result<Option<String>, String> {
    if !table_exists(conn, table) {
        return Ok(None);
    }
    let sql = format!("SELECT model FROM {table} WHERE id = ?1");
    let raw: Option<Option<String>> = conn
        .query_row(&sql, [session_id], |row| row.get(0))
        .ok();
    Ok(raw.flatten())
}

/// The jobs this session left running.
///
/// `session_id` is the session the work belongs to. A subagent is also a child session, and the
/// store names it in `child_session_id`; its title is the child's own, so a row that only has an id
/// still says something a reader can act on.
fn running_jobs(conn: &Connection, session_id: &str) -> Result<Vec<PanelJob>, String> {
    if !table_exists(conn, "job") {
        return Ok(Vec::new());
    }
    let mut statement = conn
        .prepare(
            "SELECT id, kind, title, status, time_created, child_session_id \
             FROM job WHERE session_id = ?1 AND status = 'running' \
             ORDER BY time_created DESC LIMIT ?2",
        )
        .map_err(|error| format!("cannot read the job table: {error}"))?;
    let rows = statement
        .query_map(rusqlite::params![session_id, MAX_JOBS as i64], |row| {
            Ok(PanelJob {
                id: row.get(0)?,
                kind: row.get(1)?,
                title: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                status: row.get(3)?,
                since_ms: row.get(4)?,
                child_session_id: row.get(5)?,
            })
        })
        .map_err(|error| format!("cannot read the job table: {error}"))?;
    let mut jobs = Vec::new();
    for row in rows {
        jobs.push(row.map_err(|error| format!("cannot read a job row: {error}"))?);
    }
    Ok(jobs)
}

/// Whether this store has the table at all: a store from before it existed is not an error.
fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |_| Ok(()),
    )
    .is_ok()
}

/// The panel of one session.
///
/// claude keeps no such record: its background work lives inside one process, and the pane reads
/// what that process says on its own stream. It answers an empty panel rather than an error, so the
/// caller does not have to special-case the tool.
#[tauri::command]
pub async fn agent_panel(tool: String, session_id: String) -> Result<SessionPanel, String> {
    match tool.as_str() {
        "opencode" => {
            let store = super::opencode::default_db_path().ok_or(
                "cannot locate the home directory, so the opencode store is unknown",
            )?;
            crate::modules::fs::blocking(move || opencode_panel(&store, &session_id)).await
        }
        "claude" => Ok(SessionPanel::default()),
        other => Err(format!("unsupported tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn store(sql: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("opencode.db");
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(sql).expect("schema");
        (dir, path)
    }

    const SCHEMA: &str = "
        CREATE TABLE session (
            id TEXT PRIMARY KEY,
            parent_id TEXT,
            title TEXT,
            model TEXT,
            time_updated INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE session_v2 (
            id TEXT PRIMARY KEY,
            parent_id TEXT,
            title TEXT,
            model TEXT,
            time_updated INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE job (
            notification_id TEXT,
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            child_session_id TEXT,
            kind TEXT NOT NULL,
            title TEXT,
            status TEXT NOT NULL,
            time_created INTEGER NOT NULL DEFAULT 0,
            time_updated INTEGER NOT NULL DEFAULT 0
        );
    ";

    #[test]
    fn reads_the_model_of_a_session_in_today_s_table() {
        // Measured on this machine: 38 of 48 sessions live in `session_v2` and the older `session`
        // has no row for them, so reading only the older table reported no model for every session
        // made since opencode changed - including the one the pane was open on.
        let (_dir, path) = store(SCHEMA);
        let conn = Connection::open(&path).expect("open");
        conn.execute(
            "INSERT INTO session_v2 (id, model) VALUES ('ses_new', ?1)",
            [r#"{"id":"deepseek-v4.1-flash","providerID":"workbuddy","variant":"max"}"#],
        )
        .expect("row");

        let panel = opencode_panel(&path, "ses_new").expect("panel");
        assert_eq!(panel.model.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(panel.effort.as_deref(), Some("max"));
    }

    #[test]
    fn reads_the_model_and_how_much_thinking_it_is_asked_for() {
        let (_dir, path) = store(SCHEMA);
        let conn = Connection::open(&path).expect("open");
        conn.execute(
            "INSERT INTO session (id, model) VALUES ('ses_1', ?1)",
            [r#"{"id":"glm-5.3-flash","providerID":"workbuddy","variant":"max"}"#],
        )
        .expect("row");

        let panel = opencode_panel(&path, "ses_1").expect("panel");
        assert_eq!(panel.model.as_deref(), Some("glm-5.3-flash"));
        assert_eq!(panel.provider.as_deref(), Some("workbuddy"));
        assert_eq!(panel.effort.as_deref(), Some("max"));
        assert!(panel.jobs.is_empty());
    }

    #[test]
    fn reads_the_background_work_that_outlived_its_message() {
        // The transcript cannot show these: the tool call that started them already says
        // `completed`. The panel is where they stay visible.
        let (_dir, path) = store(SCHEMA);
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(
            r#"
            INSERT INTO session (id) VALUES ('ses_1');
            INSERT INTO job (id, session_id, kind, title, status, time_created, child_session_id)
            VALUES ('sh_1', 'ses_1', 'shell', 'pnpm dev', 'running', 100, NULL);
            INSERT INTO job (id, session_id, kind, title, status, time_created, child_session_id)
            VALUES ('msg_1', 'ses_1', 'agent', '调研 X (@explore subagent)', 'running', 200, 'ses_child');
            INSERT INTO job (id, session_id, kind, title, status, time_created, child_session_id)
            VALUES ('sh_2', 'ses_1', 'shell', 'pnpm build', 'completed', 300, NULL);
            INSERT INTO job (id, session_id, kind, title, status, time_created, child_session_id)
            VALUES ('sh_3', 'ses_other', 'shell', 'other session', 'running', 400, NULL);
            "#,
        )
        .expect("rows");

        let panel = opencode_panel(&path, "ses_1").expect("panel");
        // Newest first, this session only, and only what is still running.
        assert_eq!(panel.jobs.len(), 2);
        assert_eq!(panel.jobs[0].id, "msg_1");
        assert_eq!(panel.jobs[0].kind, "agent");
        assert_eq!(panel.jobs[0].child_session_id.as_deref(), Some("ses_child"));
        assert_eq!(panel.jobs[1].id, "sh_1");
        assert_eq!(panel.jobs[1].title, "pnpm dev");
        assert_eq!(panel.jobs[1].status, "running");
    }

    #[test]
    fn a_store_without_the_tables_is_an_empty_panel_not_an_error() {
        // An older store, or a fresh one: the pane still draws, with nothing to report.
        let (_dir, path) = store("CREATE TABLE session_v2 (id TEXT);");
        let panel = opencode_panel(&path, "ses_1").expect("panel");
        assert_eq!(panel, SessionPanel::default());
    }

    #[test]
    fn a_session_with_no_model_row_reports_nothing_rather_than_a_guess() {
        let (_dir, path) = store(SCHEMA);
        let conn = Connection::open(&path).expect("open");
        conn.execute("INSERT INTO session (id, model) VALUES ('ses_1', NULL)", [])
            .expect("row");
        let panel = opencode_panel(&path, "ses_1").expect("panel");
        assert_eq!(panel.model, None);
        assert_eq!(panel.effort, None);
    }
}