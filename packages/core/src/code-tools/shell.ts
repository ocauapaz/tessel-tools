import { execFile } from 'node:child_process';
import { existsSync } from 'node:fs';

import { PIPE_GRACE_MS, PIPE_QUIET_MS } from './child-end.js';
import { windowsGit } from './git-program.js';
import { plainCommand, type PlainStep } from './plain-command.js';
import { KEPT_CHARS, nodeShellSpawn, plainStderr, runProcess, shellInvocation, warmShellScript, type Captured } from './shell-process.js';
import { createWarmShells, type WarmShells } from './warm-shell.js';
import { windowsShell } from './windows-shell.js';

export const SHELL_DEFAULT_TIMEOUT_SECONDS = 120;
export const SHELL_MAX_TIMEOUT_SECONDS = 3600;
/** The most of each stream a result keeps: its start and its end, with the middle cut. */
export const SHELL_STREAM_LIMIT = 30_000;

export interface ShellResult {
  code: number | null;
  /** Each stream, cut to `SHELL_STREAM_LIMIT`. */
  stdout: string;
  stderr: string;
  timedOut: boolean;
  seconds: number;
}

/** The start and the end of a long text, with a note where the middle was cut. */
export function middleCut(text: string, limit: number = SHELL_STREAM_LIMIT): string {
  return cutStream({ head: text, tail: text, chars: text.length }, limit);
}

/** `middleCut` of a stream kept in two parts: `head` is its start, `tail` its end, `chars` its whole length. */
function cutStream({ head, tail, chars }: { head: string; tail: string; chars: number }, limit: number = SHELL_STREAM_LIMIT): string {
  if (chars <= limit) return head;
  const half = Math.floor(limit / 2);
  return `${head.slice(0, half)}\n[... ${chars - limit} characters cut ...]\n${tail.slice(-half)}`;
}

/** One stream's start (to `HEAD_KEPT_CHARS`), end (to `KEPT_CHARS`) and whole length. */
type Stream = { head: string; tail: string; chars: number };

const streamOf = (tail: string, whole: Captured['stdoutWhole']): Stream => ({ head: whole?.head ?? tail, tail, chars: whole?.chars ?? tail.length });

const joined = (first: Stream, next: Stream): Stream => ({
  head: first.chars > first.head.length ? first.head : first.head + next.head,
  tail: (first.tail + next.tail).slice(-KEPT_CHARS),
  chars: first.chars + next.chars,
});

function killTree(pid: number): Promise<void> {
  if (process.platform === 'win32') {
    return new Promise((resolve) => execFile('taskkill', ['/pid', String(pid), '/T', '/F'], { windowsHide: true }, () => resolve()));
  }
  try {
    process.kill(-pid, 'SIGKILL');
  } catch {
    // The group already ended.
  }
  return Promise.resolve();
}

let warmShells: WarmShells | undefined;

/** The PowerShells started before their command, on Windows: PowerShell's start is most of a short command's time. */
function warm(): WarmShells | undefined {
  if (process.platform === 'win32') warmShells ??= createWarmShells({ powershell: windowsShell().file, spawn: nodeShellSpawn });
  return warmShells;
}

/** Starts PowerShells for the next commands and keeps the ones that wait, once the caller's answer went out. */
export function warmShell(): void {
  // Starting a PowerShell holds the event loop a few milliseconds.
  setImmediate(() => warm()?.prepare(process.env));
}

/** Ends the PowerShells that wait. */
export const disposeShells = (): void => warmShells?.dispose();

const shown = ({ head, tail, chars }: Stream): string => cutStream({ head: head.trimEnd(), tail: tail.trimEnd(), chars });

const GIT_AT_ONCE = 4;

/** The steps of a plain command line in turn, with the exit code PowerShell gives the line: the last step's that ran. */
async function runSteps(steps: readonly PlainStep[], git: (args: readonly string[]) => Promise<Captured>): Promise<Omit<ShellResult, 'seconds'>> {
  let stdout: Stream = { head: '', tail: '', chars: 0 };
  let stderr = stdout;
  let code: number | null = 0;
  // Each step only reads, so those that run in any case start ahead of their turn, at most GIT_AT_ONCE at a time.
  const running = new Map<PlainStep, Promise<Captured>>();
  for (const [index, step] of steps.entries()) {
    for (const ahead of steps.slice(index, index + GIT_AT_ONCE)) {
      if (ahead.run === 'git' && ahead.join === ';' && !running.has(ahead)) running.set(ahead, git(ahead.args));
    }
    if (step.join !== ';' && (step.join === '&&') !== (code === 0)) continue;
    if (step.run === 'echo') {
      const line = `${step.args.join('\n')}\n`;
      stdout = joined(stdout, { head: line, tail: line, chars: line.length });
      code = 0;
      continue;
    }
    const result = await (running.get(step) ?? git(step.args));
    if (result.startError !== undefined) throw new Error(result.startError);
    stdout = joined(stdout, streamOf(result.stdout, result.stdoutWhole));
    stderr = joined(stderr, streamOf(result.stderr, result.stderrWhole));
    code = result.code;
    if (result.timedOut) return { code, stdout: shown(stdout), stderr: shown(stderr), timedOut: true };
  }
  return { code, stdout: shown(stdout), stderr: shown(stderr), timedOut: false };
}

/**
 * Runs one command line to its end or its timeout; the timeout stops the command and everything it started. On
 * Windows a line of git reads and echoes runs without a shell; any other runs in a PowerShell that already started when one waits, and each runs one command, so no state
 * passes between commands. It answers when the command ends, also when a process the command left running still holds
 * its output open.
 */
export async function runShell(command: string, cwd: string, timeoutSeconds: number): Promise<ShellResult> {
  const started = Date.now();
  const deps = { spawn: nodeShellSpawn, killTree, env: process.env };
  const run = (use: typeof deps, file: string, args: readonly string[], marker?: string): Promise<Captured> =>
    runProcess(use, file, args, cwd, Math.max(1, started + timeoutSeconds * 1000 - Date.now()), undefined, PIPE_GRACE_MS, PIPE_QUIET_MS, marker);
  const git = process.platform === 'win32' ? windowsGit() : null;
  const steps = git === null ? null : plainCommand(command, { chains: windowsShell().file.endsWith('pwsh.exe') });
  if (git !== null && steps !== null) return { ...await runSteps(steps, (args) => run(deps, git, args)), seconds: (Date.now() - started) / 1000 };
  let result: Captured;
  if (process.platform === 'win32') {
    const waiting = warm()?.take(process.env) ?? null;
    const cold = shellInvocation(command, 'win32', windowsShell().file, waiting?.marker);
    result = waiting === null
      ? await run({ ...deps, env: { ...process.env, ...cold.env } }, cold.file, cold.args, cold.marker)
      : await run({ ...deps, spawn: () => { waiting.run(warmShellScript(command, cwd)); return waiting.child; } }, cold.file, cold.args, cold.marker);
  } else {
    result = await run(deps, existsSync('/bin/bash') ? '/bin/bash' : '/bin/sh', ['-c', command]);
  }
  if (result.startError !== undefined) throw new Error(result.startError);
  return {
    code: result.code,
    stdout: shown(streamOf(result.stdout, result.stdoutWhole)),
    stderr: shown(streamOf(plainStderr(result.stderr), result.stderrWhole?.head.includes('<Objs') ? undefined : result.stderrWhole)),
    timedOut: result.timedOut,
    seconds: (Date.now() - started) / 1000,
  };
}

export function shellResultText(result: ShellResult): string {
  const head = result.timedOut
    ? `Stopped after ${Math.round(result.seconds)} s: the command reached its timeout.`
    : `Exit code ${result.code ?? 'unknown'} after ${result.seconds.toFixed(1)} s.`;
  const parts = [head];
  if (result.stdout.trim() !== '') parts.push(`stdout:\n${result.stdout}`);
  if (result.stderr.trim() !== '') parts.push(`stderr:\n${result.stderr}`);
  return parts.join('\n\n');
}
