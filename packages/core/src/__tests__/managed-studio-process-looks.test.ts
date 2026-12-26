import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { autoClock } from './auto-clock.js';
import { BridgeService } from '../bridge-service.js';
import { ManagedInstanceRegistry, type ManagedInstanceRegistryRecord } from '../managed-instance-registry.js';
import { StudioInstanceManager, type StudioInstanceManagerOptions } from '../studio-instance-manager.js';
import { RobloxStudioTools } from '../tools/index.js';

/**
 * How often manage_instance lists the Studio processes. On Windows each list starts PowerShell (0.6 to 2 s), so an
 * action takes one only when its answer needs it, and never two for the same fact.
 */
const EXE = 'RobloxStudioBeta.exe';
const FILE = { action: 'launch', source: 'local_file', local_place_file: '/tmp/Looks.rbxl', timeout_ms: 10_000 };

function setup(options: { retained?: boolean; alive?: boolean } = {}) {
  const registryDir = fs.mkdtempSync(path.join(os.tmpdir(), 'tessel-mcp-looks-'));
  const running = new Map<number, string>();
  const counts = { lists: 0, stops: 0 };
  let nextPid = 9_100;
  let spawned!: () => void;
  const started = new Promise<void>((resolve) => { spawned = resolve; });
  const child = () => {
    spawned();
    const pid = nextPid++;
    running.set(pid, String(pid * 100));
    return { nativePid: pid, nativeStartedAt: String(pid * 100), unref: () => {} };
  };
  const managerOptions: StudioInstanceManagerOptions = {
    registryDir,
    processAdapter: {
      currentBootId: () => 'boot-1',
      resolveStudioExe: () => EXE,
      observeStudioProcesses: () => {
        counts.lists += 1;
        return {
          status: 'ok' as const,
          observedAt: Date.now(),
          processes: [...running].map(([Id, StartTimeUtcFileTime]) => ({ Id, Name: 'RobloxStudioBeta', Path: EXE, StartTimeUtcFileTime })),
        };
      },
      stopProcess: (pid: number) => { counts.stops += 1; running.delete(pid); },
      ...(options.alive === false ? {} : { isProcessAlive: (pid: number) => running.has(pid) }),
      ...(options.retained === false ? { spawnStudio: child } : {}),
    },
    platformCapabilities: {
      hostPlatform: 'win32', isWsl: false, windowsInteropAvailable: true,
      processIdentity: { supported: true, launcher: 'windows-retained' },
    } as unknown as StudioInstanceManagerOptions['platformCapabilities'],
    windowsStudioLauncher: child,
  };
  const manager = new StudioInstanceManager(managerOptions);
  const bridge = new BridgeService();
  const tools = new RobloxStudioTools(bridge);
  (tools as unknown as { instanceManager: StudioInstanceManager }).instanceManager = manager;
  const call = async (args: Record<string, unknown>) => JSON.parse((await tools.manageInstance(args)).content[0].text) as Record<string, unknown>;
  const connect = (instanceId: string, session = instanceId) => bridge.registerInstance({
    pluginSessionId: session, physicalSessionId: session, instanceId, role: 'edit', placeId: 0,
    placeName: 'Looks.rbxl', dataModelName: 'Looks.rbxl', isRunning: false, pluginVersion: '1.0.0', pluginVariant: 'main', serverVersion: '1.0.0',
  } as Parameters<BridgeService['registerInstance']>[0]);
  /** A launch whose Studio connects as soon as it was started. */
  const launch = async () => {
    const launching = call(FILE);
    await started;
    connect('anon:looks');
    return launching;
  };
  const end = async () => {
    await tools.settled();
    await manager.dispose();
    fs.rmSync(registryDir, { recursive: true, force: true });
  };
  /** The bridge starts again: a manager that knows only the records on the disk. */
  const restart = () => {
    const next = new StudioInstanceManager(managerOptions);
    (tools as unknown as { instanceManager: StudioInstanceManager }).instanceManager = next;
    return next;
  };
  return { manager, bridge, running, counts, registryDir, call, launch, connect, restart, end };
}

/** A record as the registry keeps it, of a Studio of the one place. The registry reads them in the order of their ids. */
const recordOf = (recordId: string, pid: number, launchedAt: number, closedAt?: number): ManagedInstanceRegistryRecord => ({
  version: 1, recordId, instanceId: 'anon:looks', source: 'local_file', nativeProcessId: pid, nativeProcessStartedAt: String(pid * 100),
  exe: EXE, args: [], localPlaceFile: '/tmp/Looks.rbxl', launchedAt, state: closedAt === undefined ? 'connected' : 'exited', bootId: 'boot-1',
  ...(closedAt === undefined ? {} : { closedAt, exitedAt: closedAt }),
});

test('a look that read the registry before a close does not stop that Studio a second time', async () => {
  const registryDir = fs.mkdtempSync(path.join(os.tmpdir(), 'tessel-mcp-looks-'));
  const registry = new ManagedInstanceRegistry(registryDir);
  const running = new Set<number>();
  const stopped: number[] = [];
  const stop = (pid: number) => { stopped.push(pid); running.delete(pid); };
  const manager = new StudioInstanceManager({
    registry,
    processAdapter: {
      currentBootId: () => 'boot-1',
      resolveStudioExe: () => EXE,
      spawnStudio: () => {
        running.add(9_200);
        return { pid: 9_300, nativePid: 9_200, nativeStartedAt: '920000', unref: () => {}, authorize: () => {}, release: () => {}, abort: () => stop(9_200) };
      },
      listStudioProcesses: () => [...running].map((Id) => ({ Id, Name: 'RobloxStudioBeta', Path: EXE, StartTimeUtcFileTime: '920000' })),
      stopProcess: stop,
    },
  });
  try {
    const launched = await manager.launch({ source: 'local_file', localPlaceFile: '/tmp/Looks.rbxl', requireProcessIdentity: true });
    const listOpen = registry.listOpen.bind(registry);
    registry.listOpen = async (options) => {
      const open = await listOpen(options);
      await manager.close(launched);
      return open;
    };
    await (manager as unknown as { refreshOwnedRecords(): Promise<void> }).refreshOwnedRecords();
    expect(stopped).toEqual([9_200]);
    expect(launched.state).toBe('exited');
  } finally {
    await manager.dispose();
    fs.rmSync(registryDir, { recursive: true, force: true });
  }
});

test('a status with nothing managed lists no process', async () => {
  const studio = setup();
  try {
    expect(await studio.call({ action: 'status' })).toEqual({ managed: [], connected: [] });
    expect(await studio.call({ action: 'status', instance_id: 'place:1' })).toMatchObject({ error: 'Instance is not connected or managed.' });
    expect(studio.counts.lists).toBe(0);
  } finally {
    await studio.end();
  }
});

test('a launch through the launcher that gives the process identity lists no process before Studio starts or after it connects', async () => {
  const studio = setup();
  try {
    expect(await studio.launch()).toMatchObject({ instance_id: 'anon:looks', state: 'connected', process_running: true, message: 'Studio opened.' });
    // The one list is the wait's own look for a Studio that ended.
    expect(studio.counts.lists).toBeLessThanOrEqual(1);
  } finally {
    await studio.end();
  }
});

test('a launch that connects answers at once, also while a process list is still running', async () => {
  const studio = setup();
  try {
    const slow = studio.manager as unknown as { refresh: (record: unknown) => Promise<unknown> };
    let release!: () => void;
    const held = new Promise<void>((resolve) => { release = resolve; });
    slow.refresh = async (record) => { await held; return record; };
    const launching = studio.launch();
    let late: ReturnType<typeof setTimeout> | undefined;
    const answer = await Promise.race([launching, new Promise((resolve) => { late = setTimeout(() => resolve('waits for the list'), 30_000); })]);
    // Left running, it keeps Jest from its exit for 30 s.
    clearTimeout(late);
    release();
    expect(answer).toMatchObject({ instance_id: 'anon:looks', state: 'connected' });
  } finally {
    await studio.end();
  }
});

test('a close by instance id lists the processes once at most, stops Studio and answers without a fixed wait', async () => {
  const studio = setup();
  try {
    // The coordinator's own look every 5 s stands still from the launch on: it is not the close's.
    jest.useFakeTimers({ doNotFake: ['nextTick', 'setImmediate', 'queueMicrotask', 'setTimeout', 'clearTimeout'] });
    await studio.launch();
    studio.counts.lists = 0;
    // Timers stand still: an answer that waited for one would never come.
    jest.useFakeTimers({ doNotFake: ['nextTick', 'setImmediate', 'queueMicrotask', 'Date'] });
    expect(await studio.call({ action: 'close', instance_id: 'anon:looks' })).toMatchObject({
      close_status: 'closed', state: 'exited', process_running: false, connected: false, message: 'Studio instance closed.',
    });
    expect(studio.counts).toEqual({ lists: expect.any(Number), stops: 1 });
    expect(studio.counts.lists).toBeLessThanOrEqual(1);
    expect(studio.bridge.getPublicInstances()).toEqual([]);
  } finally {
    jest.useRealTimers();
    await studio.end();
  }
});

test('a close that fails leaves the Studio that is still open connected', async () => {
  const studio = setup();
  try {
    await studio.launch();
    jest.spyOn(studio.manager as unknown as { closeProcess(): Promise<void> }, 'closeProcess').mockRejectedValue(new Error('access denied'));
    await expect(studio.call({ action: 'close' })).rejects.toThrow('access denied');
    expect(studio.bridge.getPublicInstances()).toHaveLength(1);
  } finally {
    await studio.end();
  }
});

test('a status of a running Studio reuses the last list only while its process id is in use', async () => {
  const studio = setup();
  // The clock and the coordinator's own look every 5 s stand still: this is about the calls' lists.
  jest.useFakeTimers({ doNotFake: ['nextTick', 'setImmediate', 'queueMicrotask', 'setTimeout', 'clearTimeout'] });
  try {
    await studio.launch();
    await studio.call({ action: 'status', instance_id: 'anon:looks' });
    studio.counts.lists = 0;
    expect(await studio.call({ action: 'status', instance_id: 'anon:looks' })).toMatchObject({ process_running: true });
    expect(studio.counts.lists).toBe(0);
    // Studio ends: the kept list says it runs, and the id that is free says it does not.
    studio.running.clear();
    expect(await studio.call({ action: 'status', instance_id: 'anon:looks' })).toMatchObject({ process_running: false });
    expect(studio.counts.lists).toBe(1);
  } finally {
    jest.useRealTimers();
    await studio.end();
  }
});

test('a status that reads the last list writes no record to the disk again', async () => {
  const studio = setup();
  jest.useFakeTimers({ doNotFake: ['nextTick', 'setImmediate', 'queueMicrotask', 'setTimeout', 'clearTimeout'] });
  const writes = jest.spyOn(ManagedInstanceRegistry.prototype as unknown as { writeRecordUnlocked(record: unknown): Promise<void> }, 'writeRecordUnlocked');
  try {
    await studio.launch();
    await studio.call({ action: 'status' });
    writes.mockClear();
    expect(await studio.call({ action: 'status' })).toMatchObject({ managed: [{ process_running: true, process_observation_status: 'running' }] });
    expect(writes).not.toHaveBeenCalled();
  } finally {
    writes.mockRestore();
    jest.useRealTimers();
    await studio.end();
  }
});

test('a look that waits for the disk while its Studio closes leaves that Studio closed', async () => {
  const studio = setup();
  try {
    await studio.launch();
    const { registry } = studio.manager as unknown as { registry: ManagedInstanceRegistry };
    const record = await studio.manager.get('anon:looks');
    const lock = registry as unknown as { withLock(write: () => unknown): Promise<unknown> };
    const withLock = lock.withLock.bind(registry);
    let release!: () => void;
    const held = new Promise<void>((resolve) => { release = resolve; });
    // The look's write is the first to ask for the lock and the last to get it.
    lock.withLock = async (write) => {
      lock.withLock = withLock;
      await held;
      return withLock(write);
    };
    const look = studio.manager.refresh(record!, {
      status: 'ok', observedAt: Date.now() + 1,
      processes: [...studio.running].map(([Id, StartTimeUtcFileTime]) => ({ Id, Name: 'RobloxStudioBeta', Path: EXE, StartTimeUtcFileTime })),
    });
    expect(await studio.call({ action: 'close', instance_id: 'anon:looks' })).toMatchObject({ close_status: 'closed' });
    release();
    await look;
    expect(await registry.listOpenUnchecked()).toEqual([]);
  } finally {
    await studio.end();
  }
});

test('the look every 5 s takes one list for a launch, none while its Studio runs, and ends with the last Studio', async () => {
  const studio = setup();
  jest.useFakeTimers({ doNotFake: ['nextTick', 'setImmediate', 'queueMicrotask', 'setTimeout', 'clearTimeout'] });
  const internals = studio.manager as unknown as { coordinatorRefresh?: Promise<void>; coordinatorTimer?: unknown };
  const look = async () => {
    jest.advanceTimersByTime(5_000);
    await internals.coordinatorRefresh;
  };
  try {
    await studio.launch();
    studio.counts.lists = 0;
    for (let looks = 0; looks < 6; looks += 1) await look();
    expect(studio.counts.lists).toBe(1);
    // The looks keep that list good, so a status after them starts no process either.
    expect(await studio.call({ action: 'status', instance_id: 'anon:looks' })).toMatchObject({ process_running: true });
    expect(studio.counts.lists).toBe(1);

    // Studio ends: its id is free, and two lists in a row confirm it.
    studio.running.clear();
    await look();
    await look();
    expect(studio.counts.lists).toBe(3);
    await look();
    expect(internals.coordinatorTimer).toBeUndefined();
    await look();
    expect(studio.counts.lists).toBe(3);
  } finally {
    jest.useRealTimers();
    await studio.end();
  }
});

test('where the process id cannot be asked, every status lists the processes', async () => {
  const studio = setup({ alive: false });
  jest.useFakeTimers({ doNotFake: ['nextTick', 'setImmediate', 'queueMicrotask', 'setTimeout', 'clearTimeout'] });
  try {
    await studio.launch();
    studio.counts.lists = 0;
    await studio.call({ action: 'status', instance_id: 'anon:looks' });
    await studio.call({ action: 'status', instance_id: 'anon:looks' });
    expect(studio.counts.lists).toBe(2);
  } finally {
    jest.useRealTimers();
    await studio.end();
  }
});

test('a headless Studio that closed its place is seen to exit without a list for each look', async () => {
  autoClock();
  const studio = setup();
  try {
    const record = await studio.manager.launch({ source: 'local_file', localPlaceFile: __filename, headless: true });
    await studio.manager.attachInstanceId(record, 'anon:headless');
    studio.manager.headlessPlaceCloser = async () => {
      setTimeout(() => studio.running.clear(), 120);
      return 'Saved';
    };
    studio.counts.lists = 0;
    expect(await studio.manager.closeByInstanceId('anon:headless')).toMatchObject({ status: 'closed', saved: 'Saved' });
    expect(studio.counts.stops).toBe(0);
    expect(studio.counts.lists).toBeLessThanOrEqual(1);
  } finally {
    await studio.end();
  }
});

test('a close by launch id says what the save of a headless place said', async () => {
  const studio = setup();
  try {
    const record = await studio.manager.launch({ source: 'local_file', localPlaceFile: __filename, headless: true });
    await studio.manager.attachInstanceId(record, 'anon:headless');
    studio.manager.headlessPlaceCloser = async () => {
      studio.running.clear();
      return 'Saved';
    };
    expect(await studio.call({ action: 'close', launch_id: record.recordId })).toMatchObject({ close_status: 'closed', saved: 'Saved' });
  } finally {
    await studio.end();
  }
});

describe('a place that was opened again after Tessel closed it', () => {
  // The bridge restarts often (159 starts in one bridge.log), and a closed record stays on the disk for a day.
  test('a close by instance id after a restart closes the Studio that runs, whatever closed records share its id', async () => {
    const studio = setup();
    const now = Date.now();
    const registry = new ManagedInstanceRegistry(studio.registryDir);
    for (const record of [recordOf('a-old', 9_001, now - 3_000, now - 2_000), recordOf('b-open', 9_002, now - 1_000), recordOf('c-old', 9_003, now - 4_000, now - 3_500)]) {
      await registry.upsert(() => record);
    }
    studio.running.set(9_002, '900200');
    studio.connect('anon:looks');
    const manager = studio.restart();
    try {
      expect(await studio.call({ action: 'status', instance_id: 'anon:looks' })).toMatchObject({ launch_id: 'b-open', process_running: true, connected: true });
      expect(await studio.call({ action: 'close', instance_id: 'anon:looks' })).toMatchObject({ launch_id: 'b-open', close_status: 'closed' });
      expect([...studio.running.keys()]).toEqual([]);
      expect(await studio.call({ action: 'status', instance_id: 'anon:looks' })).toMatchObject({ launch_id: 'b-open', state: 'exited', connected: false });
    } finally {
      await manager.dispose();
      await studio.end();
    }
  });

  test('a close of the launch that ended keeps the Studio that has the place open now, and a close by instance id closes that one', async () => {
    const studio = setup();
    try {
      const launched = await studio.launch();
      await studio.call({ action: 'close', launch_id: launched.launch_id });
      expect(studio.bridge.getPublicInstances()).toEqual([]);
      // The user opens the place by hand.
      studio.connect('anon:looks', 'by-hand');

      expect(await studio.call({ action: 'close', launch_id: launched.launch_id })).toMatchObject({ close_status: 'already_closed' });
      expect(studio.bridge.getPublicInstances()).toHaveLength(1);
      expect(await studio.call({ action: 'status', instance_id: 'anon:looks' })).toMatchObject({ managed: false, state: 'connected', connected: true });

      const closeConnected = jest.spyOn(studio.manager, 'closeConnectedInstance').mockResolvedValue(undefined as never);
      expect(await studio.call({ action: 'close', instance_id: 'anon:looks' })).toMatchObject({ close_status: 'closed' });
      expect(closeConnected).toHaveBeenCalledTimes(1);
      expect(studio.bridge.getPublicInstances()).toEqual([]);
    } finally {
      await studio.end();
    }
  });

  test('a Studio that opens the place right after a close stays connected', async () => {
    autoClock();
    const studio = setup();
    try {
      const launched = await studio.launch();
      await studio.call({ action: 'close', launch_id: launched.launch_id });
      studio.connect('anon:looks', 'by-hand');
      // Past the second look for late peers of the closed Studio.
      await new Promise((resolve) => setTimeout(resolve, 700));
      expect(studio.bridge.getPublicInstances()).toHaveLength(1);
    } finally {
      await studio.end();
    }
  });
});
