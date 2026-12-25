import { createServer } from "vite";
import react from "@vitejs/plugin-react";
import path from "node:path";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";

// Independent test-only entry: never loads the production app or its run command.
const root = path.resolve(import.meta.dirname, "../../..");
const probe = (name) => path.join(root, "scripts/dev/probes", name);
const server = await createServer({
  root, configFile: false, appType: "custom", plugins: [react(), {
    name: "native-chat-pane-question-probe",
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        if (!req.url?.startsWith("/native-question-probe")) return next();
        try {
          res.setHeader("Content-Type", "text/html");
          res.end(await server.transformIndexHtml("/native-question-probe", '<div id="root" style="height:900px"></div><script type="module" src="/scripts/dev/probes/NativeChatPaneQuestionProbe.tsx"></script>'));
        } catch (error) { next(error); }
      });
    },
  }],
  define: { __VERTA_BENCH__: "false" },
  resolve: { alias: [
    ...["core", "event", "webview"].map((part) => ({ find: `@tauri-apps/api/${part}`, replacement: probe("question-native-transport.ts") })),
    { find: "@/modules/terminal/lib/useTerminalFont", replacement: probe("question-font.ts") },
    { find: "@", replacement: path.join(root, "src") },
  ] },
  server: { host: "127.0.0.1", port: 0, hmr: false, cors: true },
});
try {
  await server.listen();
  process.env.VERTA_NATIVE_CHATPANE_URL = `http://127.0.0.1:${server.httpServer.address().port}/native-question-probe`;
  const origin = new URL(process.env.VERTA_NATIVE_CHATPANE_URL).origin;
  const html = await (await fetch(process.env.VERTA_NATIVE_CHATPANE_URL)).text();
  const htmlPath = path.join(mkdtempSync(path.join(tmpdir(), "verta-chatpane-entry-")), "index.html");
  writeFileSync(htmlPath, html.replaceAll('"/', `"${origin}/`).replaceAll("'/", `'${origin}/`));
  process.env.VERTA_NATIVE_CHATPANE_HTML = htmlPath;
  await import("./native-question-ipc.mjs");
} finally {
  delete process.env.VERTA_NATIVE_CHATPANE_URL;
  delete process.env.VERTA_NATIVE_CHATPANE_HTML;
  await server.close();
}
