import { execFile } from 'node:child_process';
import { existsSync } from 'node:fs';

import { PIPE_GRACE_MS, PIPE_QUIET_MS } from './child-end.js';
import type { GitAnswers } from './git-answers.js';
import { windowsGit } from './git-program.js';
import { plainCommand, steadyGitRead } from './plain-command.js';
import { runPlainSteps } from './plain-run.js';
import { HEAD_KEPT_CHARS, KEPT_CHARS, nodeShellSpawn, plainStderr, runProcess, shellInvocation, warmShellScript, type Captured } from './shell-process.js';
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

/** One git read of a command line, by an answer kept from before when the checkout has not changed since. */
async function keptGit(answers: GitAnswers, args: readonly string[], run: () => Promise<Captured>): Promise<Captured> {
  let own: Captured | undefined;
  const { code, stdout, stderr } = await answers.run(args, undefined, async () => {
    own = await run();
    // Whole streams, or none that is kept: one longer than its start here is longer than any answer kept.
    return { code: own.code ?? -1, stdout: own.stdoutWhole?.head ?? own.stdout, stderr: own.stderrWhole?.head ?? own.stderr };
  });
  const whole = (text: string) => ({ head: text.slice(0, HEAD_KEPT_CHARS), chars: text.length });
  return own ?? {
    code, stdout: stdout.slice(-KEPT_CHARS), stderr: stderr.slice(-KEPT_CHARS), timedOut: false, cancelled: false,
    stdoutWhole: whole(stdout), stderrWhole: whole(stderr),
  };
}

/**
 * Runs one command line to its end or its timeout; the timeout stops the command and everything it started. On
 * Windows a line of git reads and echoes runs without a shell; any other runs in a PowerShell that already started when one waits, and each runs one command, so no state
 * passes between commands. It answers when the command ends, also when a process the command left running still holds
 * its output open. `gitAnswers` keeps the answers of git's reads in `cwd`.
 */
export async function runShell(command: string, cwd: string, timeoutSeconds: number, gitAnswers?: GitAnswers): Promise<ShellResult> {
  const started = Date.now();
  const deps = { spawn: nodeShellSpawn, killTree, env: process.env };
  const run = (use: typeof deps, file: string, args: readonly string[], marker?: string): Promise<Captured> =>
    runProcess(use, file, args, cwd, Math.max(1, started + timeoutSeconds * 1000 - Date.now()), undefined, PIPE_GRACE_MS, PIPE_QUIET_MS, marker);
  const git = process.platform === 'win32' ? windowsGit() : null;
  const steps = git === null ? null : plainCommand(command, { chains: windowsShell().file.endsWith('pwsh.exe') });
  let result: Captured;
  if (git !== null && steps !== null) {
    result = await runPlainSteps(steps, (args) => (gitAnswers !== undefined && steadyGitRead(args)
      ? keptGit(gitAnswers, args, () => run(deps, git, args))
      : run(deps, git, args)));
  } else if (process.platform === 'win32') {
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
    stderr: shown(streamOf(plainStderr(result.stderr), /<Objs|#< CLIXML/.test(result.stderrWhole?.head ?? '') ? undefined : result.stderrWhole)),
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
