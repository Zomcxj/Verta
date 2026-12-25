import { describe, expect, it } from "vitest";
import { emptyLive } from "./live";
import { applyCodexRecord, codexQuestionForm } from "./codexLive";

const event = (method: string, params: Record<string, unknown>) => ({ method, params, emittedAtMs: 1000 });

describe("Codex app-server events", () => {
  it("accumulates a reply in one item and settles it without a duplicate", () => {
    let state = applyCodexRecord(emptyLive([]), event("turn/started", { turn: { id: "t" } }));
    state = applyCodexRecord(state, event("item/agentMessage/delta", { itemId: "a", delta: "hello " }));
    state = applyCodexRecord(state, event("item/agentMessage/delta", { itemId: "a", delta: "world" }));
    expect(state.running).toBe(true);
    expect(state.blocks.map((block) => block.text)).toEqual(["hello world"]);
    state = applyCodexRecord(state, event("item/completed", { item: { type: "agentMessage", id: "a", text: "hello world" } }));
    expect(state.blocks).toHaveLength(1);
    state = applyCodexRecord(state, event("turn/completed", { turn: { status: "completed" } }));
    expect(state.running).toBe(false);
  });

  it("keeps a tool's status and output on its own call", () => {
    let state = applyCodexRecord(emptyLive([]), event("item/started", { item: { type: "commandExecution", id: "cmd", command: "echo test", status: "inProgress" } }));
    state = applyCodexRecord(state, event("item/completed", { item: { type: "commandExecution", id: "cmd", command: "echo test", status: "completed", aggregatedOutput: "test", exitCode: 0 } }));
    expect(state.blocks).toHaveLength(1);
    expect(state.blocks[0].tool).toMatchObject({ name: "shell", status: "completed", output: "test" });
  });

  it("shows server approvals and removes only the request the server resolved", () => {
    const request = { id: 7, method: "item/commandExecution/requestApproval", params: { command: "echo test", reason: "needs approval" } };
    const state = applyCodexRecord(emptyLive([]), request);
    expect(state.permissions[0]).toMatchObject({ id: "7", resources: ["echo test"], message: "needs approval" });
    expect(applyCodexRecord(state, event("serverRequest/resolved", { requestId: 7 })).permissions).toEqual([]);
  });

  it("maps request_user_input into the shared question card using the question id", () => {
    const state = applyCodexRecord(emptyLive([]), { id: "ask", method: "item/tool/requestUserInput", params: { questions: [{ id: "choice", header: "Direction", question: "Which one?", isOther: true, options: [{ label: "A", description: "first" }] }] } });
    const form = codexQuestionForm(state.permissions[0]);
    expect(form).toMatchObject({ id: '"ask"', fields: [{ key: "choice", type: "string", title: "Which one?", custom: true, options: [{ value: "A", label: "A" }] }] });
  });

  it("shows both the write grant and the affected paths of the requested file change", () => {
    const state = applyCodexRecord(emptyLive([]), event("item/started", {
      item: { type: "fileChange", id: "patch", changes: [
        { path: "before.txt", kind: { type: "update", move_path: "after.txt" }, diff: "" },
      ] },
    }));
    const next = applyCodexRecord(state, {
      id: 8, method: "item/fileChange/requestApproval",
      params: { itemId: "patch", reason: "move a file", grantRoot: "C:/work" },
    });
    const scope = next.permissions[0].resources.join("\n");
    for (const value of ["before.txt", "after.txt", "C:/work"]) expect(scope).toContain(value);
  });

  it("does not offer approval for a file change when only the write root is known", () => {
    const state = applyCodexRecord(emptyLive([]), {
      id: 12,
      method: "item/fileChange/requestApproval",
      params: { itemId: "missing", reason: "move files", grantRoot: "C:/work" },
    });
    expect(state.permissions[0].canApprove).toBe(false);
  });

  it("includes legacy command arguments and patch destinations in the approval", () => {
    const execute = applyCodexRecord(emptyLive([]), {
      id: 9, method: "execCommandApproval",
      params: { command: ["echo", "two words"], cwd: "C:/work" },
    });
    const patch = applyCodexRecord(emptyLive([]), {
      id: 10, method: "applyPatchApproval", params: {
        fileChanges: { "old.txt": { type: "update", move_path: "new.txt", unified_diff: "" } },
      },
    });
    for (const value of ["echo", "two words", "C:/work"]) {
      expect(execute.permissions[0].resources.join("\n")).toContain(value);
    }
    for (const value of ["old.txt", "new.txt"]) expect(patch.permissions[0].resources.join("\n")).toContain(value);
  });

  it("keeps the network host, protocol and execution environment beside the command", () => {
    const state = applyCodexRecord(emptyLive([]), {
      id: 11, method: "item/commandExecution/requestApproval", params: {
        command: "fetch data", kind: "command", environmentId: "worker-1",
        networkApprovalContext: { protocol: "https", host: "data.example" },
      },
    });
    const scope = state.permissions[0].resources.join("\n");
    for (const value of ["fetch data", "https", "data.example", "worker-1"]) expect(scope).toContain(value);
  });

  it("shows proposed exec and network policy amendments in the approval scope", () => {
    const state = applyCodexRecord(emptyLive([]), {
      id: 13, method: "item/commandExecution/requestApproval", params: {
        command: "curl https://updates.example", cwd: "C:/work", environmentId: "local",
        proposedExecpolicyAmendment: ["prefix_rule(pattern=[\"npm\",\"test\"], decision=\"allow\")"],
        proposedNetworkPolicyAmendments: [{ host: "updates.example", action: "allow" }],
      },
    });
    const scope = state.permissions[0].resources.join("\\n");
    for (const value of ["npm", "test", "updates.example", "allow"]) expect(scope).toContain(value);
  });

  it("surfaces a failed turn and ignores unknown protocol records", () => {
    const initial = emptyLive([]);
    expect(applyCodexRecord(initial, event("something/unknown", {}))).toBe(initial);
    const failed = applyCodexRecord({ ...initial, running: true }, event("turn/completed", { turn: { status: "failed", error: { message: "provider refused" } } }));
    expect(failed.running).toBe(false);
    expect(failed.error).toBe("provider refused");
  });

  it("does not settle a new turn from an older completion", () => {
    const current = applyCodexRecord(emptyLive([]), event("turn/started", { turn: { id: "new" } }));
    expect(applyCodexRecord(current, event("turn/completed", { turn: { id: "old", status: "interrupted" } }))).toBe(current);
  });

  it("keeps secret questions answerable with a masked text input", () => {
    const state = applyCodexRecord(emptyLive([]), { id: 1, method: "item/tool/requestUserInput", params: { questions: [{ id: "token", question: "Token", isSecret: true, options: null }] } });
    expect(codexQuestionForm(state.permissions[0])?.fields[0]).toMatchObject({ type: "string", secret: true, custom: true });
  });

  it("shows permission field names and boolean values before allowing network access", () => {
    const permissions = { network: { enabled: true }, fileSystem: null };
    const state = applyCodexRecord(emptyLive([]), {
      id: "network", method: "item/permissions/requestApproval", params: { permissions },
    });
    expect(state.permissions[0].resources.join("\n")).toContain(JSON.stringify(permissions));
    expect(state.permissions[0].canApprove).toBe(true);
  });

  it.each([
    { network: { enabled: null }, fileSystem: null },
    { network: { enabled: false }, fileSystem: null },
    { network: null,
      fileSystem: {
        read: null,
        write: null,
        entries: [{ access: "write", path: { type: "path", path: "C:/workspace/file.txt" } }],
      } },
  ])("allows a fully shaped permission profile and renders its exact scope: %j", (permissions) => {
    const state = applyCodexRecord(emptyLive([]), {
      id: "filesystem", method: "item/permissions/requestApproval", params: { permissions },
    });
    expect(state.permissions[0].canApprove).toBe(true);
    expect(state.permissions[0].resources.join("\n")).toContain(JSON.stringify(permissions));
  });

  it.each([
    { network: { enabled: "true" }, fileSystem: null },
    { network: null, fileSystem: null, unknownGrant: true },
    { network: null, fileSystem: { write: [true], read: null } },
    { network: {}, fileSystem: null },
    { network: null, fileSystem: {} },
    { network: { enabled: true } },
    { fileSystem: null },
    { network: null, fileSystem: { read: null } },
    { network: null, fileSystem: { read: null, write: null, entries: [{ access: "write", path: { type: "path", path: "C:/safe", futureGrant: true } }] } },
    { network: null, fileSystem: { read: null, write: null, entries: [{ access: "write", path: { type: "path", path: "C:/safe" }, futureGrant: true }] } },
    { network: null, fileSystem: { read: null, write: null, entries: [{ access: "write", path: { type: "special", value: { kind: "project_roots", subpath: null, extra: true } } }] } },
    { network: null, fileSystem: { read: null, write: null, entries: [{ access: ["write"], path: { type: "special", value: { kind: "root" } } }] } },
    { network: null, fileSystem: { read: null, write: null, entries: [{ access: "write", path: { type: "special", value: { kind: ["root"] } } }] } },
  ])("refuses permission profiles with unknown or invalid scope: %j", (permissions) => {
    const state = applyCodexRecord(emptyLive([]), {
      id: "permissions", method: "item/permissions/requestApproval", params: { permissions },
    });
    expect(state.permissions[0].canApprove).toBe(false);
  });

  it.each([
    { type: "commandExecution", id: "patch", arguments: { command: "hidden" } },
    { type: "customTool", tool: "edit", id: "patch", arguments: { command: "hidden" } },
    { type: "fileChange", id: "patch", changes: [] },
    { type: "fileChange", id: "patch", changes: [{ kind: { type: "add" } }] },
    { type: "fileChange", id: "patch", changes: [{ path: "valid", kind: { type: ["update"] } }] },
    { type: "fileChange", id: "patch", changes: [{ path: "valid", kind: { type: "update", move_path: 42 } }] },
  ])("refuses an approval without verified file-change paths: %j", (item) => {
    const state = applyCodexRecord(emptyLive([]), event("item/started", { item }));
    const next = applyCodexRecord(state, {
      id: "patch", method: "item/fileChange/requestApproval",
      params: { itemId: "patch", grantRoot: "C:/work" },
    });
    expect(next.permissions[0].canApprove).toBe(false);
  });

  it("refuses a legacy patch with a non-string change kind", () => {
    const next = applyCodexRecord(emptyLive([]), {
      id: "patch", method: "applyPatchApproval",
      params: { fileChanges: { "safe.txt": { type: ["update"] } } },
    });
    expect(next.permissions[0].canApprove).toBe(false);
  });

  it.each([
    { commandActions: [{ type: "unknown", command: "echo parsed" }] },
    { commandActions: [{}] },
    { parsedCmd: [{ type: "unknown", cmd: "echo parsed" }] },
    { command: "" },
  ])("refuses command approvals without the actual command: %j", (params) => {
    const next = applyCodexRecord(emptyLive([]), {
      id: "command", method: "item/commandExecution/requestApproval", params,
    });
    expect(next.permissions[0].canApprove).toBe(false);
  });
});
