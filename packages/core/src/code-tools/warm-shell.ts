import type { ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import net from "node:net";
import os from "node:os";

import { newEndMarker, POWERSHELL_ARGS, powerShellRunner, psQuote, warmShellScript, type ShellSpawn } from "./shell-process.js";

/**
 * PowerShells started before the command they will run. A `shell` command pays PowerShell's
 * start (about 400 ms) before its first line; a process that already started, loaded its first
 * cmdlets and waits for a script takes the command at once. Each one runs one command and exits,
 * as a process started for the command does, so no state passes from a command to the next.
 *
 * The script reaches the process over a named pipe of its own, not over stdin: stdin stays the
 * null device a `shell` command always had, since a program that finds a pipe there reads it
 * (ripgrep with no path searches stdin instead of the folder).
 */

/**
 * How many started PowerShells wait at most. Each command takes one and starts one, so in a burst a process has the
 * time of this many commands to start: with 2, ten back-to-back commands took 2.6 s; with 3, 2.2 s.
 */
export const WARM_SHELL_LIMIT = 3;
/** How long they wait for a command before they are ended: a burst of commands keeps them, an idle chat does not. */
export const WARM_SHELL_IDLE_MS = 5 * 60_000;

/** One started PowerShell, taken for a command: `run` hands it the script, once; `marker` is the end marker it writes. */
export type WarmShell = Readonly<{ child: ChildProcess; marker: string; run(script: string): void }>;

export type WarmShells = Readonly<{
  /** A started PowerShell with this environment, or null when none waits. It is the caller's from then on. */
  take(env: NodeJS.ProcessEnv): WarmShell | null;
  /** Starts more for this environment until `WARM_SHELL_LIMIT` wait. */
  prepare(env: NodeJS.ProcessEnv): void;
  /** Ends every one that waits. */
  dispose(): void;
  /** How many wait. */
  waiting(): number;
}>;

export type WarmShellDeps = Readonly<{
  /** The PowerShell program (`windowsShell().file`). */
  powershell: string;
  spawn: ShellSpawn;
  idleMs?: number;
  limit?: number;
}>;

/**
 * What a started PowerShell runs: it connects to its pipe, uses once what every command uses (a
 * cmdlet, a script block, a program), so the command does not pay their first use, then reads
 * the script to the pipe's end and runs it (`powerShellRunner`, which ends with `marker`). An empty
 * script is Tessel ending a process it did not need. Before it waits it runs two command scripts of its
 * own in `folder`, where it waits, as the runner runs the command's, and writes nothing to each stream
 * once: their first use costs PowerShell several milliseconds, which the command paid (echo 22 to 11 ms). It also uses
 * the common cmdlets once, which takes about 0.2 s of a start that nobody waits for.
 */
export function warmBootstrap(pipe: string, marker: string, folder: string = os.homedir()): string {
  return [
    "$ProgressPreference = 'SilentlyContinue'",
    "if ($PSStyle) { $PSStyle.OutputRendering = 'PlainText' }",
    "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8",
    `$__tesselPipe = [System.IO.Pipes.NamedPipeClientStream]::new('.', '${pipe}', [System.IO.Pipes.PipeDirection]::In)`,
    "$__tesselPipe.Connect(10000)",
    "$null = Set-Location -LiteralPath (Get-Location).ProviderPath",
    "$null = Write-Output 0",
    "$null = . ([scriptblock]::Create('if ($? -or ($LASTEXITCODE -eq 0 -and $Error.Count -gt 0)) { 0 }'))",
    "& cmd.exe /d /c exit 0",
    // The runner's Invoke-Expression and the table format of the first object a command prints.
    "$null = Invoke-Expression '[pscustomobject]@{ A = 0 } | Out-String'",
    // An error's text: its first one in a process took about 100 ms to format.
    "$null = Write-Error 'warm' 2>&1 | Out-String",
    // The cmdlets most commands use, on PowerShell's own folder: the first use of each costs 5 to 100 ms.
    "$null = Get-ChildItem -LiteralPath $PSHOME | Select-Object -First 3 | Out-String",
    "$__tesselFile = Get-ChildItem -LiteralPath $PSHOME -File | Select-Object -First 1",
    "$null = $__tesselFile | Out-String",
    "$null = Get-Content -LiteralPath $__tesselFile.FullName -TotalCount 1",
    "$null = Test-Path -LiteralPath $__tesselFile.FullName; $null = Get-Item -LiteralPath $__tesselFile.FullName",
    "$null = 'a' | Select-String a | Out-String; $null = Get-Date | Out-String",
    "$null = 1, 2 | Where-Object { $_ } | ForEach-Object { $_ } | Sort-Object | Measure-Object | Out-String",
    "Remove-Variable __tesselFile",
    `Invoke-Expression ${psQuote(warmShellScript("$null = 0", folder))} | Out-Default`,
    `Invoke-Expression ${psQuote(warmShellScript("$null = 1", folder))} | Out-Default`,
    "$__tesselCode = $null; $global:LASTEXITCODE = 0",
    "[Console]::Out.Write(''); [Console]::Out.Flush(); [Console]::Error.Write(''); [Console]::Error.Flush()",
    "$Error.Clear()",
    "$__tesselReader = [System.IO.StreamReader]::new($__tesselPipe, [System.Text.Encoding]::UTF8)",
    "$__tesselScript = $__tesselReader.ReadToEnd()",
    "$__tesselReader.Dispose()",
    "if ($__tesselScript.Length -eq 0) { exit 0 }",
    powerShellRunner(marker),
  ].join("\n");
}

type Entry = {
  child: ChildProcess;
  marker: string;
  server: net.Server;
  env: NodeJS.ProcessEnv;
  /** The pipe's end on Tessel's side, once the process connected. */
  socket: net.Socket | null;
  /** The script of the command that took it, until the process connected. */
  script: string | null;
};

const sameEnv = (a: NodeJS.ProcessEnv, b: NodeJS.ProcessEnv): boolean => {
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every((key) => a[key] === b[key]);
};

const alive = (child: ChildProcess): boolean => child.exitCode === null && child.signalCode === null;

/** Whether a waiting process keeps Tessel's own process from ending: it must not, until a command takes it. */
function hold(entry: Entry, on: boolean): void {
  for (const handle of [entry.child, entry.child.stdout, entry.child.stderr, entry.socket]) {
    const part = handle as { ref?(): void; unref?(): void } | null;
    if (on) part?.ref?.();
    else part?.unref?.();
  }
}

export function createWarmShells(deps: WarmShellDeps): WarmShells {
  const limit = deps.limit ?? WARM_SHELL_LIMIT;
  const idleMs = deps.idleMs ?? WARM_SHELL_IDLE_MS;
  let entries: Entry[] = [];
  let idle: NodeJS.Timeout | undefined;

  const send = (entry: Entry): void => {
    if (entry.socket === null || entry.script === null) return;
    const socket = entry.socket;
    // The end waits until the process read the script; the handle then closes, which is the pipe's end for the reader.
    socket.end(entry.script, "utf8", () => socket.destroy());
  };

  const forget = (entry: Entry): void => {
    entries = entries.filter((other) => other !== entry);
  };

  const end = (entry: Entry): void => {
    forget(entry);
    entry.server.close();
    // A closed pipe is an empty script, so the process exits by itself; the kill covers one that never connected.
    entry.socket?.destroy();
    if (alive(entry.child)) entry.child.kill();
  };

  /** Whether a process started. */
  const start = (env: NodeJS.ProcessEnv): boolean => {
    const pipe = `tessel-shell-${randomUUID()}`;
    const marker = newEndMarker();
    const server = net.createServer();
    let child: ChildProcess;
    try {
      server.listen(`\\\\.\\pipe\\${pipe}`);
      child = deps.spawn(deps.powershell, [
        ...POWERSHELL_ARGS, Buffer.from(warmBootstrap(pipe, marker), "utf16le").toString("base64"),
        // The home folder: a process that waits in the project's folder would keep it from being renamed or removed.
      ], { cwd: os.homedir(), env });
    } catch {
      // No started PowerShell: the command starts its own, as it does with none waiting.
      server.close();
      return false;
    }
    const entry: Entry = { child, marker, server, env, socket: null, script: null };
    server.unref();
    server.on("error", () => { if (entries.includes(entry)) end(entry); });
    server.on("connection", (socket) => {
      server.close();
      socket.on("error", () => undefined);
      entry.socket = socket;
      if (entries.includes(entry)) socket.unref();
      send(entry);
    });
    // One that died before a command took it only leaves the list: a taken one belongs to its command.
    child.on("error", () => { if (entries.includes(entry)) end(entry); });
    child.on("exit", () => { if (entries.includes(entry)) end(entry); });
    entries.push(entry);
    hold(entry, false);
    return true;
  };

  const dispose = (): void => {
    if (idle !== undefined) clearTimeout(idle);
    idle = undefined;
    for (const entry of [...entries]) end(entry);
  };

  return {
    take(env) {
      for (const entry of [...entries]) {
        if (!alive(entry.child) || !sameEnv(entry.env, env)) {
          end(entry);
          continue;
        }
        forget(entry);
        hold(entry, true);
        let ran = false;
        return {
          child: entry.child,
          marker: entry.marker,
          run(script) {
            if (ran) return;
            ran = true;
            entry.script = script;
            send(entry);
          },
        };
      }
      return null;
    },
    prepare(env) {
      if (idle !== undefined) clearTimeout(idle);
      idle = setTimeout(dispose, idleMs);
      idle.unref?.();
      // Filled to the limit, not one more: each command takes one, so one more a command never got past one waiting.
      while (entries.length < limit && start(env));
    },
    dispose,
    waiting: () => entries.length,
  };
}
