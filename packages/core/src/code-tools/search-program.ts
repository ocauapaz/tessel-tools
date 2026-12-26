import { spawn, type ChildProcess } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readdirSync, renameSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';

import type { PathChange } from './code-map.js';
import type { ChangeCounts } from './git-answers.js';

/**
 * tessel-search: a program that keeps a folder's files indexed in memory, watches them, and answers
 * a search in milliseconds with the lines `git grep -P --untracked --heading --break` prints. It is
 * optional: `search_code` uses it when it is installed, and git grep when it is not.
 */

/** How to start the program; the folder to search follows as `mcp --root <folder>`. */
export type SearchProgram = Readonly<{ file: string; args: readonly string[] }>;

export type SearchAnswer = Readonly<{ text: string; isError: boolean }>;

/** The first search of a large folder on a busy computer builds its index. */
const ANSWER_LIMIT_MS = 60_000;

/** The installed program, or null. `tessel-search install` puts it there. */
export function installedSearchProgram(home: string = os.homedir()): SearchProgram | null {
  const file = path.join(home, '.tessel-search', 'bin', process.platform === 'win32' ? 'tessel-search.exe' : 'tessel-search');
  return existsSync(file) ? { file, args: [] } : null;
}

/**
 * The program a package carries for this system in `folder` (`npm run stage:search`), or null when it has none for it.
 * It runs from a copy of its own version in the home folder: its background process outlives the server, and Windows
 * lets no update replace a program that runs.
 */
export function bundledSearchProgram(folder: string, home: string = os.homedir()): SearchProgram | null {
  const ending = `-${process.platform}-${process.arch}${process.platform === 'win32' ? '.exe' : ''}`;
  const name = existsSync(folder) ? readdirSync(folder).find((file) => file.startsWith('tessel-search-') && file.endsWith(ending)) : undefined;
  if (name === undefined) return null;
  const file = path.join(home, '.tessel-search', 'bin', name);
  if (!existsSync(file)) {
    mkdirSync(path.dirname(file), { recursive: true });
    // Renamed into place whole: another server can start at the same moment.
    const coming = `${file}.${process.pid}.new`;
    copyFileSync(path.join(folder, name), coming);
    renameSync(coming, file);
  }
  return { file, args: [] };
}

/** Whether the program refuses `root` as too wide to index: a drive, the home folder or a folder above it. */
export function tooWideToIndex(root: string, home: string = os.homedir()): boolean {
  const down = path.relative(root, home);
  return path.dirname(root) === root || (!down.startsWith('..') && !path.isAbsolute(down));
}

type Waiting = Readonly<{ resolve(answer: SearchAnswer): void; reject(error: Error): void }>;
/** `queued`: questions asked while the program answers one (`busy`). It answers a line at a time. */
type Session = { child: ChildProcess; waiting: Map<number, Waiting>; queued: string[]; busy: boolean; ended: boolean };

type Reply = { id?: number; error?: { message?: string }; result?: { content?: Array<{ text?: string }>; isError?: boolean; serverInfo?: { version?: string } } };

export type SearchClient = Readonly<{
  search(args: Record<string, unknown>): Promise<SearchAnswer>;
  /**
   * How many changes the watcher saw in the folder, once it reported every change made before this call: two equal
   * counts mean nothing changed between them. A program that also watches the git folder of a worktree says so
   * (`outside`); an older one gives a plain number. It throws where the program is older than the count (0.4.0).
   * `files`: for an answer that reads the files. Windows reports a write only when the program closes the file, so the
   * tracked files are looked at too, and it throws there where the program is too old to do that.
   */
  changes(files?: boolean): Promise<ChangeCounts>;
  /**
   * That count, and each path that changed past the count `since`; null where the program cannot name them all. It is for
   * an answer that reads the files, so it throws where `changes(true)` does.
   */
  changedSince(since: number): Promise<Readonly<{ count: number; changed: readonly PathChange[] | null }>>;
  /** Whether a glob that starts with / names files of the root alone, which a program older than 0.4.0 does not know. */
  rootGlobs(): Promise<boolean>;
}>;

/** Whether a version is 0.4.0 or later. */
const countsChanges = (version: string): boolean => {
  const [major = 0, minor = 0] = version.split('.').map(Number);
  return major > 0 || minor >= 4;
};

/**
 * The searches of one folder over one process of the program (MCP on stdio, one JSON message a line), started
 * at the first search. A process that ended fails the searches that waited for it, and the next search starts
 * another. Its stdin closes when this process ends, which ends it too.
 */
export function createSearchClient(program: SearchProgram, root: string): SearchClient {
  let session: Session | undefined;
  /** The version of the program that answers, from its greeting. */
  let version = '';
  let lastId = 0;

  // Questions that waited go as one JSON-RPC batch: the program looks at the folder once for all of them.
  const sendQueued = (open: Session): void => {
    if (open.busy || open.queued.length === 0) return;
    const lines = open.queued.splice(0);
    open.busy = true;
    open.child.stdin?.write(`${lines.length === 1 ? lines[0] : `[${lines.join(',')}]`}\n`);
  };

  const start = (): Session => {
    const child = spawn(program.file, [...program.args, 'mcp', '--root', root], { stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true });
    const opened: Session = { child, waiting: new Map(), queued: [], busy: false, ended: false };
    const end = (why: string): void => {
      opened.ended = true;
      for (const { reject } of opened.waiting.values()) reject(new Error(`the search program ended: ${why}`));
      opened.waiting.clear();
    };
    child.on('error', (error) => end(error.message));
    child.on('exit', (code, signal) => end(`exit code ${code ?? signal}`));
    // A write to a process that just ended: its exit, above, is the answer.
    child.stdin?.on('error', () => undefined);
    createInterface({ input: child.stdout! }).on('line', (line) => {
      let answered: Reply | Reply[];
      try {
        answered = JSON.parse(line) as Reply | Reply[];
      } catch {
        // Its background process ended in the middle of this answer (an update): it closes the line with an empty batch,
        // and the whole answer follows.
        if (line.endsWith('[]')) return;
        // What it answers from here on cannot be trusted to match its question.
        end(`it wrote a line that is not JSON: ${line.slice(0, 200)}`);
        child.kill();
        return;
      }
      opened.busy = false;
      sendQueued(opened);
      for (const reply of Array.isArray(answered) ? answered : [answered]) {
        const asked = reply.id === undefined ? undefined : opened.waiting.get(reply.id);
        if (reply.id === undefined || asked === undefined) continue;
        opened.waiting.delete(reply.id);
        version = reply.result?.serverInfo?.version ?? version;
        if (reply.error !== undefined) asked.reject(new Error(reply.error.message ?? 'the search program answered an error'));
        else asked.resolve({ text: (reply.result?.content ?? []).map((block) => block.text ?? '').join('\n'), isError: reply.result?.isError === true });
      }
    });
    // It must not keep this process from ending; the timer of a search does while one waits.
    child.unref();
    for (const pipe of [child.stdin, child.stdout]) (pipe as { unref?(): void } | null)?.unref?.();
    return opened;
  };

  const ask = (open: Session, method: string, params: Record<string, unknown>): Promise<SearchAnswer> => {
    lastId += 1;
    const id = lastId;
    return new Promise<SearchAnswer>((resolve, reject) => {
      const timer = setTimeout(() => {
        open.waiting.delete(id);
        open.child.kill();
        reject(new Error(`the search program gave no answer in ${ANSWER_LIMIT_MS / 1000} s`));
      }, ANSWER_LIMIT_MS);
      open.waiting.set(id, {
        resolve(answer) { clearTimeout(timer); resolve(answer); },
        reject(error) { clearTimeout(timer); reject(error); },
      });
      open.queued.push(JSON.stringify({ jsonrpc: '2.0', id, method, params }));
      sendQueued(open);
    });
  };

  let greeted: Promise<Session> | undefined;
  const opened = (): Promise<Session> => {
    if (greeted === undefined || session === undefined || session.ended) {
      const open = start();
      session = open;
      greeted = ask(open, 'initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'tessel-tools', version: '1' } }).then(() => {
        open.child.stdin?.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
        return open;
      });
    }
    return greeted;
  };

  const askChanges = async (args: Record<string, unknown>): Promise<string> => {
    const open = await opened();
    if (!countsChanges(version)) throw new Error(`tessel-search ${version} counts no changes`);
    const answer = await ask(open, 'tools/call', { name: 'changes', arguments: args });
    if (answer.isError) throw new Error(`tessel-search gave no count: ${answer.text}`);
    return answer.text;
  };

  const changes = async (files = false): Promise<ChangeCounts> => {
    const answer = await askChanges({ refs: true, files });
    const said = JSON.parse(answer) as number | { count: number; refs: number; files?: boolean };
    const looked = typeof said !== 'number' && said.files === true;
    if (files && !looked && process.platform === 'win32') throw new Error(`tessel-search ${version} does not see a write to a file that is still open`);
    const found = typeof said === 'number' ? { all: said, refs: said, outside: false } : { all: said.count, refs: said.refs, outside: true };
    if (!Number.isSafeInteger(found.all) || !Number.isSafeInteger(found.refs)) throw new Error(`tessel-search gave no count: ${answer}`);
    return found;
  };
  return {
    search: async (args) => ask(await opened(), 'tools/call', { name: 'search', arguments: args }),
    changes,
    changedSince: async (since) => {
      // The look at the tracked files counts a write to one that is still open: only then can the program name it.
      if (process.platform === 'win32') await changes(true);
      return JSON.parse(await askChanges({ since })) as { count: number; changed: PathChange[] | null };
    },
    rootGlobs: async () => {
      await opened();
      return countsChanges(version);
    },
  };
}
