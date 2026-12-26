import { createElement } from "react";
import { renderToString } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { PermissionRequest } from "@/lib/native";
import { PermissionCards } from "./PermissionCards";

function request(over: Partial<PermissionRequest> = {}): PermissionRequest {
  return {
    id: "req-1",
    action: "bash",
    resources: ["pnpm test"],
    message: null,
    input: null,
    ...over,
  };
}

function buttons(html: string): number {
  return html.match(/<button/g)?.length ?? 0;
}

describe("what the agent is waiting for", () => {
  it("draws nothing while nothing is pending", () => {
    const out = renderToString(
      createElement(PermissionCards, {
        requests: [],
        answers: "three",
        onReply: vi.fn(async () => undefined),
      }),
    );
    expect(out).toBe("");
  });

  it("says what would be done, and names every resource it would touch", () => {
    const out = renderToString(
      createElement(PermissionCards, {
        requests: [
          request({ resources: ["/repo/a.ts", "/repo/b.ts"], message: "writes two files" }),
        ],
        answers: "three",
        onReply: vi.fn(async () => undefined),
      }),
    );
    expect(out).toContain("data-chat-permission");
    expect(out).toContain("bash");
    expect(out).toContain("/repo/a.ts · /repo/b.ts");
    expect(out).toContain("writes two files");
  });

  it("offers the answers the tool's protocol has, not one more", () => {
    // claude's control response carries allow/deny only: an "and every one after this" would mean
    // writing the reader's own settings file.
    const three = renderToString(
      createElement(PermissionCards, {
        requests: [request()],
        answers: "three",
        onReply: vi.fn(async () => undefined),
      }),
    );
    const two = renderToString(
      createElement(PermissionCards, {
        requests: [request()],
        answers: "two",
        onReply: vi.fn(async () => undefined),
      }),
    );
    expect(buttons(three)).toBe(3);
    expect(buttons(two)).toBe(2);
  });

  it("keeps only the refusal when the request carries no verified scope to approve", () => {
    // A scope that could not be validated stays reject-only rather than being coerced into a grant.
    const out = renderToString(
      createElement(PermissionCards, {
        requests: [request({ canApprove: false })],
        answers: "three",
        onReply: vi.fn(async () => undefined),
      }),
    );
    expect(buttons(out)).toBe(1);
  });

  it("draws one card per request", () => {
    const out = renderToString(
      createElement(PermissionCards, {
        requests: [request({ id: "a" }), request({ id: "b" })],
        answers: "three",
        onReply: vi.fn(async () => undefined),
      }),
    );
    expect(out.match(/data-chat-permission/g)?.length).toBe(2);
    expect(buttons(out)).toBe(6);
  });
});
