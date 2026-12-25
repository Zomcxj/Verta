import { spawn, execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(__dirname, "../../..");
const tauriDir = join(repoRoot, "src-tauri");

const args = process.argv.slice(2);
const keepArtifacts = args.includes("--keep-artifacts");
const timeoutArg = args.find((arg) => arg.startsWith("--timeout-ms="));
const timeoutMs = timeoutArg ? Number(timeoutArg.split("=")[1]) : 180_000;
if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) {
  console.error("Invalid --timeout-ms value");
  process.exit(2);
}

const requiredCases = process.env.VERTA_NATIVE_CHATPANE_URL ? [
  ["codex", "submit"], ["codex", "skip"], ["codex", "stale"], ["codex", "retry"],
  ["claude", "submit"], ["claude", "skip"], ["claude", "stale"], ["claude", "retry"],
  ["pi", "extension_submit"], ["pi", "extension_skip"], ["pi", "extension_stale"], ["pi", "extension_retry"],
  ["pi", "ask_submit"], ["pi", "ask_skip"], ["pi", "extension_multi"],
  ["opencode", "submit"], ["opencode", "skip"], ["opencode", "retry"],
] : [
  ["codex", "submit"],
  ["codex", "skip"],
  ["codex", "stale"],
  ["codex", "retry"],
  ["claude", "submit"],
  ["claude", "skip"],
  ["claude", "stale"],
  ["claude", "retry"],
  ["pi", "submit"],
  ["pi", "skip"],
  ["pi", "extension_submit"],
  ["pi", "extension_skip"],
  ["pi", "extension_stale"],
  ["pi", "retry"],
  ["pi", "extension_retry"],
  ["opencode", "submit"],
  ["opencode", "skip"],
  ["opencode", "retry"],
];

const harnessDir = mkdtempSync(join(tmpdir(), "verta-native-question-ipc-"));
const resultsPath = join(harnessDir, "results.json");

function killTree(pid) {
  if (!pid) return;
  if (process.platform === "win32") {
    try {
      execFileSync("taskkill", ["/PID", String(pid), "/T", "/F"], {
        stdio: "ignore",
      });
    } catch {
      // Already exited.
    }
  } else {
    try {
      process.kill(-pid, "SIGKILL");
    } catch {
      // Already exited.
    }
  }
}

let timedOut = false;
const child = spawn(
  "cargo",
  [
    "test",
    "--lib",
    "--locked",
    "-j",
    "1",
    "native_question_harness::native_question_ipc_harness",
    "--",
    "--ignored",
    "--exact",
    "--nocapture",
  ],
  {
    cwd: tauriDir,
    stdio: "inherit",
    detached: process.platform !== "win32",
    env: {
      ...process.env,
      VERTA_NATIVE_HARNESS_DIR: harnessDir,
      VERTA_NATIVE_HARNESS_RESULTS: resultsPath,
    },
  },
);

const timer = setTimeout(() => {
  timedOut = true;
  console.error(`Native question IPC harness timed out after ${timeoutMs}ms`);
  killTree(child.pid);
}, timeoutMs);

const exitCode = await new Promise((resolveExit) => {
  child.on("error", (err) => {
    console.error(`Failed to launch cargo test: ${err.message}`);
    resolveExit(1);
  });
  child.on("close", (code) => {
    resolveExit(code ?? 1);
  });
});
clearTimeout(timer);

let failure = null;
let report = null;
if (timedOut) {
  failure = `timeout after ${timeoutMs}ms`;
} else if (exitCode !== 0) {
  failure = `cargo test exited with code ${exitCode}`;
} else if (!existsSync(resultsPath)) {
  failure = "missing results.json despite exit code 0";
} else {
  try {
    report = JSON.parse(readFileSync(resultsPath, "utf8"));
  } catch (err) {
    failure = `invalid results.json: ${err.message}`;
  }
}

if (!failure) {
  const cases = Array.isArray(report?.cases) ? report.cases : [];
  const missing = requiredCases.filter(
    ([agent, action]) =>
      !cases.some((item) => item.agent === agent && item.action === action),
  );
  const failed = cases.filter(
    (item) => !item.outcomeMatched || !item.transportVerified || !item.fixtureVerified
      || !item.pendingStateVerified
      || (process.env.VERTA_NATIVE_CHATPANE_URL && !item.uiVerified)
      || (item.agent !== "opencode" && item.action.endsWith("retry") &&
        (!item.checkpointVerified || item.steps?.length !== 2 ||
          item.steps[0].ok !== false || item.steps[1].ok !== true ||
          item.checkpointEvidence?.pendingUnchanged !== true ||
          item.checkpointEvidence?.noSuccessfulTransport !== true ||
          item.checkpointEvidence?.fixtureTransportRestored !== true ||
          item.pendingCleared !== true)),
  );
  if (missing.length > 0) {
    failure = `missing required cases: ${missing.map(([a, b]) => `${a}:${b}`).join(", ")}`;
  } else if (failed.length > 0) {
    failure = `failed cases: ${failed.map((item) => `${item.agent}:${item.action}`).join(", ")}`;
  }
}

if (failure) {
  console.error(
    JSON.stringify(
      {
        ok: false,
        failure,
        artifactsDir: harnessDir,
        resultsPath,
      },
      null,
      2,
    ),
  );
  process.exitCode = 1;
} else {
  console.log(JSON.stringify({ ok: true, report }, null, 2));
  if (!keepArtifacts) {
    try {
      rmSync(harnessDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 250 });
    } catch (err) {
      console.warn(`Warning: failed to remove temp harness dir ${harnessDir}: ${err.message}`);
    }
  }
}
