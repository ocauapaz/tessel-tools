import type { ChildProcess } from "node:child_process";

/** How long a child's pipes may stay open after it exited or was killed. */
export const PIPE_GRACE_MS = 2_000;
/** How long held pipes may say nothing after the exit, for a caller that asks to stop waiting early. */
export const PIPE_QUIET_MS = 250;

/** "closed": every pipe closed. "pipes-held": a process the child started still held them. */
export type ChildEnd = "closed" | "pipes-held";

export type ChildEndWatch = Readonly<{
  /** Call before a kill: the quiet limit no longer counts, since pipes close late, not never, when a whole tree is killed. */
  stopping(): void;
  /** Call after a kill: the end comes at the latest one grace later, even when the kill missed the child. */
  killed(): void;
}>;

/**
 * Calls `done` once, when the child's pipes close, or one grace after the child exits or is
 * killed, whichever comes first. Node's "close" waits for every pipe, and a process the child
 * started that outlives it (the bash a Git Bash launcher starts, a daemon, an orphan a tree kill
 * cannot reach) keeps them open, so waiting for "close" alone can wait forever.
 * With `quietMs`, held pipes that say nothing for that long end the wait before the grace: the
 * grace is for output still on its way, and a silent holder (a server, a watcher) has none.
 */
export function watchChildEnd(
  child: ChildProcess,
  done: (code: number | null, end: ChildEnd) => void,
  graceMs: number = PIPE_GRACE_MS,
  quietMs?: number,
): ChildEndWatch {
  let ended = false;
  let exitCode: number | null = null;
  let grace: NodeJS.Timeout | undefined;
  let quiet: NodeJS.Timeout | undefined;
  let heard = 0;
  let stopped = false;
  const end = (code: number | null, how: ChildEnd): void => {
    if (ended) return;
    ended = true;
    if (grace !== undefined) clearTimeout(grace);
    if (quiet !== undefined) clearTimeout(quiet);
    if (how === "pipes-held") {
      child.stdout?.destroy();
      child.stderr?.destroy();
    }
    done(code, how);
  };
  const listen = (ms: number): void => {
    const at = heard;
    quiet = setTimeout(() => {
      // Checked after the poll phase: output that already waited when a late timer fired still counts.
      setImmediate(() => {
        if (ended) return;
        if (heard === at) end(exitCode, "pipes-held");
        else listen(ms);
      });
    }, ms);
  };
  if (quietMs !== undefined) {
    const count = (): void => { heard += 1; };
    child.stdout?.on("data", count);
    child.stderr?.on("data", count);
  }
  const startGrace = (): void => {
    if (ended || grace !== undefined) return;
    grace = setTimeout(() => end(exitCode, "pipes-held"), graceMs);
    if (quietMs !== undefined && !stopped) listen(quietMs);
  };
  child.on("exit", (code) => {
    exitCode = code;
    startGrace();
  });
  child.on("close", (code) => end(code, "closed"));
  return { killed: startGrace, stopping: () => { stopped = true; } };
}
