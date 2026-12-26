# Agent chat panel: manual acceptance checklist

The automated suites cover the question chain without a live agent: the isolated browser probe, the
native WebView2 runner and the Rust protocol tests (see
[../scripts/dev/probes/QUESTION_CHAIN.md](../scripts/dev/probes/QUESTION_CHAIN.md)). What is left
needs a real interactive agent holding a question pending, which no non-interactive CLI mode does.
This is the checklist for that run; the open items are the ones in
[agent-chat-remaining.md](agent-chat-remaining.md).

## Before starting

- Use a throwaway session in a scratch directory. Do not read the user's default credentials and do
  not send a real prompt into a session that holds work.
- Keep the app's own log open (`VERTA_LOG=debug` in the environment that starts `verta.exe`) so a
  failure can be told apart from the agent never having asked.
- One case at a time: each one leaves pending state in a process, and a second case started before
  the first is cleaned up hides which card a reply belonged to.

## 1. One interactive question card, end to end

| Agent | How to make it ask | What to check |
| --- | --- | --- |
| Claude | interactive session (`claude`), prompt it to use `AskUserQuestion` | the card appears in the transcript, the question text and options match the CLI's own picker, submitting removes the card, the agent continues in the same turn, and the same question answered from the terminal does not leave a second card behind |
| Pi | interactive session, prompt it to call `ask_user` | the card is held open until answered (it does not complete itself), skip sends the protocol's cancellation and the turn continues, and a card whose process dies disappears instead of staying answerable |
| Codex | Plan mode, prompt it to call `request_user_input` | the card appears only in Plan mode, submitting returns the answer to the same turn, and the pending list in the backend is empty afterwards (`codex_permission_reply` on the same id reports it as no longer pending) |

Pass: card shown, reply accepted, card gone, agent continued, nothing left pending. Fail: any card
that stays after its answer, any answer that reaches the wrong request, or a turn that stops waiting
for a reply it never got.

## 2. Several cards and a multi-select chain in a real session

1. Ask one question that opens two cards at once (two subagents each calling `ask_user`, or Claude
   asking twice in one turn).
2. Answer the second card first, then the first.
3. Then run a multi-select question and pick two options plus a custom answer.

Pass: the pending count reads `2 -> 1 -> 0` as the cards are answered, the two cards never swap their
answers, and the multi-select answer reaches the agent with every chosen option and the custom text.
Fail: a card disappearing while its request is still pending, or an answer landing on the sibling.

## 3. Codex asynchronous pipe failure

The automated case covers a synchronous queue-writer rejection. To exercise the asynchronous one:

1. Start a Codex turn that asks for approval, so the reply goes to a live child's stdin.
2. Kill the child process (Task Manager, or `taskkill /PID <pid>`) while the card is up.
3. Answer the card.

Pass: the card stays up with a failure message and the reply can be retried; the panel does not
report success for a write that never reached the pipe. Record the failure text: it is what tells a
closed pipe apart from a rejected argument.

## 4. Several agents in several panes at once

1. Open Claude, Pi, Codex and OpenCode sessions in four chat tabs, and one more of each in a split
   terminal beside it.
2. Let each chat tab hold a question or approval at the same time.
3. Switch between the tabs, answer out of order, close one tab while its card is up.

Pass: every card answers its own request, closing a tab with a pending card leaves the other tabs
untouched, and a hidden tab asks nothing (no `agent_panel` / `chat_context` traffic for a tab that is
not on screen - check the debug log). Fail: a reply reaching another session's process, a closed
pane's request staying pending, or a hidden pane still polling.

## Recording the result

For each case write down: the agent and its version, the app version and commit, what was asked, the
cards seen, the answer sent, what the agent did next, and anything in the log. A case that passes is
noted with the date it was run; a case that fails becomes an issue against
`docs/agent-chat-remaining.md` rather than a note here.
