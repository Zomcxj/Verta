# Agent 聊天面板接入 — 剩余待做

> 对应分支 `agent/chat-pane`。截至提交 `feat(chat): answer question cards and read sessions for codex, claude, pi and opencode`。

## 已完成（可复现证据）

- 四类 agent 的提问卡提交 / 跳过 / stale 清理 / 失败保留重试，均经生产回复 command：
  `codex_permission_reply`、`claude_permission_reply`、`pi_answer_ask`、`pi_extension_reply`、`chat_form_reply`。
- 隔离原生 WebView2 ChatPane：18 个用例通过（Codex 4、Claude 4、Pi 7、OpenCode 3），含 Pi held `ask_user` 与双卡 `2 → 1 → 0`。
- 合成页面原生 IPC：18 个用例通过（含失败恢复与 recovery checkpoint）。
- 正式 `run()` 生命周期 harness：`full_run_harness_tests::isolated_full_run_harness_starts_and_exits` 通过，
  打印 `full-run harness control server started` 与 `agent session watch started for 3 path(s)`。
- live provider 冒烟：Claude / Pi / Codex / OpenCode 均通过第三方 provider 返回 `PONG`。

## 剩余待做

1. **真实交互式提问卡片端到端**：非交互 CLI 模式不保留 pending 提问
   （Claude `-p` 不暴露 `AskUserQuestion`；Pi `ask_user` 在 `-p` 自行完成；Codex `request_user_input` 仅 Plan 模式）。
   需在完整应用运行时中以交互 / Plan 模式驱动真实 agent，验证真实 pending 登记、写入、清理与 UI。
2. **真实会话内的多卡/多选与并发**：真实 agent 同屏多张提问、multi-select 的真实链路。
3. **Codex 异步管道失败边界**：当前失败用例为同步队列拒绝，非异步 OS 管道写入失败后的 pending 保留。
4. **多 agent 同开多 pane 的进程级交互**：同一时刻多个 agent 会话并存时的资源与状态隔离。
5. 清理策略：`docs/superpowers/` 为本轮设计草稿，尚未纳入版本库。

## 约束

- 不启动真实桌面演示、不读取用户默认凭据、不发送真实 prompt（除非用户明确授权并使用隔离凭据/临时会话）。
- 提交：英文、`type(scope): 一句话`、不加 `Co-authored-by`。
