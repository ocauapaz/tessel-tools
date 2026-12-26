import { existsSync } from 'node:fs';
import path from 'node:path';

/**
 * The git a command line reaches on Windows, or null when the first one on PATH is a script. Git for Windows puts a
 * launcher on PATH, which starts the real git and waits for it: a second process start, about 25 ms of each command.
 * The real one sets the same environment for its helpers, so it is called directly.
 */
export function findGit(env: NodeJS.ProcessEnv, found: (file: string) => boolean = existsSync): string | null {
  for (const folder of (env.PATH ?? env.Path ?? '').split(';')) {
    if (!path.win32.isAbsolute(folder)) continue;
    // PowerShell's order in one folder: a script of its own, then PATHEXT.
    const file = ['git.ps1', 'git.com', 'git.exe', 'git.bat', 'git.cmd'].map((name) => path.win32.join(folder, name)).find(found);
    if (file === undefined) continue;
    if (!file.endsWith('git.exe')) return null;
    const real = path.win32.join(folder, '..', 'mingw64', 'bin', 'git.exe');
    return path.win32.basename(folder).toLowerCase() === 'cmd' && found(real) ? real : file;
  }
  return null;
}

let known: { path: string | undefined; file: string | null } | undefined;

/** `findGit`, looked up again when PATH changes. */
export function windowsGit(env: NodeJS.ProcessEnv = process.env): string | null {
  const searched = env.PATH ?? env.Path;
  if (known === undefined || known.path !== searched) known = { path: searched, file: findGit(env) };
  return known.file;
}

/** The program that runs a git of Tessel's own, on any system. */
export const gitProgram = (): string => (process.platform === 'win32' ? windowsGit() : null) ?? 'git';
