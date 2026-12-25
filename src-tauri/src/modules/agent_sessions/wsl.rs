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
    let out =
        crate::modules::workspace::wsl_exec_capture(distro, "python3", &["-c", SERVICE_TURNS_PY])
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
        let inside = wsl_path(&script).ok_or_else(|| {
            format!(
                "临时查询脚本不在磁盘上，无法让发行版读到：{}",
                script.display()
            )
        });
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
/// The row is removed through opencode's own store, the same way the local delete edits the database
/// directly: a bare `DELETE FROM session` would leave the child sessions and the rows that hang off
/// it behind as orphans, so the session, every session below it and every row naming any of them go
/// in one transaction. Running the CLI is not an option here for the reason `resumeCommand`
/// documents: `opencode` inside a distro is very often the Windows executable (WSL interop), which
/// resolves `$HOME` from its own filesystem and therefore deletes from this machine's store instead
/// of the distro's. The python below edits the distro's database in place, in one transaction, so
/// either the whole session goes or nothing does.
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
        let out =
            crate::modules::workspace::wsl_exec_capture(distro, "python3", &["-c", EXISTS_PY, id])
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

/// A path inside a distro's home, spelled as a path this machine can open.
///
/// The distro's filesystem is reachable as a Windows share; `wsl.localhost` is what current Windows
/// offers and `wsl$` what older builds had, so both are tried by the callers.
#[cfg(any(windows, test))]
fn home_share_path(distro: &str, home: &str, share: &str, tail: &[&str]) -> PathBuf {
    let mut root = PathBuf::from(format!(r"\\{share}\{distro}"));
    for part in home
        .trim()
        .trim_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
    {
        root.push(part);
    }
    for part in tail {
        root.push(part);
    }
    root
}

/// The first of the two share spellings where `tail` really exists inside the distro's home.
///
/// `None` is ordinary: a distro that never ran the tool has no such folder, and that is a tool with
/// nothing to show rather than a failure of the panel.
#[cfg(windows)]
fn existing_store(distro: &str, tail: &[&str]) -> Result<Option<PathBuf>, String> {
    let home = crate::modules::workspace::wsl_home(distro.to_string())
        .map_err(|e| format!("无法确定发行版 {distro} 的主目录：{e}"))?;
    Ok(store_under(distro, &home, tail))
}

/// The same question, given the home directory instead of asking for it.
#[cfg(any(windows, test))]
fn store_under(distro: &str, home: &str, tail: &[&str]) -> Option<PathBuf> {
    ["wsl.localhost", "wsl$"]
        .into_iter()
        .map(|share| home_share_path(distro, home, share, tail))
        .find(|at| at.is_dir())
}

/// Where a distro keeps its Claude Code store, as a path this machine can read.
///
/// Claude Code writes `~/.claude/projects` on whichever side it runs, so a distribution that has been
/// using it has its transcripts there. That is why answering "none" for every distro left anyone
/// running Claude Code in WSL with an empty list.
///
/// The store is plain JSONL, unlike opencode's database, so it needs no query run inside the distro:
/// the same reader that reads this machine's store reads it through the Windows share of the
/// distribution's filesystem.
/// Where a distro keeps its pi store, under the same share.
///
/// pi files one transcript per session under `~/.pi/agent/sessions/<the cwd, flattened>/`, which is
/// the shape the local reader already knows; nothing here has to run inside the distro either.
#[cfg(windows)]
pub(crate) fn claude_list(distro: &str) -> Result<AgentSessionsPayload, String> {
    match existing_store(distro, &[".claude", "projects"])? {
        Some(root) => super::claude::list_at(&root),
        // A distribution that has never run Claude Code, or one whose filesystem this machine cannot
        // reach: no sessions, and nothing to say about it.
        None => Ok(AgentSessionsPayload::default()),
    }
}

#[cfg(not(windows))]
pub(crate) fn claude_list(_distro: &str) -> Result<AgentSessionsPayload, String> {
    Ok(AgentSessionsPayload::default())
}

/// A distro's pi store, read the same way its Claude Code store is - through the share.
///
/// This used to answer "no pi sessions" for every distro on the reasoning that the platform's `pi`
/// is the Windows binary. That is true of `pi` reached through WSL interop, and false of one
/// installed inside the distro: that copy writes `~/.pi` in the distro, and answering "none" left
/// those sessions invisible and undeletable. A store that is not there still reads as nothing.
#[cfg(windows)]
pub(crate) fn pi_list(distro: &str) -> Result<AgentSessionsPayload, String> {
    match existing_store(distro, &[".pi", "agent", "sessions"])? {
        Some(root) => super::pi::list_at(&root),
        None => Ok(AgentSessionsPayload::default()),
    }
}

#[cfg(not(windows))]
pub(crate) fn pi_list(_distro: &str) -> Result<AgentSessionsPayload, String> {
    Ok(AgentSessionsPayload::default())
}

/// Deletes one of a distro's file-store sessions through the share: pi's transcripts and Claude
/// Code's are plain files, so the reader this machine already has is the one that removes them.
///
/// The proof that the path sits inside the store, and the removal itself, are the tool's own
/// `delete_at`, so there is one implementation of "delete a pi session" rather than two.
#[cfg(windows)]
pub(crate) fn delete_file_session(
    distro: &str,
    tool: &str,
    tail: &[&str],
    id: &str,
) -> Result<(), String> {
    let Some(root) = existing_store(distro, tail)? else {
        return Err(format!("发行版 {distro} 里没有 {tool} 的会话目录"));
    };
    match tool {
        "pi" => super::pi::delete_at(&root, id),
        _ => super::claude::delete_at(&root, id),
    }
}

/// Whether a distro's file store still has this session.
#[cfg(windows)]
pub(crate) fn file_session_exists(
    distro: &str,
    tool: &str,
    tail: &[&str],
    id: &str,
) -> Result<bool, String> {
    let Some(root) = existing_store(distro, tail)? else {
        return Ok(false);
    };
    match tool {
        "pi" => super::pi::exists_at(&root, id),
        _ => super::claude::exists_at(&root, id),
    }
}

/// The tail each tool's store sits at, for the two callers above.
pub(crate) const PI_TAIL: &[&str] = &[".pi", "agent", "sessions"];
pub(crate) const CLAUDE_TAIL: &[&str] = &[".claude", "projects"];

#[cfg(not(windows))]
pub(crate) fn delete_file_session(
    _distro: &str,
    _tool: &str,
    _tail: &[&str],
    _id: &str,
) -> Result<(), String> {
    Err("只有 Windows 上的 Verta 能删除 WSL 发行版里的会话".to_string())
}

#[cfg(not(windows))]
pub(crate) fn file_session_exists(
    _distro: &str,
    _tool: &str,
    _tail: &[&str],
    _id: &str,
) -> Result<bool, String> {
    Err("只有 Windows 上的 Verta 能读取 WSL 发行版里的会话".to_string())
}

#[cfg(test)]
mod claude_root_tests {
    use super::*;

    #[test]
    fn a_distro_s_store_is_reached_through_its_share() {
        // The path Claude Code's own reader expects, built for the Windows share of a distro.
        assert_eq!(
            home_share_path("Ubuntu-22.04", "/home/cxj", "wsl.localhost", CLAUDE_TAIL),
            PathBuf::from(r"\\wsl.localhost\Ubuntu-22.04\home\cxj\.claude\projects")
        );
        assert_eq!(
            home_share_path("Ubuntu-22.04", "/home/cxj", "wsl$", CLAUDE_TAIL),
            PathBuf::from(r"\\wsl$\Ubuntu-22.04\home\cxj\.claude\projects")
        );
    }

    #[test]
    fn a_home_that_arrives_with_fluff_lands_in_the_same_place() {
        // `$HOME` comes back from `wsl.exe` with whatever the shell printed around it.
        let wanted = PathBuf::from(r"\\wsl.localhost\D\home\me\.claude\projects");
        assert_eq!(
            home_share_path("D", "/home/me/", "wsl.localhost", CLAUDE_TAIL),
            wanted
        );
        assert_eq!(
            home_share_path("D", "home/me", "wsl.localhost", CLAUDE_TAIL),
            wanted
        );
        assert_eq!(
            home_share_path("D", "/home/me\n", "wsl.localhost", CLAUDE_TAIL),
            wanted
        );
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
        assert_eq!(payload.sessions[0].parent_id.as_deref(), Some("ses_parent"));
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
    fn a_distro_s_pi_store_is_reached_through_its_share() {
        // pi files one transcript per session under `~/.pi/agent/sessions/<the cwd, flattened>/`, and
        // a distro's copy is a folder this machine can open over the share - which is what makes both
        // reading and deleting it a matter of the reader this machine already has.
        assert_eq!(
            home_share_path("Ubuntu-22.04", "/home/cxj", "wsl.localhost", PI_TAIL),
            PathBuf::from(r"\\wsl.localhost\Ubuntu-22.04\home\cxj\.pi\agent\sessions")
        );
        assert_eq!(
            home_share_path("Ubuntu-22.04", "/home/cxj", "wsl$", PI_TAIL),
            PathBuf::from(r"\\wsl$\Ubuntu-22.04\home\cxj\.pi\agent\sessions")
        );
    }

    #[test]
    fn a_store_that_is_not_there_is_no_store() {
        // A distro that never ran the tool has no such folder, and that is "nothing to show" rather
        // than a failure: the share for a distro that does not exist cannot be listed either, so the
        // answer is `None` and the caller returns an empty list with nothing to say.
        assert_eq!(
            store_under(
                "no-such-distro-verta-test",
                "/home/x",
                &[".pi", "agent", "sessions"]
            ),
            None
        );
        assert_eq!(
            store_under(
                "no-such-distro-verta-test",
                "/home/x",
                &[".claude", "projects"]
            ),
            None
        );
    }
}

#[cfg(all(test, windows))]
mod share_acceptance {
    //! Check of the two file stores against a real distro.
    //!
    //! What these depend on - that a distro's filesystem is readable **and writable** through
    //! `\wsl.localhost`, which is how a pi or Claude Code session inside a distro is deleted - cannot
    //! be faked: a temp directory on this machine tests the readers, not the share. So the fixtures
    //! are written into the distro's own `/tmp` and removed again, and the test is skipped unless a
    //! distro is named:
    //!
    //! ```text
    //! VERTA_WSL_TEST_DISTRO=Ubuntu-22.04 cargo test -p verta --lib share_acceptance -- --ignored
    //! ```
    use super::*;

    const HOME: &str = "/tmp/verta-share-acceptance";

    fn distro() -> Option<String> {
        std::env::var("VERTA_WSL_TEST_DISTRO")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    }

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture dir");
        std::fs::write(path, body).expect("fixture file");
    }

    fn cleanup(distro: &str) {
        let _ = crate::modules::workspace::wsl_exec_capture(distro, "rm", &["-rf", HOME]);
    }

    #[test]
    #[ignore = "writes a fixture into a real WSL distro; needs VERTA_WSL_TEST_DISTRO"]
    fn both_file_stores_are_listed_and_deleted_through_the_share() {
        let Some(distro) = distro() else {
            eprintln!("skipped: set VERTA_WSL_TEST_DISTRO to a running distro");
            return;
        };
        cleanup(&distro);

        // pi: one directory per project, one transcript per session, the id in the header. The
        // fixtures go in through the share before the store is resolved, because a store that is not
        // there reads as "nothing to show" rather than as a path.
        let pi_fixtures = home_share_path(&distro, HOME, "wsl.localhost", PI_TAIL);
        for id in ["ses-pi-doomed", "ses-pi-kept"] {
            write(
                &pi_fixtures.join("--home-x-work--").join(format!("{id}.jsonl")),
                &format!("{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"cwd\":\"/home/x/work\"}}\n"),
            );
        }
        let pi_root = store_under(&distro, HOME, PI_TAIL).expect("pi store is not on the share");
        let listed = super::super::pi::list_at(&pi_root).expect("pi list through the share");
        assert!(
            listed.warnings.is_empty(),
            "a fixture should read cleanly: {:?}",
            listed.warnings
        );
        assert!(listed.sessions.iter().any(|s| s.id == "ses-pi-doomed"));
        super::super::pi::delete_at(&pi_root, "ses-pi-doomed").expect("pi delete");
        assert!(!pi_root.join("--home-x-work--/ses-pi-doomed.jsonl").exists());
        assert!(pi_root.join("--home-x-work--/ses-pi-kept.jsonl").exists());
        assert!(!super::super::pi::exists_at(&pi_root, "ses-pi-doomed").expect("pi exists"));

        // Claude Code: one directory per project, one transcript per session, named after its id.
        let claude_fixtures = home_share_path(&distro, HOME, "wsl.localhost", CLAUDE_TAIL);
        for id in ["claude-doomed", "claude-kept"] {
            write(
                &claude_fixtures.join("-home-x-work").join(format!("{id}.jsonl")),
                &format!(
                    "{{\"type\":\"system\",\"sessionId\":\"{id}\",\"cwd\":\"/home/x/work\",\"timestamp\":\"2026-11-30T00:00:00.000Z\"}}\n"
                ),
            );
        }
        let claude_root =
            store_under(&distro, HOME, CLAUDE_TAIL).expect("claude store is not on the share");
        let listed =
            super::super::claude::list_at(&claude_root).expect("claude list through the share");
        assert!(
            listed.warnings.is_empty(),
            "a fixture should read cleanly: {:?}",
            listed.warnings
        );
        assert!(listed.sessions.iter().any(|s| s.id == "claude-doomed"));
        super::super::claude::delete_at(&claude_root, "claude-doomed").expect("claude delete");
        assert!(!claude_root
            .join("-home-x-work/claude-doomed.jsonl")
            .exists());
        assert!(claude_root.join("-home-x-work/claude-kept.jsonl").exists());

        cleanup(&distro);
    }

    #[test]
    fn a_home_with_no_store_is_no_store() {
        // The ordinary "this distro never ran the tool", which must read as nothing to show rather
        // than as a failure of the panel.
        assert_eq!(
            store_under("Ubuntu-22.04", "/home/no-such-user", PI_TAIL),
            None
        );
        assert_eq!(
            store_under("Ubuntu-22.04", "/home/no-such-user", CLAUDE_TAIL),
            None
        );
    }
}
