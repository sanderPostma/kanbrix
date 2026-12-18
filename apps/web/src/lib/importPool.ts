import { ApiError } from "./api";

const DEFAULT_WAIT_SECONDS = 2;
const MIN_WAIT_SECONDS = 1;
const MAX_WAIT_SECONDS = 60;
const DEFAULT_MAX_RETRIES = 5;

export type PoolOptions = {
  /** Replaceable in tests so retries do not really wait. */
  sleep?: (ms: number) => Promise<void>;
  /** How many times a rate-limited (HTTP 429) request is retried. */
  maxRetries?: number;
  /** Stops the work: no new request, no new retry wait, the wait in progress ends. */
  signal?: AbortSignal;
};

export function abortError() {
  return new DOMException("Copying was stopped", "AbortError");
}

function throwIfAborted(signal?: AbortSignal) {
  if (signal?.aborted) throw abortError();
}

/** Resolves when `wait` does, or rejects as soon as the signal is aborted. */
function abortable(wait: Promise<void>, signal?: AbortSignal): Promise<void> {
  if (!signal) return wait;
  return new Promise<void>((resolve, reject) => {
    const onAbort = () => reject(abortError());
    if (signal.aborted) return onAbort();
    signal.addEventListener("abort", onAbort, { once: true });
    wait.then(resolve, reject).finally(() => signal.removeEventListener("abort", onAbort));
  });
}

const realSleep = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms));

function asError(value: unknown): Error {
  return value instanceof Error ? value : new Error(String(value));
}

/**
 * Runs `request`, and retries it when it fails with a rate-limit (HTTP 429)
 * `ApiError`: after the server's `Retry-After` (kept within 1 to 60 s, default
 * 2 s doubling per retry), at most `maxRetries` times. Any other error, or a 429
 * that outlasts the retries, is thrown. Wrap each request on its own so a slow
 * request never repeats the ones that already succeeded.
 */
export async function retryRateLimited<T>(request: () => Promise<T>, options: PoolOptions = {}): Promise<T> {
  const sleep = options.sleep ?? realSleep;
  const maxRetries = options.maxRetries ?? DEFAULT_MAX_RETRIES;
  for (let attempt = 0; ; attempt += 1) {
    throwIfAborted(options.signal);
    try {
      return await request();
    } catch (err) {
      throwIfAborted(options.signal);
      if (!(err instanceof ApiError) || err.status !== 429 || attempt >= maxRetries) throw err;
      // A server value is kept within 1..60 s so `Retry-After: 0` cannot burn
      // through every retry at once.
      const seconds = err.retryAfterSeconds ?? DEFAULT_WAIT_SECONDS * 2 ** attempt;
      await abortable(sleep(Math.min(Math.max(seconds, MIN_WAIT_SECONDS), MAX_WAIT_SECONDS) * 1000), options.signal);
    }
  }
}

/**
 * Runs `worker` for every item with at most `limit` running at once and reports
 * progress. An error is collected and returned (in item order) instead of
 * thrown, so one bad item never stops the rest. Retrying is up to the worker
 * (see `retryRateLimited`). Once `signal` is aborted no further item is started.
 */
export async function runPool<T>(
  items: T[],
  limit: number,
  worker: (item: T) => Promise<void>,
  onProgress: (done: number, total: number) => void,
  signal?: AbortSignal,
): Promise<{ item: T; error: Error }[]> {
  const total = items.length;
  const failures: { index: number; item: T; error: Error }[] = [];
  let next = 0;
  let done = 0;
  onProgress(0, total);

  async function lane() {
    while (next < total && !signal?.aborted) {
      const index = next;
      next += 1;
      try {
        await worker(items[index]);
      } catch (err) {
        failures.push({ index, item: items[index], error: asError(err) });
      }
      done += 1;
      onProgress(done, total);
    }
  }

  await Promise.all(Array.from({ length: Math.min(Math.max(limit, 1), total) }, lane));
  return failures.sort((a, b) => a.index - b.index).map(({ item, error }) => ({ item, error }));
}
