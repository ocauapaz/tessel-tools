import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';

import { getPluginsFolder } from '../studio-plugins-folder.js';
import { StudioInstanceManager } from '../studio-instance-manager.js';
import {
  findVinegar,
  flatpakCanSee,
  linuxProcessStartFileTime,
  listWineStudioProcesses,
  toWinePath,
  vinegarRobloxFolder,
  wineToLinuxPath,
  vinegarStudioExe,
} from '../vinegar.js';

const HOME = '/home/ana';

function scratch(name: string): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), `tessel-vinegar-${name}-`));
}

describe('finding Vinegar', () => {
  const exists = (files: string[]) => (file: string) => files.includes(file);

  test('the Flathub build wins, with its data in ~/.var/app', () => {
    const vinegar = findVinegar({
      env: { PATH: '/usr/bin' },
      homedir: HOME,
      exists: exists([
        `${HOME}/.local/share/flatpak/app/org.vinegarhq.Vinegar/current`,
        '/usr/bin/flatpak',
        '/usr/bin/vinegar',
      ]),
    });
    expect(vinegar).toEqual({
      kind: 'flatpak',
      command: '/usr/bin/flatpak',
      commandArgs: ['run', 'org.vinegarhq.Vinegar', 'run'],
      dataDir: `${HOME}/.var/app/org.vinegarhq.Vinegar/data/vinegar`,
    });
    expect(vinegarRobloxFolder(vinegar!)).toBe(`${HOME}/.var/app/org.vinegarhq.Vinegar/data/vinegar/appdata/Roblox`);
  });

  test('a system-wide Flatpak counts too', () => {
    expect(findVinegar({
      env: { PATH: '/usr/bin' },
      homedir: HOME,
      exists: exists(['/var/lib/flatpak/app/org.vinegarhq.Vinegar/current', '/usr/bin/flatpak']),
    })?.kind).toBe('flatpak');
  });

  test('a vinegar on PATH keeps its data under XDG_DATA_HOME', () => {
    expect(findVinegar({
      env: { PATH: '/opt/bin:/usr/bin', XDG_DATA_HOME: '/data' },
      homedir: HOME,
      exists: exists(['/opt/bin/vinegar']),
    })).toEqual({ kind: 'native', command: '/opt/bin/vinegar', commandArgs: ['run'], dataDir: '/data/vinegar' });
  });

  test('TESSEL_VINEGAR picks the native one when both exist', () => {
    expect(findVinegar({
      env: { PATH: '/usr/bin', TESSEL_VINEGAR: 'native' },
      homedir: HOME,
      exists: exists([`${HOME}/.local/share/flatpak/app/org.vinegarhq.Vinegar/current`, '/usr/bin/flatpak', '/usr/bin/vinegar']),
    })?.kind).toBe('native');
  });

  test('no Vinegar is none', () => {
    expect(findVinegar({ env: { PATH: '/usr/bin' }, homedir: HOME, exists: () => false })).toBeUndefined();
  });

  test('the newest installed Studio version is the one used', () => {
    const dataDir = scratch('versions');
    try {
      const install = { kind: 'native' as const, command: 'vinegar', commandArgs: ['run'], dataDir };
      expect(vinegarStudioExe(install)).toBeUndefined();
      for (const [version, mtime] of [['version-old', 1_000], ['version-new', 2_000]] as const) {
        fs.mkdirSync(path.join(dataDir, 'versions', version), { recursive: true });
        const exe = path.join(dataDir, 'versions', version, 'RobloxStudioBeta.exe');
        fs.writeFileSync(exe, '');
        fs.utimesSync(exe, mtime, mtime);
      }
      expect(vinegarStudioExe(install)).toBe(path.posix.join(dataDir, 'versions', 'version-new', 'RobloxStudioBeta.exe'));
    } finally {
      fs.rmSync(dataDir, { recursive: true, force: true });
    }
  });
});

describe('Wine paths and the Flatpak sandbox', () => {
  // A dosdevices link is named c:, which Windows cannot create.
  (process.platform === 'linux' ? test : test.skip)('a Windows path in a prefix follows its dosdevices links', () => {
    const prefix = scratch('prefix');
    try {
      fs.mkdirSync(path.join(prefix, 'drive_c', 'users'), { recursive: true });
      fs.mkdirSync(path.join(prefix, 'dosdevices'));
      fs.symlinkSync('../drive_c', path.join(prefix, 'dosdevices', 'c:'));
      fs.symlinkSync('/', path.join(prefix, 'dosdevices', 'z:'));
      const driveC = fs.realpathSync(path.join(prefix, 'drive_c'));
      expect(wineToLinuxPath(prefix, 'C:/users/ana/AppData/Local/Roblox/Plugins')).toBe(path.join(driveC, 'users/ana/AppData/Local/Roblox/Plugins'));
      expect(wineToLinuxPath(prefix, 'c:\\users\\ana')).toBe(path.join(driveC, 'users/ana'));
      expect(wineToLinuxPath(prefix, 'Z:\\home\\ana\\x')).toBe('/home/ana/x');
      expect(wineToLinuxPath(prefix, 'D:/x')).toBeUndefined();
      expect(wineToLinuxPath(prefix, 'RsmcpIsolatedPlugins')).toBeUndefined();
    } finally {
      fs.rmSync(prefix, { recursive: true, force: true });
    }
  });

  test('a Linux path is on Wine\'s Z: drive', () => {
    expect(toWinePath('/home/ana/My Place.rbxl')).toBe('Z:\\home\\ana\\My Place.rbxl');
    expect(() => toWinePath('relative.rbxl')).toThrow(/absolute/u);
  });

  test('the app\'s own folder is always visible', () => {
    expect(flatpakCanSee(`${HOME}/.var/app/org.vinegarhq.Vinegar/cache/x.rbxl`, [], { home: HOME })).toBe(true);
    expect(flatpakCanSee(`${HOME}/.var/app/other.App/x.rbxl`, [], { home: HOME })).toBe(false);
  });

  test('xdg, home, host and explicit grants are read like Flatpak reads them', () => {
    const grants = ['xdg-documents', 'xdg-pictures:ro', '~/games', '/srv/places', 'xdg-download/roblox'];
    expect(flatpakCanSee(`${HOME}/Documents/a.rbxl`, grants, { home: HOME })).toBe(true);
    expect(flatpakCanSee(`${HOME}/Pictures/a.rbxl`, grants, { home: HOME })).toBe(true);
    expect(flatpakCanSee(`${HOME}/Pictures/a.rbxl`, grants, { home: HOME, writable: true })).toBe(false);
    expect(flatpakCanSee(`${HOME}/games/x/a.rbxl`, grants, { home: HOME })).toBe(true);
    expect(flatpakCanSee('/srv/places/a.rbxl', grants, { home: HOME })).toBe(true);
    expect(flatpakCanSee(`${HOME}/Downloads/roblox/a.rbxl`, grants, { home: HOME })).toBe(true);
    expect(flatpakCanSee(`${HOME}/Downloads/a.rbxl`, grants, { home: HOME })).toBe(false);
    expect(flatpakCanSee(`${HOME}/projects/a.rbxl`, grants, { home: HOME })).toBe(false);
    expect(flatpakCanSee('/tmp/a.rbxl', grants, { home: HOME })).toBe(false);
    expect(flatpakCanSee(`${HOME}/projects/a.rbxl`, ['home'], { home: HOME })).toBe(true);
    expect(flatpakCanSee('/tmp/a.rbxl', ['home'], { home: HOME })).toBe(false);
    expect(flatpakCanSee('/tmp/a.rbxl', ['host'], { home: HOME })).toBe(true);
    expect(flatpakCanSee(`${HOME}/Documents/a.rbxl`, ['!xdg-documents'], { home: HOME })).toBe(false);
  });
});

describe('Studio processes in Wine', () => {
  function fakeProc(processes: Record<string, { argv: string[]; startTicks: number; comm?: string }>): string {
    const root = scratch('proc');
    fs.writeFileSync(path.join(root, 'stat'), 'cpu  1 2 3\nbtime 1700000000\nprocesses 9\n');
    for (const [pid, { argv, startTicks, comm }] of Object.entries(processes)) {
      fs.mkdirSync(path.join(root, pid));
      fs.writeFileSync(path.join(root, pid, 'cmdline'), `${argv.join('\0')}\0`);
      const fields = ['S', ...Array.from({ length: 18 }, () => '0'), String(startTicks), '0'];
      fs.writeFileSync(path.join(root, pid, 'stat'), `${pid} (${comm ?? 'x'}) ${fields.join(' ')}\n`);
    }
    fs.mkdirSync(path.join(root, 'self'));
    return root;
  }

  test('only Studio itself is listed, with its Windows command line and a FILETIME start', () => {
    const root = fakeProc({
      '4100': {
        argv: ['C:\\Program Files\\Roblox\\Versions\\version-1\\RobloxStudioBeta.exe', '--task', 'EditFile', '--localPlaceFile', 'Z:\\home\\ana\\a.rbxl'],
        startTicks: 500,
        comm: 'RobloxStudioBet',
      },
      '4101': { argv: ['C:\\Program Files\\Roblox\\Versions\\version-1\\RobloxCrashHandler.exe'], startTicks: 501 },
      '4102': { argv: ['/usr/bin/flatpak', 'run', 'org.vinegarhq.Vinegar', 'run', 'Z:\\RobloxStudioBeta.exe'], startTicks: 400 },
      '4103': { argv: ['Z:\\home\\ana\\.var\\app\\org.vinegarhq.Vinegar\\data\\vinegar\\versions\\version-1\\robloxstudiobeta.exe'], startTicks: 600, comm: 'a) (b' },
    });
    try {
      const processes = listWineStudioProcesses(root).sort((a, b) => a.Id - b.Id);
      expect(processes.map((proc) => proc.Id)).toEqual([4100, 4103]);
      expect(processes[0]).toMatchObject({
        Name: 'RobloxStudioBeta',
        Path: 'C:\\Program Files\\Roblox\\Versions\\version-1\\RobloxStudioBeta.exe',
        CommandLine: 'C:\\Program Files\\Roblox\\Versions\\version-1\\RobloxStudioBeta.exe --task EditFile --localPlaceFile Z:\\home\\ana\\a.rbxl',
      });
      // 1700000000 s after 1970 plus 500 ticks of 1/100 s, in 100 ns since 1601.
      expect(linuxProcessStartFileTime(4100, root, 100n)).toBe(String(116444736000000000n + 17000000000000000n + 50000000n));
      expect(linuxProcessStartFileTime(4103, root, 100n)).toBe(String(116444736000000000n + 17000000000000000n + 60000000n));
      expect(linuxProcessStartFileTime(9999, root, 100n)).toBeUndefined();
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  });

  (process.platform === 'linux' ? test : test.skip)('a real process is read from /proc', () => {
    const own = listWineStudioProcesses().find((proc) => proc.Id === process.pid);
    expect(own).toBeUndefined();
    const started = linuxProcessStartFileTime(process.pid);
    expect(started).toMatch(/^[1-9]\d+$/u);
    // Started within the last day.
    const nowFileTime = BigInt(Date.now()) * 10_000n + 116444736000000000n;
    expect(nowFileTime - BigInt(started!)).toBeLessThan(864_000_000_000n);
  });
});

(process.platform === 'linux' ? describe : describe.skip)('launching Studio through Vinegar', () => {
  const saved = { ...process.env };
  let home: string;

  beforeEach(() => {
    home = scratch('home');
    const bin = path.join(home, 'bin');
    fs.mkdirSync(bin);
    // A stand-in for `vinegar run <args>`: it starts a process whose argv[0]
    // is Studio's Windows path, as Wine does, and exits, as a Vinegar that
    // hands the launch to its running instance does.
    const script = [
      '#!/usr/bin/env bash',
      '[ "$1" = run ] || exit 2',
      'shift',
      `printf '%s\\n' "$@" > "${path.join(home, 'args.txt')}"`,
      `(exec -a 'C:\\Program Files\\Roblox\\RobloxStudioBeta.exe' "${process.execPath}" -e 'setInterval(()=>{},1000)' -- "$@" &)`,
      'env > "' + path.join(home, 'env.txt') + '"',
    ].join('\n');
    fs.writeFileSync(path.join(bin, 'vinegar'), script, { mode: 0o755 });
    const exe = path.join(home, 'data', 'vinegar', 'versions', 'version-1', 'RobloxStudioBeta.exe');
    fs.mkdirSync(path.dirname(exe), { recursive: true });
    fs.writeFileSync(exe, '');
    process.env.PATH = `${bin}:${saved.PATH}`;
    process.env.XDG_DATA_HOME = path.join(home, 'data');
    process.env.TESSEL_VINEGAR = 'native';
    process.env.TESSEL_JOB = 'host-token';
    delete process.env.ROBLOX_STUDIO_EXE;
  });

  afterEach(() => {
    for (const proc of listWineStudioProcesses()) {
      if (proc.CommandLine.includes(home)) process.kill(proc.Id, 'SIGKILL');
    }
    process.env = { ...saved };
    fs.rmSync(home, { recursive: true, force: true });
  });

  test('Vinegar gets Wine paths, Studio is found by its command line and closed, and it leaves Tessel\'s job', async () => {
    const place = path.join(home, 'Place.rbxl');
    fs.writeFileSync(place, '');
    const manager = new StudioInstanceManager({ registryDir: path.join(home, 'registry') });
    try {
      const record = await manager.launch({ source: 'local_file', localPlaceFile: place, connectionTimeoutMs: 60_000 });
      expect(record.exe).toBe(path.join(home, 'data', 'vinegar', 'versions', 'version-1', 'RobloxStudioBeta.exe'));
      expect(fs.readFileSync(path.join(home, 'args.txt'), 'utf8').trim().split('\n'))
        .toEqual(['--task', 'EditFile', '--localPlaceFile', toWinePath(place)]);
      expect(fs.readFileSync(path.join(home, 'env.txt'), 'utf8')).not.toMatch(/^TESSEL_JOB=/mu);
      expect(record.spawnPid).toBeUndefined();
      const studio = listWineStudioProcesses().find((proc) => proc.CommandLine.includes(toWinePath(place)));
      expect(studio).toBeDefined();
      expect(record.nativeProcessId).toBe(studio!.Id);
      expect(record.nativeProcessStartedAt).toBe(studio!.StartTimeUtcFileTime);

      expect(await manager.closeByLaunchId(record.recordId!)).toMatchObject({ status: 'closed' });
      const deadline = Date.now() + 5000;
      while (listWineStudioProcesses().some((proc) => proc.Id === studio!.Id) && Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, 50));
      }
      expect(listWineStudioProcesses().some((proc) => proc.Id === studio!.Id)).toBe(false);
    } finally {
      await manager.dispose();
    }
  }, 30_000);

  test('environment and working-folder overrides are refused, since Vinegar starts Studio itself', async () => {
    const place = path.join(home, 'Place.rbxl');
    fs.writeFileSync(place, '');
    const manager = new StudioInstanceManager({ registryDir: path.join(home, 'registry') });
    try {
      await expect(manager.launch({ source: 'local_file', localPlaceFile: place, processEnvironment: { set: { A: '1' } } }))
        .rejects.toThrow(/Vinegar/u);
      expect(fs.existsSync(path.join(home, 'args.txt'))).toBe(false);
    } finally {
      await manager.dispose();
    }
  });

  test('the plugin installs where Studio reads plugins: its PluginsDir in the Wine prefix, else the prefix user\'s default', () => {
    delete process.env.TESSEL_PLUGINS_DIR;
    const prefix = path.join(home, 'data', 'vinegar', 'prefixes', 'studio');
    const user = os.userInfo().username;
    const fallback = path.join(prefix, 'drive_c', 'users', user, 'AppData', 'Local', 'Roblox', 'Plugins');
    // No prefix yet: Studio's default, under drive_c.
    expect(getPluginsFolder()).toBe(fallback);

    fs.mkdirSync(path.join(prefix, 'drive_c'), { recursive: true });
    fs.mkdirSync(path.join(prefix, 'dosdevices'));
    fs.symlinkSync('../drive_c', path.join(prefix, 'dosdevices', 'c:'));
    fs.symlinkSync('/', path.join(prefix, 'dosdevices', 'z:'));
    expect(getPluginsFolder()).toBe(fallback);

    const settings = path.join(home, 'data', 'vinegar', 'appdata', 'Roblox', 'GlobalSettings_13.xml');
    fs.mkdirSync(path.dirname(settings), { recursive: true });
    const withDir = (dir: string) => fs.writeFileSync(settings, `<roblox><Item><Properties><QDir name="PluginsDir">${dir}</QDir></Properties></Item></roblox>`);
    withDir(`Z:/${home.slice(1)}/my plugins`);
    expect(getPluginsFolder()).toBe(path.join(home, 'my plugins'));
    // The live test harness's sentinel is not a place to install to.
    withDir('C:/windows/system32/RsmcpIsolatedPlugins');
    expect(getPluginsFolder()).toBe(fallback);
  });

  test('no installed Studio says to start Vinegar once', async () => {
    fs.rmSync(path.join(home, 'data', 'vinegar', 'versions'), { recursive: true });
    const place = path.join(home, 'Place.rbxl');
    fs.writeFileSync(place, '');
    const manager = new StudioInstanceManager({ registryDir: path.join(home, 'registry') });
    try {
      await expect(manager.launch({ source: 'local_file', localPlaceFile: place })).rejects.toThrow(/Start Vinegar once/u);
    } finally {
      await manager.dispose();
    }
  });
});

