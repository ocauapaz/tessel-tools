import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { headlessPlaceGone, headlessPlaceGoneByLog, headlessSessionByLog, StudioInstanceManager } from '../studio-instance-manager.js';

/** The lines of a headless Studio that Roblox took out of Team Create for a Studio with a window (2026-12-30). */
const KICKED = [
  '2026-12-30T22:53:50.000Z,16.0,2d68,6,Info [FLog::HeadlessMcp] Opened place 104135543226346 in headless session 7EAC64A5',
  '2026-12-30T23:29:32.983Z,2158.9,2d68,6,Warning [FLog::HeadlessMcp] Headless session 7EAC64A5 lost its Team Create server (276): This game has been disconnected',
  '2026-12-30T23:29:40.664Z,2166.6,2d68,6,Info [FLog::HeadlessMcp] Headless session 7EAC64A5 kept its edits in C:/AutoSaves/place_104135543226346.rbxl',
  "2026-12-30T23:29:43.964Z,2169.9,28dc,6,Info [FLog::HeadlessMcp] Closed the headless session's place from place 104135543226346: DataModel released 0.01 s after teardown",
].join('\r\n');

describe('a headless Studio that closed its own place', () => {
  it('is known by its log, with the recovery file', () => {
    expect(headlessPlaceGone(KICKED, { placeId: 104135543226346 })).toEqual({ placeGone: true, recoveryFile: 'C:/AutoSaves/place_104135543226346.rbxl' });
  });

  it('proves nothing for another place, an open place, or one opened again', () => {
    expect(headlessPlaceGone(KICKED, { placeId: 10413554322634 })).toBeUndefined();
    expect(headlessPlaceGone(KICKED.split('\r\n').slice(0, 3).join('\n'), { placeId: 104135543226346 })).toBeUndefined();
    expect(headlessPlaceGone(`${KICKED}\n${KICKED.split('\r\n')[0]}`, { placeId: 104135543226346 })).toBeUndefined();
    expect(headlessPlaceGone(KICKED, {})).toBeUndefined();
  });

  it('is looked for only in the logs begun right after its launch', async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'studio-logs-'));
    try {
      const file = 'C:\\Places\\Game.rbxl';
      const args = ['-localPlaceFile', file, '--headless'];
      fs.writeFileSync(path.join(dir, '0.752.612.7521766_20261230T225333Z_Studio_385AB_last.log'), `Command line:\r\nC:\\Studio\\RobloxStudioBeta.exe ${args.join(' ')}\r\n` + "[FLog::HeadlessMcp] Closed the headless session's place from C:\\places\\game.rbxl: DataModel released");
      const launchedAt = Date.UTC(2026, 11, 30, 22, 53, 33, 400);
      expect(await headlessPlaceGoneByLog({ args, launchedAt, localPlaceFile: file }, dir)).toEqual({ placeGone: true });
      expect(await headlessPlaceGoneByLog({ args, launchedAt: launchedAt - 60_000, localPlaceFile: file }, dir)).toBeUndefined();
      expect(await headlessPlaceGoneByLog({ args, launchedAt: launchedAt + 60_000, localPlaceFile: file }, dir)).toBeUndefined();
      expect(await headlessPlaceGoneByLog({ args, launchedAt, localPlaceFile: file }, path.join(dir, 'missing'))).toBeUndefined();
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe('the session of a launched headless Studio', () => {
  let dir: string;
  beforeEach(() => { dir = fs.mkdtempSync(path.join(os.tmpdir(), 'studio-logs-')); });
  afterEach(() => { fs.rmSync(dir, { recursive: true, force: true }); });

  const began = Date.UTC(2026, 11, 30, 22, 53, 33);
  const launchOf = (file: string, afterMs = 0) => ({
    args: ['-localPlaceFile', file, '--headless'],
    // The record is made once the launcher answered, which a busy computer delays: the process's own start counts.
    launchedAt: began + afterMs + 9000,
    nativeProcessStartedAt: String(BigInt(began + afterMs + 11_644_473_600_000) * 10_000n),
  });
  const log = (second: string, name: string, file: string, session?: string) => fs.writeFileSync(
    path.join(dir, `0.752.0.1_20261230T2253${second}Z_Studio_${name}_last.log`),
    `Command line:\r\n"C:\\Studio\\RobloxStudioBeta.exe" -localPlaceFile "${file}" --headless\r\n` +
      (session === undefined ? '' : `2026,2eb8,6,Info [FLog::HeadlessMcp] Opened ${file} in headless session ${session}\r\n`),
  );

  it('is that of its own process when two launches overlap, even for files of one name', async () => {
    log('33', 'AAAAA', 'C:\\one two\\Game.rbxl', 'SESSION-A');
    log('35', 'BBBBB', 'C:\\other\\Game.rbxl', 'SESSION-B');
    expect(await headlessSessionByLog(launchOf('C:\\one two\\Game.rbxl'), dir)).toBe('SESSION-A');
    expect(await headlessSessionByLog(launchOf('C:\\other\\Game.rbxl', 2000), dir)).toBe('SESSION-B');
  });

  it('is unknown until the place is open, and while two processes opened the same file together', async () => {
    const file = 'C:\\Places\\Game.rbxl';
    log('33', 'AAAAA', file);
    expect(await headlessSessionByLog(launchOf(file), dir)).toBeUndefined();
    log('33', 'AAAAA', file, 'SESSION-A');
    expect(await headlessSessionByLog(launchOf(file), dir)).toBe('SESSION-A');
    log('38', 'BBBBB', file, 'SESSION-B');
    expect(await headlessSessionByLog(launchOf(file), dir)).toBeUndefined();
    // The later process began after the first log did.
    expect(await headlessSessionByLog(launchOf(file, 5000), dir)).toBe('SESSION-B');
  });
});

describe('the record of a launch', () => {
  it('is written again when another program holds its file for a moment, and a real failure is told', async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'studio-records-'));
    const manager = new StudioInstanceManager({ registryDir: dir });
    try {
      const { registry, persist } = manager as unknown as { registry: { upsert(record: () => unknown): Promise<void> }; persist(record: unknown): Promise<void> };
      const fail = (code: string) => Object.assign(new Error(code), { code });
      const upsert = jest.spyOn(registry, 'upsert').mockRejectedValueOnce(fail('EPERM')).mockResolvedValueOnce(undefined);
      await persist.call(manager, {});
      expect(upsert).toHaveBeenCalledTimes(2);
      upsert.mockRejectedValueOnce(fail('ENOSPC'));
      await expect(persist.call(manager, {})).rejects.toThrow('ENOSPC');
      expect(upsert).toHaveBeenCalledTimes(3);
    } finally {
      manager.dispose();
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});
