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

The steps and pass conditions for the items below are in
[agent-chat-acceptance.md](agent-chat-acceptance.md); the run of 2026-12-27 there answers items 1, 2
and 4 against live agents.

1. **Codex asynchronous pipe failure.** Case 3 of the 2026-12-27 run fails. Reproduce it in a
   throwaway codex home with `sandbox_mode = "workspace-write"` and `approval_policy = "on-request"`
   (the user's own config is `danger-full-access`, under which codex never asks): prompt for a
   `require_escalated` `curl` so an `item/commandExecution/requestApproval` card is up, kill the
   `codex.exe` app-server child, then click 「允许一次」. Seen at 0 ms (100 ms poll) and at about 1 s
   after the kill: `codex_permission_reply` returns success, the card removes itself, and the rollout
   holds no `CommandExecution` item - the command never ran. `codex_permission_reply` only queues the
   line onto the writer thread, so the `cannot write to Codex` error is raised after the reply has
   already been acknowledged; the panel shows no failure, keeps nothing for retry, and the card cannot
   be re-answered because the kill's `codex://exit` has already cleared the pending list. Both halves
   of the pass condition (card stays with a failure message, reply can be retried) are unmet. The
   automated case still covers the synchronous queue-writer rejection only.
2. **Design drafts.** `docs/superpowers/` holds working notes for this round; only the files that came
   with `main` are tracked, and the rest is not yet in the repository.
3. **Codex in Plan mode.** `request_user_input` is only offered in Plan mode and the panel has no
   Plan-mode switch, so the Codex question card (as opposed to its approval card) is still unverified
   against a live agent.

## Constraints

- No desktop demo run, no reading the user's default credentials, no real prompt sent unless the user
  explicitly authorises it against isolated credentials or a temporary session.
- Commits: English, `type(scope): one line`, no `Co-authored-by`.
