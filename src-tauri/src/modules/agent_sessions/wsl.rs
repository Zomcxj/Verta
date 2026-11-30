//! Reads a distro's opencode session store.
//!
//! The store lives inside the distro's filesystem and comes to gigabytes, and
//! its database is a WAL one. Reading it across `\\wsl.localhost` cannot take
//! the shared-memory lock that needs (measured: fourteen seconds, then
//! `database is locked`), and the `immutable=1` fallback answers quickly but
//! ignores whatever has not been checkpointed, so it can quietly report a stale
//! list. A query run inside the distro is the only read that sees all of it,
//! which is what this does.
//!
//! The query travels as a file rather than as an argument: `wsl.exe` rewrites
//! quotes and newlines on the way through, and a multi-line program does not
//! survive that.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;

use super::opencode::TOOL;
use super::stats::SessionStats;
use super::types::{AgentSession, AgentSessionsPayload};

/// Rows asked for, matching what the reader for this machine asks for: the panel
/// shows the newest sessions and the store is far too large to walk.
const MAX_ROWS: usize = 200;

/// The query, run by the distro's own python3. `__LIMIT__` is substituted so the
/// count is spelled once.
const SCRIPT: &str = r#"import json, os, sqlite3, sys

path = os.path.expanduser("~/.local/share/opencode/opencode.db")
if not os.path.isfile(path):
    sys.stderr.write("这个发行版里没有 opencode 数据库，可能还没在里面跑过 opencode：" + path)
    sys.exit(0)

con = sqlite3.connect("file:" + path + "?mode=ro", uri=True, timeout=3)
rows = None
for table in ("session_v2", "session"):
    try:
        # Turns / tokens / last-talked time follow the same rules as the query for this
        # machine; give NULL when an old store has no tokens columns.
        cols = {r[1] for r in con.execute("pragma table_info('" + table + "')")}
        tokens = (
            "coalesce(tokens_input,0)+coalesce(tokens_output,0)+coalesce(tokens_reasoning,0)"
            "+coalesce(tokens_cache_read,0)+coalesce(tokens_cache_write,0)"
            if "tokens_input" in cols else "NULL"
        )
        # Two generations of message table: new versions write `session_message` (the
        # `type` column is the role), old ones write `message` (the role sits in the JSON
        # under data). Prefer the new table: the old one stops being updated once both exist.
        msg_tables = {r[0] for r in con.execute("select name from sqlite_master where type='table'")}
        if "session_message" in msg_tables:
            msg_table, is_user = "session_message", "m.type = 'user'"
        elif "message" in msg_tables:
            msg_table, is_user = "message", "json_extract(m.data, '$.role') = 'user'"
        else:
            msg_table, is_user = None, None
        # Turns count **user messages** (the assistant posts several per turn).
        turns = (
            "(select count(*) from " + msg_table + " m where m.session_id = " + table + ".id and " + is_user + ")"
            if msg_table else "NULL"
        )
        rows = con.execute(
            "select id, parent_id, title, directory, time_updated, "
            + turns + ", "
            + tokens + ", "
            "(select max(m.time_created) from " + (msg_table or "message") + " m where m.session_id = " + table + ".id) "
            "from " + table + " order by time_updated desc limit __LIMIT__"
        ).fetchall()
    except sqlite3.Error:
        continue
    break
if rows is None:
    sys.stderr.write("这个发行版的 opencode 数据库里既没有 session_v2 也没有 session 表")
    sys.exit(0)

for row in rows:
    print(json.dumps({
        "id": row[0],
        "parentId": row[1],
        "title": row[2] if row[2] is None else str(row[2]),
        "directory": row[3],
        "updatedAtMs": row[4],
        "turns": row[5],
        "tokens": row[6],
        "lastAtMs": row[7],
    }))
"#;

/// The question asked from inside a distro, by that distro's own python3.
///
/// The service listens on that distro's loopback interface, which this machine cannot reach, so the
/// request is made from inside it. The URL rules mirror the ones the local reader applies: only
/// `http://<loopback>:<port>`, no credentials inside the URL, no other path, no proxy and no
/// redirect, because the password in that file opens one service on one endpoint.
const SERVICE_TURNS_PY: &str = r#"
import base64, ipaddress, json, os, sys, urllib.parse, urllib.request

MAX_BYTES = 4 * 1024 * 1024
path = os.path.expanduser("~/.local/state/opencode/service.json")
try:
    if os.path.getsize(path) > 64 * 1024:
        sys.exit(0)
    with open(path, "r", encoding="utf-8") as handle:
        service = json.load(handle)
except Exception:
    sys.exit(0)

url, password = service.get("url"), service.get("password")
if not isinstance(url, str) or not isinstance(password, str) or not password:
    sys.exit(0)

parts = urllib.parse.urlsplit(url)
if parts.scheme != "http" or parts.path not in ("", "/") or parts.query or parts.fragment:
    sys.exit(0)
if parts.username or parts.password:
    sys.exit(0)
try:
    port = parts.port
except ValueError:
    sys.exit(0)
host = parts.hostname
if not port or not host:
    sys.exit(0)
if host == "localhost":
    host = "127.0.0.1"
try:
    if not ipaddress.ip_address(host).is_loopback:
        sys.exit(0)
except ValueError:
    sys.exit(0)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


token = base64.b64encode(("opencode:" + password).encode()).decode()
request = urllib.request.Request(
    "http://{}:{}/api/session/active".format(host, port),
    headers={"Authorization": "Basic " + token},
)
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
try:
    with opener.open(request, timeout=3) as answer:
        body = answer.read(MAX_BYTES + 1)
except Exception:
    sys.exit(0)
if len(body) > MAX_BYTES:
    sys.exit(0)

try:
    data = json.loads(body.decode("utf-8"))["data"]
except Exception:
    sys.exit(0)
if not isinstance(data, dict):
    sys.exit(0)

ids = []
for session_id, entry in data.items():
    if not isinstance(session_id, str) or not isinstance(entry, dict):
        sys.exit(0)
    # Every entry is an active session by contract; anything else is a payload this cannot read.
    if entry.get("type") != "running":
        sys.exit(0)
    ids.append(session_id)
print(json.dumps(ids))

"#;

/// Asks a distro's own opencode service which sessions are mid-turn.
///
/// `None` when there is nothing to ask, in the same sense as the local read.
pub(crate) fn running_ids(distro: &str) -> Option<Vec<String>> {
    let out = crate::modules::workspace::wsl_exec_capture(distro, "python3", &["-c", SERVICE_TURNS_PY])
        .ok()?;
    serde_json::from_str::<Vec<String>>(out.trim()).ok()
}

/// The list of sessions one distro has, or an error to show as-is.
pub(crate) fn list(distro: &str) -> Result<AgentSessionsPayload, String> {
    #[cfg(not(windows))]
    {
        let _ = distro;
        Err("只有 Windows 上的 Verta 能读取 WSL 发行版里的会话".to_string())
    }
    #[cfg(windows)]
    {
        let script = write_script()?;
        let inside = wsl_path(&script)
            .ok_or_else(|| format!("临时查询脚本不在磁盘上，无法让发行版读到：{}", script.display()));
        let stdout = inside.and_then(|path| {
            crate::modules::workspace::wsl_exec_capture(distro, "python3", &[&path])
                .map_err(|e| format!("在发行版 {distro} 内查询会话失败：{e}"))
        });
        let _ = std::fs::remove_file(&script);
        stdout.map(|stdout| parse_rows(&stdout))
    }
}

/// The delete, run by the distro's own python3.
///
/// The row is removed through opencode's own store, the way the local delete goes through
/// `opencode session delete`: the CLI also removes the session's child sessions and the rows that
/// hang off it, which a bare `DELETE FROM session` would leave behind as orphans. Running the CLI is
/// not an option here for the reason `resumeCommand` documents: `opencode` inside a distro is very
/// often the Windows executable (WSL interop), which resolves `$HOME` from its own filesystem and
/// therefore deletes from this machine's store instead of the distro's. The python below edits the
/// distro's database in place, in one transaction, so either the whole session goes or nothing does.
///
/// The id arrives as `sys.argv[1]` and is bound as a query parameter, never interpolated into a
/// statement; `validate_session_id` has already refused anything that is not a plain id.
const DELETE_PY: &str = r#"import json, os, sqlite3, sys

sid = sys.argv[1]
path = os.path.expanduser("~/.local/share/opencode/opencode.db")
if not os.path.isfile(path):
    sys.stderr.write("这个发行版里没有 opencode 数据库：" + path)
    sys.exit(1)

con = sqlite3.connect(path, timeout=5)
try:
    rows = con.execute("select name from sqlite_master where type='table'").fetchall()
    tables = {r[0] for r in rows}
    table = next((t for t in ("session_v2", "session") if t in tables), None)
    if table is None:
        sys.stderr.write("这个发行版的 opencode 数据库里既没有 session_v2 也没有 session 表")
        sys.exit(1)
    found = con.execute("select count(*) from " + table + " where id = ?", (sid,)).fetchone()[0]
    if not found:
        sys.stderr.write("opencode 里找不到会话 " + sid)
        sys.exit(1)
    # The session and every session below it: `parent_id` is how opencode records a child session,
    # and it nests, so this walks down rather than one level.
    doomed = {sid}
    frontier = [sid]
    while frontier:
        marks = ",".join("?" * len(frontier))
        children = [
            r[0]
            for r in con.execute(
                "select id from " + table + " where parent_id in (" + marks + ")", frontier
            )
        ]
        children = [c for c in children if c not in doomed]
        if not children:
            break
        doomed.update(children)
        frontier = children
    ordered = [sid] + [s for s in sorted(doomed) if s != sid]
    marks = ",".join("?" * len(ordered))
    # Every table that names a session goes with it. Which tables those are is read from the store
    # rather than listed here: this schema grows (a real one carries `session_part`, `todo`,
    # `session_share`, `instruction_state` ...), and a table added later would otherwise be left
    # holding rows for a session that no longer exists.
    for name in sorted(tables):
        cols = {r[1] for r in con.execute("pragma table_info('" + name + "')")}
        for column in ("session_id", "child_session_id"):
            if column in cols:
                con.execute(
                    "delete from " + name + " where " + column + " in (" + marks + ")", ordered
                )
        # A pointer is not ownership: a surviving session that forked from this one keeps its row,
        # it just stops naming a session that is gone. This column lives on the session table
        # itself, so it is cleared there too.
        if "fork_session_id" in cols:
            con.execute(
                "update " + name + " set fork_session_id = null where fork_session_id in ("
                + marks + ")",
                ordered,
            )
    for child in [s for s in ordered if s != sid]:
        con.execute("delete from " + table + " where id = ?", (child,))
    con.execute("delete from " + table + " where id = ?", (sid,))
    con.commit()
except sqlite3.Error as error:
    con.rollback()
    sys.stderr.write("删除 opencode 会话失败：" + str(error))
    sys.exit(1)
finally:
    con.close()
print(json.dumps({"deleted": len(ordered)}))
"#;

/// Deletes one session from a distro's store, or says why it could not.
///
/// The answer is checked the same way the local delete checks it: the distro's store is read again
/// afterwards, and only a store that no longer has the row counts as deleted.
pub(crate) fn delete(distro: &str, id: &str) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = (distro, id);
        Err("只有 Windows 上的 Verta 能删除 WSL 发行版里的会话".to_string())
    }
    #[cfg(windows)]
    {
        crate::modules::workspace::validate_wsl_distro_name(distro)?;
        crate::modules::workspace::wsl_exec_capture(distro, "python3", &["-c", DELETE_PY, id])
            .map_err(|e| format!("在发行版 {distro} 内删除会话失败：{e}"))?;
        match exists(distro, id) {
            Ok(false) => Ok(()),
            Ok(true) => Err("删除后仍能读到该会话，可能没有真正删除".to_string()),
            Err(error) => Err(error),
        }
    }
}

/// Whether a distro's store still has this session.
///
/// Nothing printed is "could not tell", never "gone": a store that cannot be read must not report a
/// session as deleted, the same rule the local reader applies.
pub(crate) fn exists(distro: &str, id: &str) -> Result<bool, String> {
    #[cfg(not(windows))]
    {
        let _ = (distro, id);
        Err("只有 Windows 上的 Verta 能读取 WSL 发行版里的会话".to_string())
    }
    #[cfg(windows)]
    {
        crate::modules::workspace::validate_wsl_distro_name(distro)?;
        let out = crate::modules::workspace::wsl_exec_capture(
            distro,
            "python3",
            &["-c", EXISTS_PY, id],
        )
        .map_err(|e| format!("在发行版 {distro} 内查询会话失败：{e}"))?;
        match out.trim() {
            "1" => Ok(true),
            "0" => Ok(false),
            _ => Err(format!(
                "无法确认发行版 {distro} 里的会话是否已经删除：没有读到答案"
            )),
        }
    }
}

/// Prints `1` when the session is still there, `0` when it is not, and nothing at all when the
/// question cannot be asked - the caller treats a missing answer as "could not tell", never as
/// "gone".
const EXISTS_PY: &str = r#"import os, sqlite3, sys

sid = sys.argv[1]
path = os.path.expanduser("~/.local/share/opencode/opencode.db")
if not os.path.isfile(path):
    sys.exit(0)

try:
    con = sqlite3.connect("file:" + path + "?mode=ro", uri=True, timeout=3)
except sqlite3.Error:
    sys.exit(0)
try:
    tables = {r[0] for r in con.execute("select name from sqlite_master where type='table'")}
    table = next((t for t in ("session_v2", "session") if t in tables), None)
    if table is None:
        sys.exit(0)
    found = con.execute("select count(*) from " + table + " where id = ?", (sid,)).fetchone()[0]
except sqlite3.Error:
    sys.exit(0)
finally:
    con.close()
print("1" if found else "0")
"#;

/// Why a distro has no `pi` sessions to delete.
///
/// The platform's `pi` is the Windows binary, which WSL resolves to the same program, so the
/// sessions it writes stay on the Windows side and are deleted there. There is nothing inside the
/// distro to remove, and saying so is the honest answer rather than a silent success.
pub(crate) fn pi_has_no_store(distro: &str) -> String {
    format!("发行版 {distro} 里没有 pi 的会话（pi 的会话都在这台机器上）")
}

/// WSL resolves the platform's own `pi` to the Windows binary, so a distro has
/// no `~/.pi` store of its own. Saying so is the honest answer; an empty list
/// would read as "nothing there yet".
/// A distro has no pi sessions of its own, and saying so every time is noise.
///
/// The platform's `pi` is the Windows binary, which WSL resolves to the same program; the sessions
/// it writes stay on the Windows side and are listed there. That is a fixed fact about the tool, not
/// a condition that changes: reporting it made the list's footer carry a notice ("N more notices")
/// on every read with the WSL switch on, which reads as a fault to look into.
pub(crate) fn pi_is_absent(_distro: &str) -> AgentSessionsPayload {
    AgentSessionsPayload {
        sessions: Vec::new(),
        warnings: Vec::new(),
    }
}

/// Where a distro keeps its Claude Code store, as a path this machine can read.
///
/// Claude Code writes `~/.claude/projects` on whichever side it runs, so a distribution that has been
/// using it has its transcripts there. That is why answering "none" for every distro left anyone
/// running Claude Code in WSL with an empty list.
///
/// The store is plain JSONL, unlike opencode's database, so it needs no query run inside the distro:
/// the same reader that reads this machine's store reads it through the Windows share of the
/// distribution's filesystem. Both share names are tried, because `wsl.localhost` is what current
/// Windows offers and `wsl$` what older builds had.
#[cfg(any(windows, test))]
fn claude_root_at(distro: &str, home: &str, share: &str) -> PathBuf {
    let mut root = PathBuf::from(format!(r"\\{share}\{distro}"));
    for part in home
        .trim()
        .trim_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
    {
        root.push(part);
    }
    root.join(".claude").join("projects")
}

#[cfg(windows)]
pub(crate) fn claude_list(distro: &str) -> Result<AgentSessionsPayload, String> {
    let home = crate::modules::workspace::wsl_home(distro.to_string())
        .map_err(|e| format!("无法确定发行版 {distro} 的主目录：{e}"))?;
    for share in ["wsl.localhost", "wsl$"] {
        let root = claude_root_at(distro, &home, share);
        if root.is_dir() {
            return super::claude::list_at(&root);
        }
    }
    // A distribution that has never run Claude Code, or one whose filesystem this machine cannot
    // reach: no sessions, and nothing to say about it.
    Ok(AgentSessionsPayload::default())
}

#[cfg(not(windows))]
pub(crate) fn claude_list(_distro: &str) -> Result<AgentSessionsPayload, String> {
    Ok(AgentSessionsPayload::default())
}

#[cfg(test)]
mod claude_root_tests {
    use super::*;

    #[test]
    fn a_distro_s_store_is_reached_through_its_share() {
        // The path Claude Code's own reader expects, built for the Windows share of a distro.
        assert_eq!(
            claude_root_at("Ubuntu-22.04", "/home/cxj", "wsl.localhost"),
            PathBuf::from(r"\\wsl.localhost\Ubuntu-22.04\home\cxj\.claude\projects")
        );
        assert_eq!(
            claude_root_at("Ubuntu-22.04", "/home/cxj", "wsl$"),
            PathBuf::from(r"\\wsl$\Ubuntu-22.04\home\cxj\.claude\projects")
        );
    }

    #[test]
    fn a_home_that_arrives_with_fluff_lands_in_the_same_place() {
        // `$HOME` comes back from `wsl.exe` with whatever the shell printed around it.
        let wanted = PathBuf::from(r"\\wsl.localhost\D\home\me\.claude\projects");
        assert_eq!(claude_root_at("D", "/home/me/", "wsl.localhost"), wanted);
        assert_eq!(claude_root_at("D", "home/me", "wsl.localhost"), wanted);
        assert_eq!(claude_root_at("D", "/home/me\n", "wsl.localhost"), wanted);
    }
}

/// One line of the query's output.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRow {
    id: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    directory: Option<String>,
    #[serde(default)]
    updated_at_ms: i64,
    #[serde(default)]
    turns: Option<i64>,
    #[serde(default)]
    tokens: Option<i64>,
    #[serde(default)]
    last_at_ms: Option<i64>,
}

/// Turns the query's output into sessions. A line that does not parse is
/// reported rather than dropped, so a damaged row shows up instead of quietly
/// shrinking the list.
pub(crate) fn parse_rows(stdout: &str) -> AgentSessionsPayload {
    let mut sessions = Vec::new();
    let mut warnings = Vec::new();
    for line in stdout.lines().filter(|line| !line.trim().is_empty()) {
        match serde_json::from_str::<WireRow>(line) {
            Ok(row) => sessions.push(AgentSession {
                tool: TOOL.to_string(),
                id: row.id,
                title: row.title.unwrap_or_default(),
                cwd: row.directory.unwrap_or_default(),
                updated_at_ms: row.updated_at_ms,
                parent_id: row.parent_id,
                stats: SessionStats {
                    turns: row.turns.and_then(|count| u32::try_from(count).ok()),
                    tokens: row.tokens.and_then(|value| u64::try_from(value).ok()),
                    last_at_ms: row.last_at_ms,
                },
            }),
            Err(error) => {
                warnings.push(format!("跳过一行无法解析的发行版会话：{error}"));
            }
        }
    }
    AgentSessionsPayload { sessions, warnings }
}

fn script() -> String {
    SCRIPT.replace("__LIMIT__", &MAX_ROWS.to_string())
}

/// Writes the query somewhere the distro can read it. The platform temp
/// directory is on the Windows drive, which every distro has under `/mnt`.
///
/// The name carries a per-call counter as well as the process id: the panel
/// refreshes can overlap, and with a name derived from the process alone one
/// call's cleanup would delete the file out from under the other (measured: the
/// second query failed with "can't open file ... No such file or directory").
fn write_script() -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "verta-wsl-sessions-{}-{}.py",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&path, script())
        .map_err(|e| format!("写临时查询脚本失败（{}）：{e}", path.display()))?;
    Ok(path)
}

/// Windows path to the path a distro sees for the same file.
pub(crate) fn wsl_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    let mut chars = text.chars();
    let drive = chars.next()?;
    if !drive.is_ascii_alphabetic() || chars.next()? != ':' {
        return None;
    }
    let rest = &text[2..];
    if !rest.starts_with('\\') && !rest.starts_with('/') {
        return None;
    }
    Some(format!(
        "/mnt/{}{}",
        drive.to_ascii_lowercase(),
        rest.replace('\\', "/")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_session_line() {
        let payload = parse_rows(
            r#"{"id":"ses_1","parentId":null,"title":"Verta Go","directory":"/home/cxj/workspace/x","updatedAtMs":1792307910721}"#,
        );
        assert_eq!(payload.warnings, Vec::<String>::new());
        assert_eq!(
            payload.sessions,
            vec![AgentSession {
                tool: "opencode".to_string(),
                id: "ses_1".to_string(),
                title: "Verta Go".to_string(),
                cwd: "/home/cxj/workspace/x".to_string(),
                updated_at_ms: 1_792_307_910_721,
                parent_id: None,
                stats: SessionStats::default(),
            }]
        );
    }

    #[test]
    fn keeps_the_parent_of_a_subagent_session() {
        let payload = parse_rows(
            r#"{"id":"ses_child","parentId":"ses_parent","title":"task","directory":"/home/cxj","updatedAtMs":5}"#,
        );
        assert_eq!(
            payload.sessions[0].parent_id.as_deref(),
            Some("ses_parent")
        );
    }

    #[test]
    fn reports_a_line_that_does_not_parse() {
        let payload = parse_rows(
            "{\"id\":\"ses_1\",\"updatedAtMs\":1}\n这行不是 JSON\n{\"id\":\"ses_2\",\"updatedAtMs\":2}",
        );
        assert_eq!(payload.sessions.len(), 2);
        assert_eq!(payload.warnings.len(), 1);
        assert!(payload.warnings[0].contains("跳过一行无法解析的发行版会话"));
    }

    #[test]
    fn a_missing_title_or_directory_is_not_a_failure() {
        let payload = parse_rows(r#"{"id":"ses_1","updatedAtMs":3}"#);
        assert_eq!(payload.warnings, Vec::<String>::new());
        assert_eq!(payload.sessions[0].title, "");
        assert_eq!(payload.sessions[0].cwd, "");
    }

    #[test]
    fn ignores_blank_output() {
        assert!(parse_rows("\n  \n").sessions.is_empty());
    }

    #[test]
    fn spells_the_row_limit_once() {
        assert!(script().contains("limit 200"));
        assert!(!script().contains("__LIMIT__"));
    }

    #[test]
    fn maps_a_windows_path_into_the_distro() {
        assert_eq!(
            wsl_path(Path::new(r"C:\Users\x\Temp\q.py")).as_deref(),
            Some("/mnt/c/Users/x/Temp/q.py")
        );
        assert_eq!(
            wsl_path(Path::new("D:/tmp/q.py")).as_deref(),
            Some("/mnt/d/tmp/q.py")
        );
    }

    #[test]
    fn refuses_a_path_with_no_drive() {
        assert_eq!(wsl_path(Path::new(r"\\server\share\q.py")), None);
        assert_eq!(wsl_path(Path::new("relative/q.py")), None);
    }

    #[test]
    fn two_writes_never_share_one_file() {
        // Panel refreshes overlap; a shared file name would be deleted by whichever run
        // finishes first, leaving the other unable to find its script.
        let first = write_script().expect("first script");
        let second = write_script().expect("second script");
        assert_ne!(first, second);
        assert!(first.exists(), "{} 应该已写下", first.display());
        assert!(second.exists(), "{} 应该已写下", second.display());
        std::fs::remove_file(&first).expect("cleanup");
        std::fs::remove_file(&second).expect("cleanup");
    }

    #[test]
    fn a_distro_reports_no_pi_sessions_and_does_not_announce_it() {
        // Empty, and quiet: the tool's sessions are Windows-side by design, so a notice about it on
        // every read was noise the footer carried for as long as the WSL switch was on.
        let payload = pi_is_absent("Ubuntu-22.04");
        assert!(payload.sessions.is_empty());
        assert!(payload.warnings.is_empty());
    }
}