# Agent chat panel: remaining work

The panel-side integration of the four agents is landed; what follows is what is still open. The
changes themselves are in [../CHANGES.md](../CHANGES.md), and the question-chain acceptance scope and
its boundaries are in [../scripts/dev/probes/QUESTION_CHAIN.md](../scripts/dev/probes/QUESTION_CHAIN.md).

## Verified

Each of these is reproducible with the probe or test named beside it.

- Submit, skip, stale cleanup and failure-retains-for-retry for all four agents, through the production
  reply commands: `codex_permission_reply`, `claude_permission_reply`, `pi_answer_ask`,
  `pi_extension_reply`, `chat_form_reply`.
- Isolated native WebView2 ChatPane runner: 18 of 18 cases pass (Codex 4, Claude 4, Pi 7, OpenCode 3),
  including Pi's held `ask_user` and two simultaneous cards going `2 -> 1 -> 0`
  ([../scripts/dev/probes/native-chat-pane-questions.mjs](../scripts/dev/probes/native-chat-pane-questions.mjs)).
- Synthetic native IPC runner: 18 cases, including failure recovery
  ([../scripts/dev/probes/native-question-ipc.mjs](../scripts/dev/probes/native-question-ipc.mjs)).
- Full `run()` lifecycle harness:
  `full_run_harness_tests::isolated_full_run_harness_starts_and_exits` prints
  `full-run harness control server started` and `agent session watch started for 3 path(s)`.
- Live provider smoke: Claude, Pi, Codex and OpenCode each completed a real turn returning `PONG` through
  the configured third-party provider.

## Remaining

The steps and pass conditions for items 1, 2 and 4 are in
[agent-chat-acceptance.md](agent-chat-acceptance.md).

1. **An interactive question card over a real agent, end to end.** Non-interactive CLI modes do not hold
   a question pending: Claude `-p` never exposes `AskUserQuestion`, Pi's `ask_user` completes itself
   under `-p`, and Codex `request_user_input` exists only in Plan mode (it answers "unavailable in
   Default mode"). This needs the full application running with an interactive or Plan-mode agent, to
   verify real pending registration, the write, the cleanup and the UI.
2. **Several cards and multi-select inside a real session.** The same question as item 1, with two cards
   at once and a real multi-select chain.
3. **Codex asynchronous pipe failure.** The failure case we cover is a synchronous queue-writer
   rejection, not a pending that survives an asynchronous OS-pipe write failure. We do not claim the
   latter.
4. **Several agents open in several panes at once.** Resource and state isolation when more than one
   agent session exists at the same time in one process.
5. **Design drafts.** `docs/superpowers/` holds working notes for this round; only the files that came
   with `main` are tracked, and the rest is not yet in the repository.

## Constraints

- No desktop demo run, no reading the user's default credentials, no real prompt sent unless the user
  explicitly authorises it against isolated credentials or a temporary session.
- Commits: English, `type(scope): one line`, no `Co-authored-by`.
