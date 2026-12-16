import { execFileSync } from 'child_process';
import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from 'fs';
import * as os from 'os';
// Vinegar runs only on Linux: its paths are POSIX on every host, tests included.
import { posix as path } from 'path';

/**
 * Roblox Studio on Linux runs under Vinegar (https://vinegarhq.org), which
 * keeps Studio, its Wine prefix and its own Local AppData in one data folder.
 * Vinegar is a single-instance GTK app: `vinegar run <studio args>` hands the
 * arguments to the running instance, which starts Studio in Wine. The process
 * Tessel spawns is therefore Vinegar's, never Studio's: Studio is found among
 * the Wine processes afterwards (`listWineStudioProcesses`).
 */

export const VINEGAR_FLATPAK_ID = 'org.vinegarhq.Vinegar';
export const STUDIO_EXE_NAME = 'RobloxStudioBeta.exe';

export interface VinegarInstall {
  kind: 'flatpak' | 'native';
  /** The program to spawn, and the arguments that come before Studio's. */
  command: string;
  commandArgs: string[];
  /** Vinegar's data folder: `versions/`, `prefixes/` and `appdata/`. */
  dataDir: string;
}

export interface VinegarProbe {
  env?: NodeJS.ProcessEnv;
  homedir?: string;
  exists?: (file: string) => boolean;
}

function onPath(name: string, env: NodeJS.ProcessEnv, exists: (file: string) => boolean): string | undefined {
  for (const dir of (env.PATH ?? '').split(path.delimiter)) {
    if (!dir) continue;
    const candidate = path.join(dir, name);
    if (exists(candidate)) return candidate;
  }
  return undefined;
}

/**
 * The Vinegar this machine has: the Flathub build (user or system install)
 * first, as Vinegar recommends it, else a `vinegar` on PATH.
 * `TESSEL_VINEGAR=flatpak|native` picks one when both are installed.
 */
export function findVinegar(probe: VinegarProbe = {}): VinegarInstall | undefined {
  const env = probe.env ?? process.env;
  const home = probe.homedir ?? os.homedir();
  const exists = probe.exists ?? existsSync;
  const wanted = env.TESSEL_VINEGAR;

  const flatpakInstalled = [
    path.join(env.XDG_DATA_HOME || path.join(home, '.local', 'share'), 'flatpak', 'app', VINEGAR_FLATPAK_ID, 'current'),
    path.join('/var/lib/flatpak/app', VINEGAR_FLATPAK_ID, 'current'),
  ].some(exists);
  const flatpak = flatpakInstalled ? onPath('flatpak', env, exists) : undefined;
  const flatpakInstall: VinegarInstall | undefined = flatpak
    ? {
      kind: 'flatpak',
      command: flatpak,
      commandArgs: ['run', VINEGAR_FLATPAK_ID, 'run'],
      // Inside the sandbox XDG_DATA_HOME is ~/.var/app/<id>/data.
      dataDir: path.join(home, '.var', 'app', VINEGAR_FLATPAK_ID, 'data', 'vinegar'),
    }
    : undefined;

  const vinegar = onPath('vinegar', env, exists);
  const nativeInstall: VinegarInstall | undefined = vinegar
    ? {
      kind: 'native',
      command: vinegar,
      commandArgs: ['run'],
      dataDir: path.join(env.XDG_DATA_HOME || path.join(home, '.local', 'share'), 'vinegar'),
    }
    : undefined;

  if (wanted === 'native') return nativeInstall;
  if (wanted === 'flatpak') return flatpakInstall;
  return flatpakInstall ?? nativeInstall;
}

/** The newest Studio Vinegar installed, or undefined before its first start. */
export function vinegarStudioExe(install: VinegarInstall): string | undefined {
  const root = path.join(install.dataDir, 'versions');
  if (!existsSync(root)) return undefined;
  const candidates = readdirSync(root)
    .filter((name) => name.startsWith('version-'))
    .map((name) => path.join(root, name, STUDIO_EXE_NAME))
    .filter((candidate) => existsSync(candidate))
    .sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs);
  return candidates[0];
}

/** Vinegar points Wine's Local AppData at `<data>/appdata`, so Studio's Roblox folder is there. */
export function vinegarRobloxFolder(install: VinegarInstall): string {
  return path.join(install.dataDir, 'appdata', 'Roblox');
}

/** The Wine prefix Vinegar runs Studio in. */
export function vinegarPrefix(install: VinegarInstall): string {
  return path.join(install.dataDir, 'prefixes', 'studio');
}

/**
 * The Linux path of a Windows path in a Wine prefix: its drive letter is a
 * link in `dosdevices` (`c:` to `drive_c`, `z:` to `/`). Undefined for a path
 * with no drive, or a drive the prefix does not have.
 */
export function wineToLinuxPath(prefix: string, windowsPath: string): string | undefined {
  const match = /^([A-Za-z]):[\\/]*(.*)$/u.exec(windowsPath.trim());
  if (!match) return undefined;
  let drive: string;
  try {
    drive = realpathSync(path.join(prefix, 'dosdevices', `${match[1].toLowerCase()}:`));
  } catch {
    return undefined;
  }
  const rest = match[2].split(/[\\/]+/u).filter(Boolean);
  return path.join(drive, ...rest);
}

/** Studio's PluginsDir setting as Studio wrote it (Windows form), if it has one. */
export function vinegarConfiguredPluginsDir(install: VinegarInstall): string | undefined {
  try {
    const settings = readFileSync(path.join(vinegarRobloxFolder(install), 'GlobalSettings_13.xml'), 'utf8');
    return /<QDir\b[^>]*\bname="PluginsDir"[^>]*>([^<]*)<\/QDir>/u.exec(settings)?.[1] || undefined;
  } catch {
    // No settings yet: Studio has not run.
    return undefined;
  }
}

/**
 * Where Studio loads local plugins from by default: the prefix user's
 * `C:/users/<user>/AppData/Local/Roblox/Plugins`, not Vinegar's AppData.
 */
export function vinegarDefaultPluginsDir(user = os.userInfo().username): string {
  return `C:/users/${user}/AppData/Local/Roblox/Plugins`;
}

/** How Wine names a Linux path: its Z: drive is `/`. */
export function toWinePath(linuxPath: string): string {
  if (!path.isAbsolute(linuxPath)) throw new Error(`Wine needs an absolute path, not ${linuxPath}.`);
  return `Z:${linuxPath.replaceAll('/', '\\')}`;
}

/**
 * The folders a Flatpak app may open, from `flatpak info --show-permissions`
 * (the app's own grants with the user's overrides applied).
 */
export function readFlatpakFilesystems(appId = VINEGAR_FLATPAK_ID): string[] {
  const out = execFileSync('flatpak', ['info', '--show-permissions', appId], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
    timeout: 10000,
  });
  const line = out.split('\n').find((entry) => entry.startsWith('filesystems='));
  return line ? line.slice('filesystems='.length).split(';').filter(Boolean) : [];
}

const XDG_DIRS: Readonly<Record<string, string>> = {
  'xdg-desktop': 'Desktop',
  'xdg-documents': 'Documents',
  'xdg-download': 'Downloads',
  'xdg-music': 'Music',
  'xdg-pictures': 'Pictures',
  'xdg-public-share': 'Public',
  'xdg-videos': 'Videos',
  'xdg-templates': 'Templates',
};

function isInside(file: string, folder: string): boolean {
  const relative = path.relative(folder, file);
  return relative === '' || (!relative.startsWith('..') && !path.isAbsolute(relative));
}

/**
 * Whether a sandboxed app sees `file` at the same path, given its filesystem
 * grants. Its own `~/.var/app/<id>` folder is always there. `writable` asks
 * for a grant that is not `:ro`.
 */
export function flatpakCanSee(
  file: string,
  filesystems: string[],
  options: { home?: string; appId?: string; writable?: boolean } = {},
): boolean {
  const home = options.home ?? os.homedir();
  const appId = options.appId ?? VINEGAR_FLATPAK_ID;
  const resolved = path.resolve(file);
  if (isInside(resolved, path.join(home, '.var', 'app', appId))) return true;
  return filesystems.some((grant) => {
    if (grant.startsWith('!')) return false;
    const [name, mode] = grant.split(':');
    if (options.writable && mode === 'ro') return false;
    if (name === 'host' || name === 'host-os') return name === 'host' || !isInside(resolved, home);
    if (name === 'home') return isInside(resolved, home);
    const xdg = Object.entries(XDG_DIRS).find(([key]) => name === key || name.startsWith(`${key}/`));
    if (xdg) {
      const [key, folder] = xdg;
      return isInside(resolved, path.join(home, folder, name.slice(key.length + 1)));
    }
    if (name.startsWith('~/')) return isInside(resolved, path.join(home, name.slice(2)));
    if (path.isAbsolute(name)) return isInside(resolved, name);
    return false;
  });
}

export interface WineStudioProcess {
  Id: number;
  Name: string;
  Path: string;
  MainWindowTitle: string;
  CommandLine: string;
  StartTimeUtcFileTime: string;
}

/** 100 ns intervals between 1601-01-01 (FILETIME's epoch) and 1970-01-01. */
const FILETIME_UNIX_EPOCH = 116444736000000000n;

let clockTicks: bigint | undefined;
function clockTicksPerSecond(): bigint {
  if (clockTicks !== undefined) return clockTicks;
  try {
    clockTicks = BigInt(execFileSync('getconf', ['CLK_TCK'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim());
  } catch {
    clockTicks = 100n;
  }
  return clockTicks;
}

/** The boot time in seconds since 1970, from `btime` in /proc/stat. */
function bootTimeSeconds(procRoot: string): bigint | undefined {
  try {
    const line = readFileSync(path.join(procRoot, 'stat'), 'utf8').split('\n').find((entry) => entry.startsWith('btime '));
    return line ? BigInt(line.slice(6).trim()) : undefined;
  } catch {
    return undefined;
  }
}

/**
 * A process's start time as a Windows FILETIME, the identity the Windows
 * launcher records: field 22 of /proc/<pid>/stat counts clock ticks since boot.
 */
export function linuxProcessStartFileTime(pid: number, procRoot = '/proc', ticksPerSecond?: bigint): string | undefined {
  try {
    const stat = readFileSync(path.join(procRoot, String(pid), 'stat'), 'utf8');
    // The command name (field 2) can hold spaces and parentheses: the fields after it follow the last ')'.
    const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
    const startTicks = BigInt(fields[19]);
    const boot = bootTimeSeconds(procRoot);
    if (boot === undefined) return undefined;
    const ticks = ticksPerSecond ?? clockTicksPerSecond();
    const unix100ns = boot * 10_000_000n + (startTicks * 10_000_000n) / ticks;
    return String(unix100ns + FILETIME_UNIX_EPOCH);
  } catch {
    return undefined;
  }
}

function readArgv(procRoot: string, pid: string): string[] | undefined {
  try {
    const raw = readFileSync(path.join(procRoot, pid, 'cmdline'), 'utf8');
    // Wine pads a process's argv with NULs to leave room for a longer one.
    return raw.split('\0').filter((part) => part.length > 0);
  } catch {
    return undefined;
  }
}

/** The Windows file a Wine process runs, as its argv[0] names it, if it is Studio. */
function studioImage(argv: string[]): string | undefined {
  const image = argv[0] ?? '';
  const name = image.split(/[\\/]/u).pop() ?? '';
  return name.toLowerCase() === STUDIO_EXE_NAME.toLowerCase() ? image : undefined;
}

/**
 * Studio processes running in Wine, read from /proc. argv[0] names the
 * Windows program: as the Linux path Vinegar started (`/.../RobloxStudioBeta.exe`)
 * or as a Windows one (`Z:\...`, `C:\...`). Studio's crash handler and WebView2
 * children have other names.
 * A process that ends while it is read is skipped.
 */
export function listWineStudioProcesses(procRoot = '/proc'): WineStudioProcess[] {
  const processes: WineStudioProcess[] = [];
  for (const entry of readdirSync(procRoot)) {
    if (!/^\d+$/u.test(entry)) continue;
    const argv = readArgv(procRoot, entry);
    if (!argv) continue;
    const image = studioImage(argv);
    if (!image) continue;
    const pid = Number(entry);
    const startedAt = linuxProcessStartFileTime(pid, procRoot);
    if (startedAt === undefined) continue;
    processes.push({
      Id: pid,
      Name: 'RobloxStudioBeta',
      Path: image,
      MainWindowTitle: '',
      CommandLine: argv.join(' '),
      StartTimeUtcFileTime: startedAt,
    });
  }
  return processes;
}
