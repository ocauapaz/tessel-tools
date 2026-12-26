import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { lstatSync, mkdirSync, realpathSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import type { RepoExec } from './code-map.js';
import { gitProgram } from './git-program.js';

/**
 * The folder the code tools work in, and the only one their file tools reach:
 * every path resolves inside it, through links too, and never into `.git`.
 */
export interface Workspace {
  /** The real path of the root folder. */
  readonly root: string;
  /** The absolute path of `relative` inside the root, or an error that says why it is refused. */
  resolve(relative: string): Promise<string>;
  /** A path as the tools show it: relative to the root, with `/`. */
  show(absolute: string): string;
  /** Runs git in the root folder. */
  git(args: readonly string[], signal?: AbortSignal): Promise<RepoExec>;
}

const GIT_MAX_BUFFER = 64 * 1024 * 1024;

export class PathRefused extends Error {}

const inside = (root: string, target: string): boolean => {
  const relative = path.relative(root, target);
  return relative === '' || (!relative.startsWith('..') && !path.isAbsolute(relative));
};

/**
 * The real path of `target`, or of its nearest folder that exists with the rest joined on. In this thread: each trip
 * to Node's file threads and back costs more than the call.
 */
function realOrNearest(target: string): string {
  let missing: string[] = [];
  let current = target;
  for (;;) {
    try {
      const real = realpathSync.native(current);
      return missing.length === 0 ? real : path.join(real, ...missing);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
      const parent = path.dirname(current);
      if (parent === current) return target;
      missing = [path.basename(current), ...missing];
      current = parent;
    }
  }
}

/** Windows 11 24H2 and later stat a path without opening it, in a tenth of the time a real path takes. */
const CHEAP_STATS = process.platform !== 'win32' || Number(os.release().split('.')[2]) >= 26_100;

/** Whether a folder or file on the way from `root` to `absolute` can be a link. Without one, what is inside stays inside. */
function mayHoldLink(root: string, absolute: string): boolean {
  if (!CHEAP_STATS) return true;
  let current = root;
  for (const segment of path.relative(root, absolute).split(path.sep)) {
    current = path.join(current, segment);
    const stat = lstatSync(current, { throwIfNoEntry: false });
    if (stat === undefined) return false;
    if (stat.isSymbolicLink()) return true;
  }
  return false;
}

export function runGit(cwd: string, args: readonly string[], signal?: AbortSignal): Promise<RepoExec> {
  return new Promise((resolve, reject) => {
    execFile(gitProgram(), [...args], { cwd, maxBuffer: GIT_MAX_BUFFER, windowsHide: true, signal, encoding: 'utf8' }, (error, stdout, stderr) => {
      if (error && typeof (error as { code?: unknown }).code !== 'number') {
        reject(error);
        return;
      }
      resolve({ code: error ? Number((error as { code: number }).code) : 0, stdout, stderr });
    });
  });
}

export function createWorkspace(rootFolder: string): Workspace {
  // The native real path, as `realOrNearest` gives: the JavaScript one keeps
  // a Windows short name (RUNNER~1), and every path would then look like it leaves the root.
  const root = realpathSync.native(path.resolve(rootFolder));
  return {
    root,
    async resolve(relative) {
      if (typeof relative !== 'string' || relative.trim() === '') throw new PathRefused('A path is required.');
      const absolute = path.resolve(root, relative);
      if (!inside(root, absolute)) throw new PathRefused(`${relative} is outside the root folder ${root}.`);
      const segments = path.relative(root, absolute).split(path.sep);
      if (segments.some((segment) => segment.toLowerCase() === '.git')) throw new PathRefused(`${relative} is inside .git, which the tools never touch.`);
      if (mayHoldLink(root, absolute) && !inside(root, realOrNearest(absolute))) throw new PathRefused(`${relative} leads outside the root folder through a link.`);
      return absolute;
    },
    show(absolute) {
      return path.relative(root, absolute).split(path.sep).join('/') || '.';
    },
    git(args, signal) {
      return runGit(root, args, signal);
    },
  };
}

/**
 * Writes a file whole: to a temporary file beside it first, so a reader never sees half of it. In this thread, as the
 * reads: the four trips to Node's file threads cost more than the write.
 */
export function writeWhole(file: string, text: string): void {
  mkdirSync(path.dirname(file), { recursive: true });
  const temporary = path.join(path.dirname(file), `.${path.basename(file)}.${randomUUID()}.tmp`);
  try {
    writeFileSync(temporary, text, 'utf8');
    renameSync(temporary, file);
  } catch (error) {
    rmSync(temporary, { force: true });
    throw error;
  }
}
