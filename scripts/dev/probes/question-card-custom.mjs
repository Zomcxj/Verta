import assert from "node:assert/strict";
import { readdirSync } from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { createServer } from "vite";
import react from "@vitejs/plugin-react";

// Mount only the question card, never the app or an agent transport.
const root = path.resolve(import.meta.dirname, "../../..");
const packages = path.join(root, "node_modules/.pnpm");
const installed = readdirSync(packages).find((name) => name.startsWith("playwright-core@"));
assert.ok(installed, "playwright-core must already be installed");
const { chromium } = await import(pathToFileURL(path.join(packages, installed, "node_modules/playwright-core/index.mjs")).href);
const probePlugin = {
  name: "question-card-probe",
  configureServer(server) {
    server.middlewares.use(async (request, response, next) => {
      if (request.url !== "/question-probe") return next();
      try {
        const html = await server.transformIndexHtml("/question-probe", `
          <div id="root"></div>
          <script type="module" src="/scripts/dev/probes/QuestionCardProbe.tsx"></script>`);
        response.setHeader("Content-Type", "text/html");
        response.end(html);
      } catch (error) { next(error); }
    });
  },
};
const server = await createServer({
  root, configFile: false, appType: "custom", plugins: [probePlugin, react()],
  optimizeDeps: { noDiscovery: true, include: ["react", "react-dom/client"] },
  define: { __VERTA_BENCH__: "false" },
  resolve: { alias: { "@": path.join(root, "src") } },
  server: { host: "127.0.0.1", port: 0, hmr: false },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({ channel: "msedge", headless: true });
  const page = await browser.newPage();
  page.on("pageerror", (error) => console.error(error));
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/question-probe`);
  const option = page.getByRole("radio", { name: "A", exact: true });
  const custom = page.locator('input[type="radio"][aria-label]');
  const input = page.locator('input[type="text"]');
  const submit = page.locator('button[type="submit"]');
  await option.check();
  assert.equal(await submit.isEnabled(), true);
  await custom.click({ position: { x: 6, y: 6 } });
  await page.waitForFunction(
    () => document.querySelector('input[placeholder="自定义答案"]')?.disabled === false,
  );
  assert.equal(await option.isChecked(), false, "choosing custom must deselect the old answer");
  assert.equal(await submit.isDisabled(), true, "blank custom must not submit the previous option");
  await input.fill("My answer");
  await option.check();
  await custom.click({ position: { x: 6, y: 6 } });
  await page.waitForFunction(
    () => document.querySelector('input[placeholder="自定义答案"]')?.disabled === false,
  );
  assert.equal(await input.inputValue(), "My answer");
  await submit.click();
  await page.waitForFunction(() => window.replies.length === 1);
  assert.deepEqual(await page.evaluate(() => window.replies), [{ pick: "My answer" }]);
  await page.locator('button[type="button"]').first().click();
  await page.waitForFunction(() => window.replies.length === 2);
  assert.deepEqual(await page.evaluate(() => window.replies), [{ pick: "My answer" }, null]);
  console.log("PASS: blank custom blocks stale answer; reselect restores typed answer; skip sends null");
} finally {
  await browser?.close();
  await server.close();
}
