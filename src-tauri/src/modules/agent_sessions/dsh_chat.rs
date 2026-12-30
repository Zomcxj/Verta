//! dsh's live runtime: one `dsh --profile sdk` process per attached tab.
//!
//! The protocol is newline-delimited JSON-RPC 2.0 on stdio (`@deepseek-ai/dsh-sdk-protocol`): a
//! request carries `id` and `method`, a response `id` alone, a notification `method` alone, and a
//! server-to-client request both. A malformed line is ignored and the reader keeps going, which is
//! the transport's own rule.
//!
//! There are no assistant deltas on this wire: text, reasoning and tool cards appear when the
//! durable record is committed, and the pane shows a working indicator until then.
//!
//! Nothing here reads dsh's credentials, profile or settings. The child authenticates itself from
//! the user's own `~/.dsh/profiles/sdk`; this process only sets `DSH_HOME`, so the child and this
//! app's reader agree on which store that is.

use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use super::attachment::{Attachment, AttachmentKind};
use super::chat_service::{ContextUsage, PermissionRequest};
use super::conversation::{Block, ToolBlock};
use super::dsh_history::{self, Route};

/// The handshake and the resume together, which is what attaching a tab costs.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(90);
/// One ordinary request. A prompt receipt is durable and quick.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// `shutdown` is a courtesy: the process may ignore it, and then stdin closes.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// How many stderr lines the exit event carries.
const STDERR_TAIL: usize = 40;
/// The longest stdout line the reader will take from the child. A tool result can be megabytes.
const MAX_LINE: usize = 8 * 1024 * 1024;
/// How much of one block's text reaches the pane.
const MAX_TEXT: usize = 32_000;
/// How much of one tool result reaches the pane.
const MAX_TOOL: usize = 16_000;

/// Which of the two installed shapes this machine runs.
#[derive(Debug, Clone, Copy, PartialEq)]
enum LaunchKind {
    /// The npm launcher (`dsh.cmd`) on PATH, started through `cmd.exe`.
    Shim,
    /// The package's own entry script, started with a resolved `node`.
    Node,
}

/// One way to start dsh, with the exact application and command line.
#[derive(Debug, Clone, PartialEq)]
struct Launch {
    kind: LaunchKind,
    application: PathBuf,
    command_line: String,
}

/// The launch plan for this machine, or a sentence saying there is none.
///
/// Order: the launcher on PATH, then the runtime bundled with DeepSeek Harness Desktop, then the
/// package entry under a global `node_modules` on PATH. The desktop runtime comes before the npm
/// one because that is the copy DeepSeek Harness keeps current for its own app: a global install is
/// a second, separately versioned copy that can be stale or half-installed while the desktop still
/// works. A missing runtime is an error - never a terminal, never a one-shot headless run.
fn launch_plan() -> Result<Launch, String> {
    let launcher = which::which("dsh").ok();
    let node = which::which("node").ok();
    let path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();
    let desktop = desktop_launcher();
    launch_plan_with(launcher.as_deref(), desktop.as_deref(), node.as_deref(), &path)
}

/// The `dsh` shim inside a DeepSeek Harness Desktop install, if one is installed.
///
/// The installer lets the user pick any folder and records it in the uninstall key, so the
/// registry is asked first; the two default folders are the fallback. The shim runs the desktop's
/// own Electron binary as node (`ELECTRON_RUN_AS_NODE`), so it needs no `node` on PATH and no
/// global npm package.
fn desktop_launcher() -> Option<PathBuf> {
    let shim = if cfg!(windows) {
        "resources/runtime/cli/bin/dsh.cmd"
    } else if cfg!(target_os = "macos") {
        "Contents/Resources/runtime/cli/bin/dsh"
    } else {
        "resources/runtime/cli/bin/dsh"
    };
    desktop_install_dirs()
        .into_iter()
        .map(|dir| dir.join(shim))
        .find(|candidate| candidate.is_file())
}

/// Folders DeepSeek Harness Desktop may be installed in, the registry's answer first.
#[cfg(windows)]
fn desktop_install_dirs() -> Vec<PathBuf> {
    // electron-builder's key for this app: UUID v5 of `com.deepseek.dsh`, the identifier its
    // installer registers under. Read with `reg` rather than a registry crate, so the lookup adds
    // no dependency and cannot fail the build on a machine without the app.
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{1bf39983-50d0-5fe0-9ef4-cece76f67c5e}";
    let mut dirs: Vec<PathBuf> = Vec::new();
    for hive in ["HKCU", "HKLM"] {
        let output = std::process::Command::new("reg")
            .args(["query", &format!("{hive}\\{KEY}"), "/v", "InstallLocation"])
            .output();
        let Ok(output) = output else { continue };
        let text = String::from_utf8_lossy(&output.stdout);
        // `    InstallLocation    REG_SZ    C:\path\to\app`
        for line in text.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() >= 3 && fields[0] == "InstallLocation" && fields[1] == "REG_SZ" {
                let value = line
                    .split_once("REG_SZ")
                    .map(|(_, rest)| rest.trim())
                    .filter(|value| !value.is_empty());
                if let Some(value) = value {
                    dirs.push(PathBuf::from(value));
                }
            }
        }
    }
    dirs.extend(
        dirs::data_local_dir()
            .map(|dir| dir.join("Programs").join("DeepSeek Harness")),
    );
    dirs.extend(
        std::env::var_os("ProgramFiles").map(|dir| PathBuf::from(dir).join("DeepSeek Harness")),
    );
    dirs
}

#[cfg(not(windows))]
fn desktop_install_dirs() -> Vec<PathBuf> {
    // macOS keeps the app bundle in /Applications or the user's own Applications folder.
    let mut dirs = Vec::new();
    if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/Applications/DeepSeek Harness.app"));
        dirs.extend(dirs::home_dir().map(|home| home.join("Applications/DeepSeek Harness.app")));
    }
    dirs
}

/// The plan with the `--patch` overlays added after `--profile sdk`. Each overlay is quoted the way
/// the launcher's own command line is quoted: an argument is one double-quoted token.
fn launch_with_patches(patches: &[&Path]) -> Result<Launch, String> {
    let launch = launch_plan()?;
    with_patches(&launch, patches)
}

/// The same plan with `--patch` overlays appended. Each overlay is one quoted argument; the PATH
/// shim's whole command line sits inside one `cmd.exe /C "..."`, so the flag joins the inner text
/// and the closing quote stays where it was.
fn with_patches(launch: &Launch, patches: &[&Path]) -> Result<Launch, String> {
    let mut launch = launch.clone();
    for patch in patches {
        // A quote inside a path would end the argument; none appears on a real drive path here.
        let quoted = patch.display().to_string().replace('"', "");
        let flag = format!(" --patch \"{quoted}\"");
        if launch.kind == LaunchKind::Shim {
            // `cmd.exe /D /S /C ""<launcher>" --profile sdk"`: the overlay goes just before the
            // outer closing quote, not after it.
            if let Some(inner) = launch.command_line.strip_suffix('"') {
                launch.command_line = format!("{inner}{flag}\"");
            } else {
                launch.command_line.push_str(&flag);
            }
        } else {
            launch.command_line.push_str(&flag);
        }
    }
    Ok(launch)
}

/// The plan from an explicit set of candidates: the PATH launcher first, then the desktop shim,
/// then the package entry under a global `node_modules`. Split out so a unit test can name each
/// without this machine's PATH deciding the answer.
fn launch_plan_with(
    launcher: Option<&Path>,
    desktop: Option<&Path>,
    node: Option<&Path>,
    path: &[PathBuf],
) -> Result<Launch, String> {
    if let Some(launcher) = launcher {
        return shim_launch(launcher);
    }
    if let Some(shim) = desktop {
        return shim_launch(shim);
    }
    launch_plan_in(node, path)
}

/// A shim launched through `cmd.exe`, with its own flags before any app argument.
fn shim_launch(shim: &Path) -> Result<Launch, String> {
    Ok(Launch {
        kind: LaunchKind::Shim,
        application: PathBuf::from("cmd.exe"),
        // `/D` skips AutoRun, `/S` makes the quoting the one written here, and the launcher's
        // own flags come before any app argument - the app takes none.
        command_line: format!("cmd.exe /D /S /C \"\"{}\" --profile sdk\"", shim.display()),
    })
}

/// The node entry under a global `node_modules` on PATH, or a sentence saying there is none.
fn launch_plan_in(
    node: Option<&Path>,
    path: &[PathBuf],
) -> Result<Launch, String> {
    let node = node.ok_or_else(|| {
        "找不到 dsh：PATH 上既没有 dsh 命令，也没有 node 可以运行它的入口脚本".to_string()
    })?;
    let entry = path
        .iter()
        .flat_map(|directory| {
            [
                directory.join("node_modules/@deepseek-ai/dsh/lib/bin.js"),
                directory.join("../lib/node_modules/@deepseek-ai/dsh/lib/bin.js"),
            ]
        })
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            "找不到 dsh：PATH 上没有 dsh 命令，全局 node_modules 里也没有 @deepseek-ai/dsh"
                .to_string()
        })?;
    Ok(Launch {
        kind: LaunchKind::Node,
        application: node.to_path_buf(),
        command_line: format!(
            "\"{}\" \"{}\" --profile sdk",
            node.display(),
            entry.display()
        ),
    })
}

/// A model a dsh session can be started on: the provider route, the model id, its display name and
/// the reasoning efforts the model declares.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DshModel {
    pub provider: String,
    pub model: String,
    pub name: String,
    pub efforts: Vec<String>,
}

/// What the user's DeepSeek Harness Desktop profile says about model routes.
pub(crate) struct DesktopRoutes {
    /// A Verta-owned patch overlay carrying only the profile's model rows, when there are any.
    /// The SDK profile does not read the Desktop profile; a `--patch` overlay is how the SDK
    /// runtime is given the same providers without touching any dsh file.
    pub patch: Option<PathBuf>,
    /// The profile's `agent-default-model` (provider, model), else the first model the profile
    /// declares, else `None` (the built-in account route).
    pub default: Option<(String, String)>,
    /// Every route the user can pick: the built-in DeepSeek routes, then the profile's.
    pub models: Vec<DshModel>,
}

/// The DeepSeek routes dsh ships with, shown alongside the user's own: `deepseek-account` uses the
/// account signed in through DeepSeek Harness, `deepseek-official` an API key.
fn builtin_models() -> Vec<DshModel> {
    let efforts = ["off", "low", "high", "max"]
        .iter()
        .map(|effort| effort.to_string())
        .collect::<Vec<_>>();
    let mut models = Vec::new();
    for provider in ["deepseek-account", "deepseek-official"] {
        for (model, name) in [
            ("deepseek-flash", "DeepSeek-V4.1-Flash"),
            ("deepseek-v4-pro", "DeepSeek-V4-Pro"),
        ] {
            models.push(DshModel {
                provider: provider.to_string(),
                model: model.to_string(),
                name: name.to_string(),
                efforts: efforts.clone(),
            });
        }
    }
    models
}

/// The model routes the user's DeepSeek Harness Desktop profile names, copied into a
/// Verta-owned patch so the SDK runtime can use the same providers and stored credentials
/// without any dsh file being touched.
///
/// Only the profile rows that configure model routes (`agent-default-model` and any `llm-*` row)
/// are kept; everything else in the profile stays private to dsh. Key material is never read: a
/// provider names its key by `apiKeyEnv`, and the child resolves that reference itself.
///
/// `default` is the profile's `agent-default-model` when it names one, else the first model the
/// profile declares: the built-in account route needs a DeepSeek sign-in the SDK profile does not
/// carry, so a route the user actually configured is the better starting point when there is one.
fn desktop_routes(home: &Path, overlay: &Path) -> DesktopRoutes {
    let mut routes = DesktopRoutes {
        patch: None,
        default: None,
        models: builtin_models(),
    };
    let Ok(text) = std::fs::read_to_string(home.join("profiles/desktop/cordis.patch.yml")) else {
        return routes;
    };
    let rows = model_rows(&text);
    if rows.is_empty() {
        return routes;
    }
    if std::fs::create_dir_all(overlay.parent().unwrap_or(overlay)).is_err() {
        return routes;
    }
    let mut first_profile: Option<(String, String)> = None;
    for row in &rows {
        if row.id == "agent-default-model" {
            let provider = value_of(row, "provider");
            let model = value_of(row, "model");
            if let (Some(provider), Some(model)) = (provider, model) {
                routes.default = Some((provider, model));
            }
        }
        for (provider, models) in providers_of(row) {
            for (model, name, efforts) in models {
                if first_profile.is_none() {
                    first_profile = Some((provider.clone(), model.clone()));
                }
                routes.models.push(DshModel {
                    provider: provider.clone(),
                    model,
                    name,
                    efforts,
                });
            }
        }
    }
    if routes.default.is_none() {
        routes.default = first_profile;
    }
    let rows = resolved_rows(&rows);
    let text = format!(
        "# Generated by Verta from the DeepSeek Harness Desktop profile; model rows only.\n{rows}"
    );
    if std::fs::write(overlay, text).is_ok() {
        routes.patch = Some(overlay.to_path_buf());
    }
    routes
}

/// One top-level patch row that configures a model route, kept as its original text: the rows are
/// written to the overlay verbatim, so comments and `!!js` expressions stay intact.
struct ModelRow {
    id: String,
    text: String,
}

/// The top-level rows whose `id` is `agent-default-model` or starts with `llm-`.
fn model_rows(text: &str) -> Vec<ModelRow> {
    let mut rows = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in text.lines() {
        let is_top = !line.starts_with(' ') && !line.starts_with('\t');
        if line.starts_with("- ") {
            if let Some(done) = current.take() {
                push_row(&mut rows, &done);
            }
            current = Some(vec![line]);
        } else if is_top {
            // A comment or a blank line outside any row, or a new top-level document key.
            if let Some(done) = current.take() {
                push_row(&mut rows, &done);
            }
        } else if let Some(ref mut body) = current {
            body.push(line);
        }
    }
    if let Some(done) = current {
        push_row(&mut rows, &done);
    }
    rows
}

fn push_row(rows: &mut Vec<ModelRow>, lines: &[&str]) {
    let text = lines.join("\n");
    // A row's own `id` is on its first line, `- id: ...`; a nested item's `id` is indented under
    // `models:`, so only the row's first line is read for the id.
    let first = lines.first().unwrap_or(&"");
    let Some(id) = first.trim_start().strip_prefix("- ").and_then(|rest| rest.strip_prefix("id:")) else {
        return;
    };
    let Some(id) = unquote(id) else {
        return;
    };
    if id == "agent-default-model" || id.starts_with("llm-") {
        rows.push(ModelRow { id, text });
    }
}

/// The kept rows' original text, one per top-level entry, joined for the overlay file.
fn resolved_rows(rows: &[ModelRow]) -> String {
    rows.iter()
        .map(|row| row.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The value of a top-level `key: value` line in one row text.
fn value_of(row: &ModelRow, key: &str) -> Option<String> {
    value_of_text(&row.text, key)
}

fn value_of_text(text: &str, key: &str) -> Option<String> {
    // A row's `provider`/`model` sit under `config:` (indented), so every line is searched. The
    // plural keys (`providers:`, `models:`) do not match a singular prefix, and a nested field is
    // only ever found in a row whose id is `agent-default-model`, which has no nested providers.
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix(&format!("{key}:")) {
            return unquote(rest.trim());
        }
    }
    None
}

/// Strip the YAML quoting a scalar may carry.
fn unquote(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value == "[]" || value == "{}" {
        return None;
    }
    let value = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .or_else(|| {
            value
                .strip_prefix('\'')
                .and_then(|rest| rest.strip_suffix('\''))
        })
        .unwrap_or(value);
    Some(value.to_string())
}

/// One model inside a provider: (model id, display name, the reasoning efforts it declares).
type ModelEntry = (String, String, Vec<String>);

/// The provider blocks one `llm-*` row names: provider -> its models.
fn providers_of(row: &ModelRow) -> Vec<(String, Vec<ModelEntry>)> {
    let mut providers = Vec::new();
    let lines: Vec<&str> = row.text.lines().collect();
    let mut index = 0;
    while index < lines.len() {
        let trimmed = lines[index].trim_start();
        if trimmed == "providers:" {
            let base_indent = lines[index].len() - trimmed.len();
            index += 1;
            while index < lines.len() {
                let line = lines[index];
                let indent = line.len() - line.trim_start().len();
                if !line.trim().is_empty() && indent <= base_indent {
                    break;
                }
                if let Some(name) = line
                    .trim_start()
                    .strip_suffix(':')
                    .filter(|name| !name.is_empty())
                {
                    let provider_indent = indent;
                    let mut models = Vec::new();
                    index += 1;
                    while index < lines.len() {
                        let inner = lines[index];
                        let inner_indent = inner.len() - inner.trim_start().len();
                        if !inner.trim().is_empty() && inner_indent <= provider_indent {
                            break;
                        }
                        if inner.trim_start() == "models:" {
                            let models_indent = inner_indent;
                            index += 1;
                            while index < lines.len() {
                                let item = lines[index];
                                let item_indent = item.len() - item.trim_start().len();
                                if !item.trim().is_empty() && item_indent <= models_indent {
                                    break;
                                }
                                if item.trim_start().starts_with("- ") {
                                    let mut block = Vec::new();
                                    block.push(item.to_string());
                                    index += 1;
                                    while index < lines.len() {
                                        let field = lines[index];
                                        let field_indent =
                                            field.len() - field.trim_start().len();
                                        if field.trim().is_empty() {
                                            index += 1;
                                            continue;
                                        }
                                        if field_indent <= item_indent {
                                            break;
                                        }
                                        block.push(field.to_string());
                                        index += 1;
                                    }
                                    if let Some(entry) = model_block(&block) {
                                        models.push(entry);
                                    }
                                    continue;
                                }
                                index += 1;
                            }
                        } else {
                            index += 1;
                        }
                    }
                    providers.push((name.to_string(), models));
                    continue;
                }
                index += 1;
            }
            break;
        }
        index += 1;
    }
    providers
}

/// One model block from a `- id: ...` list item: (id, name, reasoning effort names).
///
/// The block's lines keep their original indentation, because `reasoningEfforts` comes in two
/// shapes: an inline map (`{ "high": "high", ... }`) and a nested block (`high: high` on the next
/// lines). The nested form ends where the indentation returns to the key's own level.
fn model_block(block: &[String]) -> Option<ModelEntry> {
    let mut id = None;
    let mut name = None;
    let mut efforts = Vec::new();
    let mut index = 0;
    while index < block.len() {
        let raw = &block[index];
        let trimmed = raw.trim_start();
        let indent = raw.len() - trimmed.len();
        if let Some(rest) = trimmed.strip_prefix("- ") {
            if let Some(value) = rest.strip_prefix("id:") {
                id = unquote(value);
            }
        } else if let Some(value) = trimmed.strip_prefix("name:") {
            name = unquote(value);
        } else if let Some(value) = trimmed.strip_prefix("reasoningEfforts:") {
            let inline = effort_names(value);
            if !inline.is_empty() {
                efforts = inline;
            } else {
                index += 1;
                while index < block.len() {
                    let field = &block[index];
                    let field_trimmed = field.trim_start();
                    let field_indent = field.len() - field_trimmed.len();
                    if field_trimmed.is_empty() {
                        index += 1;
                        continue;
                    }
                    if field_indent <= indent {
                        break;
                    }
                    if let Some(key) = field_trimmed.split(':').next().and_then(unquote) {
                        efforts.push(key);
                    }
                    index += 1;
                }
                continue;
            }
        }
        index += 1;
    }
    let id = id?;
    let name = name.unwrap_or_else(|| id.clone());
    Some((id, name, efforts))
}

/// The key names of an inline `{ "medium": "medium", ... }` effort map.
fn effort_names(value: &str) -> Vec<String> {
    let Some(inner) = value.trim().strip_prefix('{').and_then(|v| v.strip_suffix('}')) else {
        return Vec::new();
    };
    inner
        .split(',')
        .filter_map(|pair| {
            let key = pair.split(':').next()?.trim();
            unquote(key)
        })
        .collect()
}

/// Where this app keeps its dsh overlay: a cache, rebuilt from the Desktop profile on every read.
fn overlay_path() -> Option<PathBuf> {
    Some(
        dirs::cache_dir()?
            .join("verta")
            .join("dsh")
            .join("desktop-routes.patch.yml"),
    )
}

/// The `initialize` parameters. `approvalRequests` and `capabilities.userQuestions` are what make
/// the server send approvals and questions at all; without them the pane waits for cards that never
/// arrive. `reasoningEffort` is omitted when the log recorded none: sending a default would rewrite
/// the session's selection on resume.
fn initialize_params(route: &Route, cwd: &str) -> Value {
    let mut params = json!({
        "cwd": cwd,
        "provider": route.provider,
        "model": route.model,
        "approvalRequests": true,
        "capabilities": { "userQuestions": true },
    });
    if let Some(effort) = &route.effort {
        params["reasoningEffort"] = json!(effort);
    }
    params
}

/// `session/resume` takes the session id and nothing else: the installed server rejects extra keys,
/// and `permissionMode` would rewrite the session's saved permissions.
fn resume_params(session_id: &str) -> Value {
    json!({ "sessionId": session_id })
}

/// The content blocks of one prompt: the text, then each inline raster image.
///
/// dsh has no upload path for a generic file, so anything but an image is refused here rather than
/// converted into a path the reader never chose to share.
fn prompt_blocks(text: &str, attachments: &[Attachment]) -> Result<Vec<Value>, String> {
    let mut blocks = Vec::new();
    if !text.trim().is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    for attachment in attachments {
        if attachment.kind != AttachmentKind::Image {
            return Err(format!(
                "dsh 只能发送图片：{} 不是图片，不能作为附件发送",
                attachment.name
            ));
        }
        let bytes = std::fs::read(&attachment.path)
            .map_err(|error| format!("无法读取附件 {}：{error}", attachment.path))?;
        use base64::Engine as _;
        blocks.push(json!({
            "type": "image",
            "data": base64::engine::general_purpose::STANDARD.encode(bytes),
            "mimeType": attachment.mime,
        }));
    }
    if blocks.is_empty() {
        return Err("消息是空的".into());
    }
    Ok(blocks)
}

/// The card one `approval/request` becomes: the tool, the call it belongs to and why.
fn approval_card(id: &Value, params: &Value) -> PermissionRequest {
    let mut resources = Vec::new();
    if let Some(call) = params.get("callId").and_then(Value::as_str) {
        resources.push(call.to_string());
    }
    PermissionRequest {
        id: id_string(id),
        action: params
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or("approval/request")
            .to_string(),
        resources,
        message: params
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        input: Some(json!({
            "sessionId": params.get("sessionId").cloned().unwrap_or(Value::Null),
            "callId": params.get("callId").cloned().unwrap_or(Value::Null),
        })),
    }
}

/// The card one `user-question/ask` becomes. The questions travel reduced to the fields the card
/// draws; anything else the server adds is dropped before the WebView sees it.
fn question_card(id: &Value, params: &Value) -> PermissionRequest {
    PermissionRequest {
        // The server's own `requestId` is what `user-question.cancelled` names, so it is the id the
        // pane holds; the JSON-RPC id is kept beside it for the reply.
        id: params
            .get("requestId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| id_string(id)),
        action: "user-question/ask".into(),
        resources: Vec::new(),
        message: None,
        input: Some(json!({ "questions": allow_questions(params) })),
    }
}

fn allow_questions(params: &Value) -> Value {
    let items = params
        .get("questions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Value::Array(
        items
            .into_iter()
            .map(|item| {
                json!({
                    "id": item.get("id").cloned().unwrap_or(Value::Null),
                    "question": item.get("question").cloned().unwrap_or(Value::Null),
                    "detail": item.get("detail").cloned().unwrap_or(Value::Null),
                    "header": item.get("header").cloned().unwrap_or(Value::Null),
                    "multiSelect": item.get("multiSelect").cloned().unwrap_or(json!(false)),
                    "options": item.get("options").cloned().unwrap_or(json!([])),
                })
            })
            .collect(),
    )
}

fn id_string(id: &Value) -> String {
    match id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The answer batch one card's answers become, validated against the questions that were asked.
///
/// Every question id exactly once, selected labels only from the offered options, and anything else
/// the reader typed as `custom`. The server answers `BAD_ANSWER` for a batch that does not name each
/// question once, and a guessed answer is worse than a refused one.
fn answer_batch(questions: &Value, answers: &Value) -> Result<Value, String> {
    let questions = questions.as_array().ok_or("这张提问卡没有题目")?;
    let answers = answers.as_object().ok_or("回答的格式不对")?;
    let mut batch = Vec::new();
    for question in questions {
        let id = question
            .get("id")
            .and_then(Value::as_str)
            .ok_or("题目没有 id")?;
        let offered: Vec<&str> = question
            .get("options")
            .and_then(Value::as_array)
            .map(|options| {
                options
                    .iter()
                    .filter_map(|option| option.get("label").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        let multi = question.get("multiSelect").and_then(Value::as_bool) == Some(true);
        let value = answers
            .get(id)
            .ok_or_else(|| format!("问题 {id} 还没有回答"))?;
        let values: Vec<&str> = match value {
            Value::String(text) => vec![text.as_str()],
            Value::Array(items) => {
                if !multi {
                    return Err(format!("问题 {id} 只能选一个"));
                }
                items.iter().filter_map(Value::as_str).collect()
            }
            _ => return Err(format!("问题 {id} 的回答格式不对")),
        };
        let (selected, custom): (Vec<&str>, Vec<&str>) =
            values.into_iter().partition(|value| offered.contains(value));
        // A blank line is not an answer: the card is still waiting when the reader presses send
        // on an empty box, and a `custom` of "" would be sent as if it were one.
        let custom: Vec<&str> = custom
            .into_iter()
            .filter(|value| !value.trim().is_empty())
            .collect();
        if selected.is_empty() && custom.is_empty() {
            return Err(format!("问题 {id} 还没有回答"));
        }
        let mut item = json!({ "id": id, "selected": selected });
        if !custom.is_empty() {
            item["custom"] = json!(custom.join(" "));
        }
        batch.push(item);
    }
    if answers.len() != batch.len() {
        return Err("回答里有这张卡没问的问题".into());
    }
    Ok(json!({ "answers": batch }))
}

/// The outcomes the server accepts, from the pane's decisions. Only `allowed-once` grants an
/// operation; anything else is a refusal.
fn approval_outcome(decision: &str) -> Result<&'static str, String> {
    match decision {
        "once" => Ok("allowed-once"),
        "reject" => Ok("rejected"),
        "cancel" => Ok("cancelled"),
        other => Err(format!("dsh 不接受这个回答：{other}")),
    }
}

/// What one line from the child turned out to be.
#[derive(Debug, PartialEq)]
enum Routed {
    Response {
        id: Value,
        result: Result<Value, String>,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Ignored,
}

/// The pure half of the transport: the framing rules and the id counter.
#[derive(Default)]
struct Codec {
    next_id: u64,
}

impl Codec {
    /// One stdout line, classified. A malformed line is ignored - the transport's own rule - and so
    /// is a line that is not an object.
    fn read_line(&mut self, line: &str) -> Routed {
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            return Routed::Ignored;
        };
        let Some(object) = value.as_object() else {
            return Routed::Ignored;
        };
        let id = object.get("id").cloned();
        let method = object
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string);
        match (id, method) {
            (Some(id), Some(method)) => Routed::ServerRequest {
                id,
                method,
                params: object.get("params").cloned().unwrap_or(Value::Null),
            },
            (Some(id), None) => {
                let result = match object.get("error") {
                    Some(error) => Err(error_message(error)),
                    None => Ok(object.get("result").cloned().unwrap_or(Value::Null)),
                };
                Routed::Response { id, result }
            }
            (None, Some(method)) => Routed::Notification {
                method,
                params: object.get("params").cloned().unwrap_or(Value::Null),
            },
            (None, None) => Routed::Ignored,
        }
    }

    /// The id of the next request this process sends.
    fn next_id(&mut self) -> String {
        self.next_id += 1;
        format!("dsh_{}", self.next_id)
    }
}

/// A `-32603` message as the server wrote it, which is the text the pane shows verbatim.
fn error_message(error: &Value) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("dsh 报了一个没有说明的错误");
    match error.get("code").and_then(Value::as_i64) {
        Some(code) => format!("{message}（{code}）"),
        None => message.to_string(),
    }
}

/// One text run, clamped the way the history reader clamps it, so a block the history page drew and
/// the same block the live stream reports have the same text.
fn clamp(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…", &text[..end])
}

/// A server request the pane is holding, and the JSON-RPC id its answer is written to.
enum Held {
    Approval {
        card: PermissionRequest,
        reply: Value,
    },
    Question {
        card: PermissionRequest,
        questions: Value,
        reply: Value,
    },
}

impl Held {
    fn card(&self) -> &PermissionRequest {
        match self {
            Held::Approval { card, .. } | Held::Question { card, .. } => card,
        }
    }
}

/// What the pane is told when the runtime reports a record.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DshEvent {
    pub session_id: String,
    /// Blocks the record settles. A tool result settles the call's own block, by its id.
    pub blocks: Vec<Block>,
    /// `Some` when the whole-agent status changed.
    pub running: Option<bool>,
    /// A card the pane must show, or the id of one the runtime withdrew.
    pub card: Option<PermissionRequest>,
    pub withdrawn: Option<String>,
}

/// The exit notice: the process is gone, and this is what it said last.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DshExit {
    pub session_id: String,
    pub stderr_tail: Vec<String>,
    /// True when this app closed it on purpose (stop or close), which is not a failure.
    pub expected: bool,
}

/// What the pane draws about one tab's runtime.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DshState {
    pub installed: bool,
    pub running: bool,
    pub ready: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<String>,
    pub context_usage: Option<ContextUsage>,
    pub pending: Vec<PermissionRequest>,
    pub error: Option<String>,
}

/// The waiters of the requests this process has sent, by JSON-RPC id: a response resolves its
/// waiter, and an exit or a timeout drops it.
type Pending = Arc<Mutex<HashMap<String, mpsc::Sender<Result<Value, String>>>>>;

type Shared = Arc<Mutex<Session>>;

/// One tab's runtime.
struct Session {
    /// The application handle that receives this session's events. `None` in tests.
    app: Option<AppHandle>,
    session_id: String,
    child: Arc<Mutex<crate::modules::proc::job::JobProcess>>,
    writer: Option<mpsc::Sender<Value>>,
    codec: Arc<Mutex<Codec>>,
    pending: Pending,
    /// Server requests waiting for the pane, by the id the pane was given.
    held: HashMap<String, Held>,
    /// The JSON-RPC id of each held question's `requestId`, for `user-question.cancelled`.
    questions: HashMap<String, String>,
    /// The name and arguments of each tool call in flight, so its result can settle the same block.
    calls: HashMap<String, (String, Option<String>)>,
    provider: String,
    model: String,
    effort: Option<String>,
    permission: Option<String>,
    /// The directory this tab's session runs in: `initialize.cwd` on every runtime start for it
    /// (a route switch restarts the runtime on the same session).
    cwd: String,
    ready: bool,
    running: bool,
    context: Option<ContextUsage>,
    // The pane's `error` field in `DshState`. Only `open_over` clears it today: nothing in this
    // runtime has a failure that is not raised to the caller instead, so no setter exists yet.
    error: Option<String>,
    // The shared tail the reader collects for the exit event, kept on the session as the same
    // handle `attach_threads` reads it through; nothing reads it back from here today.
    #[allow(dead_code)]
    stderr: Arc<Mutex<VecDeque<String>>>,
    /// Set once this session is being closed on purpose, so its exit is not an error.
    closing: bool,
    /// A test-only mailbox: when set, events go here instead of through the application handle.
    #[cfg(test)]
    events: Option<mpsc::Sender<DshEvent>>,
}

impl Session {
    fn connected(&self) -> Result<mpsc::Sender<Value>, String> {
        self.writer
            .clone()
            .ok_or_else(|| "dsh 已经关闭，需要重新连接".to_string())
    }
}

fn sessions() -> &'static Mutex<HashMap<String, Shared>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Shared>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn start_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// The session's recorded cwd when it is a directory this process can start in, else the temp
/// directory: a child that cannot chdir must still start, because the authoritative working
/// directory travels in `initialize.cwd`.
fn usable_cwd(cwd: &str) -> PathBuf {
    let path = PathBuf::from(cwd);
    if path.is_dir() {
        return path;
    }
    std::env::temp_dir()
}

/// Start one child and wire its three pipes: a writer thread, a reader thread and a stderr thread.
fn start_session(
    app: Option<AppHandle>,
    session_id: &str,
    cwd: &str,
    route: &Route,
    home: &Path,
    patch: Option<&Path>,
) -> Result<Shared, String> {
    let patches: Vec<&Path> = patch.into_iter().collect();
    let launch = launch_with_patches(&patches)?;
    let directory = usable_cwd(cwd);
    // `spawn_owned_with` layers this over this process's own environment, but `vars_os` never
    // forwards the `=`-prefixed hidden names (`=C:` and the like): they are only cmd's drive
    // defaults, and `cmd.exe` sets them itself for the shim launch needing them.
    let env = [(OsString::from("DSH_HOME"), home.as_os_str().to_os_string())];
    let child = crate::modules::proc::job::spawn_owned_with(
        OsStr::new(&launch.application),
        OsStr::new(&launch.command_line),
        &directory,
        &env,
        true,
    )
    .map_err(|error| format!("无法启动 dsh：{error}"))?;
    let (writer, writes) = mpsc::channel::<Value>();
    let pending: Pending =
        Arc::new(Mutex::new(HashMap::new()));
    let codec = Arc::new(Mutex::new(Codec::default()));
    let stderr = Arc::new(Mutex::new(VecDeque::new()));
    let session: Shared = Arc::new(Mutex::new(Session {
        app,
        session_id: session_id.to_string(),
        child: Arc::new(Mutex::new(child.process)),
        writer: Some(writer),
        codec: Arc::clone(&codec),
        pending: Arc::clone(&pending),
        held: HashMap::new(),
        questions: HashMap::new(),
        calls: HashMap::new(),
        provider: route.provider.clone(),
        model: route.model.clone(),
        effort: route.effort.clone(),
        permission: None,
        cwd: cwd.to_string(),
        ready: false,
        running: false,
        context: None,
        error: None,
        stderr: Arc::clone(&stderr),
        closing: false,
        #[cfg(test)]
        events: None,
    }));
    attach_threads(session.clone(), child.writer, child.reader, child.errors, writes, pending, codec, stderr);
    Ok(session)
}

#[allow(clippy::too_many_arguments)]
fn attach_threads(
    session: Shared,
    stdin: std::io::PipeWriter,
    stdout: std::io::PipeReader,
    errors: Option<std::io::PipeReader>,
    writes: mpsc::Receiver<Value>,
    pending: Pending,
    codec: Arc<Mutex<Codec>>,
    stderr: Arc<Mutex<VecDeque<String>>>,
) {
    // One writer thread: a blocked write must never stop the reader from draining stdout.
    std::thread::spawn(move || {
        let mut stdin = stdin;
        for value in writes {
            if writeln!(stdin, "{value}").and_then(|_| stdin.flush()).is_err() {
                break;
            }
        }
    });
    // One reader thread: the child's stdout is protocol only.
    {
        let session = Arc::clone(&session);
        let pending = Arc::clone(&pending);
        let codec = Arc::clone(&codec);
        let stderr = Arc::clone(&stderr);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line.len() > MAX_LINE {
                    continue;
                }
                let routed = codec.lock().expect("dsh codec").read_line(&line);
                route_record(&session, routed);
            }
            // stdout closed: the runtime is gone, and every waiter hears it.
            for (_, waiter) in pending.lock().expect("dsh pending").drain() {
                let _ = waiter.send(Err("dsh 进程已退出".to_string()));
            }
            let tail = stderr.lock().expect("dsh stderr").iter().cloned().collect();
            let expected = session.lock().expect("dsh session").closing;
            emit_exit(&session, tail, expected);
        });
    }
    // One stderr thread, keeping only the tail.
    if let Some(errors) = errors {
        std::thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                let mut tail = stderr.lock().expect("dsh stderr");
                if tail.len() == STDERR_TAIL {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        });
    }
}

impl DshEvent {
    fn blocks(session_id: &str, blocks: Vec<Block>) -> Self {
        DshEvent {
            session_id: session_id.to_string(),
            blocks,
            running: None,
            card: None,
            withdrawn: None,
        }
    }

    fn status(session_id: &str, running: bool) -> Self {
        DshEvent {
            session_id: session_id.to_string(),
            blocks: Vec::new(),
            running: Some(running),
            card: None,
            withdrawn: None,
        }
    }

    fn card(session_id: &str, card: PermissionRequest) -> Self {
        DshEvent {
            session_id: session_id.to_string(),
            blocks: Vec::new(),
            running: None,
            card: Some(card),
            withdrawn: None,
        }
    }

    fn withdrawn(session_id: &str, id: String) -> Self {
        DshEvent {
            session_id: session_id.to_string(),
            blocks: Vec::new(),
            running: None,
            card: None,
            withdrawn: Some(id),
        }
    }
}

/// One classified line, dispatched.
fn route_record(session: &Shared, routed: Routed) {
    match routed {
        Routed::Response { id, result } => {
            let waiter = session
                .lock()
                .expect("dsh session")
                .pending
                .lock()
                .expect("dsh pending")
                .remove(&id_string(&id));
            if let Some(waiter) = waiter {
                let _ = waiter.send(result);
            }
        }
        Routed::ServerRequest { id, method, params } => {
            let events = handle_server_request(session, id, method, params);
            emit(session, events);
        }
        Routed::Notification { method, params } => {
            let events = handle_notification(session, method, params);
            emit(session, events);
        }
        Routed::Ignored => {}
    }
}

/// A server request becomes a card the pane holds, or an explicit refusal for a method this adapter
/// does not implement - an unanswered server request blocks the agent.
fn handle_server_request(
    session: &Shared,
    id: Value,
    method: String,
    params: Value,
) -> Vec<DshEvent> {
    let mut state = session.lock().expect("dsh session");
    // Only this tab's session is answered: an approval for another session in the same runtime is
    // not this pane's to give.
    if let Some(target) = params.get("sessionId").and_then(Value::as_str) {
        if target != state.session_id {
            return Vec::new();
        }
    }
    let session_id = state.session_id.clone();
    match method.as_str() {
        "approval/request" => {
            let card = approval_card(&id, &params);
            state.held.insert(
                card.id.clone(),
                Held::Approval {
                    card: card.clone(),
                    reply: id,
                },
            );
            vec![DshEvent::card(&session_id, card)]
        }
        "user-question/ask" => {
            let card = question_card(&id, &params);
            let questions = card
                .input
                .as_ref()
                .map(|input| input["questions"].clone())
                .unwrap_or(Value::Null);
            state.questions.insert(card.id.clone(), card.id.clone());
            state.held.insert(
                card.id.clone(),
                Held::Question {
                    card: card.clone(),
                    questions,
                    reply: id,
                },
            );
            vec![DshEvent::card(&session_id, card)]
        }
        other => {
            if let Ok(writer) = state.connected() {
                let _ = writer.send(json!({
                    "id": id,
                    "error": { "code": -32601, "message": format!("unsupported request: {other}") },
                }));
            }
            Vec::new()
        }
    }
}

/// One notification: status, a committed record, or a withdrawn question.
fn handle_notification(session: &Shared, method: String, params: Value) -> Vec<DshEvent> {
    let mut state = session.lock().expect("dsh session");
    // A session being closed has no runtime left to report: a notification already in flight when
    // `stop_over` ran must not make a stopped tab look busy again, the same rule its held cards
    // die by.
    if state.closing {
        return Vec::new();
    }
    if let Some(target) = params.get("sessionId").and_then(Value::as_str) {
        if target != state.session_id {
            return Vec::new();
        }
    }
    let session_id = state.session_id.clone();
    match method.as_str() {
        "session.status" => {
            let running = params.get("status").and_then(Value::as_str) == Some("running");
            state.running = running;
            vec![DshEvent::status(&session_id, running)]
        }
        "session.event" => {
            let event = params.get("event").cloned().unwrap_or(Value::Null);
            blocks_of(&mut state, &event)
                .into_iter()
                .map(|blocks| DshEvent::blocks(&session_id, blocks))
                .collect()
        }
        "user-question.cancelled" => {
            let id = params
                .get("requestId")
                .and_then(Value::as_str)
                .map(str::to_string);
            match id {
                Some(id) if state.held.remove(&id).is_some() => {
                    vec![DshEvent::withdrawn(&session_id, id)]
                }
                _ => Vec::new(),
            }
        }
        // A command finishing is bookkeeping: the turn's own end arrives as `session.status`.
        _ => Vec::new(),
    }
}

/// One durable record, as the blocks the pane draws.
///
/// The mapping is the history reader's, record for record, so a block the page drew and the same
/// block reported live have the same id: the pane replaces rather than appends.
///
/// A `user/message` is not reported live. The pane already drew the message it sent, and the durable
/// copy arrives with the resync the turn's end triggers.
fn blocks_of(state: &mut Session, event: &Value) -> Option<Vec<Block>> {
    let kind = event.get("type").and_then(Value::as_str)?;
    let seq = event.get("seq").and_then(Value::as_u64)?;
    let at_ms = event.get("time").and_then(Value::as_i64).unwrap_or(0);
    let data = &event["data"];
    match kind {
        "assistant/message" => {
            let mut blocks = Vec::new();
            if let Some(items) = data["message"]["content"].as_array() {
                for (index, item) in items.iter().enumerate() {
                    let (block_kind, text) = match item.get("type").and_then(Value::as_str) {
                        Some("text") => ("text", item.get("text").and_then(Value::as_str)),
                        Some("reasoning") => ("reasoning", item.get("text").and_then(Value::as_str)),
                        _ => continue,
                    };
                    if let Some(text) = text {
                        blocks.push(Block {
                            id: format!("dsh:{seq}:{index}"),
                            turn_id: None,
                            role: "assistant".into(),
                            kind: block_kind.into(),
                            at_ms,
                            text: Some(clamp(text, MAX_TEXT)),
                            tool: None,
                            raw: None,
                        });
                    }
                }
            }
            // The context figure follows the route the session is on, as the history reader pairs it.
            if let Some(usage) = super::usage::dsh_usage_of_line(event) {
                let matches = usage.provider.as_deref() == Some(state.provider.as_str())
                    && usage.model.as_deref() == Some(state.model.as_str());
                if matches && usage.tokens.unsplit == 0 {
                    let used = usage.tokens.input + usage.tokens.cache_read;
                    state.context = Some(ContextUsage {
                        used,
                        window: state.context.as_ref().and_then(|usage| usage.window),
                        model: usage.model.clone(),
                    });
                }
            }
            Some(blocks)
        }
        "tool/call" => {
            let call = data.get("callId").and_then(Value::as_str).unwrap_or_default();
            let name = data
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let input = data.get("arguments").map(|value| match value {
                Value::String(text) => clamp(text, MAX_TOOL),
                other => clamp(&other.to_string(), MAX_TOOL),
            });
            state
                .calls
                .insert(call.to_string(), (name.clone(), input.clone()));
            Some(vec![Block {
                id: format!("dsh:tool:{call}"),
                turn_id: None,
                role: "tool".into(),
                kind: "tool".into(),
                at_ms,
                text: None,
                tool: Some(ToolBlock {
                    name,
                    status: "pending".into(),
                    input,
                    output: None,
                    child_session_id: None,
                }),
                raw: None,
            }])
        }
        "tool/result" => {
            let message = &data["message"];
            let call = message
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // The history reader drops a result whose call it never saw (`tools.get(call)`): a
            // result with no call, or for a call this generation did not open, settles nothing the
            // page drew, so no block is reported for it.
            let (name, input) = state.calls.get(call).cloned()?;
            let failed = message.get("isError").and_then(Value::as_bool) == Some(true);
            let output = match &message["content"] {
                Value::String(text) => clamp(text, MAX_TOOL),
                Value::Array(items) => clamp(
                    &items
                        .iter()
                        .filter_map(|item| item.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    MAX_TOOL,
                ),
                _ => String::new(),
            };
            Some(vec![Block {
                id: format!("dsh:tool:{call}"),
                turn_id: None,
                role: "tool".into(),
                kind: "tool".into(),
                at_ms,
                text: None,
                tool: Some(ToolBlock {
                    name,
                    status: if failed { "error" } else { "completed" }.into(),
                    input,
                    output: Some(output),
                    child_session_id: None,
                }),
                raw: None,
            }])
        }
        "model/selection" => {
            // Resume appends a selection of its own: the pane applies that record instead of
            // assuming the route it asked for won.
            if let Some(provider) = data.get("provider").and_then(Value::as_str) {
                state.provider = provider.to_string();
            }
            if let Some(model) = data.get("model").and_then(Value::as_str) {
                state.model = model.to_string();
            }
            state.effort = data
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .map(str::to_string);
            None
        }
        "permission/preset" => {
            state.permission = data
                .get("preset")
                .and_then(Value::as_str)
                .map(str::to_string);
            None
        }
        "request/context" => {
            let provider = data.get("provider").and_then(Value::as_str);
            let model = data.get("model").and_then(Value::as_str);
            if provider == Some(state.provider.as_str()) && model == Some(state.model.as_str()) {
                if let Some(window) = data.get("contextWindow").and_then(Value::as_u64) {
                    let used = state.context.as_ref().map_or(0, |usage| usage.used);
                    state.context = Some(ContextUsage {
                        used,
                        window: Some(window),
                        model: model.map(str::to_string),
                    });
                }
            }
            None
        }
        _ => None,
    }
}

/// Whether this `Shared` may still reach the pane for its session id.
///
/// A replaced generation (a leftover stopped and a fresh runtime started in `dsh_open`) must not
/// reach the pane: its late events and its exit notice belong to a runtime the pane has moved on
/// from. The comparison is by identity - `Arc::ptr_eq` - so a registry entry for the same id that
/// is a different session is what silences this one. An id no longer in the registry at all is this
/// session's own stop or close, and its exit notice is what the pane resyncs on.
fn current(session: &Shared) -> bool {
    let session_id = session.lock().expect("dsh session").session_id.clone();
    let registry = sessions().lock().expect("dsh sessions");
    match registry.get(&session_id) {
        Some(entry) => Arc::ptr_eq(entry, session),
        None => true,
    }
}

/// Send one event to whoever is listening: the application, or a test's mailbox.
fn emit(session: &Shared, events: Vec<DshEvent>) {
    if events.is_empty() {
        return;
    }
    #[cfg(test)]
    {
        let state = session.lock().expect("dsh session");
        if let Some(sender) = &state.events {
            for event in events {
                let _ = sender.send(event);
            }
            return;
        }
    }
    // The app handle is cloned out and the session lock released before the registry is consulted:
    // `current` takes this same session lock, and re-locking a `Mutex` on the same thread deadlocks.
    let app = session.lock().expect("dsh session").app.clone();
    let Some(app) = app else {
        return;
    };
    if !current(session) {
        return;
    }
    for event in events {
        let _ = app.emit("dsh://event", event);
    }
}

fn emit_exit(session: &Shared, stderr_tail: Vec<String>, expected: bool) {
    let (app, payload) = {
        let state = session.lock().expect("dsh session");
        (
            state.app.clone(),
            DshExit {
                session_id: state.session_id.clone(),
                stderr_tail,
                expected,
            },
        )
    };
    let Some(app) = app else {
        return;
    };
    if !current(session) {
        return;
    }
    let _ = app.emit("dsh://exit", payload);
}

/// One request, answered or timed out. A timed-out request keeps running on the server; this only
/// drops the waiter, and the caller must not retry it blindly.
fn request(session: &Shared, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
    let (id, waiter) = {
        let state = session.lock().expect("dsh session");
        let writer = state.connected()?;
        let id = state.codec.lock().expect("dsh codec").next_id();
        let (sender, receiver) = mpsc::channel();
        state
            .pending
            .lock()
            .expect("dsh pending")
            .insert(id.clone(), sender);
        let mut frame = json!({ "id": id, "method": method });
        if !params.is_null() {
            frame["params"] = params;
        }
        if writer.send(frame).is_err() {
            state.pending.lock().expect("dsh pending").remove(&id);
            return Err("dsh 已经关闭，需要重新连接".into());
        }
        (id, receiver)
    };
    match waiter.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => {
            session
                .lock()
                .expect("dsh session")
                .pending
                .lock()
                .expect("dsh pending")
                .remove(&id);
            Err(format!("dsh 的 {method} 没有在时限内回答"))
        }
    }
}

/// The handshake, then the resume - when `resume` is set. A brand-new session has no log to
/// restore: its agent is created lazily by the first prompt (`session/query`), so the resume would
/// fail on an unknown id.
fn open_over(
    session: &Shared,
    session_id: &str,
    cwd: &str,
    route: &Route,
    resume: bool,
) -> Result<bool, String> {
    let initialize = request(
        session,
        "initialize",
        initialize_params(route, cwd),
        STARTUP_TIMEOUT,
    )?;
    if initialize.get("serverInfo").is_none() {
        return Err("dsh 的 initialize 回答里没有 serverInfo".into());
    }
    if resume {
        request(session, "session/resume", resume_params(session_id), STARTUP_TIMEOUT)?;
    }
    let mut state = session.lock().expect("dsh session");
    // The route the handshake asked for is the route `dsh_state` reports until a `model/selection`
    // record of the resumed session replaces it (`blocks_of`).
    state.provider = route.provider.clone();
    state.model = route.model.clone();
    state.effort = route.effort.clone();
    state.ready = true;
    state.error = None;
    Ok(true)
}

/// One prompt. The receipt is durable enqueue, not completion: the turn's own end arrives as a
/// `session.status` transition.
fn query_over(session: &Shared, text: &str, attachments: &[Attachment]) -> Result<Value, String> {
    let (session_id, blocks) = {
        let state = session.lock().expect("dsh session");
        if !state.ready {
            return Err("dsh 还没有连接：这条会话要先连接它的运行时".into());
        }
        (state.session_id.clone(), prompt_blocks(text, attachments)?)
    };
    let receipt = request(
        session,
        "session/query",
        json!({ "sessionId": session_id, "contentBlocks": blocks }),
        COMMAND_TIMEOUT,
    )?;
    Ok(receipt)
}

/// The shutdown ladder: `shutdown` with a short budget, stdin closed, the process waited for, the
/// tree terminated. There is no cancel RPC, so this is the whole of "stop".
///
/// An error from either `launcher_exited` or `terminate` is returned with the session already out
/// of the registry: nothing reports its cleared `ready`/`running`, and a later `dsh_open` starts a
/// fresh runtime instead of handing this one back. The process still dies with the job: its
/// `JobProcess` is a KILL_ON_JOB_CLOSE object, so the last handle to this `Session` closing kills
/// the tree.
fn stop_over(session: &Shared) -> Result<(), String> {
    let (child, ready) = {
        let mut state = session.lock().expect("dsh session");
        state.closing = true;
        state.running = false;
        state.ready = false;
        // Questions and approvals die with the process that asked them: a stale answer must never
        // reach a later runtime generation.
        state.held.clear();
        state.questions.clear();
        state.calls.clear();
        (Arc::clone(&state.child), state.writer.is_some())
    };
    if ready {
        let _ = request(session, "shutdown", Value::Null, SHUTDOWN_TIMEOUT);
    }
    // Closing stdin is what the sdk app binds to its own bounded shutdown.
    session.lock().expect("dsh session").writer.take();
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    loop {
        let exited = {
            let child = child.lock().expect("dsh child");
            child
                .launcher_exited()
                .map_err(|error| format!("无法查询 dsh 进程：{error}"))?
        };
        if exited {
            return Ok(());
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let child = child.lock().expect("dsh child");
    child
        .terminate()
        .map_err(|error| format!("无法结束 dsh 进程树：{error}"))
}

/// The pane's answer to an approval card.
fn reply_permission(session: &Shared, request_id: &str, decision: &str) -> Result<(), String> {
    let outcome = approval_outcome(decision)?;
    let mut state = session.lock().expect("dsh session");
    let held = state
        .held
        .get(request_id)
        .ok_or_else(|| format!("dsh 已经不再等这个许可：{request_id}"))?;
    let reply = match held {
        Held::Approval { reply, .. } => reply.clone(),
        Held::Question { .. } => return Err("这个请求是提问，不是许可".into()),
    };
    let writer = state.connected()?;
    state.held.remove(request_id);
    writer
        .send(json!({ "id": reply, "result": { "outcome": outcome } }))
        .map_err(|_| "dsh 已经关闭，回答没有送到".to_string())
}

/// The pane's answer to a question card.
fn answer_question(session: &Shared, request_id: &str, answers: &Value) -> Result<(), String> {
    let mut state = session.lock().expect("dsh session");
    let (reply, questions) = match state.held.get(request_id) {
        Some(Held::Question {
            reply, questions, ..
        }) => (reply.clone(), questions.clone()),
        Some(Held::Approval { .. }) => return Err("这个请求是许可，不是提问".into()),
        None => return Err(format!("dsh 已经不再等这个提问：{request_id}")),
    };
    let batch = answer_batch(&questions, answers)?;
    let writer = state.connected()?;
    state.held.remove(request_id);
    writer
        .send(json!({ "id": reply, "result": batch }))
        .map_err(|_| "dsh 已经关闭，回答没有送到".to_string())
}

/// Dismiss a question: the server's `{ cancelled: true }`, which is never an approval.
fn cancel_question(session: &Shared, request_id: &str) -> Result<(), String> {
    let mut state = session.lock().expect("dsh session");
    let reply = match state.held.remove(request_id) {
        Some(Held::Question { reply, .. }) => reply,
        Some(held) => {
            // Put a permission back: a cancel is not an answer to one.
            state.held.insert(request_id.to_string(), held);
            return Err("这个请求是许可，不是提问".into());
        }
        None => return Ok(()),
    };
    let writer = state.connected()?;
    writer
        .send(json!({ "id": reply, "result": { "cancelled": true } }))
        .map_err(|_| "dsh 已经关闭，取消没有送到".to_string())
}

fn snapshot(session: &Shared) -> Result<DshState, String> {
    let state = session.lock().expect("dsh session");
    Ok(DshState {
        installed: true,
        running: state.running,
        ready: state.ready,
        provider: Some(state.provider.clone()),
        model: Some(state.model.clone()),
        effort: state.effort.clone(),
        permission: state.permission.clone(),
        context_usage: state.context.clone(),
        pending: state.held.values().map(|held| held.card().clone()).collect(),
        error: state.error.clone(),
    })
}

/// A change of permission preset is a native command through the same query path, never a model
/// change and never a picker built from a catalogue that does not exist.
fn set_permission_over(session: &Shared, preset: &str) -> Result<(), String> {
    if preset.is_empty()
        || !preset
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(format!("dsh 不认这个权限档位：{preset}"));
    }
    let session_id = session.lock().expect("dsh session").session_id.clone();
    request(
        session,
        "session/query",
        json!({
            "sessionId": session_id,
            "contentBlocks": [{ "type": "text", "text": format!("/permission {preset}") }],
        }),
        COMMAND_TIMEOUT,
    )?;
    Ok(())
}

/// Hold a server request the way the reader thread does, for the tests that need a card without a
/// peer that asks for one.
#[cfg(test)]
fn hold_approval(session: &Shared, id: &Value, params: &Value) {
    let events = handle_server_request(session, id.clone(), "approval/request".into(), params.clone());
    emit(session, events);
}

#[cfg(test)]
fn hold_question(session: &Shared, id: &Value, params: &Value) {
    let events = handle_server_request(session, id.clone(), "user-question/ask".into(), params.clone());
    emit(session, events);
}

/// The fake runtime the pipe tests use: this same test binary, started with the recorder's name.
#[cfg(test)]
fn spawn_peer_for_test(session_id: &str) -> Result<(Shared, mpsc::Receiver<DshEvent>), String> {
    let executable = std::env::current_exe().expect("test binary");
    let line = format!(
        "\"{}\" --exact modules::agent_sessions::dsh_chat::tests::dsh_peer_recorder --ignored --nocapture",
        executable.display()
    );
    let child = crate::modules::proc::job::spawn_owned_with(
        executable.as_os_str(),
        OsStr::new(&line),
        &std::env::temp_dir(),
        &[],
        true,
    )
    .map_err(|error| format!("cannot start the fake runtime: {error}"))?;
    let (writer, writes) = mpsc::channel::<Value>();
    let (events, received) = mpsc::channel();
    let pending: Pending =
        Arc::new(Mutex::new(HashMap::new()));
    let codec = Arc::new(Mutex::new(Codec::default()));
    let stderr = Arc::new(Mutex::new(VecDeque::new()));
    let session: Shared = Arc::new(Mutex::new(Session {
        app: None,
        session_id: session_id.to_string(),
        child: Arc::new(Mutex::new(child.process)),
        writer: Some(writer.clone()),
        codec: Arc::clone(&codec),
        pending: Arc::clone(&pending),
        held: HashMap::new(),
        questions: HashMap::new(),
        calls: HashMap::new(),
        provider: String::new(),
        model: String::new(),
        effort: None,
        permission: None,
        cwd: String::new(),
        ready: false,
        running: false,
        context: None,
        error: None,
        stderr: Arc::clone(&stderr),
        closing: false,
        events: Some(events),
    }));
    attach_threads(
        session.clone(),
        child.writer,
        child.reader,
        child.errors,
        writes,
        pending,
        codec,
        stderr,
    );
    Ok((session, received))
}

/// What this tab's runtime is doing, and the route its log recorded when nothing is attached.
#[tauri::command]
pub async fn dsh_state(session_id: String) -> Result<DshState, String> {
    crate::modules::fs::blocking(move || {
        if let Some(session) = sessions()
            .lock()
            .expect("dsh sessions")
            .get(&session_id)
            .cloned()
        {
            return snapshot(&session);
        }
        // Nothing attached: the log still knows the route, and the pane draws it read-only.
        let root = super::dsh::default_root()
            .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
        let transcript = dsh_history::route(&root, &session_id)?;
        Ok(DshState {
            installed: true,
            running: false,
            ready: false,
            provider: transcript.route.as_ref().map(|route| route.provider.clone()),
            model: transcript.route.as_ref().map(|route| route.model.clone()),
            effort: transcript.route.as_ref().and_then(|route| route.effort.clone()),
            permission: transcript.permission.clone(),
            context_usage: Some(transcript.context.clone()),
            pending: Vec::new(),
            error: None,
        })
    })
    .await
}

/// Attach the runtime, or hand back the one this tab already has.
///
/// Refusals happen before a process exists: an unknown session, a subagent, a session with no
/// recorded route, and a preset this build does not mirror. A resume rewrites the session's stored
/// selection, so a route that is missing must fail in place rather than be guessed.
#[tauri::command]
pub async fn dsh_open(app: AppHandle, session_id: String) -> Result<DshState, String> {
    crate::modules::fs::blocking(move || {
        let _start = start_lock().lock().expect("dsh startup");
        let existing = sessions()
            .lock()
            .expect("dsh sessions")
            .get(&session_id)
            .cloned();
        if let Some(session) = existing {
            let state = snapshot(&session)?;
            if state.ready || state.running {
                return Ok(state);
            }
            // A session that is in the registry but not attached is a leftover: replace it.
            let _ = stop_over(&session);
            sessions().lock().expect("dsh sessions").remove(&session_id);
        }
        super::delete::validate_session_id(&session_id)?;
        let home = super::dsh::home_root()
            .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
        let root = super::dsh::default_root()
            .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
        let transcript = dsh_history::route(&root, &session_id)?;
        if transcript.origin.as_deref() == Some("subagent") {
            return Err(
                "这是 dsh 的子代理会话：它只能在它的主会话里运行，不能单独接着聊".to_string(),
            );
        }
        if let Some(preset) = transcript.agent_preset.as_deref() {
            if preset != "standard" {
                return Err(format!(
                    "这个会话用的是 {preset} 预设，dsh 的 sdk profile 不套用它；直接恢复会让模型看到另一套工具"
                ));
            }
        }
        let route = transcript.route.clone().ok_or(
            "这条 dsh 会话的记录里没有模型路由，无法恢复：dsh 没有模型目录，不能替你选一个",
        )?;
        let cwd = transcript
            .cwd
            .clone()
            .ok_or("这条 dsh 会话的记录里没有工作目录")?;
        let patch = routes().patch;
        let session = start_session(
            Some(app),
            &session_id,
            &cwd,
            &route,
            &home,
            patch.as_deref(),
        )?;
        if let Err(error) = open_over(&session, &session_id, &cwd, &route, true) {
            let _ = stop_over(&session);
            return Err(error);
        }
        let state = snapshot(&session)?;
        sessions()
            .lock()
            .expect("dsh sessions")
            .insert(session_id, session);
        Ok(state)
    })
    .await
}

/// The route overlay this app generates from the user's Desktop profile. Rebuilt on every read:
/// the profile can change while the app runs, and the file is a cache, not a document.
fn routes() -> DesktopRoutes {
    let Some(home) = super::dsh::home_root() else {
        return DesktopRoutes {
            patch: None,
            default: None,
            models: builtin_models(),
        };
    };
    let overlay = overlay_path().unwrap_or_else(|| {
        std::env::temp_dir()
            .join("verta-dsh")
            .join("desktop-routes.patch.yml")
    });
    desktop_routes(&home, &overlay)
}

/// What a new dsh session came back as: the id the runtime will create its agent under, and the
/// pane's state.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DshNew {
    pub session_id: String,
    pub state: DshState,
}

/// A random UUID v4, the shape dsh names its sessions with.
fn new_session_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("无法生成会话 id：{error}"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    Ok(format!(
        "session-{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

/// The route a new session starts on: the Desktop profile's `agent-default-model`, else the
/// profile's first model (a route the user configured, which the SDK profile can actually use),
/// else the built-in account route.
fn default_route(routes: &DesktopRoutes) -> Route {
    let (provider, model) = routes
        .default
        .clone()
        .unwrap_or_else(|| ("deepseek-account".to_string(), "deepseek-flash".to_string()));
    Route {
        provider,
        model,
        effort: None,
    }
}

/// Start a new dsh session in `workspace` on `route` (the default route when none is given).
///
/// dsh creates the agent lazily on the first prompt for an unknown session id, so no resume is
/// sent here. The runtime is attached and initialized; the pane's first send is the prompt that
/// creates the session.
#[tauri::command]
pub async fn dsh_new(
    app: AppHandle,
    workspace: String,
    provider: Option<String>,
    model: Option<String>,
    effort: Option<String>,
) -> Result<DshNew, String> {
    crate::modules::fs::blocking(move || {
        let _start = start_lock().lock().expect("dsh startup");
        let directory = PathBuf::from(&workspace);
        if !directory.is_dir() {
            return Err(format!("不是文件夹：{workspace}"));
        }
        let home = super::dsh::home_root()
            .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
        let routes = routes();
        let route = match (provider, model) {
            (Some(provider), Some(model)) => Route {
                provider,
                model,
                effort: effort.filter(|value| !value.is_empty()),
            },
            _ => default_route(&routes),
        };
        let session_id = new_session_id()?;
        let session = start_session(
            Some(app),
            &session_id,
            &workspace,
            &route,
            &home,
            routes.patch.as_deref(),
        )?;
        // `open_over` writes the route that actually took into the session, so only the refusal
        // is worth keeping here: a fallback is reported as the route the session is on.
        let (_, route_error) = match open_on_route(&session, &session_id, &workspace, &route, false) {
            Ok(opened) => opened,
            Err(error) => {
                let _ = stop_over(&session);
                return Err(error);
            }
        };
        let mut state = snapshot(&session)?;
        // The refusal is reported with the state, not as an error: the tab is usable on the
        // fallback route, and refusing it would leave the user with no session at all.
        state.error = route_error;
        sessions()
            .lock()
            .expect("dsh sessions")
            .insert(session_id.clone(), session);
        Ok(DshNew { session_id, state })
    })
    .await
}

/// An `initialize` refusal that names the route rather than the runtime: the profile's provider
/// has no adapter in the SDK profile, or the model is not configured under it.
///
/// dsh's Desktop app answers a bad route with the same sort of sentence. A new session falls back
/// to the built-in account route in that case and reports the failure to the pane, rather than
/// leaving an empty tab that cannot even be talked to.
fn is_route_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("no adapter registered")
        || lower.contains("has no configured model")
        || lower.contains("unknown provider")
}

/// Initialize on `route`, falling back to the built-in account route when the route itself was
/// what dsh refused. Returns the route actually in use and the refusal that caused the fallback.
fn open_on_route(
    session: &Shared,
    session_id: &str,
    cwd: &str,
    route: &Route,
    resume: bool,
) -> Result<(Route, Option<String>), String> {
    match open_over(session, session_id, cwd, route, resume) {
        Ok(_) => Ok((route.clone(), None)),
        Err(error) if is_route_error(&error) => {
            let fallback = Route {
                provider: "deepseek-account".to_string(),
                model: "deepseek-flash".to_string(),
                effort: None,
            };
            if fallback.provider == route.provider && fallback.model == route.model {
                return Err(error);
            }
            open_over(session, session_id, cwd, &fallback, resume)?;
            Ok((fallback, Some(error)))
        }
        Err(error) => Err(error),
    }
}

/// The model routes a new session can be started on: the built-in DeepSeek routes and the ones
/// the user's Desktop profile declares.
#[tauri::command]
pub async fn dsh_models() -> Result<Vec<DshModel>, String> {
    crate::modules::fs::blocking(move || Ok(routes().models)).await
}

/// Switch this session's model: restart its runtime on the new route, then resume the log when
/// there is one. dsh's wire has no model setter - `initialize` fixes the route for the whole
/// process - so a switch is a fresh runtime on the same session id, the way the Desktop app's
/// own model picker works.
#[tauri::command]
pub async fn dsh_set_route(
    app: AppHandle,
    session_id: String,
    provider: String,
    model: String,
    effort: Option<String>,
) -> Result<DshState, String> {
    crate::modules::fs::blocking(move || {
        let _start = start_lock().lock().expect("dsh startup");
        let old = sessions()
            .lock()
            .expect("dsh sessions")
            .remove(&session_id);
        if let Some(old) = &old {
            let _ = stop_over(old);
        }
        let home = super::dsh::home_root()
            .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
        let route = Route {
            provider,
            model,
            effort: effort.filter(|value| !value.is_empty()),
        };
        // A blank session has no log yet: its agent is created on the first prompt, under the new
        // route, and it keeps the directory its runtime was started in. A session with a log
        // resumes on the new route.
        let logged = dsh_history::route(
            &super::dsh::default_root()
                .ok_or("cannot locate the home directory, so the dsh store is unknown")?,
            &session_id,
        )
        .ok()
        .and_then(|transcript| transcript.cwd.clone());
        let running_cwd = old
            .as_ref()
            .map(|session| session.lock().expect("dsh session").cwd.clone())
            .filter(|cwd| !cwd.is_empty());
        let (cwd, resume) = match (logged, running_cwd) {
            (Some(cwd), _) => (cwd, true),
            (None, Some(cwd)) => (cwd, false),
            (None, None) => {
                return Err("不知道这条 dsh 会话在哪个目录里：请重新打开它再切模型".to_string());
            }
        };
        let patch = routes().patch;
        let session = start_session(
            Some(app),
            &session_id,
            &cwd,
            &route,
            &home,
            patch.as_deref(),
        )?;
        // The state carries the route that actually took: `open_over` writes it, so a fallback is
        // reported as the route the session is on.
        let (_, route_error) = match open_on_route(&session, &session_id, &cwd, &route, resume) {
            Ok(opened) => opened,
            Err(error) => {
                let _ = stop_over(&session);
                return Err(error);
            }
        };
        let mut state = snapshot(&session)?;
        state.error = route_error;
        sessions()
            .lock()
            .expect("dsh sessions")
            .insert(session_id, session);
        Ok(state)
    })
    .await
}

/// Send one message. The pane attaches first (`dsh_open`), so this refuses a session with no
/// runtime instead of starting one behind the reader's back.
#[tauri::command]
pub async fn dsh_send(
    session_id: String,
    text: String,
    attachments: Option<Vec<Attachment>>,
) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = live(&session_id)?;
        let attachments = attachments.unwrap_or_default();
        let receipt = query_over(&session, &text, &attachments)?;
        if receipt.get("kind").and_then(Value::as_str) == Some("command") {
            // A native command's own completion arrives as `session.query.completed`.
            return Ok(());
        }
        if receipt.get("messageId").is_none() {
            return Err(format!("dsh 没有接收这条消息：{receipt}"));
        }
        Ok(())
    })
    .await
}

/// Stop this tab's runtime. There is no cancel RPC: the turn ends when the process does.
///
/// The session leaves the registry first, so a stop that fails its ladder can never leave a
/// half-closed session behind for `dsh_state` to misreport or `dsh_open` to hand back.
#[tauri::command]
pub async fn dsh_stop(session_id: String) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = sessions().lock().expect("dsh sessions").remove(&session_id);
        let Some(session) = session else {
            return Ok(());
        };
        stop_over(&session)
    })
    .await
}

/// Close the runtime without asking anything of the session. The session itself stays on disk.
#[tauri::command]
pub async fn dsh_close(session_id: String) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = sessions()
            .lock()
            .expect("dsh sessions")
            .remove(&session_id);
        let Some(session) = session else {
            return Ok(());
        };
        stop_over(&session)
    })
    .await
}

#[tauri::command]
pub async fn dsh_answer_question(
    session_id: String,
    request_id: String,
    answers: Value,
) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = live(&session_id)?;
        answer_question(&session, &request_id, &answers)
    })
    .await
}

#[tauri::command]
pub async fn dsh_cancel_question(session_id: String, request_id: String) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = live(&session_id)?;
        cancel_question(&session, &request_id)
    })
    .await
}

#[tauri::command]
pub async fn dsh_permission_reply(
    session_id: String,
    request_id: String,
    decision: String,
) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = live(&session_id)?;
        reply_permission(&session, &request_id, &decision)
    })
    .await
}

#[tauri::command]
pub async fn dsh_set_permission(session_id: String, preset: String) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = live(&session_id)?;
        set_permission_over(&session, &preset)
    })
    .await
}

fn live(session_id: &str) -> Result<Shared, String> {
    sessions()
        .lock()
        .expect("dsh sessions")
        .get(session_id)
        .cloned()
        .ok_or_else(|| "dsh 还没有连接：这条会话要先连接它的运行时".to_string())
}

/// Stop every dsh child this app started. Called from the app-exit hook: a panel crash must not
/// leave a runtime or its shell children behind.
pub fn kill_all() {
    let _start = start_lock().lock().expect("dsh startup");
    let ids: Vec<String> = sessions()
        .lock()
        .expect("dsh sessions")
        .keys()
        .cloned()
        .collect();
    for id in ids {
        let session = sessions().lock().expect("dsh sessions").remove(&id);
        if let Some(session) = session {
            let _ = stop_over(&session);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn image(mime: &str, data: &str) -> Attachment {
        Attachment {
            path: String::new(),
            name: "shot.png".into(),
            mime: mime.into(),
            kind: AttachmentKind::Image,
            size: data.len() as u64,
        }
    }

    fn text_file() -> Attachment {
        Attachment {
            path: "C:\\notes\\a.txt".into(),
            name: "a.txt".into(),
            mime: "text/plain".into(),
            kind: AttachmentKind::Text,
            size: 10,
        }
    }

    fn pdf_file() -> Attachment {
        Attachment {
            path: "C:\\notes\\a.pdf".into(),
            name: "a.pdf".into(),
            mime: "application/pdf".into(),
            kind: AttachmentKind::Pdf,
            size: 10,
        }
    }

    #[test]
    fn the_launch_plan_uses_the_launcher_when_it_is_on_path() {
        let plan = launch_plan_with(Some(Path::new("C:\\tools\\dsh.cmd")), None, None, &[])
            .expect("plan");
        assert_eq!(plan.kind, LaunchKind::Shim);
        assert!(plan.command_line.contains("--profile sdk"), "{}", plan.command_line);
        // The app takes no arguments: launcher flags first, then nothing.
        assert!(!plan.command_line.contains("--session"));
        assert!(!plan.command_line.contains("--prompt"));
    }

    #[test]
    fn the_desktop_shim_is_used_before_a_global_package() {
        // DeepSeek Harness Desktop ships its own runtime; a global npm copy is a second, separately
        // versioned one that can be broken while the desktop still works.
        let root = tempfile::tempdir().expect("temp");
        let global = root.path().join("npm-global");
        let entry = global.join("node_modules/@deepseek-ai/dsh/lib/bin.js");
        std::fs::create_dir_all(entry.parent().expect("dir")).expect("dirs");
        std::fs::write(&entry, b"// entry").expect("entry");
        let node = root.path().join("node.exe");
        let shim = Path::new("C:\\Programs\\DeepSeek Harness\\resources\\runtime\\cli\\bin\\dsh.cmd");
        let plan = launch_plan_with(None, Some(shim), Some(&node), &[global]).expect("plan");
        assert_eq!(plan.kind, LaunchKind::Shim);
        assert!(plan.command_line.contains("DeepSeek Harness"), "{}", plan.command_line);
        assert!(!plan.command_line.contains("bin.js"), "{}", plan.command_line);
        // The PATH launcher still wins over the desktop's copy.
        let plan = launch_plan_with(Some(Path::new("C:\\tools\\dsh.cmd")), Some(shim), None, &[])
            .expect("plan");
        assert!(plan.command_line.contains("C:\\tools\\dsh.cmd"), "{}", plan.command_line);
    }

    #[test]
    fn the_launch_plan_falls_back_to_the_package_entry_under_a_global_node_modules() {
        let root = tempfile::tempdir().expect("temp");
        let global = root.path().join("npm-global");
        let entry = global.join("node_modules/@deepseek-ai/dsh/lib/bin.js");
        std::fs::create_dir_all(entry.parent().expect("dir")).expect("dirs");
        std::fs::write(&entry, b"// entry").expect("entry");
        let node = root.path().join("node.exe");
        let plan = launch_plan_with(None, None, Some(&node), &[global]).expect("plan");
        assert_eq!(plan.kind, LaunchKind::Node);
        assert!(plan.command_line.contains("bin.js"), "{}", plan.command_line);
        assert!(plan.command_line.contains("--profile sdk"), "{}", plan.command_line);
    }

    #[test]
    fn a_missing_runtime_is_an_error_not_a_terminal() {
        let error = launch_plan_with(None, None, None, &[]).expect_err("no runtime");
        assert!(error.contains("dsh"), "{error}");
    }

    #[test]
    fn initialize_turns_on_approvals_and_questions_and_names_the_route() {
        let params = initialize_params(
            &Route {
                provider: "deepseek-account".into(),
                model: "deepseek-flash".into(),
                effort: Some("high".into()),
            },
            "F:\\proj",
        );
        assert_eq!(params["provider"], "deepseek-account");
        assert_eq!(params["model"], "deepseek-flash");
        assert_eq!(params["reasoningEffort"], "high");
        assert_eq!(params["cwd"], "F:\\proj");
        assert_eq!(params["approvalRequests"], true);
        assert_eq!(params["capabilities"]["userQuestions"], true);
        assert!(params.get("maxTokens").is_none());
    }

    #[test]
    fn initialize_omits_an_absent_effort_rather_than_sending_a_default() {
        let params = initialize_params(
            &Route {
                provider: "p".into(),
                model: "m".into(),
                effort: None,
            },
            "F:\\proj",
        );
        assert!(params.get("reasoningEffort").is_none(), "{params}");
    }

    #[test]
    fn resume_sends_only_the_session_id() {
        assert_eq!(
            resume_params("5896da74-6485-4194-8d1e-43b9d1521f9f"),
            json!({ "sessionId": "5896da74-6485-4194-8d1e-43b9d1521f9f" })
        );
    }

    #[test]
    fn a_prompt_carries_text_and_inline_images_and_nothing_else() {
        let path = tempfile::tempdir().expect("temp");
        let file = path.path().join("shot.png");
        std::fs::write(&file, b"\x89PNG\r\n\x1a\n").expect("image");
        let mut shot = image("image/png", "x");
        shot.path = file.to_string_lossy().to_string();
        let blocks = prompt_blocks("look", &[shot]).expect("blocks");
        assert_eq!(blocks[0], json!({ "type": "text", "text": "look" }));
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert!(blocks[1]["data"].as_str().is_some_and(|data| !data.is_empty()));
        assert!(blocks[1].get("name").is_none());
    }

    #[test]
    fn a_generic_file_attachment_is_refused_before_it_is_sent() {
        let error = prompt_blocks("look", &[text_file()]).expect_err("refused");
        assert!(error.contains("图片"), "{error}");
        assert!(prompt_blocks("look", &[pdf_file()]).is_err());
    }

    #[test]
    fn an_empty_prompt_is_refused() {
        assert!(prompt_blocks("   ", &[]).is_err());
        // An image on its own is a prompt.
        let path = tempfile::tempdir().expect("temp");
        let file = path.path().join("shot.png");
        std::fs::write(&file, b"\x89PNG\r\n\x1a\n").expect("image");
        let mut shot = image("image/png", "x");
        shot.path = file.to_string_lossy().to_string();
        assert!(prompt_blocks("", &[shot]).is_ok());
    }

    #[test]
    fn a_malformed_stdout_line_is_ignored_and_the_next_one_still_reads() {
        let mut codec = Codec::default();
        assert_eq!(codec.read_line("not json"), Routed::Ignored);
        assert_eq!(codec.read_line("[]"), Routed::Ignored);
        assert!(matches!(
            codec.read_line(r#"{"id":1,"result":{"serverInfo":{"name":"x"}}}"#),
            Routed::Response { .. }
        ));
    }

    #[test]
    fn a_response_to_an_unknown_id_is_dropped() {
        let mut codec = Codec::default();
        assert!(matches!(
            codec.read_line(r#"{"id":"gone","result":{}}"#),
            Routed::Response { .. }
        ));
        // `route_record` drops it: no waiter has that id any more (its timeout or the exit removed
        // it), and a late answer must not wake anything.
        let (session, _events) = peer();
        route_record(&session, Routed::Response {
            id: json!("gone"),
            result: Ok(json!({})),
        });
    }

    #[test]
    fn an_error_response_keeps_the_servers_own_words() {
        let mut codec = Codec::default();
        match codec.read_line(
            r#"{"id":"dsh_1","error":{"code":-32603,"message":"SDK session is already open or opening: s"}}"#,
        ) {
            Routed::Response { result, .. } => {
                let error = result.expect_err("error");
                assert!(error.contains("SDK session is already open or opening: s"), "{error}");
                assert!(error.contains("-32603"), "{error}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_server_request_is_kept_for_the_pane_and_a_notification_is_passed_on() {
        let mut codec = Codec::default();
        match codec.read_line(
            r#"{"id":"server-1","method":"approval/request","params":{"sessionId":"s","toolName":"pwsh","callId":"c","reason":"run a command"}}"#,
        ) {
            Routed::ServerRequest { id, method, params } => {
                assert_eq!(id, json!("server-1"));
                assert_eq!(method, "approval/request");
                assert_eq!(params["toolName"], "pwsh");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            codec.read_line(r#"{"method":"session.status","params":{"sessionId":"s","status":"running"}}"#),
            Routed::Notification { .. }
        ));
    }

    #[test]
    fn an_approval_card_carries_the_tool_the_call_and_the_reason() {
        let request = approval_card(
            &json!("server-1"),
            &json!({ "sessionId": "s", "toolName": "pwsh", "callId": "c-1", "reason": "run a command" }),
        );
        assert_eq!(request.id, "server-1");
        assert_eq!(request.action, "pwsh");
        assert!(request.resources.iter().any(|item| item == "c-1"));
        assert_eq!(request.message.as_deref(), Some("run a command"));
        assert_eq!(request.input.as_ref().expect("input")["callId"], "c-1");
    }

    #[test]
    fn a_question_card_keeps_the_questions_and_their_options() {
        let request = question_card(
            &json!("q-1"),
            &json!({ "requestId": "q-1", "sessionId": "s", "questions": [
                { "id": "one", "question": "which?", "header": "pick",
                  "options": [{ "label": "A", "description": "first" }, { "label": "B" }] },
                { "id": "two", "question": "how many?", "multiSelect": true,
                  "options": [{ "label": "1" }, { "label": "2" }] },
            ] }),
        );
        assert_eq!(request.id, "q-1");
        assert_eq!(request.action, "user-question/ask");
        let questions = request.input.as_ref().expect("input")["questions"]
            .as_array()
            .expect("questions");
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0]["options"][0]["label"], "A");
        assert_eq!(questions[1]["multiSelect"], true);
        // Anything the card does not draw is dropped before the WebView sees it.
        assert!(questions[0].get("intent").is_none());
    }

    #[test]
    fn an_answer_is_validated_against_the_questions_that_were_asked() {
        let questions = json!([
            { "id": "one", "question": "which?",
              "options": [{ "label": "A" }, { "label": "B" }] },
            { "id": "two", "question": "how many?", "multiSelect": true,
              "options": [{ "label": "1" }, { "label": "2" }] },
        ]);
        let batch = answer_batch(&questions, &json!({ "one": "B", "two": ["1", "2"] })).expect("batch");
        assert_eq!(batch, json!({ "answers": [
            { "id": "one", "selected": ["B"] },
            { "id": "two", "selected": ["1", "2"] },
        ] }));
        // A question left out is refused: the server answers BAD_ANSWER for a partial batch.
        assert!(answer_batch(&questions, &json!({ "one": "A" })).is_err());
        // A single-select question takes one label.
        assert!(answer_batch(&questions, &json!({ "one": ["A", "B"], "two": ["1"] })).is_err());
        // Free text rides as `custom`, never as a label.
        let custom = answer_batch(&questions, &json!({ "one": "something else", "two": ["1"] }))
            .expect("custom");
        assert_eq!(custom["answers"][0]["selected"], json!([]));
        assert_eq!(custom["answers"][0]["custom"], "something else");
        // A blank custom answer is not an answer: the card is still waiting.
        assert!(answer_batch(&questions, &json!({ "one": "   ", "two": ["1"] })).is_err());
        assert!(answer_batch(&questions, &json!({ "one": "", "two": ["1"] })).is_err());
    }

    #[test]
    fn only_the_three_approval_outcomes_are_written() {
        assert_eq!(approval_outcome("once").expect("once"), "allowed-once");
        assert_eq!(approval_outcome("reject").expect("reject"), "rejected");
        assert_eq!(approval_outcome("cancel").expect("cancel"), "cancelled");
        assert!(approval_outcome("always").is_err());
        assert!(approval_outcome("allow").is_err());
    }

    /// The fake runtime the pipe tests start: an inert recorder that answers the handshake, the
    /// resume and a prompt, and then reports one committed answer, one tool call and its result.
    #[test]
    #[ignore = "fake dsh runtime used only by the isolated pipe tests"]
    fn dsh_peer_recorder() {
        let mut out = std::io::stdout();
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let method = value["method"].as_str().unwrap_or_default().to_string();
            let id = value["id"].clone();
            let answer = match method.as_str() {
                "initialize" => {
                    json!({ "serverInfo": { "name": "deepseek-harness-sdk-runtime", "version": "0.0.1" } })
                }
                "session/query" => json!({ "kind": "prompt", "messageId": "m-1" }),
                _ => json!({}),
            };
            if !id.is_null() {
                writeln!(out, "{}", json!({ "id": id, "result": answer })).unwrap();
                out.flush().unwrap();
            }
            if method == "session/resume" {
                for event in [
                    json!({ "type": "assistant/message", "seq": 10, "time": 2_000i64, "data": {
                        "message": { "role": "assistant", "id": "m-2",
                            "source": { "kind": "model", "provider": "p", "model": "m" },
                            "content": [{ "type": "text", "text": "hello" }] },
                        "usage": { "inputTokens": 5, "outputTokens": 3, "totalTokens": 8 } } }),
                    json!({ "type": "tool/call", "seq": 11, "time": 3_000i64, "data": {
                        "callId": "c-1", "name": "pwsh", "arguments": "{}" } }),
                    json!({ "type": "tool/result", "seq": 12, "time": 4_000i64, "data": {
                        "message": { "role": "tool", "toolCallId": "c-1", "isError": false,
                            "content": [{ "type": "text", "text": "ok" }] } } }),
                ] {
                    writeln!(out, "{}", json!({ "method": "session.event", "params": {
                        "sessionId": "session-1", "event": event } })).unwrap();
                }
                writeln!(out, "{}", json!({ "method": "session.status", "params": {
                    "sessionId": "session-1", "status": "running" } })).unwrap();
                out.flush().unwrap();
            }
        }
    }

    /// One session over a real pipe to the fake runtime, with no Tauri app behind it.
    fn peer() -> (Shared, mpsc::Receiver<DshEvent>) {
        let events = spawn_peer_for_test("session-1").expect("peer");
        (events.0, events.1)
    }

    fn route() -> Route {
        Route {
            provider: "deepseek-account".into(),
            model: "deepseek-flash".into(),
            effort: Some("high".into()),
        }
    }

    #[test]
    fn open_initializes_with_the_route_and_resumes_with_only_the_id() {
        let (session, _events) = peer();
        assert!(open_over(&session, "session-1", "F:\\proj", &route(), true).expect("open"));
        let state = snapshot(&session).expect("state");
        assert!(state.ready, "{state:?}");
        assert_eq!(state.model.as_deref(), Some("deepseek-flash"));
        assert_eq!(state.provider.as_deref(), Some("deepseek-account"));
    }

    #[test]
    fn a_committed_answer_and_a_tool_call_reach_the_pane_as_blocks() {
        let (session, events) = peer();
        open_over(&session, "session-1", "F:\\proj", &route(), true).expect("open");
        let mut blocks: Vec<Block> = Vec::new();
        let mut running = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let Ok(event) = events.recv_timeout(Duration::from_millis(200)) else {
                continue;
            };
            blocks.extend(event.blocks);
            if let Some(status) = event.running {
                running = Some(status);
            }
            if running == Some(true) && blocks.len() >= 2 {
                break;
            }
        }
        assert!(
            blocks.iter().any(|block| block.text.as_deref() == Some("hello")),
            "{blocks:?}"
        );
        // A tool call and its result carry the same block id (the pane replaces the pending block
        // with the settled one), so the block to check is the last one the tests collected for that
        // call, not the first.
        let tool = blocks
            .iter()
            .rev()
            .find_map(|block| block.tool.as_ref())
            .expect("tool block");
        assert_eq!(tool.name, "pwsh");
        assert_eq!(tool.status, "completed");
        assert_eq!(tool.output.as_deref(), Some("ok"));
        assert_eq!(running, Some(true));
    }

    #[test]
    fn a_prompt_is_a_receipt_and_not_a_completed_turn() {
        let (session, _events) = peer();
        open_over(&session, "session-1", "F:\\proj", &route(), true).expect("open");
        let receipt = query_over(&session, "hello", &[]).expect("receipt");
        assert_eq!(receipt["kind"], "prompt");
        assert_eq!(receipt["messageId"], "m-1");
        // A receipt is durable enqueue, not completion: the turn is still the runtime's.
        assert!(snapshot(&session).expect("state").running);
    }

    #[test]
    fn a_send_into_a_session_that_is_not_attached_is_refused() {
        let (session, _events) = peer();
        let error = query_over(&session, "hello", &[]).expect_err("not ready");
        assert!(error.contains("dsh"), "{error}");
    }

    #[test]
    fn stop_closes_the_process_and_leaves_the_session_unattached() {
        let (session, _events) = peer();
        open_over(&session, "session-1", "F:\\proj", &route(), true).expect("open");
        stop_over(&session).expect("stop");
        let state = snapshot(&session).expect("state");
        assert!(!state.running, "{state:?}");
        assert!(!state.ready);
    }

    #[test]
    fn a_question_is_held_until_it_is_answered_and_a_second_answer_is_refused() {
        let (session, _events) = peer();
        open_over(&session, "session-1", "F:\\proj", &route(), true).expect("open");
        hold_question(&session, &json!("server-2"), &json!({
            "requestId": "q-1", "sessionId": "session-1",
            "questions": [{ "id": "one", "question": "which?", "options": [{ "label": "A" }] }],
        }));
        assert_eq!(snapshot(&session).expect("state").pending.len(), 1);
        answer_question(&session, "q-1", &json!({ "one": "A" })).expect("answer");
        assert!(snapshot(&session).expect("state").pending.is_empty());
        // A second answer for a request that is already settled is refused, not written again.
        assert!(answer_question(&session, "q-1", &json!({ "one": "A" })).is_err());
    }

    #[test]
    fn a_cancelled_question_leaves_the_card_and_refuses_a_late_answer() {
        let (session, _events) = peer();
        open_over(&session, "session-1", "F:\\proj", &route(), true).expect("open");
        hold_question(&session, &json!("server-3"), &json!({
            "requestId": "q-2", "sessionId": "session-1",
            "questions": [{ "id": "one", "question": "which?", "options": [{ "label": "A" }] }],
        }));
        cancel_question(&session, "q-2").expect("cancel");
        assert!(snapshot(&session).expect("state").pending.is_empty());
        assert!(answer_question(&session, "q-2", &json!({ "one": "A" })).is_err());
    }

    #[test]
    fn an_approval_is_answered_with_one_of_the_three_outcomes_and_nothing_else() {
        let (session, _events) = peer();
        open_over(&session, "session-1", "F:\\proj", &route(), true).expect("open");
        hold_approval(&session, &json!("server-4"), &json!({
            "sessionId": "session-1", "toolName": "pwsh", "callId": "c-9", "reason": "run",
        }));
        assert_eq!(snapshot(&session).expect("state").pending[0].action, "pwsh");
        reply_permission(&session, "server-4", "once").expect("reply");
        assert!(snapshot(&session).expect("state").pending.is_empty());
        assert!(reply_permission(&session, "server-4", "always").is_err());
    }

    #[test]
    fn a_server_request_for_another_session_is_not_this_panes_to_answer() {
        let (session, _events) = peer();
        open_over(&session, "session-1", "F:\\proj", &route(), true).expect("open");
        hold_approval(&session, &json!("server-5"), &json!({
            "sessionId": "another-session", "toolName": "pwsh",
        }));
        assert!(snapshot(&session).expect("state").pending.is_empty());
    }

    /// A tool result settles the call it names and nothing else: one whose call this generation
    /// never opened (an empty id, or an id the history page drew under another generation) draws a
    /// nameless `dsh:tool:` card the page never had, so no block is reported for it.
    #[test]
    fn a_tool_result_with_no_matching_call_settles_nothing() {
        let (session, _events) = peer();
        let mut state = session.lock().expect("dsh session");
        let result = |call: &str| {
            json!({ "type": "tool/result", "seq": 20, "time": 5_000i64, "data": {
                "message": { "role": "tool", "toolCallId": call, "isError": false,
                    "content": [{ "type": "text", "text": "ok" }] } } })
        };
        assert!(blocks_of(&mut state, &result("never-opened")).is_none());
        assert!(blocks_of(&mut state, &result("")).is_none());
        // A call that this generation did open still settles its own block.
        let call = json!({ "type": "tool/call", "seq": 19, "time": 4_000i64, "data": {
            "callId": "c-7", "name": "pwsh", "arguments": "{}" } });
        assert_eq!(blocks_of(&mut state, &call).expect("call block").len(), 1);
        let settled = blocks_of(&mut state, &result("c-7")).expect("settled block");
        assert_eq!(settled[0].id, "dsh:tool:c-7");
        assert_eq!(settled[0].tool.as_ref().expect("tool").status, "completed");
    }

    /// A replaced generation is silenced: once the registry maps an id to a fresh session, the old
    /// one's late events and exit notice must not reach the pane. An id no longer in the registry
    /// is that session's own stop, whose exit notice the pane still reads.
    #[test]
    fn a_replaced_generation_is_no_longer_the_one_the_registry_names() {
        let (old, _events) = peer();
        let (fresh, _events) = peer();
        assert!(!Arc::ptr_eq(&old, &fresh));
        sessions()
            .lock()
            .expect("dsh sessions")
            .insert("session-1".to_string(), fresh.clone());
        assert!(current(&fresh));
        assert!(!current(&old));
        sessions().lock().expect("dsh sessions").remove("session-1");
        assert!(current(&old), "an id the registry no longer maps is its own stop");
        // Leave nothing behind for the other tests: the registry is process-wide.
    }

    /// The Desktop profile as this machine has it: two rows that configure model routes, a
    /// `agent-default-model` that names one of them, an unrelated row, and the header comments.
    const DESKTOP_PATCH: &str = "# profile patch\n- id: \"llm-pi-ai\"\n  name: \"@deepseek-ai/dsh-llm-pi-ai\"\n  config:\n    providers:\n      agent2api:\n        apiKeyEnv: \"AGENT2API_API_KEY\"\n        api: \"openai-completions\"\n        baseURL: \"http://127.0.0.1:3065/v1\"\n        models:\n          - id: \"deepseek-v4.1-flash\"\n            name: \"deepseek-v4.1-flash\"\n            contextWindow: 320000\n            reasoningEfforts: { \"medium\": \"medium\", \"high\": \"high\", \"xhigh\": \"xhigh\", \"max\": \"max\" }\n          - id: \"hy4.1-flash\"\n            name: \"hy4.1-flash\"\n            reasoningEfforts: { \"medium\": \"medium\", \"high\": \"high\" }\n          - id: \"relay-auto\"\n            name: \"Relay Auto\"\n            reasoningEfforts:\n              high: high\n              low: low\n- id: \"agent-default-model\"\n  config:\n    provider: \"agent2api\"\n    model: \"deepseek-v4.1-flash\"\n- id: \"something-else\"\n  config:\n    provider: \"not-a-route\"\n";

    #[test]
    fn desktop_routes_copies_only_the_model_rows_into_its_own_overlay() {
        let home = tempfile::tempdir().expect("temp");
        let profile = home.path().join("profiles/desktop/cordis.patch.yml");
        std::fs::create_dir_all(profile.parent().expect("dir")).expect("dirs");
        std::fs::write(&profile, DESKTOP_PATCH).expect("profile");
        let overlay = home.path().join("cache/verta/dsh/desktop-routes.patch.yml");
        let routes = desktop_routes(home.path(), &overlay);
        assert_eq!(
            routes.default,
            Some(("agent2api".to_string(), "deepseek-v4.1-flash".to_string()))
        );
        assert!(routes.models.iter().any(|model| model.provider == "agent2api"
            && model.model == "hy4.1-flash"
            && model.efforts == vec!["medium", "high"]));
        // A block-map `reasoningEfforts` (one `key: value` per line) reads the same as an inline one.
        assert!(routes.models.iter().any(|model| model.provider == "agent2api"
            && model.model == "relay-auto"
            && model.name == "Relay Auto"
            && model.efforts == vec!["high", "low"]));
        // The built-in routes are always there, in front of the profile's.
        assert!(routes.models.iter().any(|model| model.provider == "deepseek-account"
            && model.model == "deepseek-flash"));
        let patch = routes.patch.expect("patch written");
        assert_eq!(patch, overlay);
        let written = std::fs::read_to_string(&overlay).expect("overlay");
        assert!(written.contains("llm-pi-ai"), "{written}");
        assert!(written.contains("agent-default-model"), "{written}");
        assert!(written.contains("AGENT2API_API_KEY"), "{written}");
        assert!(!written.contains("something-else"), "{written}");
        assert!(!written.contains("not-a-route"), "{written}");
    }

    #[test]
    fn a_profile_with_no_model_rows_leaves_the_builtin_routes_alone() {
        let home = tempfile::tempdir().expect("temp");
        let overlay = home.path().join("cache/desktop-routes.patch.yml");
        let routes = desktop_routes(home.path(), &overlay);
        assert!(routes.patch.is_none());
        assert!(routes.default.is_none());
        assert_eq!(routes.models, builtin_models());
        assert!(!overlay.exists());
    }

    #[test]
    fn a_profile_with_models_and_no_default_starts_on_its_first_model() {
        // The built-in account route needs a DeepSeek sign-in the SDK profile does not carry, so a
        // profile that names models but no `agent-default-model` starts on its first model.
        let home = tempfile::tempdir().expect("temp");
        let profile = home.path().join("profiles/desktop/cordis.patch.yml");
        std::fs::create_dir_all(profile.parent().expect("dir")).expect("dirs");
        std::fs::write(
            &profile,
            "- id: \"llm-pi-ai\"\n  config:\n    providers:\n      relay:\n        apiKeyEnv: \"RELAY_KEY\"\n        models:\n          - id: \"auto\"\n            name: \"Relay Auto\"\n          - id: \"big\"\n            name: \"Relay Big\"\n",
        )
        .expect("profile");
        let overlay = home.path().join("cache/desktop-routes.patch.yml");
        let routes = desktop_routes(home.path(), &overlay);
        assert_eq!(routes.default, Some(("relay".to_string(), "auto".to_string())));
        let route = default_route(&routes);
        assert_eq!(route.provider, "relay");
        assert_eq!(route.model, "auto");
        assert_eq!(route.effort, None);
    }

    #[test]
    fn the_launch_adds_the_overlay_after_the_profile_flag() {
        // Both kinds of launch must carry the overlay: the PATH shim's command line is one quoted
        // `cmd.exe /C "..."`, the node entry's is a plain argument list.
        let shim = launch_plan_with(Some(Path::new("C:\\tools\\dsh.cmd")), None, None, &[])
            .expect("plan");
        let quoted = with_patches(&shim, &[Path::new("C:\\cache\\verta\\dsh\\desktop-routes.patch.yml")])
            .expect("patched");
        assert!(
            quoted.command_line.contains("--profile sdk --patch \"C:\\cache\\verta\\dsh\\desktop-routes.patch.yml\""),
            "{}",
            quoted.command_line
        );
        assert!(quoted.command_line.ends_with("\""), "{}", quoted.command_line);

        let root = tempfile::tempdir().expect("temp");
        let global = root.path().join("npm-global");
        let entry = global.join("node_modules/@deepseek-ai/dsh/lib/bin.js");
        std::fs::create_dir_all(entry.parent().expect("dir")).expect("dirs");
        std::fs::write(&entry, b"// entry").expect("entry");
        let node = root.path().join("node.exe");
        let node_plan = launch_plan_with(None, None, Some(&node), &[global]).expect("plan");
        let quoted = with_patches(&node_plan, &[Path::new("C:\\cache\\desktop-routes.patch.yml")])
            .expect("patched");
        assert!(
            quoted
                .command_line
                .ends_with("--profile sdk --patch \"C:\\cache\\desktop-routes.patch.yml\""),
            "{}",
            quoted.command_line
        );
        // No overlay, no flag.
        let plain = with_patches(&shim, &[]).expect("plain");
        assert_eq!(plain.command_line, shim.command_line);
    }

    #[test]
    fn a_new_session_id_is_a_uuid_v4() {
        let id = new_session_id().expect("uuid");
        assert!(id.starts_with("session-"), "{id}");
        let rest = id.trim_start_matches("session-");
        let parts: Vec<&str> = rest.split('-').collect();
        assert_eq!(parts.len(), 5, "{id}");
        assert_eq!(parts[0].len(), 8);
        assert_eq!(parts[1].len(), 4);
        assert_eq!(parts[2].len(), 4);
        assert_eq!(parts[3].len(), 4);
        assert_eq!(parts[4].len(), 12);
        assert!(parts[2].starts_with('4'), "{id}");
        assert!(
            parts[3].starts_with('8') || parts[3].starts_with('9')
                || parts[3].starts_with('a') || parts[3].starts_with('b'),
            "{id}"
        );
        assert_ne!(id, new_session_id().expect("uuid"), "two ids must differ");
    }

    #[test]
    fn only_a_route_refusal_is_worth_falling_back_from() {
        // dsh's own sentences for a provider the SDK profile cannot reach.
        assert!(is_route_error("no adapter registered for provider agent2api"));
        assert!(is_route_error("provider agent2api has no configured model x"));
        assert!(is_route_error("Unknown provider: relay"));
        // Anything else is a real failure: a bad cwd or a dead runtime must not be retried on
        // another route, which would hide it.
        assert!(!is_route_error("dsh 的 initialize 回答里没有 serverInfo"));
        assert!(!is_route_error("dsh 已经关闭，需要重新连接"));
    }

    #[test]
    fn the_default_route_is_the_profiles_or_the_builtin_account_route() {
        let routes = DesktopRoutes {
            patch: None,
            default: Some(("agent2api".into(), "deepseek-v4.1-flash".into())),
            models: builtin_models(),
        };
        assert_eq!(default_route(&routes).provider, "agent2api");
        assert_eq!(default_route(&routes).model, "deepseek-v4.1-flash");
        let routes = DesktopRoutes {
            patch: None,
            default: None,
            models: builtin_models(),
        };
        assert_eq!(default_route(&routes).provider, "deepseek-account");
        assert_eq!(default_route(&routes).model, "deepseek-flash");
        assert_eq!(default_route(&routes).effort, None);
    }
}

