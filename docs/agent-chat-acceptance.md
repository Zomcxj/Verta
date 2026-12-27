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

## Run of 2026-12-27

App 1.0.3, branch `agent/chat-pane` at `61e88e7`, release build (`verta.exe`) driven over the WebView2
DevTools protocol. Agents: Claude Code 2.1.358, Pi 1.12.0, codex-cli 0.180.0, opencode 2.6.7, all
pointed at the same local provider (three throwaway sessions in `%TEMP%`, plus a throwaway codex home
whose `config.toml` sets `sandbox_mode = "workspace-write"` - the user's own config is
`danger-full-access`, under which codex never asks for approval).

### Case 1: pass

Claude, scratch session `f425dcd0`. Asked for one `AskUserQuestion` (「你最喜欢的颜色是什么？」,
A 红色 / B 蓝色). The card drew the question and both options as the CLI's own picker names them;
choosing A red submitted, the card left the transcript, the transcript recorded
`AskUserQuestion · completed` with `已提交答案 你最喜欢的颜色是什么？: A 红色`, the agent answered
「中！你选了 A 红色。」 inside the same turn and the turn ended. Nothing stayed pending. (The click
that submitted was seen to have landed before the scripted one, so the submitter is ambiguous; the
submit path itself was exercised in Case 2.)

### Case 2: pass

Claude, same session. Asked for two `AskUserQuestion` calls in one turn: the cards stayed up together
(radio `选 A 还是 B？`, checkbox `要哪些水果？` with 苹果 / 香蕉 / 橘子 and a custom answer). The
second was answered first (苹果 + 香蕉): pending went `2 -> 1`, transcript `已提交答案 要哪些水果？:
苹果, 香蕉`. Then the first (A): `1 -> 0`, transcript `已提交答案 选 A 还是 B？: A`, agent
「中！你选的是 A，水果是苹果和香蕉。」 - no answer landed on the sibling. A third card (「要哪些饮料？」茶 /
咖啡 / 水 + 自定义答案) took 茶, 咖啡 and a typed 果汁 (the custom checkbox enabled and focused its text
input), reached the agent as `茶, 咖啡, 果汁`, and it answered 「中！你选了茶和咖啡，还自定义加了果汁。」

### Case 3: fail

Codex, throwaway home above, thread `01a2b617`. Prompted for a `require_escalated` `curl`, which drew
a real `item/commandExecution/requestApproval` card; the `codex.exe` app-server child was then killed
while the card was up and 「允许一次」 clicked. This fails, and no failure text exists to record: see
item 1 of [agent-chat-remaining.md](agent-chat-remaining.md) for the reproduction and what was seen.

### Case 4: pass, with two limits noted

Four chat tabs at once, one per agent (Claude tab `f425dcd0`, Pi `01a2b5eb`, opencode `ses_d49d4ae8`,
Codex `01a2b617`): Claude `AskUserQuestion` (「选 5 还是 6？」), Pi `ask_user` (「选甲还是乙？」),
opencode `question` (its `frm_` form, 「选丙还是丁？」) and Codex
`item/commandExecution/requestApproval` all held at the same time. Answered out of order (opencode
丁, Pi 乙, Codex allow-once, Claude 6): each reply landed on its own request, each agent answered with
that answer only, and the Codex approval ran the command it had asked for. While three tabs held
pending cards behind the visible one, 17 seconds of patched `window.fetch` showed `agent_panel` only
for the visible tab's session (2 calls, the eight-second period) and nothing for the hidden ones.

The run spanned two launches of the app (the throwaway codex home was only set up for the second). In
the first, with Claude, Pi and opencode tabs open, closing the Pi tab while its card was up sent
`pi_close`, the card went with the tab, and the other two cards were untouched.

Limits: the Codex tab held an approval rather than `request_user_input` (`request_user_input` is only
offered in Plan mode, and the panel has no Plan-mode switch); and the split-terminal companion
session from step 1 was not opened in this run.
