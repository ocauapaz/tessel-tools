import { existsSync, unlinkSync } from 'fs';
import { execSync } from 'child_process';
import { join } from 'path';
import { homedir } from 'os';
import { getStudioPlatformCapabilities } from './studio-platform.js';
import {
  findVinegar,
  vinegarConfiguredPluginsDir,
  vinegarDefaultPluginsDir,
  vinegarPrefix,
  wineToLinuxPath,
  type VinegarInstall,
} from './vinegar.js';

/**
 * Studio's Plugins folder, and the cleanup of the plugin files Tessel used to
 * install there. Tessel runs every Studio operation through Studio's built-in
 * MCP now, so it installs nothing: a plugin file of its own left in the folder
 * is removed, because Studio would still load it and its old code would talk
 * to a bridge that no longer answers it.
 */

/** The server edition: the full bridge, or the read-only inspector. */
export type PluginVariant = 'main' | 'inspector';

/** The files the full and the inspector editions installed, before Tessel stopped installing a plugin. */
export const RETIRED_PLUGIN_FILES = ['BrogerPlugin.rbxmx', 'MCPInspectorPlugin.rbxmx'] as const;
export function isWSL(): boolean {
  return getStudioPlatformCapabilities().isWsl;
}

interface WindowsUserLocalAppData {
  linuxPath: string;
  windowsPath: string;
}

function getWindowsUserLocalAppData(): WindowsUserLocalAppData | null {
  // Resolve Windows %LOCALAPPDATA% from the WSL side and translate it via
  // wslpath. cmd.exe spams a "UNC paths are not supported" warning to stderr
  // when the CWD is on the Linux side - silence it with stdio: 'ignore'.
  try {
    const windowsPath = execSync('cmd.exe /c "echo %LOCALAPPDATA%"', {
      stdio: ['ignore', 'pipe', 'ignore'],
    })
      .toString()
      .trim();
    if (!windowsPath || windowsPath.includes('%')) return null;
    const linuxPath = execSync(`wslpath -u '${windowsPath.replace(/'/g, "'\\''")}'`, {
      stdio: ['ignore', 'pipe', 'ignore'],
    })
      .toString()
      .trim();
    if (!linuxPath) return null;
    return { linuxPath, windowsPath };
  } catch {
    return null;
  }
}

export function getPluginsFolder(): string {
  // TESSEL_PLUGINS_DIR is the highest-priority override on every platform.
  // Useful for custom Studio installs, network shares, or CI.
  if (process.env.TESSEL_PLUGINS_DIR) return process.env.TESSEL_PLUGINS_DIR;

  if (process.platform === 'win32') {
    return join(
      process.env.LOCALAPPDATA || join(homedir(), 'AppData', 'Local'),
      'Roblox',
      'Plugins',
    );
  }

  if (isWSL()) {
    const localAppData = getWindowsUserLocalAppData();
    if (localAppData) return join(localAppData.linuxPath, 'Roblox', 'Plugins');
    console.warn(
      '[plugins-folder] WSL detected but could not resolve Windows %LOCALAPPDATA%. ' +
        'Using ~/Documents/Roblox/Plugins/. Set TESSEL_PLUGINS_DIR to name the folder.',
    );
  }

  // Native Linux: Studio runs under Vinegar, whose Wine Local AppData is its own folder.
  if (process.platform === 'linux' && !isWSL()) {
    const vinegar = findVinegar();
    if (vinegar) return vinegarPluginsFolder(vinegar);
  }

  return join(homedir(), 'Documents', 'Roblox', 'Plugins');
}

const STALE_TEST_PLUGINS_DIRECTORY = 'RsmcpIsolatedPlugins';

/**
 * The Linux folder Vinegar's Studio loads plugins from: its PluginsDir, a
 * Windows path in the Wine prefix, unless that is the old test harness's
 * sentinel, else Studio's default.
 */
function vinegarPluginsFolder(vinegar: VinegarInstall): string {
  const prefix = vinegarPrefix(vinegar);
  const configured = vinegarConfiguredPluginsDir(vinegar);
  const chosen = configured && !isStaleTestPluginsDirectory(configured) ? configured : vinegarDefaultPluginsDir();
  return wineToLinuxPath(prefix, chosen) ??
    join(prefix, 'drive_c', ...vinegarDefaultPluginsDir().slice('C:/'.length).split('/'));
}

/**
 * Whether a PluginsDir value is the live test harness's sentinel.
 *
 * The harness writes the bare relative name, but Studio does not keep it that
 * way: on its next settings save it resolves the name against its own working
 * directory and writes the result back, so a Studio launched from the Start
 * menu leaves `C:/WINDOWS/system32/RsmcpIsolatedPlugins` behind. Matching only
 * the bare name meant the repair recognised the sentinel exactly until Studio
 * had touched it, which is the case that needs repairing.
 */
function isStaleTestPluginsDirectory(value: string): boolean {
  const segments = value.trim().split(/[\\/]+/u);
  return segments[segments.length - 1] === STALE_TEST_PLUGINS_DIRECTORY;
}

export interface RemovedPlugins {
  folder: string;
  removed: string[];
  /** A file that is there and could not be removed, with the reason. */
  failed: Array<{ file: string; reason: string }>;
}

/** Removes the plugin files Tessel used to install, and says which it removed and which it could not. */
export function removeRetiredPlugins(folder: string = getPluginsFolder()): RemovedPlugins {
  const result: RemovedPlugins = { folder, removed: [], failed: [] };
  for (const file of RETIRED_PLUGIN_FILES) {
    const target = join(folder, file);
    if (!existsSync(target)) continue;
    try {
      unlinkSync(target);
      result.removed.push(file);
    } catch (error) {
      result.failed.push({ file, reason: error instanceof Error ? error.message : String(error) });
    }
  }
  return result;
}