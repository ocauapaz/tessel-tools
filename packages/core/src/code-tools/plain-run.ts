import type { PlainStep } from './plain-command.js';
import { HEAD_KEPT_CHARS, KEPT_CHARS, type Captured } from './shell-process.js';

/** One stream so far: its end (to `KEPT_CHARS`), its start (to `HEAD_KEPT_CHARS`) and its whole length. */
type Stream = Readonly<{ tail: string; head: string; chars: number }>;

const EMPTY: Stream = { tail: '', head: '', chars: 0 };

const streamOf = (tail: string, whole: Captured['stdoutWhole']): Stream => ({ tail, head: whole?.head ?? tail, chars: whole?.chars ?? tail.length });

const joined = (first: Stream, next: Stream): Stream => ({
  tail: (first.tail + next.tail).slice(-KEPT_CHARS),
  head: first.chars > first.head.length ? first.head : (first.head + next.head).slice(0, HEAD_KEPT_CHARS),
  chars: first.chars + next.chars,
});

const GIT_AT_ONCE = 4;

/**
 * The steps of a plain command line in turn, as one command's result, with the exit code PowerShell gives the line: the
 * last step's that ran. `git` runs one git to its end. `soFar` gets the result of the steps that ended, after each one.
 */
export async function runPlainSteps(
  steps: readonly PlainStep[], git: (args: readonly string[]) => Promise<Captured>, soFar?: (result: Captured) => void,
): Promise<Captured> {
  let stdout = EMPTY;
  let stderr = EMPTY;
  let code: number | null = 0;
  const answer = (last?: Captured): Captured => ({
    ...last, code, timedOut: last?.timedOut ?? false, cancelled: last?.cancelled ?? false,
    stdout: stdout.tail, stderr: stderr.tail, stdoutWhole: { head: stdout.head, chars: stdout.chars }, stderrWhole: { head: stderr.head, chars: stderr.chars },
  });
  // Each step only reads, so those that run in any case start ahead of their turn, at most GIT_AT_ONCE at a time.
  const running = new Map<PlainStep, Promise<Captured>>();
  for (const [index, step] of steps.entries()) {
    for (const ahead of steps.slice(index, index + GIT_AT_ONCE)) {
      if (ahead.run === 'git' && ahead.join === ';' && !running.has(ahead)) running.set(ahead, git(ahead.args));
    }
    if (step.join !== ';' && (step.join === '&&') !== (code === 0)) continue;
    if (step.run === 'echo') {
      const line = `${step.args.join('\n')}\n`;
      stdout = joined(stdout, streamOf(line, undefined));
      code = 0;
      soFar?.(answer());
      continue;
    }
    const result = await (running.get(step) ?? git(step.args));
    stdout = joined(stdout, streamOf(result.stdout, result.stdoutWhole));
    stderr = joined(stderr, streamOf(result.stderr, result.stderrWhole));
    code = result.code;
    if (result.timedOut || result.cancelled || result.startError !== undefined) return answer(result);
    soFar?.(answer());
  }
  return answer();
}
