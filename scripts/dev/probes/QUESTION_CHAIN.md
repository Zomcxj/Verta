# Isolated question-chain probe

Run from the repository root:

```sh
node scripts/dev/probes/chat-pane-questions.mjs
```

The probe mounts the production `ChatPane`, `QuestionCard`, and native wrappers in
a headless browser. Only the Tauri transport, webview drag/drop API, and terminal
font hook are replaced. Pending questions and history come from synthetic fixtures;
no application session, provider configuration, or credentials are read.

For Codex, Claude, and OpenCode it selects answers, submits the first pending card,
skips the second, and checks that both cards disappear. The six captured IPC calls
are saved under a new OS temporary directory. Three explicitly ignored Rust tests
consume that exact file and run the production protocol converters. OpenCode uses
a loopback HTTP fixture. The runner then asserts the resulting protocol payloads.

This verifies browser interaction through native argument serialization and backend
protocol conversion using the same captured data, not a real Tauri dispatcher or
live agent process. It does not cover process ownership, live CLI compatibility,
streaming events, write failures, or provider behavior. The Rust bridge constructs
pending requests rather than inserting them in production session registries.

Codex requests use single-choice answers. Claude and OpenCode additionally exercise
multi-select answers. Test outputs remain in the temporary directory for inspection.
Codex's internal request lookup key is the JSON serialization of the wire id; the
bridge decodes that key when constructing its pending-request fixture and checks
that the final protocol envelope carries the original wire id.

Run `node scripts/dev/probes/chat-pane-questions.mjs --recovery` to verify Codex,
Claude, and OpenCode stale-request removal and ordinary reply-failure retention/retry in the real pane.
These recovery cases inject errors at the IPC boundary, without a live process.

Additional Codex backend checks (run from `src-tauri`):

```sh
cargo test --lib --locked -j 1 permission_command_reaches_child_stdin
cargo test --lib --locked -j 1 codex_reply_dispatcher
```

The first invokes the actual reply command and uses the shared production queue
writer to send exact JSONL to an inert test-runner child over a real stdin pipe.
The second uses Tauri's generated command handler and official MockRuntime to
check argument deserialization, registry lookup, response, and stale-request errors.
It does not create a native WebView or run the application's full handler setup.
Queue acceptance still does not acknowledge eventual OS-pipe write success.

The application-level MockRuntime harness in `src-tauri/src/lib.rs` initializes
the production reply plugins and command surface together, then stops before
creating a native WebView. Calling `run()` is intentionally excluded from the
automated suite: it creates the desktop window, starts the control server and
session watcher, and enters Tauri's process event loop. Running it would require
a separate disposable desktop process and would violate the isolated no-demo,
no-real-session acceptance boundary. A successful `cargo check --all-targets`
and production `pnpm build` verify that this complete builder configuration
compiles; they are not native WebView or live CLI evidence.

`isolated_application_harness_enters_and_exits_the_tauri_event_loop` additionally
creates a MockRuntime window, enters `App::run`, and closes that window from a
bounded test thread. This checks application-level event-loop cleanup. Tauri's
official MockRuntime implementation routes `get_ipc_response` directly through
`Webview::on_message`, so this remains a MockRuntime lifecycle test rather than
evidence from a native WebView renderer.

The Node capability
probe detected WebView2 version `136.0.3240.37` under the WOW6432Node EdgeUpdate
registration and `C:\Program Files (x86)\Microsoft\EdgeWebView\Application`.
Earlier shell registry checks were inconclusive, not proof of a missing runtime.
`pnpm tauri dev --help` has no headless or auto-exit option, but a dedicated Rust
harness implements its own lifecycle; this is not an environment blocker.
Starting the production app still runs its normal control server and session
watcher. An auto-exit timer does not isolate those effects, so the experimental
production auto-exit hook was removed without launching the production app.
The capability probe alone makes no native WebView IPC claim; the independent
native runner below supplies that evidence.
Run `node scripts/dev/probes/native-webview-capability.mjs` to repeat this read-only
check. Exit code 0 means a registry value or installation directory was detected;
it does not prove that a renderer can start. Exit code 2 means those checks found
no installation; it does not exclude a custom/fixed runtime location.

An isolated native WebView2 IPC harness now exists in
`src-tauri/src/native_question_harness.rs` (compiled only under `#[cfg(test)]`,
marked `#[ignore]`) and is driven by:

```sh
node scripts/dev/probes/native-question-ipc.mjs --timeout-ms=300000
```

It runs with app identifier `app.verta.native-question-harness`, a disposable
WebView2 user-data directory, `tauri::Builder::default().any_thread()`, and no
production `run()` startup/control-server/watcher logic. A local synthetic page
calls `window.__TAURI_INTERNALS__.invoke` for submit and skip on all four agents
(`codex_permission_reply`, `claude_permission_reply`, `pi_answer_ask`,
`pi_extension_reply`, `chat_form_reply`), plus stale-request rejection
(`codex:stale`, `claude:stale`, `pi:extension_stale`) and OpenCode error/retry
(`opencode:retry`: 500 `temporary failure` followed by 204 success). The runner requires
`outcomeMatched`, `transportVerified`, and `fixtureVerified` for all 18 cases in
`results.json`.

Verified on Windows with WebView2 `136.0.3240.37`: all 18 synthetic/native-command
cases passed
(`native_question_harness::native_question_ipc_harness ... ok`, `ok: true`).
This verifies native WebView2 JavaScript IPC into the production reply commands,
exact fake-transport output, and pending-state cleanup. A second runner now mounts
the production `ChatPane` and `QuestionCard` in the same native WebView2 entry:

```sh
node scripts/dev/probes/native-chat-pane-questions.mjs --keep-artifacts --timeout-ms=300000
```

The latest run covers 18 cases with `uiVerified: true` and exact transport
verification: Codex 4, Claude 4, Pi 7 (extension dialogs 4, held `ask_user` 2,
and simultaneous extension cards 1), and OpenCode 3. Submit and skip use pending
counts `[1,0]`; stale cleanup preserves `[1,1]`; failure retention and retry use
`[1,1,0]`. The simultaneous Pi case renders two independent cards and verifies
`[2,1,0]`, including first-card removal and no cross-submit. All replies enter
the production commands through native IPC. Only the ChatPane's unrelated
history/state reads use the synthetic isolated transport.

These native UI cases still do not verify the production `run()` lifecycle, live
CLI compatibility, or provider responses; overall agent integration remains
incomplete.

The production run lifecycle has a separate ignored test-only harness:
`full_run_harness_tests::isolated_full_run_harness_starts_and_exits`. Run it from
`src-tauri` with:

```sh
cargo test --quiet --lib --locked -j 1 \
  full_run_harness_tests::isolated_full_run_harness_starts_and_exits \
  -- --ignored --exact --nocapture
```

The test uses temporary control, home, cache, watcher-target, and Tauri app
directories, starts the production `run()` builder with the test-only
`any_thread()` and stdout log target, then exits automatically after three
seconds. The latest run printed `full-run harness control server started` and
`agent session watch started for 3 path(s)`, and exited with code 0. It proves
the production builder and controlled startup lifecycle; it does not start an
agent, send a prompt, or prove live CLI/provider behavior.

## Live provider smoke check (2026-12-25)

All four installed CLIs were exercised in a temporary git workspace against the
configured third-party provider (`agent2api` / workbuddy at `http://127.0.0.1:3065/v1`),
each asked to reply `PONG`:

- `claude -p ... --output-format json` → `result: "PONG"`, `is_error: false`, cost `$0.0075`.
- `pi --provider agent2api --model deepseek-v4.1-flash -p ...` → `PONG`.
- `codex exec --skip-git-repo-check ...` → `PONG` (provider `workbuddy`).
- `opencode run -m agent2api/deepseek-v4.1-flash ...` → `PONG`.

This proves each CLI can complete a real turn through its real provider — the
live CLI/provider compatibility baseline. It does **not** prove the interactive
question card end to end: non-interactive modes do not keep a question pending.
Specifically, Claude `-p` did not expose `AskUserQuestion`, Pi `ask_user` in `-p`
self-completed, and Codex `request_user_input` is only available in Plan mode
("unavailable in Default mode"). Exercising the real question card therefore
requires driving the full app runtime with an interactive/Plan-mode agent, which
remains unverified.

Evidence clarification: stale cases assert preservation of the original pending
request, reporting `pendingCleared: false` and `pendingStateVerified: true`.
OpenCode now queries its stateful loopback fixture through the production
`list_forms` parser before and after each invoke. Submit/skip require pending
counts `[1,0]`; retry requires `[1,1,0]`, proving failure retention and successful
cleanup against the synthetic service's authoritative state. This is not a real
OpenCode service or ChatPane recovery test. All cases require
`pendingStateVerified: true`.
Codex submit/skip now use production `write_queued` and a disposable stdin
recorder child; verification waits for and checks the child's exact JSONL bytes.
Its stale case still checks no queued write and preservation of the real pending
request. No installed agent is launched.

Four additional retry cases cover Claude, Codex, Pi held asks and Pi extension
replies. Claude/Pi reap the inert recorder before the first invoke, producing an
OS stdin write error. Codex closes the queue receiver, producing synchronous
queue-writer rejection (not an asynchronous OS-pipe error). A test-only native
IPC recovery checkpoint verifies unchanged pending state and no successful
transport, then restores transport for the same session/request. The identical
command/body is retried through native IPC. Exact recorder JSONL and pending
clearance are checked afterward. Reports require `checkpointVerified` and include
`checkpointEvidence` and `retryFailureBoundary`; no pending retention claim is
made for Codex writes that fail asynchronously after queue acceptance.
