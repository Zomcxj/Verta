//! Isolated native WebView2 IPC harness for the four agent reply commands.
//!
//! Compiled only under `#[cfg(test)]` and marked `#[ignore]` so normal builds
//! and unit test runs never create a native window or touch real sessions.

use crate::modules::agent_sessions::{chat_service, claude_chat, codex_chat, pi_chat};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::utils::assets::{AssetKey, AssetsIter, CspHash};
use tauri::{AppHandle, Assets, State, WebviewUrl, WebviewWindowBuilder};

const INDEX_HTML: &str = r#"<!doctype html>
<html>
<head><meta charset="utf-8"><title>Verta Native Question IPC Harness</title></head>
<body>
<script>
(async () => {
  const invoke = window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke;
  const outcomes = [];
  if (typeof invoke !== "function") {
    return;
  }
  let cases = [];
  try {
    cases = await invoke("native_harness_cases");
  } catch (err) {
    try {
      await invoke("native_harness_finish", {
        outcomes: [{
          agent: "harness",
          action: "load_cases",
          command: "native_harness_cases",
          ok: false,
          value: null,
          error: String(err),
        }],
      });
    } catch (_) {}
    return;
  }
  for (const item of cases) {
    const steps = [];
    const pendingCounts = [];
    let checkpointVerified = false;
    const readPending = async () => {
      if (item.agent === "opencode") {
        const forms = await invoke("native_harness_pending", { sessionId: item.body.sessionId });
        pendingCounts.push(forms.length);
      }
    };
    await readPending();
    const total = item.retryOnError ? 2 : 1;
    for (let attempt = 0; attempt < total; attempt++) {
      try {
        const value = await invoke(item.command, item.body);
        steps.push({ ok: true, value: value === undefined ? null : value, error: null });
        await readPending();
        if (item.retryOnError && attempt === 0) {
          continue;
        }
        break;
      } catch (err) {
        steps.push({ ok: false, value: null, error: String(err) });
        await readPending();
        if (item.retryOnError && attempt === 0 && item.agent !== "opencode") {
          checkpointVerified = await invoke("native_harness_recover", {
            agent: item.agent, action: item.action,
          });
        }
      }
    }
    const last = steps[steps.length - 1];
    outcomes.push({
      agent: item.agent,
      action: item.action,
      command: item.command,
      ok: last.ok,
      value: last.value,
      error: last.error,
      steps,
      pendingCounts,
      checkpointVerified,
    });
  }
  await invoke("native_harness_finish", { outcomes });
})();
</script>
</body>
</html>
"#;

struct HarnessAssets;

impl<R: tauri::Runtime> Assets<R> for HarnessAssets {
    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        let path = key.as_ref().trim_start_matches('/');
        if path == "index.html" || path == "/" || path.is_empty() {
            if let Some(path) = std::env::var_os("VERTA_NATIVE_CHATPANE_HTML") {
                return Some(Cow::Owned(std::fs::read(path).expect("read isolated ChatPane entry")));
            }
            Some(Cow::Borrowed(INDEX_HTML.as_bytes()))
        } else {
            None
        }
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::once((
            Cow::Borrowed("index.html"),
            Cow::Borrowed(INDEX_HTML.as_bytes()),
        )))
    }

    fn csp_hashes(&self, _html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

enum AgentFixture {
    Codex(codex_chat::tests::NativeFixture),
    Claude(claude_chat::tests::NativeFixture),
    Pi(pi_chat::tests::NativeFixture),
    OpenCode(chat_service::tests::NativeFixture),
}

impl AgentFixture {
    fn recovery(&self) -> Box<dyn FnOnce() + Send> {
        match self {
            Self::Codex(f) => f.recovery(),
            Self::Claude(f) => f.recovery(),
            Self::Pi(f) => f.recovery(),
            Self::OpenCode(_) => unreachable!(),
        }
    }

    fn command(&self) -> &'static str {
        match self {
            Self::Codex(f) => f.command(),
            Self::Claude(f) => f.command(),
            Self::Pi(f) => f.command(),
            Self::OpenCode(f) => f.command(),
        }
    }

    fn body(&self) -> Value {
        match self {
            Self::Codex(f) => f.body(),
            Self::Claude(f) => f.body(),
            Self::Pi(f) => f.body(),
            Self::OpenCode(f) => f.body(),
        }
    }

    fn verify(&self) {
        match self {
            Self::Codex(f) => f.verify(),
            Self::Claude(f) => f.verify(),
            Self::Pi(f) => f.verify(),
            Self::OpenCode(f) => f.verify(),
        }
    }
}

struct HarnessCase {
    agent: &'static str,
    action: &'static str,
    fixture: AgentFixture,
    expected_error: Option<&'static str>,
    retry_on_error: bool,
}

#[derive(Clone, Serialize)]
struct HarnessCaseDto {
    agent: &'static str,
    action: &'static str,
    command: &'static str,
    body: Value,
    #[serde(rename = "retryOnError")]
    retry_on_error: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct StepOutcome {
    ok: bool,
    value: Value,
    error: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct InvokeOutcome {
    agent: String,
    action: String,
    command: String,
    ok: bool,
    value: Value,
    error: Option<String>,
    #[serde(default)]
    steps: Vec<StepOutcome>,
    #[serde(default, rename = "pendingCounts")]
    pending_counts: Vec<usize>,
    #[serde(default, rename = "checkpointVerified")]
    checkpoint_verified: bool,
    #[serde(default, rename = "uiEvidence")]
    ui_evidence: Vec<String>,
}

type RecoveryCheckpoint = (String, String, Box<dyn FnOnce() + Send>);

struct HarnessState {
    cases: Vec<HarnessCaseDto>,
    outcomes: Arc<Mutex<Option<Vec<InvokeOutcome>>>>,
    recoveries: Mutex<Vec<RecoveryCheckpoint>>,
}

#[tauri::command]
fn native_harness_recover(
    state: State<'_, HarnessState>,
    agent: String,
    action: String,
) -> Result<bool, String> {
    let recovery = {
        let mut recoveries = state.recoveries.lock().unwrap();
        let index = recoveries.iter().position(|(a, b, _)| *a == agent && *b == action)
            .ok_or("no recovery checkpoint for case")?;
        recoveries.remove(index).2
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(recovery))
        .map_err(|_| "retry checkpoint failed".to_string())?;
    Ok(true)
}

#[tauri::command]
fn native_harness_codex_pending(session_id: String) -> usize {
    codex_chat::tests::native_pending_count(&session_id)
}

#[tauri::command]
async fn native_harness_pending_count(agent: String, session_id: String) -> Result<usize, String> {
    match agent.as_str() {
        "codex" => Ok(codex_chat::tests::native_pending_count(&session_id)),
        "claude" => Ok(claude_chat::tests::native_pending_count(&session_id)),
        "pi" => Ok(pi_chat::tests::native_pending_count(&session_id)),
        "opencode" => Ok(chat_service::tests::native_pending(session_id).await?.len()),
        other => Err(format!("unknown native harness agent: {other}")),
    }
}

#[tauri::command]
async fn native_harness_pending(session_id: String) -> Result<Vec<Value>, String> {
    chat_service::tests::native_pending(session_id).await
}

#[tauri::command]
fn native_harness_cases(state: State<'_, HarnessState>) -> Vec<HarnessCaseDto> {
    eprintln!("[harness] native_harness_cases called ({})", state.cases.len());
    state.cases.clone()
}

#[tauri::command]
fn native_harness_finish(
    app: AppHandle,
    state: State<'_, HarnessState>,
    outcomes: Vec<InvokeOutcome>,
) {
    eprintln!("[harness] native_harness_finish called ({})", outcomes.len());
    *state.outcomes.lock().unwrap() = Some(outcomes);
    app.exit(0);
}

#[test]
#[ignore = "launches a disposable native WebView2 window; run via scripts/dev/probes/native-question-ipc.mjs"]
fn native_question_ipc_harness() {
    // Only this ignored test accepts an external isolated probe entry point.
    let real_chatpane = std::env::var_os("VERTA_NATIVE_CHATPANE_HTML").is_some();
    let temp_dir = tempfile::tempdir().expect("temp harness dir");
    let harness_dir = std::env::var_os("VERTA_NATIVE_HARNESS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| temp_dir.path().to_path_buf());
    let results_path = std::env::var_os("VERTA_NATIVE_HARNESS_RESULTS").map(PathBuf::from);
    let webview_data_dir = harness_dir.join("webview-data");
    std::fs::create_dir_all(&webview_data_dir).expect("create webview data dir");

    let mut cases = if real_chatpane {
        vec![
            HarnessCase { agent: "codex", action: "submit", fixture: AgentFixture::Codex(codex_chat::tests::NativeFixture::new(false)), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "codex", action: "skip", fixture: AgentFixture::Codex(codex_chat::tests::NativeFixture::new(true)), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "codex", action: "stale", fixture: AgentFixture::Codex(codex_chat::tests::NativeFixture::new_stale()), expected_error: Some("Codex request is no longer pending"), retry_on_error: false },
            HarnessCase { agent: "codex", action: "retry", fixture: AgentFixture::Codex(codex_chat::tests::NativeFixture::new_retry()), expected_error: None, retry_on_error: true },
            HarnessCase { agent: "claude", action: "submit", fixture: AgentFixture::Claude(claude_chat::tests::NativeFixture::new_ui(false)), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "claude", action: "skip", fixture: AgentFixture::Claude(claude_chat::tests::NativeFixture::new_ui(true)), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "claude", action: "stale", fixture: AgentFixture::Claude(claude_chat::tests::NativeFixture::new_stale()), expected_error: Some("the Claude request is no longer pending"), retry_on_error: false },
            HarnessCase { agent: "claude", action: "retry", fixture: AgentFixture::Claude(claude_chat::tests::NativeFixture::new_ui_retry()), expected_error: None, retry_on_error: true },
            HarnessCase { agent: "pi", action: "extension_submit", fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new_extension(false)), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "pi", action: "extension_skip", fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new_extension(true)), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "pi", action: "extension_stale", fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new_extension_stale()), expected_error: Some("the Pi extension request is no longer pending"), retry_on_error: false },
            HarnessCase { agent: "pi", action: "extension_retry", fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new_retry(true)), expected_error: None, retry_on_error: true },
            HarnessCase { agent: "pi", action: "ask_submit", fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new(false)), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "pi", action: "ask_skip", fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new(true)), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "pi", action: "extension_multi", fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new_extension_multi()), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "opencode", action: "submit", fixture: AgentFixture::OpenCode(chat_service::tests::NativeFixture::new(false)), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "opencode", action: "skip", fixture: AgentFixture::OpenCode(chat_service::tests::NativeFixture::new(true)), expected_error: None, retry_on_error: false },
            HarnessCase { agent: "opencode", action: "retry", fixture: AgentFixture::OpenCode(chat_service::tests::NativeFixture::new_retry()), expected_error: None, retry_on_error: true },
        ]
    } else { vec![
        HarnessCase {
            agent: "codex",
            action: "submit",
            fixture: AgentFixture::Codex(codex_chat::tests::NativeFixture::new(false)),
            expected_error: None,
            retry_on_error: false,
        },
        HarnessCase {
            agent: "codex",
            action: "skip",
            fixture: AgentFixture::Codex(codex_chat::tests::NativeFixture::new(true)),
            expected_error: None,
            retry_on_error: false,
        },
        HarnessCase {
            agent: "codex",
            action: "stale",
            fixture: AgentFixture::Codex(codex_chat::tests::NativeFixture::new_stale()),
            expected_error: Some("Codex request is no longer pending"),
            retry_on_error: false,
        },
        HarnessCase {
            agent: "claude",
            action: "submit",
            fixture: AgentFixture::Claude(claude_chat::tests::NativeFixture::new(false)),
            expected_error: None,
            retry_on_error: false,
        },
        HarnessCase {
            agent: "claude",
            action: "skip",
            fixture: AgentFixture::Claude(claude_chat::tests::NativeFixture::new(true)),
            expected_error: None,
            retry_on_error: false,
        },
        HarnessCase {
            agent: "claude",
            action: "stale",
            fixture: AgentFixture::Claude(claude_chat::tests::NativeFixture::new_stale()),
            expected_error: Some("the Claude request is no longer pending"),
            retry_on_error: false,
        },
        HarnessCase {
            agent: "pi",
            action: "submit",
            fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new(false)),
            expected_error: None,
            retry_on_error: false,
        },
        HarnessCase {
            agent: "pi",
            action: "skip",
            fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new(true)),
            expected_error: None,
            retry_on_error: false,
        },
        HarnessCase {
            agent: "pi",
            action: "extension_submit",
            fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new_extension(false)),
            expected_error: None,
            retry_on_error: false,
        },
        HarnessCase {
            agent: "pi",
            action: "extension_skip",
            fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new_extension(true)),
            expected_error: None,
            retry_on_error: false,
        },
        HarnessCase {
            agent: "pi",
            action: "extension_stale",
            fixture: AgentFixture::Pi(pi_chat::tests::NativeFixture::new_extension_stale()),
            expected_error: Some("the Pi extension request is no longer pending"),
            retry_on_error: false,
        },
        HarnessCase {
            agent: "opencode",
            action: "submit",
            fixture: AgentFixture::OpenCode(chat_service::tests::NativeFixture::new(false)),
            expected_error: None,
            retry_on_error: false,
        },
        HarnessCase {
            agent: "opencode",
            action: "skip",
            fixture: AgentFixture::OpenCode(chat_service::tests::NativeFixture::new(true)),
            expected_error: None,
            retry_on_error: false,
        },
        HarnessCase {
            agent: "opencode",
            action: "retry",
            fixture: AgentFixture::OpenCode(chat_service::tests::NativeFixture::new_retry()),
            expected_error: None,
            retry_on_error: true,
        },
    ] };

    if !real_chatpane { for (agent, action, fixture) in [
        ("codex", "retry", AgentFixture::Codex(codex_chat::tests::NativeFixture::new_retry())),
        ("claude", "retry", AgentFixture::Claude(claude_chat::tests::NativeFixture::new_retry())),
        ("pi", "retry", AgentFixture::Pi(pi_chat::tests::NativeFixture::new_retry(false))),
        ("pi", "extension_retry", AgentFixture::Pi(pi_chat::tests::NativeFixture::new_retry(true))),
    ] {
        cases.push(HarnessCase { agent, action, fixture, expected_error: None, retry_on_error: true });
    } }
    let recoveries = cases.iter()
        .filter(|case| case.retry_on_error && case.agent != "opencode")
        .map(|case| (case.agent.to_string(), case.action.to_string(), case.fixture.recovery()))
        .collect();

    let case_dtos: Vec<HarnessCaseDto> = cases
        .iter()
        .map(|case| HarnessCaseDto {
            agent: case.agent,
            action: case.action,
            command: case.fixture.command(),
            body: case.fixture.body(),
            retry_on_error: case.retry_on_error,
        })
        .collect();

    let outcomes = Arc::new(Mutex::new(None));
    let mut context: tauri::Context<tauri::Wry> = tauri::test::mock_context(HarnessAssets);
    context.config_mut().identifier = "app.verta.native-question-harness".to_string();
    context.config_mut().product_name = Some("Verta Native Question Harness".to_string());
    context.config_mut().app.with_global_tauri = true;

    let app = tauri::Builder::default()
        .any_thread()
        .on_page_load(|webview, payload| {
            eprintln!(
                "[harness] page_load label={} event={:?} url={}",
                webview.label(),
                payload.event(),
                payload.url()
            );
        })
        .manage(HarnessState {
            cases: case_dtos,
            outcomes: Arc::clone(&outcomes),
            recoveries: Mutex::new(recoveries),
        })
        .invoke_handler(tauri::generate_handler![
            native_harness_cases,
            native_harness_pending,
            native_harness_codex_pending,
            native_harness_pending_count,
            native_harness_recover,
            native_harness_finish,
            codex_chat::codex_permission_reply,
            claude_chat::claude_permission_reply,
            pi_chat::pi_extension_reply,
            pi_chat::pi_answer_ask,
            chat_service::chat_form_reply,
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(if real_chatpane { 90 } else { 25 }));
                handle.exit(2);
            });
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Verta Native Question IPC Harness")
                .visible(false)
                .data_directory(webview_data_dir)
                .build()?;
            Ok(())
        })
        .build(context)
        .expect("build isolated native question harness app");

    let exit_code = app.run_return(|_, _| {});
    let captured = outcomes.lock().unwrap().clone();
    assert_eq!(exit_code, 0, "native harness event loop exited with {exit_code}");
    let captured = captured.expect("native renderer never reported IPC outcomes");

    let mut report_cases = Vec::new();
    let mut failures = Vec::new();
    for case in &cases {
        let outcome = captured
            .iter()
            .find(|item| item.agent == case.agent && item.action == case.action);
        let (invoke_ok, invoke_error, invoke_value, steps) = match outcome {
            Some(item) => (
                item.ok,
                item.error.clone(),
                item.value.clone(),
                item.steps.clone(),
            ),
            None => (
                false,
                Some("missing native invoke outcome".into()),
                Value::Null,
                Vec::new(),
            ),
        };
        let outcome_matched = if let Some(expected_err) = case.expected_error {
            !invoke_ok
                && invoke_error
                    .as_deref()
                    .is_some_and(|err| err.contains(expected_err))
        } else if case.retry_on_error {
            let expected_error = match case.agent {
                "codex" => "Codex writer is closed:",
                "claude" => "cannot write to claude:",
                "pi" if case.action == "extension_retry" => "cannot reply to Pi extension:",
                "pi" => "cannot write to pi:",
                _ => "",
            };
            steps.len() == 2 && !steps[0].ok && steps[1].ok && invoke_ok
                && steps[0].error.as_deref().is_some_and(|error| error.starts_with(expected_error))
                && (case.agent == "opencode" || outcome.is_some_and(|item| item.checkpoint_verified))
        } else {
            invoke_ok
        };
        let verify_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            case.fixture.verify();
        }));
        let (transport_verified, fixture_verified, verify_error) = match verify_result {
            Ok(()) => (true, true, None),
            Err(payload) => {
                let message = payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "verification panicked".to_string());
                (false, false, Some(message))
            }
        };
        let pending_counts = outcome.map(|item| item.pending_counts.clone()).unwrap_or_default();
        let expected_pending = if case.action == "extension_multi" {
            vec![2, 1, 0]
        } else if case.expected_error.is_some() {
            vec![1, 1]
        } else if case.retry_on_error {
            vec![1, 1, 0]
        } else {
            vec![1, 0]
        };
        let pending_state_verified = fixture_verified && (!real_chatpane
            && case.agent != "opencode"
            || pending_counts == expected_pending);
        let pending_cleared = if pending_state_verified {
            Some(case.expected_error.is_none())
        } else {
            None
        };
        let ui_verified = !real_chatpane || outcome.is_some_and(|item| {
            item.ui_evidence.iter().any(|step| step == "question-visible" || step == "multiple-questions-visible")
                && item.ui_evidence.iter().any(|step| step == "question-removed")
                && (!case.retry_on_error || item.ui_evidence.iter().any(|step| step == "failure-alert-question-retained"))
                && (case.action != "extension_multi" || item.ui_evidence.iter().any(|step| step == "cards-independent"))
                && item.pending_counts == expected_pending
        });
        if !outcome_matched || !transport_verified || !fixture_verified || !pending_state_verified || !ui_verified {
            failures.push(format!(
                "{}:{}: outcomeMatched={} invokeOk={} transportVerified={} invokeError={:?} verifyError={:?}",
                case.agent, case.action, outcome_matched, invoke_ok, transport_verified, invoke_error, verify_error
            ));
        }
        report_cases.push(json!({
            "agent": case.agent,
            "action": case.action,
            "command": case.fixture.command(),
            "outcomeMatched": outcome_matched,
            "invokeOk": invoke_ok,
            "invokeValue": invoke_value,
            "invokeError": invoke_error,
            "steps": steps,
            "checkpointVerified": outcome.is_some_and(|item| item.checkpoint_verified),
            "uiEvidence": outcome.map(|item| &item.ui_evidence),
            "uiVerified": ui_verified,
            "checkpointEvidence": if outcome.is_some_and(|item| item.checkpoint_verified) {
                Some(json!({ "pendingUnchanged": true, "noSuccessfulTransport": true, "fixtureTransportRestored": true }))
            } else { None },
            "retryFailureBoundary": if case.retry_on_error && case.agent != "opencode" {
                Some(if case.agent == "codex" { "queue-writer rejection (not OS-pipe acknowledgement)" } else { "OS stdin write failure" })
            } else { None },
            "transportVerified": transport_verified,
            "fixtureVerified": fixture_verified,
            "pendingStateVerified": pending_state_verified,
            "pendingCounts": pending_counts,
            "pendingCleared": pending_cleared,
            "verifyError": verify_error,
        }));
    }

    let report = json!({
        "runtime": "native-webview2",
        "renderer": if real_chatpane { "real-isolated-chatpane" } else { "synthetic-command-page" },
        "identifier": "app.verta.native-question-harness",
        "cases": report_cases,
    });
    let serialized = serde_json::to_string_pretty(&report).expect("serialize report");
    if let Some(path) = results_path {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create results parent dir");
        }
        std::fs::write(&path, &serialized).expect("write results.json");
    }
    println!("{serialized}");
    assert!(
        failures.is_empty(),
        "native question IPC harness failures:\n{}",
        failures.join("\n")
    );
}
