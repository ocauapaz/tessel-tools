import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { promises as fs, realpathSync } from 'node:fs';
import path from 'node:path';

import type { RepoExec } from './code-map.js';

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

/** The real path of `target`, or of its nearest folder that exists with the rest joined on. */
async function realOrNearest(target: string): Promise<string> {
  let missing: string[] = [];
  let current = target;
  for (;;) {
    try {
      const real = await fs.realpath(current);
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

export function runGit(cwd: string, args: readonly string[], signal?: AbortSignal): Promise<RepoExec> {
  return new Promise((resolve, reject) => {
    execFile('git', [...args], { cwd, maxBuffer: GIT_MAX_BUFFER, windowsHide: true, signal, encoding: 'utf8' }, (error, stdout, stderr) => {
      if (error && typeof (error as { code?: unknown }).code !== 'number') {
        reject(error);
        return;
      }
      resolve({ code: error ? Number((error as { code: number }).code) : 0, stdout, stderr });
    });
  });
}

export function createWorkspace(rootFolder: string): Workspace {
  // The native real path, as fs.promises.realpath gives below: the JavaScript one keeps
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
      const real = await realOrNearest(absolute);
      if (!inside(root, real)) throw new PathRefused(`${relative} leads outside the root folder through a link.`);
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

/** Writes a file whole: to a temporary file beside it first, so a reader never sees half of it. */
export async function writeWhole(file: string, text: string): Promise<void> {
  await fs.mkdir(path.dirname(file), { recursive: true });
  const temporary = path.join(path.dirname(file), `.${path.basename(file)}.${randomUUID()}.tmp`);
  try {
    await fs.writeFile(temporary, text, 'utf8');
    await fs.rename(temporary, file);
  } catch (error) {
    await fs.rm(temporary, { force: true }).catch(() => {});
    throw error;
  }
}
