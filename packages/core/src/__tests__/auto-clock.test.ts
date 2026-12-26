import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { setTimeout as promised } from 'timers/promises';
import { expect, test } from '@jest/globals';
import { autoClock, endClock } from './auto-clock.js';

const real = setTimeout;
const pause = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

test('a wait of an hour ends at once, a longer one never before it, and a file being written holds the clock', async () => {
  const folder = fs.mkdtempSync(path.join(os.tmpdir(), 'tessel-clock-'));
  const file = path.join(folder, 'a.txt');
  autoClock(4_000_000);
  try {
    const from = Date.now();
    const order: string[] = [];
    const work = async () => {
      for (let step = 0; step < 20; step += 1) await fs.promises.writeFile(file, 'x'.repeat(100_000));
      order.push('files');
    };
    await Promise.all([work(), pause(3_600_001).then(() => order.push('more')), pause(3_600_000).then(() => order.push('hour'))]);
    expect(order).toEqual(['files', 'hour', 'more']);
    expect(Date.now() - from).toBe(3_600_001);
  } finally {
    fs.rmSync(folder, { recursive: true, force: true });
  }
});

test('a wait of timers/promises goes by the same clock, and ends when its signal aborts', async () => {
  autoClock();
  let beats = 0;
  const beat = setInterval(() => { beats += 1; }, 5_000);
  const from = Date.now();
  await promised(50);
  expect({ beats, passed: Date.now() - from }).toEqual({ beats: 0, passed: 50 });
  const stopped = new AbortController();
  const wait = promised(3_600_000, undefined, { signal: stopped.signal });
  stopped.abort();
  await expect(wait).rejects.toMatchObject({ name: 'AbortError' });
  expect(await promised(5_000, 'done')).toBe('done');
  expect(beats).toBe(1);
  clearInterval(beat);
});

test('a test whose code waits longer than the clock may move fails at its end', async () => {
  autoClock();
  await pause(15_001);
  expect(endClock).toThrow('waited 15001 ms');
});

test('the end of the test before gave the real clock back', async () => {
  expect(setTimeout).toBe(real);
  let fired = false;
  setTimeout(() => { fired = true; }, 5);
  while (!fired) await new Promise<void>((resolve) => { setImmediate(resolve); });
  const from = performance.now();
  await promised(20);
  expect(performance.now() - from).toBeGreaterThan(15);
});
