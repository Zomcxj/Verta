# VERTA.md

Verta loads `VERTA.md` from the workspace root as agent memory (similar to AGENTS.md / CLAUDE.md).
It is the entry point: the project, the bar a change is held to, the conventions, and a map of where
the detail lives.

## Project

**Verta**: Windows-first desktop workbench for the coding-agent sessions already on this machine.
Tauri 2 + Rust (`portable-pty`) backend, React 19 + TypeScript + libghostty-vt WASM client (WebGPU,
Verta WebGL fallback). The upstream AI assistant is not part of this fork (see `CHANGES.md`).

- Bundle id: `app.verta`
- Package manager: **pnpm**
- Platforms: Windows is the target; the upstream macOS and Linux paths remain in the tree
- Frontend checks: `pnpm lint`, `pnpm check-types`, `pnpm test`
- Rust checks: `cd src-tauri && cargo clippy --all-targets --locked -- -D warnings`,
  `cd src-tauri && cargo test --lib`

## Quality bar

Production-grade or it does not ship. Every change is judged against all of these, not just "it
works":

- **Correctness**: edge cases, failure modes, concurrent access. No "works for now".
- **Performance**: ultra-lightweight is the product. ~7-8 MB bundle, high-performance terminal. For
  every change ask: how much RAM it costs, whether it adds IPC round-trips or redundant requests,
  whether it triggers extra re-renders or wasted work, whether it pulls a heavy dependency. Unused
  features consume zero resources.
- **Security**: no critical security holes. Validate at every boundary (IPC, fs, network, process
  spawn). File, git and spawn paths go through the `WorkspaceRegistry` allow-list.
- **UI/UX**: polished, professional, premium. Every state and detail considered.
- **Architecture**: new or changed logic lives in pure, dependency-light functions (functional core);
  tauri commands and React components stay thin (imperative shell). Keeps it testable without a later
  rewrite.

Verify before claiming done:

- Frontend: `pnpm lint`, `pnpm check-types`, `pnpm test`
- Rust: `cd src-tauri && cargo clippy --all-targets --locked -- -D warnings`,
  `cd src-tauri && cargo test --lib`
  On Windows MSVC the library test harness links Tauri's generated `resource.lib` for Common Controls v6. No custom linker flags are needed.

A change to a core subsystem (terminal/shell spawn, workspace auth, git, fs, IPC or process spawn)
needs a test that locks the invariant. [docs/testing.md](docs/testing.md) says what each layer of
testing is for, how to run a probe against a real build, and which failures are known flakes.

## Conventions

- **Comments**: default to none, the code should explain itself. If genuinely needed, 1-2 lines on
  *why*, never *what*, and always in English: the code is read by the upstream and by outside readers,
  while only interface text is Chinese. No AI-generic filler.
- **No em-dash** anywhere: code, comments, commits, docs.
- **No emojis** anywhere.
- **Imports**: always `@/...` on the frontend, never relative across modules.
- **pnpm only**, never npm/npx/yarn.
- **One fact, one source**: never give the same fact two entry points or two ways of saying it.

UI rules that are measurements rather than taste (compositing budget, animation cost, startup graph,
floating surfaces, window styling) are in [docs/ui-conventions.md](docs/ui-conventions.md).

## Architecture map

The full index is [docs/README.md](docs/README.md); the documents themselves are below.

The system is two processes with a narrow waist: Rust owns every OS resource, the webview owns every
pixel, and the only thing between them is `invoke()`.

The chat transcript and its question rail use the same paged history. Opening a pane reads enough
history for five question markers. Earlier pages load on demand or when needed to fill the viewport.
History images are read on click. Pending OpenCode forms and Claude Code questions appear above the
composer and are answered through the local agent that issued them. Confirmed answers appear in the
open pane's transcript and survive a history refresh.
OpenCode, Claude Code, Pi, and Codex share the composer controls for model, effort, and context usage;
each agent supplies its own values and handles its own settings changes.
Pi shows the saved model and thinking level from the active transcript branch while RPC starts; those controls and the last context reading stay usable until the agent's own state arrives.
Pi store readers use `PI_CODING_AGENT_SESSION_DIR`, then `PI_CODING_AGENT_DIR/sessions`, then the home default. Custom stores are flat; default stores group sessions by project. Flat discovery recognizes a root transcript or timestamp-named orphan artifact directory, so mixed layouts are not supported. Relative overrides are anchored to Verta's working directory; another process's CLI/settings overrides are not inferred.
Pi selection, confirmation, input, and editor prompts use the shared question card; a custom `Other` answer stays in that one card and is sent as the select reply through Pi RPC. Submitted answers show one question/answer line and streamed replies stay below them.
Skipping a combined Pi question card cancels the current dialog, or queues one cancellation until
the first dialog arrives. The extension then ends the question call; no remaining answers are queued.
Claude effort changes restart the pane-owned CLI and suppress a stale busy-registry report during the short close window, so the reopened panel does not mistake its just-killed process for another owner.
Claude cards whose request is no longer pending are removed after a reply attempt; ordinary write
errors leave the card available for retry.
Codex question cards also clear explicit no-longer-pending replies. OpenCode reconciles failed
form replies with the service's pending list so withdrawn forms disappear and retryable ones stay.
The isolated application harness initializes the production reply plugins and command surface in one
MockRuntime app; native WebView creation and the live desktop event loop remain outside its scope.
Claude, OpenCode, and Pi can all switch their transcript tab to a terminal; the in-app process is released first and the resume command waits for the shell prompt. The launcher's session hover card and the transcript's question directory also close from a global pointer hit-test. Opening a transcript pre-attaches its terminal pane, and terminal-first session tabs expose the view toggle; every chat tab keeps the way back from its terminal. The chat pane follows the configured terminal font, and its folded machinery line, shell/subagent chips and composer model row use the larger sizes.
The composer lists stashed drafts beside background tasks. Sending a stashed draft leaves the
current composer text and attachments in place.
CLI/panel switching and transcript density live in the tab context menu, not a pane header or CLI
overlay. Session tabs omit the plain shell's rename and close-tab items. The composer has stash and
copy icons, an effort slider mounted only while open, and a context ring with usage in an app-themed
tooltip on hover or keyboard focus, without a native title bubble.
Drafts are cleared at the start of a new app run, before restored composers read them; reloading the
same window preserves the text written during that run.
Codex reads its paged rollout without resuming it, drives turns and approvals through the installed
app-server, and recalls through `thread/revert`. Its terminal is lazy: switching releases the panel
writer first, and returning from the CLI replaces that terminal before the panel resumes the thread.
Reconnect retries closing a retained disconnected owner; a failed cleanup keeps the old owner registered
and prevents a replacement app-server from starting.
Claude option-question cards refuse duplicate question text before submission, matching the CLI's
exact-question-text answer keys instead of allowing an unrepresentable answer through.
Choosing a blank custom answer clears the previous single-choice value; returning to a typed custom
answer restores that value before submission.
Claude images nested in tool results also appear as metadata-only rows and load from their exact
content index only when opened; transcript pages do not carry image payloads.
Codex approvals show full structured scope, including boolean permissions. Missing file paths or an
absent execution command leave only refusal available; parsed command actions are not execution proof.
Secret question inputs stay masked, including custom answers beside options.
Codex history pages cap the serialized response at 4 MiB without splitting items. Rollout individual
line/window reads are capped at 32 MiB; aligning an in-line page boundary can temporarily retain one
partial line plus one page window, still a fixed bound. Legacy output aggregation has a separate 4 MiB
budget. Complete legacy outputs may require a suffix scan per call, so the memory bound is not a
constant-time I/O guarantee.
OpenCode service success payloads and error bodies are limited to 4 MiB based on received bytes,
including chunked responses that omit `Content-Length`.
Turn-stat pairing uses the user-message interval and the answer's final row rather than list position,
so missing or seconds-rounded statistics do not slide onto an adjacent answer.
Native recall must succeed before the panel hides the turn or restores its draft. Pi serializes
owner close and transcript rewrite with startup/state/send and every pane-originated RPC write; it captures verified shim children
before releasing stdin and retains the input or verified handles on failure. A Windows shell stop
requires both the recorded launch window and membership in the current Pi launch's tracking job.
Shells without ownership proof are read-only. Claude recall still ends background tasks in its process tree; Pi's preservation rule does
not apply to it. See `docs/architecture.md` for details.

- [docs/architecture.md](docs/architecture.md) - the two-process model, the command surface per
  module, PTY shell integration, the frontend layout and the module map, and the known gotchas.
- [docs/terminal-rendering.md](docs/terminal-rendering.md) - the terminal: the model, the renderers,
  presentation resources, resize rules, the PTY transport and its budgets. Read it before touching
  `src/modules/terminal/` or `src-tauri/src/modules/pty/`.
- [docs/ui-conventions.md](docs/ui-conventions.md) - surfaces, compositing and animation budgets, the
  startup graph, window styling.
- [docs/platform-and-bundle.md](docs/platform-and-bundle.md) - Tauri capabilities, cross-platform
  rules, what the installer carries.
- [docs/session-list.md](docs/session-list.md) - the session list, the hover card and the info dialog,
  subagents, delete.
- [docs/usage.md](docs/usage.md) - the usage window: the six readers, model identity, folding, the
  trend chart and its axis.
- [docs/phase-3-remaining.md](docs/phase-3-remaining.md) - the phase 3 backlog: Nerd Font glyph
  placement, lazy loading, key encoding, and the smaller upstream commits still to take.
- [docs/agent-chat-remaining.md](docs/agent-chat-remaining.md) - what the agent chat panel still owes:
  the Codex asynchronous pipe failure, the design drafts, and the Codex question card in Plan mode.
- [docs/agent-chat-acceptance.md](docs/agent-chat-acceptance.md) - the manual acceptance run for those
  open items: how to make each agent ask, what counts as a pass, and the run of 2026-12-27.

## No built-in agent

This fork removed the upstream assistant: `src/modules/ai/**`, `src/modules/agents/**`,
`src/components/ai-elements/**`, `src-tauri/src/modules/ai_sessions.rs` and
`src-tauri/src/modules/agent.rs` are gone, together with the AI diff tab, inline completion, the
notification bell and the model / API-key settings. Do not describe an AI feature in these docs and do
not rebuild one from a leftover reference.

What remains on purpose:

- `src/components/chat-code.tsx` renders fenced code blocks (with a run button) for the terminal block
  overlay and Markdown. It is not an AI surface.
- `net::ai_http_*`, `lm_ping`, `secrets::*`, `shell_session_*` and `shell_bg_*` are still registered in
  Rust and wrapped in `src/lib/native.ts`, but nothing in the frontend calls them. They are cleanup
  candidates, kept until the network and keychain layer is either reused or removed.
- `TerminalTab.private` and the status bar badge that reads it lost their meaning with the assistant.

## Two identifiers stay in the source project's spelling

They are compiled into the prebuilt libghostty wasm, and renaming them means rebuilding it with zig:
the import module `terax` that `packages/ghostty-core/lib/official/callbackBridge.ts` has to supply
(the name is also spelled out as bytes in that file), and the `terax_blocks=0` marker compared inside
`packages/ghostty-core/adapted/ghostty-vt.wasm` (and kept in step in
`packages/ghostty-core/adapted/wasm/src/verta.zig`, the shell init scripts and the tests). Everything
else is named Verta; do not "finish the rename" by touching these two.

## Further reading

- [README.md](README.md) - what the app does, how to run it, how to build it (English).
- [README.zh-CN.md](README.zh-CN.md) - the same page in Chinese.
- [CONTRIBUTING.md](CONTRIBUTING.md) - how a change gets in.
- [SECURITY.md](SECURITY.md) - how to report a vulnerability.
- [CHANGES.md](CHANGES.md) - every difference from upstream, by date, with the reason.

Working records (requirements, design, plans, probe screenshots) are kept on this machine under
`.superpowers/` and are not tracked.
