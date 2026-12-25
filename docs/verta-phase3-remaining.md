# Verta 第 3 期（终端输入与渲染）剩余待做

> 状态截至 `main` = `01c6aaa`（已推送）。上游基线 `E:\GitPro\terax-ai`（HEAD `359f492`）。

## 已完成（第 3 期，供对照）

**PTY 环境 / shell 集成**（`78aa1c9`、`4314dd3`、`f198feb`、`c144da7`、`46b9d79`）
- 普通面板清除 `VERTA_BLOCKS`；WSL fish 补 `VERTA_TERMINAL=1`
- bash：数组 `PROMPT_COMMAND` 去重、`PS0` 去掉 readline 标记、`precmd` 返回状态、`set -u` 安全
- fish：prompt 状态还原时机、路径换行编码
- PowerShell：StrictMode 安全、`$LASTEXITCODE`/`$?` 取值、标签按字符边界截断
- CI 增加 `bashrc.test.bash` + `profile.test.ps1`（5.1 与 7 双跑）；`init.test.fish` 需装 fish

**终端前端**
- `c43908a` `BoundedPtyWriter` 大写入分片（64 KiB）+ 在途字节计入 256 KiB 上限
- `5d61bc6` MouseTracking 模式滚轮累计（每事件最多一 tick、反向清余量）
- `1a59c2a` NumLock 关小键盘导航键（Numpad1→End 等）
- `3721fb9` macOS fn 组合键（fn+Backspace→Delete，fn+方向→Home/End/PgUp/PgDn）
- 选择手势 5 项：`cb1a60f` 主键松开停拖；`7f2be0c` 3px 拖动阈值；`3137e87` 第二指针不抢占；
  `fe05386` 双击/三击选词选行；`b45d1cc` 自动滚动按帧时缩放
- `dcfc15c` 截断/播报按码点边界（新 `lib/utf16.ts`）
- `89ce98c` 字体名保留撇号

**Rust / PTY**
- `70adf34` `queue.rs` 改 `VecDeque` 环形缓冲区
- `bfbc5bb` `pty_close_all` 只关调用方 webview 的终端

**其它（第 2 期 + 设置窗口）**
- 快速打开 `Ctrl+P`（`e0cd696`）、Markdown 实时预览（`e8acdf5`）
- 设置窗口左侧导航 + 顶栏搜索（`6dc91c3`）

---

## 待做（按建议优先级）

### 1. `#1422` 渲染、字体与 Nerd Font 字形摆放 —— 需单独立项（建议拆成两半）

上游提交 `96d64fae`（60 文件 / +3703 −288）。整包不能搬（我们是 WebGPU 为主、上游改动含 WebGL 双渲染器、
随包字体资源等）。

**A 半（可先独立落地，不碰着色器）：**
- 随包 Symbols Nerd Font：`src/assets/fonts/verta-terminal-symbols.woff2`（~365 KB）+
  `…-mdi.woff2`（~349 KB，懒取）；`src/lib/fonts.ts` + `src/styles/fonts.css` 注入 `@font-face`；
  已装 Symbols Nerd Font 优先；许可证文件 `LICENSE.nerd-fonts`、`OFL.txt`
- `src/lib/terminalSymbols.ts`（新）：内嵌 face 描述、`extendedSymbolsPending()`
- `src/modules/terminal/ghostty/gpu/GlyphPlacement.ts`（新，281 行）+ 359 行测试：
  按码点区间给约束（`native` / `icon` / `stretch 1|2`），Powerline 分隔符撑满、双格字形仅在右格为空时用双格形态
- `GlyphRasterizer.ts`：接 `placeGlyph/layoutGlyph/drawGlyph`，`rasterize(text, style, roomy)`
- `legacyComputing.ts` 补 sextant/octant（`U+1FB00..1FB3B`、`U+1CD00..1CDE5`）及 Legacy Computing 其余段
- 风险：调字体度量（`TextMetrics.actualBoundingBox*`）在 Windows WebView2 上需实测；需自造字形样本验证

**B 半（着色器/渲染器，风险更高，放后面）：**
- `cursorText.ts`（新）+ `shaders.ts` 的 `cursor_text` uniform 与 `FLAG_CURSOR_BLOCK`：块光标下的字用对比色
  （`SCREEN_UNIFORM_BYTES` 192→208，shader 里 `cursor_cell/cursor_columns` 宽字符处理）
- 文本对比度曲线（`textContrast.ts`）统一；WebGPU/WebGL 渲染器选择自动 fallback
- WebGL：`WebGlCellRenderer`/`WebGlGlyphAtlas`/`WebGlPoolExhaustedError`（新）等
- 右 gutter 让文字避开覆盖式滚动条

### 2. `#1429` 懒加载（性能）—— 依赖 `#1422` A 半

上游提交 `dd4f9dc2`（27 文件 / +1400 −673），主终端 chunk 71.4 → 68.7 kB gzip。
- `gpu/builtin/lazyGlyphs.ts`（新）：几何形状 / sextant / octant / Legacy Computing 画出代码懒加载，
  码点区间常驻；到达后 `notifySymbolFontsChanged` 重刷字形图集
- `GhosttySearchEngine.ts`（新）从 `GhosttySearchController` 拆出（255 → 引擎 241 行）
- `sessionDiagnostics.ts`（新）从 `useGhosttyTerminalSession.ts` 拆出
- 依赖：`extendedSymbolsPending`/`notifySymbolFontsChanged`（来自 `#1422`）；我们的
  `GlyphRasterizer` 与 `BuiltinGlyphs` 结构略有差异，需对照改
- 现状：`useGhosttyTerminalSession` 所在 chunk 约 167 KB（`dist/assets/useGhosttyTerminalSession-*.js`）

### 3. `#1419` 键盘编码 / IME / 粘贴顺序 —— 多数依赖上游新机制，需评估后逐项挑

上游在这块有 85 个终端提交；我们缺上游的 `routeKeyDown` + `enqueueTerminalInput` + `commandTracked`
这一层（我们的输入路由在 `GhosttyInputController.handleKeyDown` 内联）。
以下为已确认**不适用**的项：
- `f7bee29d` / `2995bc50` / `b62dca0c` / `3db82dd2` / `bb949c44` / `28efef7b`（Ctrl+V 转发为按键、
  未决粘贴顺序）：需要上游的 `pasteKeys` + `clipboard.readText` 异步机制，我们没有
- `2171dd3e`（Kitty 模式小键盘 Enter 识别）：需要 `enqueueTerminalInput`/`commandTracked`
- `30582c9e` / `7366c9bf`（原生菜单 IME anchor）：需 macOS 原生菜单链路

可能仍可挑的（未评估）：
- `ca7a80ee` 保留 macOS input-only 文本提交
- `147a441c` 迁移：terminal input 加固（大杂烩）
- `c9fb6ef2` 页面重载时取消挂起的终端打开（Rust，需 `pending_opens`，我们没有）
- `9f08c54f` input-bar 跟随活动 shell（我们是否有 input-bar 需确认）

### 4. 其它零散候选（已扫过、未做）
- `c717323d` 复用 adapted WASM view（`packages/ghostty-core/lib/adapted/*`，需对接我们的 adapted 层）
- `0f2423c5` 等待每个 PTY 写入的最终呈现状态（`PromptPresentationGate` / `SynchronizedOutputPresentationGate`）
- `5d72da86` 动画回调停摆时仍绘制待发输出（12 文件 / +297 −135，牵涉 search 与 WebGL runtime）
- `406e433e` 文件拖入按会话保序
- `9167ca26` 从菜单/提示复制完整原生选择
- `70c7aab8` 主窗口复制路径保序
- `e081e70c` 原生拖拽方向 + 矩形复制行（Rust native vt，我们没有 native 模块）
- `5f6a61d6` 块时长换算：我们没有 `formatDuration`（属上游 1.0 新特性）

---

## 约束与约定

- 平台只发 Windows；门禁：`pnpm check-types`、`pnpm lint`、`pnpm test`、`pnpm build`、
  `cargo clippy --all-targets -j 2 --locked -- -D warnings`、`cargo test --lib -j 2 --locked`
  （Rust 在 `src-tauri` 跑，先 `unset COLORFGBG TERM`）；用 `pnpm exec`；不加依赖
- 提交：英文、`type(scope): 一句话`、一笔一主题、不加 `Co-authored-by`、只在 `main`
- 界面文案中英同笔（`src/modules/i18n/messages.ts` 的 `zh` 与 `en`）
- 移植上游时 `TERAX_*` → `VERTA_*`、`terax` → `verta` 反向翻译
- 验收用自造临时数据，不动用户真实会话
- **重大改动先发用户审核，通过后再提交**
