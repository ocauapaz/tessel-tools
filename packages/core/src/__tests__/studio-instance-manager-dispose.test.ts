import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';

import { StudioInstanceManager } from '../studio-instance-manager.js';

test('a disposed manager stops refreshing its records', async () => {
  const registryDir = fs.mkdtempSync(path.join(os.tmpdir(), 'tessel-mcp-registry-'));
  let snapshots = 0;
  const processAdapter = {
    currentBootId: () => 'boot-1',
    resolveStudioExe: () => 'RobloxStudioBeta.exe',
    spawnStudio: () => ({ pid: 7001, nativePid: 7001, nativeStartedAt: '700100', unref: () => {} }),
    observeStudioProcesses: () => {
      snapshots += 1;
      return { status: 'ok' as const, observedAt: Date.now(), processes: [{ Id: 7001, Name: 'RobloxStudioBeta', Path: 'RobloxStudioBeta.exe', StartTimeUtcFileTime: '700100' }] };
    },
    stopProcess: () => {},
  };
  jest.useFakeTimers({ doNotFake: ['nextTick', 'setImmediate', 'queueMicrotask'] });
  try {
    const manager = new StudioInstanceManager({ registryDir, processAdapter });
    await manager.launch({ source: 'local_file', localPlaceFile: '/tmp/dispose.rbxl' });
    await manager.dispose();
    snapshots = 0;
    await jest.advanceTimersByTimeAsync(20_000);
    expect(snapshots).toBe(0);
  } finally {
    jest.useRealTimers();
    fs.rmSync(registryDir, { recursive: true, force: true });
  }
});
