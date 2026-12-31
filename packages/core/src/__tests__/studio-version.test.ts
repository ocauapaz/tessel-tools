import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { BridgeService } from '../bridge-service.js';
import { StudioInstanceManager } from '../studio-instance-manager.js';
import { readExeVersion, requireHeadlessStudio, StudioTooOldForHeadlessError } from '../studio-version.js';
import { RobloxStudioTools } from '../tools/index.js';

/** The smallest file with what the reader looks at: a PE header, one .rsrc section and its version block. */
function programOf([major, minor, build]: readonly [number, number, number]): Buffer {
  const file = Buffer.alloc(0x400);
  file.writeUInt32LE(0x80, 0x3c);
  file.write('PE\0\0', 0x80, 'latin1');
  file.writeUInt16LE(1, 0x86);
  file.writeUInt16LE(0xf0, 0x94);
  const section = 0x80 + 24 + 0xf0;
  file.write('.rsrc', section, 'latin1');
  file.writeUInt32LE(0x100, section + 16);
  file.writeUInt32LE(0x300, section + 20);
  file.writeUInt32LE(0xfeef04bd, 0x320);
  file.writeUInt32LE(0x00010000, 0x324);
  file.writeUInt16LE(minor, 0x328);
  file.writeUInt16LE(major, 0x32a);
  file.writeUInt16LE(build, 0x32e);
  return file;
}

describe('the Studio a headless launch starts', () => {
  let root: string;
  beforeEach(() => { root = fs.mkdtempSync(path.join(os.tmpdir(), 'tessel-mcp-version-')); });
  afterEach(() => { fs.rmSync(root, { recursive: true, force: true }); });

  const install = (name: string, content: Buffer | string): string => {
    const exe = path.join(root, 'Versions', name, 'RobloxStudioBeta.exe');
    fs.mkdirSync(path.dirname(exe), { recursive: true });
    fs.writeFileSync(exe, content);
    return exe;
  };

  test('reads the version, and none from a file that is missing or no program', () => {
    expect(readExeVersion(install('version-a', programOf([0, 752, 612])))).toEqual([0, 752, 612]);
    expect(readExeVersion(install('version-b', 'not a program'))).toBeUndefined();
    expect(readExeVersion(path.join(root, 'gone.exe'))).toBeUndefined();
  });

  test('refuses only a version known to be too old', () => {
    expect(() => requireHeadlessStudio(install('version-a', programOf([0, 751, 900])))).toThrow(StudioTooOldForHeadlessError);
    expect(() => requireHeadlessStudio(install('version-a', programOf([0, 752, 399])))).toThrow(/early access/);
    expect(() => requireHeadlessStudio(install('version-a', programOf([0, 752, 400])))).not.toThrow();
    expect(() => requireHeadlessStudio(install('version-a', programOf([1, 0, 0])))).not.toThrow();
    expect(() => requireHeadlessStudio(install('version-a', 'unknown'))).not.toThrow();
  });

  test('names a newer install whose update is not finished', () => {
    const old = install('version-old', programOf([0, 751, 0]));
    install('version-new', programOf([0, 752, 612]));
    expect(() => requireHeadlessStudio(old)).toThrow(/is 0\.751\.0 .*Studio 0\.752\.612 is already downloaded.*Start menu/);
  });

  test('a headless launch of an old Studio starts no process, and one with a window still does', async () => {
    const exe = install('version-old', programOf([0, 751, 0]));
    const place = path.join(root, 'Place.rbxl');
    fs.writeFileSync(place, '');
    let spawned = 0;
    const manager = new StudioInstanceManager({
      registryDir: path.join(root, 'registry'),
      processAdapter: {
        currentBootId: () => 'boot-1',
        resolveStudioExe: () => exe,
        observeStudioProcesses: () => ({ status: 'ok' as const, observedAt: Date.now(), processes: [] }),
        spawnStudio: () => { spawned += 1; throw new Error('spawn reached'); },
      },
    });
    try {
      await expect(manager.launch({ source: 'local_file', localPlaceFile: place, headless: true })).rejects.toThrow(StudioTooOldForHeadlessError);
      expect(spawned).toBe(0);
      await expect(manager.launch({ source: 'local_file', localPlaceFile: place })).rejects.toThrow('spawn reached');
      expect(spawned).toBe(1);
    } finally {
      await manager.dispose();
    }
  });

  test('the launch tool answers an old Studio with the hint, and still throws any other failure', async () => {
    const tools = new RobloxStudioTools(new BridgeService());
    const launchFailing = (failure: Error) => {
      Object.defineProperty(tools, 'instanceManager', {
        configurable: true,
        value: { list: () => [], launch: async () => { throw failure; } },
      });
      return tools.manageInstance({ action: 'launch', source: 'baseplate', headless: true });
    };
    const answer = await launchFailing(new StudioTooOldForHeadlessError('finish the update'));
    expect(JSON.parse((answer as { content: { text: string }[] }).content[0]!.text)).toEqual({
      error: 'This Studio is too old to run headless.', headless_hint: 'finish the update',
    });
    await expect(launchFailing(new Error('spawn failed'))).rejects.toThrow('spawn failed');
  });
});
