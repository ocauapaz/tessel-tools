import { afterEach, jest } from '@jest/globals';

/** The turns of the event loop with nothing to do after which everybody waits for the clock. */
const QUIET_TURNS = 8;
/** With no timer to move to for this long, the clock stops holding the process: a test that waits for nothing is Jest's to end. */
const GIVE_UP_MS = 250;
/** How far one test may move its clock. A wait that grew this long ends at once here and would pass, where on real time it was seen. */
const LIMIT_MS = 15_000;
/** Node's own clock, whatever Jest puts in its place. */
const now = performance.now.bind(performance);

/** Where jest.setup.cjs looks for the wait that stands in for the one of `timers/promises`. */
const CLOCK_WAIT = Symbol.for('tessel.clock-wait');
const waits = globalThis as unknown as Record<symbol, unknown>;

/** `setTimeout` of `timers/promises` by the clock of the test. */
const clockWait = <T>(ms?: number, value?: T, options?: { signal?: AbortSignal }): Promise<T> => new Promise((resolve, reject) => {
  const signal = options?.signal;
  const abort = () => {
    clearTimeout(timer);
    reject(Object.assign(new Error('The operation was aborted', { cause: signal?.reason }), { name: 'AbortError', code: 'ABORT_ERR' }));
  };
  const timer = setTimeout(() => {
    signal?.removeEventListener('abort', abort);
    resolve(value as T);
  }, ms);
  if (signal?.aborted) abort();
  else signal?.addEventListener('abort', abort, { once: true });
});

let stop: (() => void) | undefined;
/** Gives the real clock back. Each test does it at its end by itself. */
export const endClock = (): void => stop?.();
afterEach(endClock);

/**
 * Puts Jest's timers and Date, and the wait of `timers/promises`, in place until the test ends, and moves them to the next timer each time nothing else
 * has work left. Code that waits 5 s for something that never comes ends at once, with each of
 * its waits taken, and a busy PC cannot make a timer late: they fire in the order of their times.
 *
 * Only for a test in one process with no sockets: the clock waits for files that are open, read or written, and does
 * not see that an answer from another process is on its way.
 *
 * A test that moves the clock past `limitMs` fails at its end. One whose code waits longer on purpose gives its own limit.
 */
export function autoClock(limitMs = LIMIT_MS): void {
  jest.useFakeTimers({ doNotFake: ['nextTick', 'queueMicrotask', 'setImmediate', 'clearImmediate'] });
  waits[CLOCK_WAIT] = clockWait;
  let on = true;
  const from = Date.now();
  stop = () => {
    on = false;
    stop = undefined;
    delete waits[CLOCK_WAIT];
    const waited = Date.now() - from;
    jest.useRealTimers();
    if (waited > limitMs) throw new Error(`the code of this test waited ${waited} ms on the clock, and may wait ${limitMs} ms`);
  };
  void (async () => {
    let busy = now();
    for (let quiet = 0; on; quiet += 1) {
      const hold = jest.getTimerCount() > 0 || now() - busy < GIVE_UP_MS;
      await new Promise<void>((resolve) => {
        const next = setImmediate(resolve);
        if (!hold) next.unref();
      });
      if (process.getActiveResourcesInfo().some((name) => /req/i.test(name))) quiet = -1;
      else if (on && quiet >= QUIET_TURNS && jest.getTimerCount() > 0) {
        jest.advanceTimersToNextTimer();
        quiet = -1;
      }
      if (quiet === -1) busy = now();
    }
  })();
}
