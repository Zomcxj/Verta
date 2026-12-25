/** Pair an asynchronous watcher acquire with exactly one release. */
export function retainAsyncSubscription(
  acquire: () => Promise<void>,
  release: () => Promise<void>,
): () => void {
  let disposed = false;
  let acquired = false;
  let released = false;

  const releaseOnce = () => {
    if (released) return;
    released = true;
    void release().catch(() => undefined);
  };

  void acquire().then(() => {
    if (disposed) releaseOnce();
    else acquired = true;
  }).catch(() => undefined);

  return () => {
    disposed = true;
    if (acquired) releaseOnce();
  };
}
