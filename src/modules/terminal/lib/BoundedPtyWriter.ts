const MAX_PENDING_INPUT_BYTES = 256 * 1024;
/** Headroom over the queue limit kept for keystrokes and Ctrl+C behind a blocked paste. */
const INTERACTIVE_HEADROOM_BYTES = 8 * 1024;
const MAX_WRITE_BATCH_BYTES = 64 * 1024;

type PtyWriter = { write(bytes: Uint8Array): Promise<void> };

/**
 * Queues what the terminal hands the PTY and writes it in bounded batches.
 *
 * A paste or a large agent reply arrives as one `Uint8Array`; written whole it
 * can exceed what the PTY accepts in one call, so it is cut into
 * `MAX_WRITE_BATCH_BYTES` pieces. The pieces stay in order, and the bytes a
 * write still has in flight count toward `MAX_PENDING_INPUT_BYTES` - without
 * that the queue could take another 256 KiB while the first 256 KiB was still
 * being written.
 */
export class BoundedPtyWriter {
  private readonly queue: Uint8Array[] = [];
  private pty: PtyWriter | null = null;
  private flushing = false;
  private disposed = false;
  private queuedBytes = 0;
  private inFlightBytes = 0;

  constructor(private readonly onError: (error: unknown) => void) {}

  get pendingBytes(): number {
    return this.queuedBytes + this.inFlightBytes;
  }

  attach(pty: PtyWriter): void {
    if (this.disposed) return;
    this.pty = pty;
    void this.flush();
  }

  detach(): void {
    this.pty = null;
  }

  clear(): void {
    this.queue.length = 0;
    this.queuedBytes = 0;
  }

  enqueue(bytes: Uint8Array, interactive = false): boolean {
    if (this.disposed || bytes.byteLength === 0) return false;
    const limit =
      MAX_PENDING_INPUT_BYTES + (interactive ? INTERACTIVE_HEADROOM_BYTES : 0);
    if (this.pendingBytes + bytes.byteLength > limit) {
      this.onError(new Error("Terminal input queue is full"));
      return false;
    }
    if (bytes.byteLength <= MAX_WRITE_BATCH_BYTES) {
      this.queue.push(bytes);
    } else {
      for (
        let offset = 0;
        offset < bytes.byteLength;
        offset += MAX_WRITE_BATCH_BYTES
      )
        this.queue.push(bytes.subarray(offset, offset + MAX_WRITE_BATCH_BYTES));
    }
    this.queuedBytes += bytes.byteLength;
    void this.flush();
    return true;
  }

  dispose(): void {
    this.disposed = true;
    this.pty = null;
    this.queue.length = 0;
    this.queuedBytes = 0;
  }

  private async flush(): Promise<void> {
    if (this.flushing || this.disposed || !this.pty) return;
    this.flushing = true;
    try {
      while (!this.disposed && this.pty && this.queue.length > 0) {
        const pty = this.pty;
        const batch = this.takeBatch();
        this.inFlightBytes = batch.byteLength;
        try {
          await pty.write(batch);
        } catch (error) {
          this.onError(error);
          return;
        } finally {
          this.inFlightBytes = 0;
        }
      }
    } finally {
      this.flushing = false;
      if (!this.disposed && this.pty && this.queue.length > 0) {
        queueMicrotask(() => void this.flush());
      }
    }
  }

  private takeBatch(): Uint8Array {
    let length = 0;
    let count = 0;
    while (count < this.queue.length) {
      const nextLength = this.queue[count].byteLength;
      if (count > 0 && length + nextLength > MAX_WRITE_BATCH_BYTES) break;
      length += nextLength;
      count += 1;
      if (length >= MAX_WRITE_BATCH_BYTES) break;
    }

    if (count === 1) {
      const single = this.queue.shift();
      if (!single) return new Uint8Array(0);
      this.queuedBytes -= single.byteLength;
      return single;
    }
    const batch = new Uint8Array(length);
    let offset = 0;
    for (let index = 0; index < count; index += 1) {
      const chunk = this.queue[index];
      batch.set(chunk, offset);
      offset += chunk.byteLength;
    }
    this.queue.splice(0, count);
    this.queuedBytes -= length;
    return batch;
  }
}
