import { describe, expect, it, vi } from "vitest";
import { BoundedPtyWriter } from "./BoundedPtyWriter";

describe("BoundedPtyWriter", () => {
  it("counts an in-flight write toward the pending input limit", async () => {
    let finish = () => {};
    const write = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        }),
    );
    const writer = new BoundedPtyWriter(vi.fn());
    try {
      writer.attach({ write });
      expect(writer.enqueue(new Uint8Array(256 * 1024))).toBe(true);
      expect(write).toHaveBeenCalledOnce();
      expect(writer.pendingBytes).toBe(256 * 1024);
      expect(writer.enqueue(Uint8Array.of(1))).toBe(false);
      finish();
      await vi.waitFor(() => expect(write).toHaveBeenCalledTimes(2));
      expect(writer.pendingBytes).toBe(192 * 1024);
      expect(writer.enqueue(Uint8Array.of(1))).toBe(true);
    } finally {
      writer.dispose();
      finish();
    }
  });

  it("reserves bounded space for keystrokes and Ctrl+C behind a blocked paste", async () => {
    let release = () => {};
    let blocked = true;
    const write = vi.fn((_bytes: Uint8Array) => {
      if (!blocked) return Promise.resolve();
      blocked = false;
      return new Promise<void>((resolve) => {
        release = resolve;
      });
    });
    const onError = vi.fn();
    const writer = new BoundedPtyWriter(onError);
    try {
      writer.attach({ write });
      expect(writer.enqueue(new Uint8Array(256 * 1024))).toBe(true);
      expect(writer.enqueue(new Uint8Array(128).fill(65), true)).toBe(true);
      expect(writer.enqueue(Uint8Array.of(3), true)).toBe(true);
      expect(writer.enqueue(new Uint8Array(8 * 1024), true)).toBe(false);
      expect(onError).toHaveBeenCalledOnce();

      release();
      await vi.waitFor(() => expect(writer.pendingBytes).toBe(0));
      const written = Buffer.concat(
        write.mock.calls.map(([bytes]) => Buffer.from(bytes)),
      );
      expect(written.length).toBe(256 * 1024 + 128 + 1);
      // The keystroke and Ctrl+C reach the PTY in order after the paste.
      expect(Array.from(written.subarray(-129, -1))).toEqual(
        new Array(128).fill(65),
      );
      expect(written[written.length - 1]).toBe(3);
    } finally {
      writer.dispose();
      release();
    }
  });

  it("splits a large paste into bounded writes without reordering bytes", async () => {
    const maxBatch = 64 * 1024;
    const paste = Uint8Array.from(
      { length: maxBatch * 2 + 13 },
      (_, i) => i % 251,
    );
    const tail = Uint8Array.of(13, 10);
    const write = vi.fn(async (_bytes: Uint8Array) => {});
    const onError = vi.fn();
    const writer = new BoundedPtyWriter(onError);
    try {
      expect(writer.enqueue(paste)).toBe(true);
      expect(writer.enqueue(tail)).toBe(true);
      writer.attach({ write });
      await vi.waitFor(() => expect(write).toHaveBeenCalledTimes(3));
      const chunks = write.mock.calls.map(([bytes]) => bytes);
      expect(chunks.map((bytes) => bytes.length)).toEqual([
        maxBatch,
        maxBatch,
        15,
      ]);
      expect(Buffer.concat(chunks).equals(Buffer.concat([paste, tail]))).toBe(
        true,
      );
      expect(writer.pendingBytes).toBe(0);
      expect(onError).not.toHaveBeenCalled();
    } finally {
      writer.dispose();
    }
  });

  it("drops everything queued after dispose and reports a write failure once", async () => {
    const error = new Error("pty closed");
    const onError = vi.fn();
    const write = vi.fn(async () => {
      throw error;
    });
    const writer = new BoundedPtyWriter(onError);
    writer.attach({ write });
    expect(writer.enqueue(Uint8Array.of(1, 2, 3))).toBe(true);
    await vi.waitFor(() => expect(onError).toHaveBeenCalledWith(error));
    expect(onError).toHaveBeenCalledOnce();
    writer.dispose();
    expect(writer.enqueue(Uint8Array.of(4))).toBe(false);
    expect(writer.pendingBytes).toBe(0);
  });
});
