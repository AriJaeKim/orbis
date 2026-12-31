/** Runs at most `max` jobs at once, in order. A job cancelled while it waits never starts. */
export function boundedQueue(max: number) {
  const waiting = new Set<() => Promise<unknown>>();
  let active = 0;
  function drain() {
    for (const job of waiting) {
      if (active >= max) return;
      waiting.delete(job);
      active++;
      void job().finally(() => {
        active--;
        drain();
      });
    }
  }
  return function enqueue<T>(run: () => Promise<T>): { promise: Promise<T>; cancel: () => void } {
    let job!: () => Promise<void>;
    const promise = new Promise<T>((resolve, reject) => {
      job = () => Promise.resolve().then(run).then(resolve, reject);
    });
    waiting.add(job);
    drain();
    return { promise, cancel: () => { waiting.delete(job); } };
  };
}
