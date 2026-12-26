import { createHash } from 'crypto';
import { promises as fs } from 'fs';
import type { Dirent } from 'fs';
import * as path from 'path';
import { RECOGNIZED_ENDINGS } from './project-walk.js';

/**
 * What Rojo's sourcemap of a project depends on, as one hash: the project
 * files, and under every folder they map, the name of each folder and of each
 * file Rojo reads, with the date and size of the files whose text shapes the
 * tree (project, model and meta files, and the other data files).
 *
 * A script's own text is left out: it changes what the script says, never
 * which file makes which instance. So an edit to a script leaves the hash as
 * it was, and the sourcemap read for one edit still holds for the next. A
 * file or folder that is added, removed or renamed changes it, and so does a
 * project, model or meta file that is saved.
 *
 * `rojo sourcemap` starts a process and reads every file of the game, which is
 * most of the time of a script edit in a linked place. Reading the names takes
 * a few milliseconds.
 *
 * Answers undefined when the hash would not be the whole truth, and the caller
 * then asks Rojo: a project file that cannot be read as plain JSON, one that
 * sets `syncRules` (files Rojo reads under names this does not know), or more
 * entries than `MAX_ENTRIES`.
 */

const MAX_ENTRIES = 60_000;
const MAX_PROJECTS = 64;
const SCRIPT = /\.luau?$/i;
const PROJECT = /\.project\.jsonc?$/i;

const recognized = (name: string): boolean => {
  const lower = name.toLowerCase();
  return RECOGNIZED_ENDINGS.some((ending) => lower.endsWith(ending));
};

/** Every `$path` under a project tree node, as written. */
function pathsOf(node: unknown, into: string[]): void {
  if (!node || typeof node !== 'object' || Array.isArray(node)) return;
  for (const [key, value] of Object.entries(node as Record<string, unknown>)) {
    if (key === '$path') {
      if (typeof value === 'string') into.push(value);
      else if (value && typeof value === 'object' && typeof (value as { optional?: unknown }).optional === 'string') {
        into.push((value as { optional: string }).optional);
      }
    } else if (!key.startsWith('$')) {
      pathsOf(value, into);
    }
  }
}

class Unknown extends Error {}

export async function projectFingerprint(projectFile: string): Promise<string | undefined> {
  // A set: a folder two paths map can be read by both at once, and the hash must not say so.
  const lines = new Set<string>();
  const seenProjects = new Set<string>();
  const walked = new Set<string>();
  let entries = 0;

  const count = (): void => {
    entries += 1;
    if (entries > MAX_ENTRIES) throw new Unknown();
  };

  const fileLine = async (file: string): Promise<void> => {
    const info = await fs.stat(file).catch(() => undefined);
    lines.add(info === undefined ? `f ${file} gone` : `f ${file} ${info.mtimeMs} ${info.size}`);
  };

  /** The names in one folder; `deep` goes on into its folders. */
  const walk = async (dir: string, deep: boolean): Promise<void> => {
    const key = `${deep ? 'deep' : 'flat'}:${dir}`;
    if (walked.has(key) || walked.has(`deep:${dir}`)) return;
    walked.add(key);
    let listed: Dirent[];
    try {
      listed = await fs.readdir(dir, { withFileTypes: true });
    } catch {
      lines.add(`D ${dir} unreadable`);
      return;
    }
    lines.add(`D ${dir}`);
    const folders: { path: string; link: boolean }[] = [];
    const inner: string[] = [];
    const reads: Promise<void>[] = [];
    for (const entry of listed) {
      count();
      const full = path.join(dir, entry.name);
      const link = entry.isSymbolicLink();
      const isFolder = link ? await fs.stat(full).then((info) => info.isDirectory(), () => false) : entry.isDirectory();
      if (isFolder) {
        lines.add(`d ${full}`);
        folders.push({ path: full, link });
      } else if (recognized(entry.name)) {
        if (PROJECT.test(entry.name)) inner.push(full);
        if (SCRIPT.test(entry.name)) lines.add(`s ${full}`);
        else reads.push(fileLine(full));
      }
    }
    // Started once nothing is left to await above: a project that cannot be read rejects, and Promise.all must be there to take it.
    reads.push(...inner.map(readProject));
    if (deep) reads.push(...folders.map(async (folder) => {
      if (folder.link) {
        // A link back up the tree would never end: a linked folder is walked by its real path once.
        const real = await fs.realpath(folder.path).catch(() => folder.path);
        if (walked.has(`deep:${real}`)) return;
        walked.add(`deep:${real}`);
      }
      await walk(folder.path, true);
    }));
    await Promise.all(reads);
  };

  /** One project file, and everything it maps, read side by side. */
  const readProject = async (file: string): Promise<void> => {
    if (seenProjects.has(file)) return;
    seenProjects.add(file);
    if (seenProjects.size > MAX_PROJECTS) throw new Unknown();
    let project: unknown;
    try {
      project = JSON.parse(await fs.readFile(file, 'utf8'));
    } catch {
      throw new Unknown();
    }
    if (!project || typeof project !== 'object' || Array.isArray(project)) throw new Unknown();
    if ((project as { syncRules?: unknown }).syncRules !== undefined) throw new Unknown();
    const mapped: string[] = [];
    pathsOf((project as { tree?: unknown }).tree, mapped);
    await Promise.all([fileLine(file), ...mapped.map(async (written) => {
      const target = path.resolve(path.dirname(file), written);
      const info = await fs.stat(target).catch(() => undefined);
      if (info === undefined) {
        lines.add(`p ${target} gone`);
      } else if (info.isDirectory()) {
        await walk(target, true);
      } else {
        // One file: its folder holds the meta file that goes with it.
        await Promise.all([PROJECT.test(target) ? readProject(target) : undefined, walk(path.dirname(target), false)]);
      }
    })]);
  };

  try {
    await readProject(path.resolve(projectFile));
  } catch (error) {
    if (error instanceof Unknown) return undefined;
    throw error;
  }
  // The walk's order depends on which read finished first; the hash must not.
  return createHash('sha1').update([...lines].sort().join('\n')).digest('hex');
}
