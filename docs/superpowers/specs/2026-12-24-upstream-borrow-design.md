# 借鉴上游（terax-ai 1.0）的实施设计

**日期**：2026-12-24
**背景**：基线仓库 `E:\GitPro\terax-ai` 已从我们导入的 `1a68067` 前进到 `359f492`（1.0）。上游在 1.0 做了架构级重写（前端 React→Solid、状态搬进 Rust、终端换原生 libghostty-vt），整体不可搬；本设计只取**功能上能借鉴的部分**，按顺序分四期。

## 取舍与理由

1. **整包合并上游**：不可行。前端框架不同（React 19 vs Solid），状态层在 Rust，终端核心从 wasm 换成原生，等于重写。
2. **只挑能独立落地的修复与功能**（选定）：每一期都能独立发布、独立验收，不牵动架构。
3. **照搬提交**：不做。上游提交与我们的分叉无关，只按功能对齐（同一问题在我们仓库里是否存在）。

## 四期范围

| 期 | 内容 | 目的 |
|---|---|---|
| 1 | Windows 相关小修一批（见计划 Task 1–5） | 低风险、见效快，修我们和上游共有的 Windows 缺陷 |
| 2 | Ctrl+P 快速打开文件；Markdown 预览随磁盘变化重载 | 小而实用，复用现有索引与预览面板 |
| 3 | 终端输入（键盘编码 / IME / 粘贴 / 滚轮）与 Nerd Font 渲染 | 终端观感与输入体验，工作量大 |
| 4 | Git 块/行级操作 + 每回合检查点 | 与「会话 + 终端」的定位最搭，工程最大 |

## 已定的接口与约定（第 1、2 期）

- **批量移动**：`excludeNestedSources(sources, windowsPaths)`、`executeBatchMove(sources, toDir, windowsPaths, deps)`。`windowsPaths` 为真时才把 `\` 当分隔符归一化；Linux 上文件名里允许 `\`，不能无条件替换。
- **复制路径给终端**：`escapeForShell(path, isWindows)` 与 `copyPathToClipboard(path)`（`src/modules/explorer/lib/contextActions.ts`）。Windows 用单引号字面量（PowerShell 双引号会展开 `$` 和反引号），只含安全字符时不加引号。
- **拖入终端的路径**：`quoteShellPath(path, windows)` 的 Windows 分支改成单引号字面量，和 `quoteShellArg` 的 Windows 规则一致。
- **原生拖放坐标**：新文件 `src/lib/nativeDropPoint.ts`，`nativeDropClientPoint(position, isWindows, pixelRatio)`；Windows 下 WebView2 给物理像素，其他平台是逻辑坐标，不缩放。
- **标签条滚轮**：新文件 `src/modules/tabs/lib/tabWheel.ts`，`tabWheelPixels(event, viewportWidth)`；`deltaMode` 0/1/2 分别是像素/行(16px)/页，`ctrlKey`/`metaKey` 与横向滚轮返回 0。
- **快速打开**：命令面板加 `files` 模式（`PaletteMode` 增加 `"files"`），默认快捷键 Ctrl+P；命令面板改到 Ctrl+Shift+P，文件内容搜索改到 Ctrl+Shift+H。
- **Markdown 实时重载**：预览面板用现有 `watchAdd([], [path])` + `listenFsChanged` 订阅自己这个文件，变了就重读并保持滚动位置。

## 不做

- 不引入上游的新依赖（Solid、nucleo 的 Rust 侧新代码等）。
- 不改我们的界面语言规则、提交规则与门禁（见计划 Global Constraints）。
