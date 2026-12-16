import { execFile, spawn } from 'node:child_process';
import { existsSync } from 'node:fs';

import { windowsShell } from './windows-shell.js';

export const SHELL_DEFAULT_TIMEOUT_SECONDS = 120;
export const SHELL_MAX_TIMEOUT_SECONDS = 3600;
/** The most of each stream a result keeps: its start and its end, with the middle cut. */
export const SHELL_STREAM_LIMIT = 30_000;

export interface ShellResult {
  code: number | null;
  stdout: string;
  stderr: string;
  timedOut: boolean;
  seconds: number;
}

/** The program and arguments that run `command` here: PowerShell on Windows, bash (or sh) elsewhere. */
export function shellInvocation(command: string, platform: NodeJS.Platform = process.platform): { file: string; args: string[]; description: string } {
  if (platform === 'win32') {
    const shell = windowsShell();
    // The exit code is the last native command's, or 1 when the last statement failed.
    const script = [
      '$ProgressPreference = "SilentlyContinue"',
      '[Console]::OutputEncoding = [System.Text.Encoding]::UTF8',
      command,
      '$__ok = $?; if ($LASTEXITCODE) { exit $LASTEXITCODE }; if (-not $__ok) { exit 1 }',
    ].join('\n');
    return {
      file: shell.file,
      args: ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-EncodedCommand', Buffer.from(script, 'utf16le').toString('base64')],
      description: shell.description,
    };
  }
  const bash = existsSync('/bin/bash');
  return { file: bash ? '/bin/bash' : '/bin/sh', args: ['-c', command], description: bash ? 'bash -c' : 'sh -c' };
}

/** The start and the end of a long text, with a note where the middle was cut. */
export function middleCut(text: string, limit: number = SHELL_STREAM_LIMIT): string {
  if (text.length <= limit) return text;
  const half = Math.floor(limit / 2);
  return `${text.slice(0, half)}\n[... ${text.length - limit} characters cut ...]\n${text.slice(text.length - half)}`;
}

function killTree(pid: number): void {
  if (process.platform === 'win32') {
    execFile('taskkill', ['/pid', String(pid), '/T', '/F'], { windowsHide: true }, () => {});
    return;
  }
  try {
    process.kill(-pid, 'SIGKILL');
  } catch {
    // The group already ended.
  }
}

/** Runs one command line to its end or its timeout; the timeout stops the command and everything it started. */
export function runShell(command: string, cwd: string, timeoutSeconds: number): Promise<ShellResult> {
  const { file, args } = shellInvocation(command);
  const started = Date.now();
  return new Promise((resolve, reject) => {
    const child = spawn(file, args, {
      cwd,
      env: process.env,
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
      detached: process.platform !== 'win32',
    });
    const out: Buffer[] = [];
    const err: Buffer[] = [];
    child.stdout.on('data', (chunk: Buffer) => out.push(chunk));
    child.stderr.on('data', (chunk: Buffer) => err.push(chunk));
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      if (child.pid !== undefined) killTree(child.pid);
    }, timeoutSeconds * 1000);
    child.on('error', (error) => {
      clearTimeout(timer);
      reject(error);
    });
    child.on('close', (code) => {
      clearTimeout(timer);
      resolve({
        code,
        stdout: Buffer.concat(out).toString('utf8'),
        stderr: Buffer.concat(err).toString('utf8'),
        timedOut,
        seconds: (Date.now() - started) / 1000,
      });
    });
  });
}

export function shellResultText(result: ShellResult): string {
  const head = result.timedOut
    ? `Stopped after ${Math.round(result.seconds)} s: the command reached its timeout.`
    : `Exit code ${result.code ?? 'unknown'} after ${result.seconds.toFixed(1)} s.`;
  const parts = [head];
  if (result.stdout.trim() !== '') parts.push(`stdout:\n${middleCut(result.stdout.trimEnd())}`);
  if (result.stderr.trim() !== '') parts.push(`stderr:\n${middleCut(result.stderr.trimEnd())}`);
  return parts.join('\n\n');
}
