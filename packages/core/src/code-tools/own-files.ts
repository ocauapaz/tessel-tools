import { promises as fs } from 'node:fs';
import path from 'node:path';

import type { RepoExec } from './code-map.js';

/**
 * Which files are a checkout's own: one rule for every tool that takes a list
 * of files from git. On Windows git walks through a junction as through a
 * folder: its lists name the files behind it, git grep and git diff read them,
 * and git add stores them. A file counts only where its path says it is.
 */

/** The path as the disk resolves it (links, the true case), relative to `root`, the real path of the checkout; null when that is outside it. */
export async function placeInside(root: string, relative: string): Promise<string | null> {
  const rest: string[] = [];
  for (let probe = path.join(root, relative); ; probe = path.dirname(probe)) {
    try {
      const real = path.relative(root, await fs.realpath(probe));
      if (real.startsWith('..') || path.isAbsolute(real)) return null;
      return [...real.split(path.sep).filter(Boolean), ...rest].join('/');
    } catch (error) {
      // ENOTDIR: a file has taken the place of a folder on the path.
      if (!['ENOENT', 'ENOTDIR'].includes((error as NodeJS.ErrnoException).code ?? '') || path.dirname(probe) === probe) throw error;
      rest.unshift(path.basename(probe));
    }
  }
}

/**
 * Whether each file is where its path says, with no link on the way, for the thousands a search or a map can find. One
 * list of each folder on their paths shows the links (2,200 folders in 120 ms, a tenth of asking for each file's real
 * path), and only what lies at or under one is resolved: a cloud file is marked as a link too.
 */
export async function whereNamed(checkout: string, files: readonly string[]): Promise<boolean[]> {
  const named = (file: string): string => file.normalize('NFC').toLowerCase();
  const above = path.posix.dirname;
  const folders = new Set<string>();
  for (const file of files) for (let folder = above(file); !folders.has(folder); folder = above(folder)) folders.add(folder);
  const links = new Set<string>();
  await Promise.all([...folders].map(async (folder) => {
    const entries = await fs.readdir(path.join(checkout, folder), { withFileTypes: true }).catch(() => null);
    // A folder that cannot be listed shows no links, so what is in it is resolved.
    if (entries === null) links.add(named(folder));
    for (const entry of entries ?? []) if (entry.isSymbolicLink()) links.add(named(path.posix.join(folder, entry.name)));
  }));
  if (links.size === 0) return files.map(() => true);
  const behind = new Map<string, boolean>();
  const isBehind = (at: string): boolean => {
    const known = behind.get(at) ?? (links.has(named(at)) || (at !== '.' && isBehind(above(at))));
    behind.set(at, known);
    return known;
  };
  let root: Promise<string> | undefined;
  return Promise.all(files.map(async (file) => {
    if (!isBehind(file)) return true;
    const real = await placeInside(await (root ??= fs.realpath(checkout)), file);
    return real !== null && named(real) === named(file);
  }));
}

/**
 * The same for what git names of its own work (a status, a diff). A link that git knows as one is an entry of its own,
 * which git stores as the path it holds, so there only the folder the entry is in counts. An entry that ends in / is a
 * repository in the checkout, or the link to one.
 */
export const gitEntriesWhereNamed = (checkout: string, entries: readonly string[]): Promise<boolean[]> =>
  whereNamed(checkout, entries.map((entry) => (entry.endsWith('/') ? entry.slice(0, -1) : path.posix.dirname(entry))));

/** The note for the files an answer leaves out, or "" for none: `count` files, `example` one of them. */
export const leftOutNote = (count: number, example: string, rule: string): string =>
  count === 0 ? '' : `[${count} file${count === 1 ? '' : 's'} behind a link left out, such as ${example}: ${rule}.]`;

/**
 * A search's answer without the files behind a link, and what was left out. git walks through a junction to files
 * outside the checkout, and the desktop's addon, whose walk follows no link, still reads a tracked file whose folder has
 * become one. Asked each time: a link can come with no change git sees.
 */
export async function withoutLinked(checkout: string, found: RepoExec, output: 'lines' | 'count' | 'files'): Promise<{ found: RepoExec; note: string }> {
  if (found.code !== 0) return { found, note: '' };
  // A block a file, whose first line is its path, with an empty line between two; else a `path` or `path:count` line a file.
  const separator = output === 'lines' ? '\n\n' : '\n';
  const pathOf = (part: string): string => part.slice(0, output === 'lines' ? part.indexOf('\n') : output === 'count' ? part.lastIndexOf(':') : undefined);
  const parts = found.stdout.replace(/\n$/, '').split(separator);
  const own = await whereNamed(checkout, parts.map(pathOf));
  const kept = parts.filter((_, index) => own[index]);
  if (kept.length === parts.length) return { found, note: '' };
  const note = leftOutNote(parts.length - kept.length, pathOf(parts[own.indexOf(false)]), "a search stays in the checkout's own folders");
  return { found: kept.length === 0 ? { ...found, code: 1, stdout: '' } : { ...found, stdout: `${kept.join(separator)}\n` }, note };
}

/** How git writes a diff of the files on the disk that `diffWithoutLinked` can read, whatever the user's git settings. */
export const DISK_DIFF = ['-c', 'core.quotePath=false', '-c', 'diff.relative=false', 'diff', '--no-color', '--no-ext-diff', '--src-prefix=a/', '--dst-prefix=b/'] as const;

/** A `DISK_DIFF` answer without the text of files behind a link: a tracked file whose folder a junction replaced is, to git, changed to the file there. */
export async function diffWithoutLinked(checkout: string, found: RepoExec): Promise<{ found: RepoExec; note: string }> {
  if (found.code !== 0 || found.stdout === '') return { found, note: '' };
  // In a file's text every line starts with its sign or a space, so only a header starts with "diff".
  const parts = found.stdout.split(/(?<=\n)(?=diff --(?:git|cc|combined) )/);
  // The `+++` line names the file the new text was read from; a part without one shows no text of the disk.
  const paths = parts.map((part) => /\n\+\+\+ b\/([^\n]+?)\t?\n/.exec(part)?.[1]);
  const read = paths.filter((file) => file !== undefined);
  const own = await gitEntriesWhereNamed(checkout, read);
  const linked = new Set(read.filter((_, index) => !own[index]));
  const note = leftOutNote(linked.size, [...linked][0], "a diff shows the checkout's own files");
  return { found: linked.size === 0 ? found : { ...found, stdout: parts.filter((_, index) => !linked.has(paths[index] ?? '')).join('') }, note };
}
