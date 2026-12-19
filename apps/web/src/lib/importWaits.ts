import { ApiError } from "./api";

/** How long the page waits when a request to Kanbrix fails, and when it gives up. */

/** The waits after the first to the fifth failure in a row; the sixth ends it. */
const BACKOFF_SECONDS = [2, 4, 8, 16, 30];
export const MAX_FAILURES = BACKOFF_SECONDS.length + 1;
/** What the server says without a `Retry-After`; it is doubled while it repeats. */
const RATE_LIMIT_DEFAULT_SECONDS = 2;
const RATE_LIMIT_MAX_SECONDS = 60;
/** The waits of a lane that hears `busy` again and again; the last one repeats. */
const BUSY_SECONDS = [1, 2, 4, 5];
/** A timer of the browser that is longer than this fires at once. */
const MAX_TIMER_MS = 2 ** 31 - 1;

export const NO_ANSWER = "The server could not be reached or did not answer, several times in a row.";

const pick = (list: number[], count: number) => list[Math.min(Math.max(count, 1), list.length) - 1];

/** The wait after the `count`-th failure in a row. */
export const backoffSeconds = (count: number) => pick(BACKOFF_SECONDS, count);

/** The wait after the `count`-th `busy` in a row, never shorter than what the server asks for. */
export const busySeconds = (count: number, asked: number) => Math.max(asked, pick(BUSY_SECONDS, count));

/** The wait after the `count`-th rate limit in a row: what was asked for, or the default, doubled. */
export function rateLimitSeconds(count: number, asked: number | undefined) {
  if (asked !== undefined && asked > RATE_LIMIT_DEFAULT_SECONDS) return asked;
  return Math.min(RATE_LIMIT_MAX_SECONDS, RATE_LIMIT_DEFAULT_SECONDS * 2 ** (Math.max(count, 1) - 1));
}

export const abortError = () => new DOMException("The import was stopped", "AbortError");
export const isAbort = (error: unknown) => error instanceof DOMException && error.name === "AbortError";

/** No answer, or none that says what happened: the server may have done the work all the same. */
export const isUnanswered = (error: unknown) =>
  error instanceof ApiError ? error.status >= 500 || error.status === 408 : !isAbort(error);

/** An error of the page itself, with a text for people. */
export class PlainError extends Error {}

/** What an error says to a person. Without an answer of the server, its text is the browser's: not for people. */
export const reasonOf = (error: unknown) =>
  error instanceof PlainError || (error instanceof ApiError && !isUnanswered(error))
    ? error.message
    : "The server could not be reached or did not answer.";

/** Resolves after `ms`, or as soon as the signal aborts; the timer is cleared either way. */
export function pause(ms: number, signal: AbortSignal, sleep?: (ms: number) => Promise<void>): Promise<void> {
  return new Promise<void>(resolve => {
    if (signal.aborted) return resolve();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const done = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", done);
      resolve();
    };
    signal.addEventListener("abort", done, { once: true });
    if (sleep) void sleep(ms).then(done, done);
    else timer = setTimeout(done, Math.min(ms, MAX_TIMER_MS));
  });
}

/** Asks until there is an answer, with the waits and the limit of a step. For requests that change nothing. */
export async function askAgain<T>(ask: () => Promise<T>, signal: AbortSignal): Promise<T> {
  let failures = 0;
  let rateLimits = 0;
  for (;;) {
    if (signal.aborted) throw abortError();
    let seconds: number;
    try {
      return await ask();
    } catch (error) {
      if (signal.aborted) throw abortError();
      if (error instanceof ApiError && error.status === 429) {
        rateLimits += 1;
        seconds = rateLimitSeconds(rateLimits, error.retryAfterSeconds);
      } else if (isUnanswered(error)) {
        failures += 1;
        if (failures >= MAX_FAILURES) throw new PlainError(NO_ANSWER);
        seconds = backoffSeconds(failures);
      } else throw error;
    }
    await pause(seconds * 1000, signal);
  }
}
