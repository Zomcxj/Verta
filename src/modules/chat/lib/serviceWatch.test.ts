import { describe, expect, it } from "vitest";
import { retainAsyncSubscription } from "./serviceWatch";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((settle) => { resolve = settle; });
  return { promise, resolve };
}

describe("async service watcher lifetime", () => {
  it("releases after an in-flight acquire completes", async () => {
    const acquire = deferred<void>();
    let released = 0;
    const release = () => {
      released += 1;
      return Promise.resolve();
    };

    const dispose = retainAsyncSubscription(() => acquire.promise, release);
    dispose();
    expect(released).toBe(0);

    acquire.resolve();
    await acquire.promise;
    await Promise.resolve();
    expect(released).toBe(1);
  });

  it("releases an acquired watcher once", async () => {
    let released = 0;
    const dispose = retainAsyncSubscription(
      () => Promise.resolve(),
      () => {
        released += 1;
        return Promise.resolve();
      },
    );
    await Promise.resolve();
    dispose();
    dispose();
    expect(released).toBe(1);
  });
});
