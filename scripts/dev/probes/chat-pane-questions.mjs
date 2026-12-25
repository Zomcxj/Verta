import assert from "node:assert/strict";
import { readdirSync, mkdtempSync, writeFileSync, readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { createServer } from "vite";
import react from "@vitejs/plugin-react";

const root = path.resolve(import.meta.dirname, "../../..");
const probe = (name) => path.join(root, "scripts/dev/probes", name);
const packages = path.join(root, "node_modules/.pnpm");
const installed = readdirSync(packages).find((name) => name.startsWith("playwright-core@"));
assert.ok(installed);
const { chromium } = await import(pathToFileURL(path.join(packages, installed, "node_modules/playwright-core/index.mjs")).href);
const server = await createServer({
  root, configFile: false, appType: "custom", plugins: [react(), {
    name: "chat-pane-question-probe",
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        if (!req.url?.startsWith("/question-probe")) return next();
        try {
          res.setHeader("Content-Type", "text/html");
          res.end(await server.transformIndexHtml("/question-probe", '<div id="root" style="height:900px"></div><script type="module" src="/scripts/dev/probes/ChatPaneQuestionProbe.tsx"></script>'));
        } catch (error) { next(error); }
      });
    },
  }],
  define: { __VERTA_BENCH__: "false" },
  optimizeDeps: { force: true },
  resolve: { alias: [
    { find: "@tauri-apps/api/core", replacement: probe("question-transport.ts") },
    { find: "@tauri-apps/api/event", replacement: probe("question-transport.ts") },
    { find: "@tauri-apps/api/webview", replacement: probe("question-transport.ts") },
    { find: "@/modules/terminal/lib/useTerminalFont", replacement: probe("question-font.ts") },
    { find: "@", replacement: path.join(root, "src") },
  ] },
  server: { host: "127.0.0.1", port: 0, hmr: false },
});
let browser;
const captured = [];
try {
  await server.listen();
  browser = await chromium.launch({ channel: "msedge", headless: true });
  if (process.argv.includes("--recovery")) {
    const failures = [];
    for (const tool of ["codex", "opencode", "claude"]) {
    for (const recovery of ["stale", "write-failure"]) {
      const page = await browser.newPage();
      try {
      await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/question-probe?tool=${tool}&recovery=${recovery}`, { timeout: 90000 });
      const cards = page.locator("[data-chat-question]");
      await cards.first().waitFor();
      await cards.first().getByRole("button", { name: "跳过提问", exact: true }).click();
      await page.waitForFunction(() => window.questionCalls.length === 1);
      if (recovery === "stale") {
        await page.waitForFunction(() => document.querySelectorAll("[data-chat-question]").length === 1, undefined, { timeout: 10000 });
      } else {
        await cards.first().getByRole("alert").waitFor();
        assert.equal(await cards.count(), 2, "write failure must retain the question");
        await cards.first().getByRole("button", { name: "跳过提问", exact: true }).click();
        await page.waitForFunction(() => document.querySelectorAll("[data-chat-question]").length === 1);
      }
      console.log(`PASS: real ChatPane ${tool} recovery ${recovery}`);
      } catch (error) { failures.push(`${tool}/${recovery}: ${error.message}`); }
      finally { await page.close(); }
    }
    }
    assert.deepEqual(failures, []);
  } else {
  for (const tool of ["codex", "claude", "opencode"]) {
    const page = await browser.newPage();
    page.setDefaultTimeout(15000);
    page.on("pageerror", (error) => console.error(`${tool}:`, error));
    await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/question-probe?tool=${tool}`, { timeout: 90000 });
    const cards = page.locator("[data-chat-question]");
    await cards.first().waitFor();
    assert.equal(await cards.count(), 2, `${tool}: two pending question cards`);
    await cards.first().getByRole("radio", { name: "Brief", exact: true }).check();
    await cards.first().getByRole("button", { name: "下一题", exact: true }).click();
    if (tool === "codex") {
      await cards.first().getByRole("radio", { name: "API", exact: true }).check();
    } else {
      const select = cards.first().getByRole("checkbox");
      await select.nth(0).check();
      await select.nth(1).check();
    }
    await cards.first().getByRole("button", { name: "提交答案", exact: true }).click();
    console.log(`${tool} after submit:`, await page.evaluate(() => ({ calls: window.questionCalls, alerts: [...document.querySelectorAll('[role="alert"]')].map((el) => el.textContent), invalid: [...document.querySelectorAll(':invalid')].map((el) => el.outerHTML), cards: [...document.querySelectorAll('[data-chat-question]')].map((el) => el.textContent) })));
    await page.waitForFunction(() => window.questionCalls.length === 1);
    await page.waitForFunction(() => document.querySelectorAll("[data-chat-question]").length === 1);
    await cards.first().getByRole("button", { name: "跳过提问", exact: true }).click();
    await page.waitForFunction(() => window.questionCalls.length === 2);
    await page.waitForFunction(() => document.querySelectorAll("[data-chat-question]").length === 0);
    const calls = await page.evaluate(() => window.questionCalls);
    captured.push(...calls);
    console.log(`PASS: real ChatPane ${tool} submit/skip -> native invoke (${calls.length} calls)`);
    await page.close();
  }
  const directory = mkdtempSync(path.join(os.tmpdir(), "verta-question-chain-"));
  const fixture = path.join(directory, "ipc.json");
  writeFileSync(fixture, JSON.stringify(captured, null, 2));
  console.log(`IPC_FIXTURE=${fixture}`);
  execFileSync("cargo", ["test", "--quiet", "--lib", "--locked", "-j", "1", "question_ipc_probe_", "--", "--ignored", "--test-threads=1"], {
    cwd: path.join(root, "src-tauri"), stdio: "inherit",
    env: { ...process.env, VERTA_QUESTION_IPC_FIXTURE: fixture, VERTA_QUESTION_RPC_OUTPUT: directory },
  });
  const output = (tool) => JSON.parse(readFileSync(path.join(directory, `${tool}.json`), "utf8"));
  assert.deepEqual(output("codex"), [
    { id: "req-submit", result: { answers: { format: { answers: ["Brief"] }, sections: { answers: ["API"] } } } },
    { id: "req-skip", result: { answers: {} } },
  ]);
  const claude = output("claude");
  assert.equal(claude[0].response.request_id, "req-submit");
  assert.equal(claude[0].response.response.behavior, "allow");
  assert.deepEqual(claude[0].response.response.updatedInput.answers, { "Format?": "Brief", "Sections?": "API, Notes" });
  assert.equal(claude[1].response.request_id, "req-skip");
  assert.equal(claude[1].response.response.behavior, "deny");
  assert.deepEqual(output("opencode"), [
    { method: "POST", path: "/api/session/isolated-opencode/form/frm_submit/reply", body: { answer: { format: "Brief", sections: ["API", "Notes"] } } },
    { method: "DELETE", path: "/api/session/isolated-opencode/form/frm_skip", body: null },
  ]);
  console.log("PASS: captured ChatPane IPC -> Rust production converters -> exact Codex/Claude payloads and OpenCode loopback HTTP");
  }
} finally {
  await browser?.close();
  await server.close();
}
