import { spawn as nodeSpawn, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";

import { watchChildEnd, PIPE_GRACE_MS } from "./child-end.js";
import { WINDOWS_POWERSHELL } from "./windows-shell.js";

/**
 * One command's process: the PowerShell script and runner around it, and its run to the end, the timeout or
 * the cancel. The desktop app's `shell` and the public code tools share it.
 */

export type ShellSpawn = (command: string, args: readonly string[], options: { cwd: string; env: NodeJS.ProcessEnv }) => ChildProcess;

/** What `runProcess` needs of the machine. */
export type ProcessDeps = Readonly<{
  spawn: ShellSpawn;
  killTree(pid: number): Promise<void>;
  env: NodeJS.ProcessEnv;
}>;

/** The end of each stream that is kept. */
export const KEPT_CHARS = 64 * 1024;
/** The start of each stream that is kept beside its end: what the output file holds of a very long output. */
export const HEAD_KEPT_CHARS = 2_000_000;

/** PowerShell's single-quoted string of a text. */
export const psQuote = (text: string): string => `'${text.replace(/'/g, "''")}'`;

/**
 * Keeps the exit code a Windows PowerShell script's last statement earned in `$__tesselCode`. Windows
 * PowerShell 5.1 marks a program as failed when its stderr is redirected (`2>&1`, `2>$null`)
 * and it wrote there, although it exited 0: a test run with a warning then read as "Exit code
 * 1". Such an end counts as a pass. A failed end answers the exit code of the last program the
 * command ran (the preamble sets `$LASTEXITCODE` to 0, so a failed cmdlet with no program
 * answers 1), and an `exit` or a thrown error in the command never reaches these lines.
 */
const POWERSHELL_CODE = "if ($? -or ($LASTEXITCODE -eq 0 -and $Error.Count -gt 0 -and $Error[0].FullyQualifiedErrorId -like 'NativeCommandError*')) { $__tesselCode = 0 } elseif ($LASTEXITCODE -is [int] -and $LASTEXITCODE -ne 0) { $__tesselCode = $LASTEXITCODE } else { $__tesselCode = 1 }";

/**
 * What a PowerShell started for one command runs before anything else: UTF-8 out and no progress bars in the captured
 * output. PowerShell 7 colours a native program's redirected stderr with ANSI codes; plain text reads the same in 5.1,
 * which has no $PSStyle. It comes before the runner's first cmdlet: 5.1 may report progress as it looks that up, which
 * opens its CLIXML on stderr in the console's code page, and every error after it then loses its accents.
 */
const POWERSHELL_PREAMBLE = "$ProgressPreference = 'SilentlyContinue'; if ($PSStyle) { $PSStyle.OutputRendering = 'PlainText' }; [Console]::OutputEncoding = [System.Text.Encoding]::UTF8";

/**
 * The command and the code it earns: `$LASTEXITCODE` starts at 0, so a failed cmdlet with no program answers 1. That
 * line comes first here and in `warmShellScript`, so an error names the same line of the command on both paths.
 */
const commandScript = (command: string): string => `$global:LASTEXITCODE = 0\n${command}\n${POWERSHELL_CODE}`;

/** A command's end marker: what PowerShell writes last on stdout and stderr once the command's output is all out. */
export const newEndMarker = (): string => `tessel-end-${randomUUID()}`;

const END_MARKER = /^tessel-end-[0-9a-f-]{36}$/;

/**
 * The lines that run the script in `$__tesselScript` and end the process. Its output goes through an `Out-Default` of
 * its own, which prints every object it holds when the script ends: PowerShell keeps a table back for up to 300 ms
 * to size its columns, and an exit before that lost it. Then the end marker goes out on stdout with the exit code and
 * on stderr, so Tessel has the whole output without waiting for the process to exit, which takes PowerShell about
 * 50 ms more. An `exit` or a thrown error in the command never reaches the marker: the process's end answers then.
 * `Invoke-Expression` runs the script in this scope, as a dot-sourced script block does, but a `Write-Error` in it
 * reads "Write-Error: boom", not the runner's own line.
 */
export function powerShellRunner(marker: string): string {
  if (!END_MARKER.test(marker)) throw new Error(`not an end marker: ${marker}`);
  return [
    "Invoke-Expression $__tesselScript | Out-Default",
    "if ($null -eq $__tesselCode) { $__tesselCode = 1 }",
    `[Console]::Out.Write([char]10 + '${marker}:' + $__tesselCode + [char]10); [Console]::Out.Flush(); [Console]::Error.Write([char]10 + '${marker}' + [char]10); [Console]::Error.Flush(); exit $__tesselCode`,
  ].join("\n");
}

/**
 * The script a started PowerShell gets for a command (`WarmShell.run`). The process waited in another folder, so the
 * script goes to the command's first, for PowerShell and for .NET, and runs nothing when it cannot. The preamble ran
 * when the process started (`warmBootstrap`), so the script holds only the folder and the command.
 */
export function warmShellScript(command: string, cwd: string): string {
  const folder = psQuote(cwd);
  return `Set-Location -LiteralPath ${folder} -ErrorAction Stop; [Environment]::CurrentDirectory = ${folder}; ${commandScript(command)}`;
}

/**
 * The arguments before a command's base64 runner. `-OutputFormat Text` makes PowerShell 7 write its errors to stderr as
 * text, at once and in order; without it they come as one CLIXML block when the process exits, and a failed command
 * waited for that exit (about 150 ms more). It also prints a warning on stdout, as a console does. Windows PowerShell
 * 5.1 still writes CLIXML, and `runProcess` waits for its exit then.
 */
export const POWERSHELL_ARGS: readonly string[] = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-OutputFormat", "Text", "-EncodedCommand"];

/** The line PowerShell opens its CLIXML with, at its first record: what a program wrote before it may come first. */
const CLIXML_HEADER = /^#< CLIXML\r?$/m;

/** The environment variable that hands a started-for-the-command PowerShell its script; the runner removes it first. */
export const SHELL_SCRIPT_VARIABLE = "TESSEL_SHELL_SCRIPT";

/**
 * The program, arguments and environment that run a command line: PowerShell on Windows (`powershell`, 7 or 5.1),
 * bash elsewhere. On Windows the command's script travels in `env` (no quoting can break it and it costs no command
 * line length), the runner as base64 UTF-16, and `marker` is the end marker it writes, for `runProcess`.
 */
export function shellInvocation(
  command: string, platform: NodeJS.Platform, powershell: string = WINDOWS_POWERSHELL.file, marker: string = newEndMarker(),
): { file: string; args: string[]; env?: Record<string, string>; marker?: string } {
  if (platform !== "win32") return { file: "bash", args: ["-lc", command] };
  // A .NET call, not Remove-Item: the cmdlet's module load cost a cold start about 70 ms.
  const runner = `${POWERSHELL_PREAMBLE}\n$__tesselScript = $env:${SHELL_SCRIPT_VARIABLE}\n[Environment]::SetEnvironmentVariable('${SHELL_SCRIPT_VARIABLE}', $null)\n${powerShellRunner(marker)}`;
  return {
    file: powershell,
    args: [...POWERSHELL_ARGS, Buffer.from(runner, "utf16le").toString("base64")],
    env: { [SHELL_SCRIPT_VARIABLE]: commandScript(command) },
    marker,
  };
}

export type Captured = {
  code: number | null; stdout: string; stderr: string; timedOut: boolean; cancelled: boolean; startError?: string;
  /** The start of each stream (at most `HEAD_KEPT_CHARS`) and its whole length; `stdout` and `stderr` are the ends. */
  stdoutWhole?: Readonly<{ head: string; chars: number }>;
  stderrWhole?: Readonly<{ head: string; chars: number }>;
  /** A process the command started still held its output when Tessel stopped waiting. */
  pipesHeld?: true;
  /** The command's own process, once it started. */
  pid?: number;
  /** The end marker came before the process exited: it settles once the process has exited. */
  exited?: Promise<void>;
  /** The command still runs, as a job of who took it (`HandOver`): this is its output so far. */
  handedOver?: true;
  /** `RunningProcess.stop` ended it. */
  stopped?: true;
};

/** A command that goes on after the call that started it answered. */
export type RunningProcess = Readonly<{
  pid: number;
  /** Its output up to now, as a result; `ended` has all of it again, from the start. */
  soFar(): Captured;
  /** Its result, once it ends: by itself, by `stop` or by the call's own signal. It never rejects. */
  ended: Promise<Captured>;
  /** Stops it and all it started; `ended` then says `stopped`. */
  stop(): void;
}>;

/** When a call stops waiting for its command, which goes on as a job. */
export type HandOver = Readonly<{
  afterMs: number;
  /** Takes the running command: true, and the call answers now; false when there is no room, and it is offered again. */
  take(job: RunningProcess): boolean;
  /** How long until a refused command is offered again. */
  retryMs?: number;
}>;

const HAND_OVER_RETRY_MS = 1_000;

/** How long a stop waits for its kill before it stops waiting for the output: Windows' taskkill takes 0.3 to 3 s. */
const KILL_WAIT_MS = 5_000;

/**
 * Offers `job` once its time is over, and again until it is taken, which calls `taken`, or until `refused` says that the
 * command stops instead. Returns what ends the offers.
 */
export function offerJob(handOver: HandOver, job: () => RunningProcess, taken: () => void, refused: () => boolean): () => void {
  let timer: NodeJS.Timeout;
  const offer = (): void => {
    if (handOver.take(job())) taken();
    else if (!refused()) timer = setTimeout(offer, handOver.retryMs ?? HAND_OVER_RETRY_MS);
  };
  timer = setTimeout(offer, handOver.afterMs);
  return () => clearTimeout(timer);
}

/** The text without an end marker's lines, and how many characters they took. */
function withoutMarker(text: string, line: RegExp): { text: string; removed: number } {
  const match = line.exec(text);
  return match === null ? { text, removed: 0 } : { text: text.slice(0, match.index) + text.slice(match.index + match[0].length), removed: match[0].length };
}

/**
 * One process to its end, its time limit or the signal; whatever it started is stopped with it.
 * It never waits more than `graceMs` for the output once the process exits or is killed, so a
 * process it started that outlives it (and holds its output open) cannot hang the call. With
 * `quietMs` it stops sooner when that process writes nothing (`watchChildEnd`).
 *
 * With `marker` (`powerShellRunner`) it ends as soon as the marker closed both streams, without waiting for the
 * process to exit; the marker never shows in the output. PowerShell writes its own errors to a redirected stderr only
 * as it exits (a `#< CLIXML` block), so a stderr that holds one still waits for the end.
 *
 * With `handOver` the time limit counts only while `handOver` refuses the command: the call answers when the command
 * ends or, `handedOver`, when `handOver` takes it. A command handed over goes on with the same buffers, so its end holds
 * its whole output; `signal` still stops it.
 */
export function runProcess(
  deps: ProcessDeps, file: string, args: readonly string[], cwd: string, limitMs: number, signal: AbortSignal | undefined,
  graceMs: number = PIPE_GRACE_MS, quietMs?: number, marker?: string, handOver?: HandOver,
): Promise<Captured> {
  if (marker !== undefined && !END_MARKER.test(marker)) throw new Error(`not an end marker: ${marker}`);
  const outEnd = marker === undefined ? undefined : new RegExp(`\\n${marker}:(-?\\d+)\\n`);
  const errEnd = marker === undefined ? undefined : new RegExp(`\\n${marker}\\n`);
  return new Promise((resolve) => {
    if (signal?.aborted) {
      resolve({ code: null, stdout: "", stderr: "", timedOut: false, cancelled: true });
      return;
    }
    let stdout = "";
    let stderr = "";
    let timedOut = false;
    let child: ChildProcess;
    try {
      child = deps.spawn(file, args, { cwd, env: deps.env });
    } catch (error) {
      resolve({ code: null, stdout, stderr, timedOut, cancelled: false, startError: error instanceof Error ? error.message : String(error) });
      return;
    }
    const limitAt = performance.now() + limitMs;
    let settled = false;
    let stopped = false;
    let endOffers = (): void => undefined;
    /** Takes the end: the call itself, or, once handed over, the job. */
    let answer: (result: Captured) => void = resolve;
    // Only the timer and the abort call it, both after `watch` below exists.
    const stop = (): void => {
      // An offer while the kill works would call a stopped command a running job.
      endOffers();
      watch.stopping();
      if (child.pid === undefined) {
        watch.killed();
        return;
      }
      // The wait for its output starts once the kill is done: the quiet limit is shorter than a taskkill, so the call
      // ended with the process alive and said that something else held its output.
      const late = setTimeout(() => watch.killed(), KILL_WAIT_MS);
      void deps.killTree(child.pid).catch(() => undefined).then(() => {
        clearTimeout(late);
        watch.killed();
      });
    };
    const limit = handOver === undefined
      ? setTimeout(() => {
        timedOut = true;
        stop();
      }, limitMs)
      : undefined;
    signal?.addEventListener("abort", stop, { once: true });
    child.stdout?.setEncoding("utf8");
    child.stderr?.setEncoding("utf8");
    const whole = { stdout: { head: "", chars: 0 }, stderr: { head: "", chars: 0 } };
    const keep = (name: "stdout" | "stderr", text: string): void => {
      const stream = whole[name];
      if (stream.head.length < HEAD_KEPT_CHARS) stream.head += text.slice(0, HEAD_KEPT_CHARS - stream.head.length);
      stream.chars += text.length;
    };
    /** The streams without the marker's lines, wherever they are: an end that waited for the exit may hold them too. */
    const cleaned = (): Pick<Captured, "stdout" | "stderr" | "stdoutWhole" | "stderrWhole"> => {
      if (outEnd === undefined || errEnd === undefined) return { stdout, stderr, stdoutWhole: whole.stdout, stderrWhole: whole.stderr };
      const strip = (name: "stdout" | "stderr", kept: string, line: RegExp) => {
        const head = withoutMarker(whole[name].head, line);
        const tailText = withoutMarker(kept, line);
        return { kept: tailText.text, whole: { head: head.text, chars: whole[name].chars - Math.max(head.removed, tailText.removed) } };
      };
      const out = strip("stdout", stdout, outEnd);
      const err = strip("stderr", stderr, errEnd);
      return { stdout: out.kept, stderr: err.kept, stdoutWhole: out.whole, stderrWhole: err.whole };
    };
    const finish = (result: Captured): void => {
      if (settled) return;
      settled = true;
      clearTimeout(limit);
      endOffers();
      signal?.removeEventListener("abort", stop);
      answer(stopped ? { ...result, stopped: true } : result);
    };
    const markerEnd = (): void => {
      if (settled || outEnd === undefined || errEnd === undefined) return;
      const code = outEnd.exec(stdout.slice(-200));
      if (code === null || !stdout.endsWith(code[0]) || !stderr.endsWith(`\n${marker}\n`) || CLIXML_HEADER.test(whole.stderr.head) || CLIXML_HEADER.test(stderr)) return;
      const exited = child.exitCode !== null || child.signalCode !== null
        ? Promise.resolve()
        : new Promise<void>((settle) => { child.once("exit", () => settle()); });
      finish({
        code: Number(code[1]), timedOut, cancelled: signal?.aborted === true, ...cleaned(), exited,
        ...(child.pid === undefined ? {} : { pid: child.pid }),
      });
    };
    child.stdout?.on("data", (text: string) => { keep("stdout", text); stdout = (stdout + text).slice(-KEPT_CHARS); markerEnd(); });
    child.stderr?.on("data", (text: string) => { keep("stderr", text); stderr = (stderr + text).slice(-KEPT_CHARS); markerEnd(); });
    child.on("error", (error) => finish({ code: null, stdout, stderr, timedOut, cancelled: signal?.aborted === true, startError: error.message }));
    const watch = watchChildEnd(child, (code, end) => finish({
      code, timedOut, cancelled: signal?.aborted === true, ...(end === "pipes-held" ? { pipesHeld: true as const } : {}),
      ...cleaned(),
      ...(child.pid === undefined ? {} : { pid: child.pid }),
    }), graceMs, quietMs);
    // A child with no pid did not start: its error comes next.
    const pid = child.pid;
    if (handOver !== undefined && pid !== undefined) {
      const soFar = (): Captured => ({ code: null, timedOut: false, cancelled: false, pid, ...cleaned() });
      let end!: (result: Captured) => void;
      const ended = new Promise<Captured>((settle) => { end = settle; });
      const job: RunningProcess = { pid, soFar, ended, stop: () => { stopped = true; stop(); } };
      endOffers = offerJob(handOver, () => job, () => {
        answer = end;
        resolve({ ...soFar(), handedOver: true });
      }, () => {
        if (performance.now() < limitAt) return false;
        timedOut = true;
        stop();
        return true;
      });
    }
  });
}

const unescapeClixml = (text: string): string => text
  .replace(/_x([0-9A-Fa-f]{4})_/g, (_, hex: string) => String.fromCharCode(Number.parseInt(hex, 16)))
  .replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, "&");

/**
 * The frame Windows PowerShell 5.1 puts around the first stderr line of a program whose stderr
 * the command redirected: where the command is in the script, the command again, and an error
 * record named NativeCommandError. None of it is the program's output, and it reads as a
 * failure of the command.
 */
const NATIVE_STDERR_FRAME = /\r?\n[^\r\n]*\r?\n\+ [^\r\n]*\r?\n\+ ~+[ \t]*\r?\n[ \t]+\+ CategoryInfo[ \t]+: NotSpecified: [^\r\n]*RemoteException[ \t]*\r?\n[ \t]+\+ FullyQualifiedErrorId : NativeCommandError[ \t]*(?:\r?\n \r?\n)?/g;

/**
 * Windows PowerShell started with -EncodedCommand writes its own errors and warnings to a
 * redirected stderr as CLIXML blocks; each block becomes the text it holds, without the frame
 * around a program's stderr (its first line keeps the `program : ` PowerShell starts it with).
 * The header line goes on its own: PowerShell writes it at its first record and the block as it
 * exits, so what a program wrote in between separates them, and a running job has no block yet.
 * Anything else in stderr (a program's own output) is kept as it is.
 */
export function plainStderr(text: string): string {
  if (!text.includes("<Objs") && !text.includes("#< CLIXML")) return text;
  return text.replace(/^#< CLIXML\r?\n/gm, "").replace(/<Objs\b[\s\S]*?<\/Objs>/g, (block) =>
    [...block.matchAll(/<S S="(?:Error|Warning|Verbose|Debug)">([\s\S]*?)<\/S>/gi)].map((match) => unescapeClixml(match[1])).join("")
      .replace(NATIVE_STDERR_FRAME, "\n"));
}

/** The real process functions. */
export const nodeShellSpawn: ShellSpawn = (command, args, options) => nodeSpawn(command, [...args], {
  cwd: options.cwd, env: options.env, stdio: ["ignore", "pipe", "pipe"], windowsHide: true,
  // Its own process group outside Windows, so the tree kill takes everything it started.
  detached: process.platform !== "win32",
});
