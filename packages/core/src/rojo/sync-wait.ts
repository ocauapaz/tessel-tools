export type SyncState = 'synced' | 'pending' | 'diverged';

/** Where one expected change stands in Studio: arrived, not yet, or something else is there. */
export type CheckState = 'done' | 'before' | 'other';

/**
 * How long to wait before each read when the caller names no interval: Rojo
 * usually delivers a saved file in a tenth of a second or two, so the first
 * reads come quickly and the wait settles at a quarter of a second. A fixed
 * quarter of a second found a delivery of 100 ms only 250 ms after the save.
 */
const WAIT_STEPS_MS = [40, 60, 90, 130, 190];
const WAIT_MS = 250;
/**
 * The wait before the first read. Rojo has not delivered a file in the moment
 * it was saved, so a read made at once only ever answered "not yet" and cost
 * a round trip to Studio before the first read that could say yes.
 */
const FIRST_WAIT_MS = 30;

/** The wait before read `round` (0 is the wait after the first read). */
function waitBefore(round: number, intervalMs: number | undefined): number {
  return intervalMs ?? WAIT_STEPS_MS[round] ?? WAIT_MS;
}

/**
 * Waits for Rojo to make a set of saved changes in Studio, reading every one
 * each round: synced once all have arrived. At the deadline it is diverged if
 * any shows something else instead, and pending otherwise; a set half
 * delivered is still only pending, since Rojo applies its changes in no set order.
 */
export async function waitForAll(
  readStates: () => Promise<CheckState[]>,
  options: { timeoutMs?: number; intervalMs?: number; sleep?: (ms: number) => Promise<void>; now?: () => number } = {},
): Promise<SyncState> {
  const timeoutMs = options.timeoutMs ?? 5_000;
  const sleep = options.sleep ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)));
  const now = options.now ?? Date.now;
  const deadline = now() + timeoutMs;
  if (options.intervalMs === undefined) await sleep(FIRST_WAIT_MS);
  for (let round = 0; ; round += 1) {
    const states = await readStates().catch((): CheckState[] => []);
    if (states.length > 0 && states.every((state) => state === 'done')) return 'synced';
    if (now() >= deadline) return states.includes('other') ? 'diverged' : 'pending';
    await sleep(waitBefore(round, options.intervalMs));
  }
}

/**
 * Waits for Rojo to carry a saved file into Studio, by reading the script's
 * revision until it is the new one. A revision that is neither old nor new
 * means Studio changed on its own, which is reported rather than overwritten.
 */
export async function waitForStudio(
  readRevision: () => Promise<string | undefined>,
  previous: string,
  next: string,
  options: { timeoutMs?: number; intervalMs?: number; sleep?: (ms: number) => Promise<void>; now?: () => number } = {},
): Promise<SyncState> {
  const timeoutMs = options.timeoutMs ?? 5_000;
  const sleep = options.sleep ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)));
  const now = options.now ?? Date.now;
  const deadline = now() + timeoutMs;
  if (options.intervalMs === undefined) await sleep(FIRST_WAIT_MS);
  for (let round = 0; ; round += 1) {
    const revision = await readRevision().catch(() => undefined);
    if (revision === next) return 'synced';
    if (revision !== undefined && revision !== previous) return 'diverged';
    if (now() >= deadline) return 'pending';
    await sleep(waitBefore(round, options.intervalMs));
  }
}
