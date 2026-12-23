import { spawn, type ChildProcess } from 'node:child_process';
import { existsSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';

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

/** Whether the program refuses `root` as too wide to index: a drive, the home folder or a folder above it. */
export function tooWideToIndex(root: string, home: string = os.homedir()): boolean {
  const down = path.relative(root, home);
  return path.dirname(root) === root || (!down.startsWith('..') && !path.isAbsolute(down));
}

type Waiting = Readonly<{ resolve(answer: SearchAnswer): void; reject(error: Error): void }>;
/** `queued`: questions asked while the program answers one (`busy`). It answers a line at a time. */
type Session = { child: ChildProcess; waiting: Map<number, Waiting>; queued: string[]; busy: boolean; ended: boolean };

type Reply = { id?: number; error?: { message?: string }; result?: { content?: Array<{ text?: string }>; isError?: boolean } };

/**
 * The searches of one folder over one process of the program (MCP on stdio, one JSON message a line), started
 * at the first search. A process that ended fails the searches that waited for it, and the next search starts
 * another. Its stdin closes when this process ends, which ends it too.
 */
export function createSearchClient(program: SearchProgram, root: string): (args: Record<string, unknown>) => Promise<SearchAnswer> {
  let session: Session | undefined;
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

  return async (args) => {
    if (session === undefined || session.ended) {
      session = start();
      const opened = session;
      await ask(opened, 'initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'tessel-tools', version: '1' } });
      opened.child.stdin?.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
    }
    return ask(session, 'tools/call', { name: 'search', arguments: args });
  };
}
