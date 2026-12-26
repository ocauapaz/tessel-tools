import { isUtf8 } from 'node:buffer';
import { promises as fs, readFileSync, statSync } from 'node:fs';
import path from 'node:path';

import type { ToolDefinition } from '../tools/definitions.js';
import { createCodeMap, findSymbols, gitFiles, mapAfter, mapOverview, outlinePath, type CodeMap, type FileLister, type MapFile } from './code-map.js';
import { commandHost, forbiddenCommand } from './command-rules.js';
import { createGitAnswers, type ChangeCounts } from './git-answers.js';
import { DISK_DIFF, diffWithoutLinked, placeInside, withoutLinked } from './own-files.js';
import { createSearchClient, installedSearchProgram, tooWideToIndex, type SearchProgram } from './search-program.js';
import { runShell, warmShell, shellResultText, SHELL_DEFAULT_TIMEOUT_SECONDS, SHELL_MAX_TIMEOUT_SECONDS, middleCut } from './shell.js';
import { createWorkspace, PathRefused, writeWhole, type Workspace } from './workspace.js';

/**
 * The code tools: read, search, map, edit and write the files of one root
 * folder, read its git state, and run shell commands. A server offers them
 * beside the Studio tools (ServerConfig.extraTools).
 */

export interface CodeToolsOptions {
  /** The folder the file tools reach; the process's working folder when left out. */
  root?: string;
  /** Whether the `shell` tool is offered. */
  shell?: boolean;
  /** The search program `search_code` uses in a git checkout; the installed one when left out, git grep when null. */
  searchProgram?: SearchProgram | null;
}

export interface CodeTools {
  readonly root: string;
  readonly definitions: ToolDefinition[];
  call(name: string, args: Record<string, unknown>): Promise<CodeToolResult>;
}

export interface CodeToolResult {
  content: Array<{ type: 'text'; text: string }>;
  isError?: boolean;
}

export const READ_DEFAULT_LINES = 2000;
export const READ_MAX_LINES = 5000;
const READ_MAX_BYTES = 20 * 1024 * 1024;
const LINE_MAX_CHARS = 2000;
const SEARCH_MAX_LINES = 300;
const TEXT_LIMIT = 60_000;
const WALK_MAX_FILES = 50_000;
/** The git reads a run asks first, asked in the background once the folder is indexed. */
const GIT_STATUS = ['status', '-sb', '--untracked-files=all'];
const GIT_LOG = ['log', '--oneline', '-n', '30', '--no-color'];
/** After a change the code map is made again in the background, when it was asked for this lately. */
const MAP_WANTED_MS = 10 * 60_000;
const MAP_REFRESH_DELAY_MS = 120;
const SKIPPED_FOLDERS = new Set(['.git', 'node_modules', 'dist', 'build', 'out', 'target', '.next', '.cache']);

const text = (value: string): CodeToolResult => ({ content: [{ type: 'text', text: value }] });
const refused = (value: string): CodeToolResult => ({ content: [{ type: 'text', text: value }], isError: true });

const READ: ToolDefinition['annotations'] = { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false };

function definitions(shell: boolean): ToolDefinition[] {
  const list: ToolDefinition[] = [
    {
      name: 'read_file',
      category: 'read',
      description: 'Read a text file of the root folder, with line numbers.',
      annotations: READ,
      inputSchema: {
        type: 'object',
        properties: {
          path: { type: 'string', description: 'File path, from the root.' },
          start_line: { type: 'integer', minimum: 1, description: 'First line, 1 by default.' },
          line_count: { type: 'integer', minimum: 1, maximum: READ_MAX_LINES, description: 'Lines to read, 2000 by default.' },
        },
        required: ['path'],
        additionalProperties: false,
      },
    },
    {
      name: 'search_code',
      category: 'read',
      description: 'Search the files of the root folder for a regular expression (git grep -P).',
      annotations: READ,
      inputSchema: {
        type: 'object',
        properties: {
          pattern: { type: 'string', description: 'Perl-compatible regex.' },
          path: { type: 'string', description: 'A folder, file or glob.' },
          context: { type: 'integer', minimum: 0, maximum: 5, description: 'Lines shown around a match.' },
          output: { type: 'string', enum: ['lines', 'count', 'files'], description: 'lines (default), count or files.' },
          ignore_case: { type: 'boolean', description: 'Match in any case.' },
        },
        required: ['pattern'],
        additionalProperties: false,
      },
    },
    {
      name: 'code_map',
      category: 'read',
      description: 'Find Luau and TypeScript symbols by name, outline a file, or list a folder.',
      annotations: READ,
      inputSchema: {
        type: 'object',
        properties: {
          query: { type: 'string', description: 'A symbol or file name to find.' },
          path: { type: 'string', description: 'A file to outline, a folder.' },
        },
        additionalProperties: false,
      },
    },
    {
      name: 'edit_file',
      category: 'write',
      description: 'Replace exact text in a file: each old_text must occur exactly once.',
      annotations: { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: false },
      inputSchema: {
        type: 'object',
        properties: {
          path: { type: 'string', description: 'File path, from the root.' },
          old_text: { type: 'string', description: 'Exact text to replace.' },
          new_text: { type: 'string', description: 'Text that replaces it.' },
          edits: {
            type: 'array',
            description: 'Several replacements, in order.',
            maxItems: 50,
            items: {
              type: 'object',
              properties: { old_text: { type: 'string' }, new_text: { type: 'string' } },
              required: ['old_text', 'new_text'],
              additionalProperties: false,
            },
          },
        },
        required: ['path'],
        additionalProperties: false,
      },
    },
    {
      name: 'write_file',
      category: 'write',
      description: 'Create a file, or replace a whole file, in the root folder.',
      annotations: { readOnlyHint: false, destructiveHint: true, idempotentHint: true, openWorldHint: false },
      inputSchema: {
        type: 'object',
        properties: {
          path: { type: 'string', description: 'File path, from the root.' },
          content: { type: 'string', description: 'The whole file.' },
        },
        required: ['path', 'content'],
        additionalProperties: false,
      },
    },
    {
      name: 'git',
      category: 'read',
      description: 'Read the git state of the root folder: status, diff, log or show.',
      annotations: READ,
      inputSchema: {
        type: 'object',
        properties: {
          action: { type: 'string', enum: ['status', 'diff', 'log', 'show'], description: 'What to read.' },
          paths: { type: 'array', items: { type: 'string' }, maxItems: 100, description: 'Limit to these paths.' },
          ref: { type: 'string', description: 'A commit or range.' },
          staged: { type: 'boolean', description: 'diff: the staged changes.' },
        },
        required: ['action'],
        additionalProperties: false,
      },
    },
  ];
  if (shell) {
    list.push({
      name: 'shell',
      category: 'write',
      description: `Run a command line on this computer (${process.platform === 'win32' ? 'PowerShell' : 'bash'}), with the user's permissions.`,
      annotations: { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: true },
      inputSchema: {
        type: 'object',
        properties: {
          command: { type: 'string', description: 'The command line.' },
          cwd: { type: 'string', description: 'Folder, the root by default.' },
          timeout_seconds: { type: 'integer', minimum: 1, maximum: SHELL_MAX_TIMEOUT_SECONDS, description: 'Stop after, 120 by default.' },
        },
        required: ['command'],
        additionalProperties: false,
      },
    });
  }
  return list;
}

/** The map's own hints name the repo tool's actions; here they are separate tools. */
export function forTheseTools(answer: string): string {
  return answer
    .replace("{action:'map', query} finds a symbol or a file by name; {action:'map', path} outlines a file or lists a folder.", 'code_map {query} finds a symbol or a file by name; code_map {path} outlines a file or lists a folder.')
    .replace("{action:'search'}", 'search_code');
}

const optionalString = (args: Record<string, unknown>, key: string): string | undefined => {
  const value = args[key];
  if (value === undefined || value === null) return undefined;
  if (typeof value !== 'string') throw new PathRefused(`${key} must be a string.`);
  return value;
};

const requiredString = (args: Record<string, unknown>, key: string): string => {
  const value = optionalString(args, key);
  if (value === undefined) throw new PathRefused(`${key} is required.`);
  return value;
};

const optionalInteger = (args: Record<string, unknown>, key: string, min: number, max: number): number | undefined => {
  const value = args[key];
  if (value === undefined || value === null) return undefined;
  if (typeof value !== 'number' || !Number.isInteger(value) || value < min || value > max) {
    throw new PathRefused(`${key} must be a whole number from ${min} to ${max}.`);
  }
  return value;
};

/** Every place `needle` occurs in `haystack`, without overlaps. */
function occurrences(haystack: string, needle: string): number[] {
  const found: number[] = [];
  for (let at = haystack.indexOf(needle); at !== -1; at = haystack.indexOf(needle, at + needle.length)) found.push(at);
  return found;
}

const lineOf = (textBefore: string): number => textBefore.split('\n').length;

export interface Replacement { old_text: string; new_text: string }

/**
 * Applies every replacement in order, or none: each old_text must occur once in the text as it is
 * after the ones before it. In a CRLF file, a replacement written with LF is matched in CRLF.
 */
export function applyReplacements(original: string, replacements: readonly Replacement[]): { text: string; firstLine: number } | { error: string } {
  const crlf = original.includes('\r\n');
  let current = original;
  let firstLine = Number.POSITIVE_INFINITY;
  for (const [index, replacement] of replacements.entries()) {
    const which = replacements.length === 1 ? 'old_text' : `edits[${index}].old_text`;
    if (replacement.old_text === '') return { error: `${which} is empty.` };
    let oldText = replacement.old_text;
    let newText = replacement.new_text;
    let places = occurrences(current, oldText);
    if (places.length === 0 && crlf && !oldText.includes('\r')) {
      oldText = oldText.replace(/\n/g, '\r\n');
      newText = newText.replace(/\r?\n/g, '\r\n');
      places = occurrences(current, oldText);
    }
    if (places.length === 0) return { error: `${which} was not found in the file. Read the file and copy the text exactly.` };
    if (places.length > 1) return { error: `${which} occurs ${places.length} times. Add lines around it so it occurs once.` };
    firstLine = Math.min(firstLine, lineOf(current.slice(0, places[0])));
    current = current.slice(0, places[0]) + newText + current.slice(places[0] + oldText.length);
  }
  return { text: current, firstLine };
}

/** A search's output, cut to `SEARCH_MAX_LINES` and `TEXT_LIMIT`; a CRLF file's lines lose their carriage return. */
function searchText(output: string): string {
  const lines = output.replace(/\r?\n?$/, '').split(/\r?\n/);
  const kept = lines.slice(0, SEARCH_MAX_LINES);
  const more = lines.length > kept.length ? [`[${lines.length - kept.length} more lines: narrow the path or the pattern, or ask for files.]`] : [];
  return middleCut([...kept, ...more].join('\n'), TEXT_LIMIT);
}

function walkLister(root: string): FileLister {
  return async () => {
    const files: string[] = [];
    const visit = async (folder: string, prefix: string): Promise<void> => {
      if (files.length >= WALK_MAX_FILES) return;
      const entries = await fs.readdir(folder, { withFileTypes: true }).catch(() => []);
      for (const entry of entries) {
        if (files.length >= WALK_MAX_FILES) return;
        const relative = prefix === '' ? entry.name : `${prefix}/${entry.name}`;
        if (entry.isDirectory()) {
          if (!SKIPPED_FOLDERS.has(entry.name)) await visit(path.join(folder, entry.name), relative);
        } else if (entry.isFile()) {
          files.push(relative);
        }
      }
    };
    await visit(root, '');
    return files;
  };
}

export function createCodeTools(options: CodeToolsOptions = {}): CodeTools {
  const workspace: Workspace = createWorkspace(options.root ?? process.cwd());
  const shellOn = options.shell !== false;
  const list = definitions(shellOn);
  let top: Promise<string | null> | undefined;
  /** The top folder of the checkout the root is in, which git's status and diff name their files from; null outside one. */
  const checkoutTop = (): Promise<string | null> => {
    top ??= workspace.git(['rev-parse', '--is-inside-work-tree', '--show-cdup']).then(({ code, stdout }) => {
      const [inside, up = ''] = stdout.split(/\r?\n/);
      return code === 0 && inside === 'true' ? path.join(workspace.root, up) : null;
    }, () => null);
    return top;
  };
  const isRepo = async (): Promise<boolean> => (await checkoutTop()) !== null;
  const program = options.searchProgram === undefined ? installedSearchProgram() : options.searchProgram;
  const searcher = program === null || tooWideToIndex(workspace.root) ? undefined : createSearchClient(program, workspace.root);
  let counting: Promise<void> | undefined;
  let counted = false;
  /** The watcher's count of changes. The first one waits for the program to read the folder once: until it came, git answers by itself. */
  const changes = async (_root: string, files?: boolean): Promise<ChangeCounts> => {
    if (searcher === undefined) throw new Error('no search program');
    if (counted) return searcher.changes(files);
    counting ??= searcher.changes().then(() => {
      counted = true;
      answers.ahead(GIT_STATUS);
      answers.ahead(GIT_LOG);
      refresh();
    }, () => { counting = undefined; });
    throw new Error('the folder is not indexed yet');
  };
  const answers = createGitAnswers({ checkout: workspace.root, git: workspace.git, native: { changes } });
  let map: Promise<CodeMap> | undefined;
  const codeMap = (): Promise<CodeMap> => {
    map ??= isRepo().then((repo) => createCodeMap(workspace.root, repo ? gitFiles(workspace.git) : walkLister(workspace.root)));
    return map;
  };
  /** The files of the code map, kept as git's answers are; where the watcher names the changes since, only those files are read again. */
  let keptMap: { count: number; files: readonly MapFile[] } | undefined;
  let mapAsked = Number.NEGATIVE_INFINITY;
  let mapTimer: NodeJS.Timeout | undefined;
  const mapFiles = async (): Promise<readonly MapFile[]> => {
    if (keptMap !== undefined && searcher !== undefined) {
      const kept = keptMap;
      // As with the count: a program that cannot say leaves the list to git.
      const since = await searcher.changedSince(kept.count).catch(() => null);
      const files = since === null || since.changed === null ? null : mapAfter(workspace.root, kept.files, since.changed);
      if (since !== null && files !== null) {
        // A change while the files were read is past the count: the next call reads it again.
        if (keptMap === kept) keptMap = { count: since.count, files };
        return files;
      }
    }
    const before = await answers.count();
    const files = await (await codeMap()).files();
    if (before !== null && (await answers.count()) === before) keptMap = { count: before, files };
    return files;
  };
  /** Asks again in the background for what was asked lately, when something changed since: the next ask then finds it kept. */
  const refresh = (): void => {
    answers.refresh();
    if (Date.now() - mapAsked > MAP_WANTED_MS) return;
    clearTimeout(mapTimer);
    // A map that fails here fails again, and says why, in the call that needs it.
    mapTimer = setTimeout(() => void mapFiles().catch(() => undefined), MAP_REFRESH_DELAY_MS);
    mapTimer.unref();
  };

  async function readFile(args: Record<string, unknown>): Promise<CodeToolResult> {
    const file = await workspace.resolve(requiredString(args, 'path'));
    const start = optionalInteger(args, 'start_line', 1, Number.MAX_SAFE_INTEGER) ?? 1;
    const count = optionalInteger(args, 'line_count', 1, READ_MAX_LINES) ?? READ_DEFAULT_LINES;
    // In this thread: each trip to Node's file threads and back costs more than the read.
    const stat = statSync(file, { throwIfNoEntry: false });
    if (stat === undefined) return refused(`${workspace.show(file)} does not exist.`);
    if (stat.isDirectory()) return refused(`${workspace.show(file)} is a folder: list it with code_map {path} or search_code.`);
    if (stat.size > READ_MAX_BYTES) return refused(`${workspace.show(file)} is ${stat.size} bytes, more than a read takes.`);
    const bytes = readFileSync(file);
    if (bytes.subarray(0, 8000).includes(0)) return refused(`${workspace.show(file)} is a binary file.`);
    const lines = bytes.toString('utf8').split(/\r?\n/);
    if (lines.length > 1 && lines[lines.length - 1] === '') lines.pop();
    if (start > lines.length) return refused(`${workspace.show(file)} has ${lines.length} lines; start_line ${start} is past its end.`);
    const last = Math.min(lines.length, start + count - 1);
    const body = lines.slice(start - 1, last).map((line, index) => {
      const shown = line.length > LINE_MAX_CHARS ? `${line.slice(0, LINE_MAX_CHARS)} [line cut: ${line.length} characters]` : line;
      return `${start + index}\t${shown}`;
    });
    const head = `${workspace.show(file)}: lines ${start}-${last} of ${lines.length}`;
    const other = isUtf8(bytes) ? [] : ['Not UTF-8 text: each \uFFFD below is another byte in the file.'];
    return text(middleCut([head, ...other, ...body].join('\n'), TEXT_LIMIT * 4));
  }

  /** The folder or file a search or a map is asked for, as the disk has it: what they find is named by its own path, not by a link's. */
  const scopeOf = async (where: string): Promise<string> => {
    const shown = workspace.show(await workspace.resolve(where));
    const place = await placeInside(workspace.root, shown);
    if (place === null) throw new PathRefused(`${where} leads outside the root folder through a link.`);
    return place === '' ? '.' : place;
  };

  async function searchCode(args: Record<string, unknown>): Promise<CodeToolResult> {
    const pattern = requiredString(args, 'pattern');
    const where = optionalString(args, 'path');
    const context = optionalInteger(args, 'context', 0, 5);
    const output = optionalString(args, 'output') ?? 'lines';
    if (!['lines', 'count', 'files'].includes(output)) return refused('output must be lines, count or files.');
    const none = `No match for ${pattern}${where ? ` in ${where}` : ''}.`;
    const pathspecs: string[] = [];
    let scope: { path?: string; glob?: string } = {};
    if (where !== undefined && where.trim() !== '') {
      if (/[*?[]/.test(where)) {
        if (where.includes('..')) return refused(`${where} leaves the root folder.`);
        pathspecs.push(`:(glob)${where}`);
        // A glob with no slash names files of the root folder here, and files at any depth in the program.
        scope = { glob: where.includes('/') ? where : `/${where}` };
      } else {
        const shown = await scopeOf(where);
        pathspecs.push(`:(literal)${shown}`);
        scope = { path: shown };
      }
    }
    const repo = await isRepo();
    // Only in a checkout: outside one, git grep reads the files the ignore files name too.
    if (repo && searcher !== undefined && (scope.glob?.startsWith('/') !== true || await searcher.rootGlobs())) {
      const found = await searcher.search({ pattern, ...scope, output, ...(context ? { context } : {}), ignore_case: args.ignore_case === true });
      if (found.isError) return refused(`The search failed: ${found.text}`);
      return text(found.text === 'No match.' ? none : searchText(found.text));
    }
    const shape = output === 'count' ? ['-c'] : output === 'files' ? ['-l'] : ['-n', '--heading', '--break', ...(context ? [`-C${context}`] : [])];
    // --no-recurse-submodules: a submodule.recurse=true in the user's git config refuses --untracked.
    // quotePath: git writes a path with an accent as escaped bytes, which is the path of no file.
    const base = ['-c', 'core.quotePath=false', 'grep', ...(repo ? ['--untracked', '--no-recurse-submodules'] : ['--no-index']), '--no-color', '-I', ...(args.ignore_case === true ? ['-i'] : []), ...shape];
    let result = await workspace.git([...base, '-P', '-e', pattern, '--', ...pathspecs]);
    if (result.code > 1 && /PCRE|perl/i.test(result.stderr)) result = await workspace.git([...base, '-E', '-e', pattern, '--', ...pathspecs]);
    // The program follows no link; git walks through a junction.
    const { found, note } = await withoutLinked(workspace.root, result, output as 'lines' | 'count' | 'files');
    const noted = note === '' ? '' : `\n${note}`;
    if (found.code === 1 && found.stderr.trim() === '') return text(`${none}${noted}`);
    if (found.code !== 0) return refused(`git grep failed: ${found.stderr.trim()}`);
    return text(`${searchText(found.stdout)}${noted}`);
  }

  async function mapCode(args: Record<string, unknown>): Promise<CodeToolResult> {
    const query = optionalString(args, 'query');
    const where = optionalString(args, 'path');
    mapAsked = Date.now();
    const files = await mapFiles();
    const scope = where !== undefined && where.trim() !== '' ? await scopeOf(where) : undefined;
    if (query !== undefined && query.trim() !== '') return text(forTheseTools(findSymbols(files, query, scope === '.' ? undefined : scope)));
    if (scope !== undefined && scope !== '.') return text(forTheseTools(outlinePath(files, scope)));
    return text(forTheseTools(mapOverview(files)));
  }

  async function editFile(args: Record<string, unknown>): Promise<CodeToolResult> {
    const file = await workspace.resolve(requiredString(args, 'path'));
    const edits = args.edits;
    let replacements: Replacement[];
    if (edits !== undefined) {
      if (!Array.isArray(edits) || edits.length === 0) return refused('edits must be a list of {old_text, new_text}.');
      if (args.old_text !== undefined || args.new_text !== undefined) return refused('Send old_text and new_text, or edits, not both.');
      replacements = edits.map((edit, index) => {
        const entry = (edit ?? {}) as Record<string, unknown>;
        if (typeof entry.old_text !== 'string' || typeof entry.new_text !== 'string') throw new PathRefused(`edits[${index}] needs old_text and new_text as strings.`);
        return { old_text: entry.old_text, new_text: entry.new_text };
      });
    } else {
      replacements = [{ old_text: requiredString(args, 'old_text'), new_text: requiredString(args, 'new_text') }];
    }
    if (statSync(file, { throwIfNoEntry: false })?.isFile() !== true) return refused(`${workspace.show(file)} does not exist: create it with write_file.`);
    const bytes = readFileSync(file);
    // The whole file is written back: read as UTF-8, each byte that is not becomes a replacement character.
    if (!isUtf8(bytes)) return refused(`${workspace.show(file)} is not UTF-8 text, and an edit would damage its other characters: nothing changed. Convert it to UTF-8 first.`);
    const original = bytes.toString('utf8');
    const applied = applyReplacements(original, replacements);
    if ('error' in applied) return refused(`Nothing changed. ${applied.error}`);
    if (applied.text === original) return text(`${workspace.show(file)} already holds that text: nothing changed.`);
    writeWhole(file, applied.text);
    const count = replacements.length;
    return text(`Edited ${workspace.show(file)}${count === 1 ? '' : ` (${count} replacements)`}, from line ${applied.firstLine}.`);
  }

  async function writeFile(args: Record<string, unknown>): Promise<CodeToolResult> {
    const file = await workspace.resolve(requiredString(args, 'path'));
    const content = args.content;
    if (typeof content !== 'string') return refused('content must be a string.');
    const before = statSync(file, { throwIfNoEntry: false });
    if (before?.isDirectory()) return refused(`${workspace.show(file)} is a folder.`);
    const existed = before?.isFile() === true;
    // What a read showed of such a file lost characters, so a whole file written from it would lose them too.
    if (existed && !isUtf8(readFileSync(file))) return refused(`${workspace.show(file)} is not UTF-8 text, and this tool writes UTF-8: nothing changed. Convert it first, or delete it to put a new file in its place.`);
    writeWhole(file, content);
    const lines = content === '' ? 0 : content.split(/\r?\n/).length;
    return text(`${existed ? 'Replaced' : 'Created'} ${workspace.show(file)} (${lines} lines).`);
  }

  async function gitRead(args: Record<string, unknown>): Promise<CodeToolResult> {
    const action = requiredString(args, 'action');
    const ref = optionalString(args, 'ref');
    if (ref !== undefined && (ref.startsWith('-') || /\s/.test(ref))) return refused('ref must be a commit or a range, not an option.');
    const rawPaths = args.paths;
    if (rawPaths !== undefined && !Array.isArray(rawPaths)) return refused('paths must be a list.');
    const paths: string[] = [];
    for (const entry of (rawPaths ?? []) as unknown[]) {
      if (typeof entry !== 'string') return refused('paths must be strings.');
      paths.push(`:(literal)${workspace.show(await workspace.resolve(entry))}`);
    }
    const checkout = await checkoutTop();
    if (checkout === null) return refused(`${workspace.root} is not in a git repository.`);
    const tail = paths.length > 0 ? ['--', ...paths] : [];
    let call: string[];
    switch (action) {
      case 'status': call = [...GIT_STATUS, ...tail]; break;
      case 'diff': call = [...DISK_DIFF, ...(args.staged === true ? ['--staged'] : []), ...(ref ? [ref] : []), ...tail]; break;
      case 'log': call = [...GIT_LOG, ...(ref ? [ref] : []), ...tail]; break;
      case 'show': call = ['show', '--no-color', '--stat', '--patch', ref ?? 'HEAD', ...tail]; break;
      default: return refused('action must be status, diff, log or show.');
    }
    const result = await answers.run(call);
    if (result.code !== 0) return refused(`git ${action} failed: ${result.stderr.trim()}`);
    // A diff of the index or of two commits reads no file of the disk.
    const ofDisk = action === 'diff' && args.staged !== true && ref?.includes('..') !== true;
    const { found, note } = ofDisk ? await diffWithoutLinked(checkout, result) : { found: result, note: '' };
    const output = found.stdout.trimEnd();
    const answer = output === '' ? (action === 'diff' ? 'No changes.' : 'Nothing to show.') : middleCut(output, TEXT_LIMIT);
    return text(note === '' ? answer : `${answer}\n${note}`);
  }

  async function shell(args: Record<string, unknown>): Promise<CodeToolResult> {
    const command = requiredString(args, 'command');
    if (command.trim() === '') return refused('command is empty.');
    const where = optionalString(args, 'cwd');
    const cwd = where === undefined || where.trim() === '' ? workspace.root : path.resolve(workspace.root, where);
    const forbidden = forbiddenCommand(command, process.platform, commandHost(cwd));
    if (forbidden !== null) return refused(forbidden);
    if (statSync(cwd, { throwIfNoEntry: false })?.isDirectory() !== true) return refused(`${cwd} is not a folder.`);
    const timeout = optionalInteger(args, 'timeout_seconds', 1, SHELL_MAX_TIMEOUT_SECONDS) ?? SHELL_DEFAULT_TIMEOUT_SECONDS;
    const result = await runShell(command, cwd, timeout, cwd === workspace.root ? answers : undefined);
    const answer = shellResultText(result);
    return result.code === 0 && !result.timedOut ? text(answer) : refused(answer);
  }

  const handlers: Record<string, (args: Record<string, unknown>) => Promise<CodeToolResult>> = {
    read_file: readFile,
    search_code: searchCode,
    code_map: mapCode,
    edit_file: editFile,
    write_file: writeFile,
    git: gitRead,
    ...(shellOn ? { shell } : {}),
  };

  return {
    root: workspace.root,
    definitions: list,
    async call(name, args) {
      const handler = handlers[name];
      if (handler === undefined) return refused(`Unknown tool: ${name}`);
      try {
        return await handler(args ?? {});
      } catch (error) {
        if (error instanceof PathRefused) return refused(error.message);
        return refused(`${name} failed: ${error instanceof Error ? error.message : String(error)}`);
      } finally {
        // At any code tool, not at the server's start: a server used only for Studio starts no PowerShell and indexes no folder.
        if (shellOn) warmShell();
        if (counted) refresh();
        else void answers.count();
      }
    },
  };
}

