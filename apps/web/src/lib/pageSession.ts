import { abortError } from "./importWaits";

/** Asks the server something for the session it was made in; throws an `AbortError` once the page is in another one. */
export type Ask = <T>(call: (signal: AbortSignal) => Promise<T>) => Promise<T>;

/**
 * Keeps apart what a page does one after the other. `next` begins a new session: the requests of the
 * one before are aborted, and an answer, an error or an end that still comes changes nothing.
 */
export function createPageSession<Action extends string>(onBusy: (underway: Action[]) => void) {
  let generation = 0;
  let requests = new AbortController();
  const underway = new Set<Action>();

  function asking(): Ask {
    const mine = generation;
    const { signal } = requests;
    return async call => {
      try {
        const answer = await call(signal);
        if (mine === generation) return answer;
      } catch (error) {
        if (mine === generation) throw error;
      }
      throw abortError();
    };
  }

  return {
    asking,
    underway: (action: Action) => underway.has(action),
    next() {
      generation += 1;
      requests.abort();
      requests = new AbortController();
      underway.clear();
      onBusy([]);
    },
    /** Does an action once at a time: a second click while it is on its way does nothing. Rejects when it fails. */
    async once<T>(action: Action, work: (ask: Ask) => Promise<T>): Promise<T | undefined> {
      if (underway.has(action)) return undefined;
      const mine = generation;
      underway.add(action);
      onBusy([...underway]);
      try {
        return await work(asking());
      } finally {
        if (mine === generation) {
          underway.delete(action);
          onBusy([...underway]);
        }
      }
    },
  };
}
