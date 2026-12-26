import { stat } from "node:fs/promises";
import path from "node:path";

import type { RepoExec } from "./code-map.js";

/**
 * The answers of git's reads (a status, a diff, a log) kept while the checkout does not
 * change. A git process costs 40 ms or more on Windows before it reads a file,
 * so a run that asks the status again and again waits on git each time. The
 * index's file watcher (tessel-search, in the desktop's native addon or as the program
 * beside the public tools) counts every change under the checkout, ignored
 * files and `.git` included: an answer is kept with the count it was given at,
 * and only when the count was the same before and after git ran, so a change
 * during the run is never hidden. Any change, even in a build folder, asks git
 * again, but for an answer about commits alone (`commits`), which only a change
 * of a ref or a setting drops. A worktree (a `.git` file) keeps its refs outside
 * its folder: its answers are kept where the watcher says that it sees the
 * repository's git folder too (`ChangeCounts.outside`), and git answers it each
 * time where an older one does not. Windows reports a write only when the
 * program closes the file, so for an answer that reads files the watcher also looks
 * at each tracked one (`changes` with `files`), as git does.
 *
 * A run asks the status or a diff right after it changed a file, which is when
 * no answer is kept. So after this process changes the checkout (an edit, a
 * write, a delete, a commit), `refresh` asks git again in the background for
 * what was asked lately (but a diff of the files, `mapsFiles`), and the next ask finds its answer kept. Those calls
 * pass `--no-optional-locks`: a status nobody waits for must never hold
 * `index.lock` while the run's own `git add` or commit wants it. An ask that
 * arrives while the background call runs, with the count it started at, waits
 * for that call in place of starting a second git. The other way round, a
 * background call starts no git for what a run's own call asks at that moment:
 * a status sent in the same turn as an edit is one git, not two.
 */

type Git = (args: readonly string[], signal?: AbortSignal) => Promise<RepoExec>;

/**
 * What the watcher counted: `all` changes, and the `refs` ones among them that can change git's answers about commits,
 * which an edit does not. `outside`: it also sees the git folder of a worktree, which is not in the worktree.
 */
export type ChangeCounts = Readonly<{ all: number; refs: number; outside: boolean }>;

/**
 * Counts the changes the watcher saw under a folder: two equal counts mean nothing in it changed between them. A
 * number alone is every change, from a watcher that sees no git folder outside the checkout. `files`: the counts are
 * for an answer that reads the files, so a write to one that is still open must count too.
 */
export type ChangeCounter = Readonly<{ changes(root: string, files?: boolean): Promise<number | ChangeCounts> }>;

/**
 * `commits`: the answer reads commits, refs and settings alone, never the index or a file, so an edit leaves it kept.
 * `once`: an operation asks it for itself, so no refresh asks it again.
 */
export type AskedHow = Readonly<{ commits?: boolean; once?: boolean }>;

export type GitAnswers = Readonly<{
  /**
   * git's answer to these arguments, kept from an earlier call while the checkout did not change. `git` runs this ask
   * in place of the checkout's own, for a caller with a time limit of its own.
   */
  run(args: readonly string[], signal?: AbortSignal, git?: Git, how?: AskedHow): Promise<RepoExec>;
  /** This process changed the checkout: what was asked lately is asked again in the background, once a turn's changes have landed. */
  refresh(): void;
}>;

export type KeptGitAnswers = GitAnswers & Readonly<{
  /** Asks git in the background for what will likely be asked, unless its answer is already kept. */
  ahead(args: readonly string[]): void;
  /** The watcher's count of changes, writes to a file that is still open among them, or null when there is none to trust. */
  count(): Promise<number | null>;
}>;

export type GitAnswersDeps = Readonly<{
  checkout: string;
  git: Git;
  native: ChangeCounter;
  /** Whether the checkout's `.git` is a folder, for a watcher that sees no other one; read once, by default from the disk. */
  gitFolder?: () => Promise<boolean>;
  /** How long `refresh` waits for more changes before it asks git. */
  refreshDelayMs?: number;
  now?: () => number;
}>;

/** The most argument lists whose answer is kept: status and a few diffs. */
const MAX_KEPT_ANSWERS = 32;
/** The longest answer kept: a diff of the whole checkout can be many megabytes. */
const MAX_KEPT_CHARS = 1_000_000;
/** The most argument lists a refresh asks again: the status, and what was asked last beside it. */
const MAX_REFRESHED = 3;
/** What no run asked for in this long is not asked again: the run moved on. */
const REFRESH_WINDOW_MS = 10 * 60_000;
/** A turn's edits land together: git is asked once after the last of them. */
const REFRESH_DELAY_MS = 120;

/**
 * Whether git maps files of the checkout for this answer, as a diff of them does; a status reads them. Windows lets no
 * program write a new text over a mapped file ("UNKNOWN: unknown error, open"): a formatter or a shell job that saves
 * one at that moment fails. So git is asked such a diff only when a run asks, never by a refresh, which comes right
 * after an edit, when those programs write.
 */
const mapsFiles = (args: readonly string[], how: AskedHow): boolean =>
  how.commits !== true && args.includes('diff') && !args.includes('--cached') && !args.includes('--staged');

export function createGitAnswers(deps: GitAnswersDeps): KeptGitAnswers {
  const gitFolder = deps.gitFolder ?? (() => stat(path.join(deps.checkout, ".git")).then((found) => found.isDirectory(), () => false));
  let inFolder: Promise<boolean> | undefined;
  const answers = new Map<string, Readonly<{ count: number; result: RepoExec }>>();
  /** When a run last asked for each argument list, oldest first. */
  const asked = new Map<string, Readonly<{ args: readonly string[]; how: AskedHow; at: number }>>();
  /** The background calls that run now, each with the count it started at. */
  const flying = new Map<string, Readonly<{ count: number; result: Promise<RepoExec> }>>();
  /** The count each run's own call that runs now started at: its answer is kept, so the background asks no second one. */
  const direct = new Map<string, number>();
  const now = deps.now ?? Date.now;
  let timer: ReturnType<typeof setTimeout> | undefined;
  /** The watcher's counts, or null when there are none to trust: git then answers. */
  const counts = async (files = false): Promise<ChangeCounts | null> => {
    // The index could not count (the folder is gone, the walk failed): git answers, and says why if it fails too.
    const counted = await deps.native.changes(deps.checkout, files).catch(() => null);
    if (counted === null) return null;
    const found = typeof counted === "number" ? { all: counted, refs: counted, outside: false } : counted;
    if (found.outside) return found;
    inFolder ??= gitFolder();
    return (await inFolder) ? found : null;
  };
  const count = async (): Promise<number | null> => (await counts(true))?.all ?? null;
  /** The count that drops an answer: an edit does not move the one of an answer about commits alone. */
  const countOf = async (how: AskedHow): Promise<number | null> => {
    const found = await counts(how.commits !== true);
    return found === null ? null : how.commits === true ? found.refs : found.all;
  };
  /** The two counts are no one series, so an answer's name says which one it is kept by. */
  const keyOf = (args: readonly string[], how: AskedHow): string => `${how.commits === true ? "commits" : ""}\0${args.join("\0")}`;
  const keep = (key: string, at: number, result: RepoExec): void => {
    answers.delete(key);
    if (result.stdout.length + result.stderr.length > MAX_KEPT_CHARS) return;
    if (answers.size >= MAX_KEPT_ANSWERS) answers.delete(answers.keys().next().value as string);
    answers.set(key, { count: at, result });
  };
  /** git's answer to these arguments, asked for by no one yet: kept when the checkout stayed as it was while git ran. */
  const again = async (args: readonly string[], how: AskedHow = {}): Promise<void> => {
    const key = keyOf(args, how);
    const before = await countOf(how);
    if (before === null || answers.get(key)?.count === before || flying.get(key)?.count === before || direct.get(key) === before) return;
    const result = (async () => {
      const answer = await deps.git(["--no-optional-locks", ...args]);
      if (answer.code === 0 && (await countOf(how)) === before) keep(key, before, answer);
      return answer;
    })();
    const flight = { count: before, result };
    flying.set(key, flight);
    // Nobody reads this answer here. A git that fails is the next real ask's to report: it asks git itself.
    await result.catch(() => undefined);
    if (flying.get(key) === flight) flying.delete(key);
  };
  return {
    count,
    ahead: (args) => void again(args).catch(() => undefined),
    run: async (args, signal, git = deps.git, how = {}) => {
      const key = keyOf(args, how);
      if (how.once !== true) {
        asked.delete(key);
        if (asked.size >= MAX_KEPT_ANSWERS) asked.delete(asked.keys().next().value as string);
        asked.set(key, { args: [...args], how, at: now() });
      }
      const before = await countOf(how);
      const kept = answers.get(key);
      if (before !== null && kept !== undefined && kept.count === before) return kept.result;
      // The background call started at this count: its answer is the one git would give this ask.
      const flight = flying.get(key);
      if (before !== null && flight !== undefined && flight.count === before) return flight.result;
      if (before === null) return git(args, signal);
      direct.set(key, before);
      let result: RepoExec;
      try {
        result = await git(args, signal);
      } finally {
        if (direct.get(key) === before) direct.delete(key);
      }
      if (result.code !== 0) return result;
      // A change while git ran may or may not be in its answer: such an answer is not kept. The count takes a look at
      // each tracked file (13 ms for 15,000), so nobody waits for it. An ask that comes before its end, at the same
      // count, finds the answer as it finds a background call's.
      const landed = { count: before, result: Promise.resolve(result) };
      flying.set(key, landed);
      void countOf(how).then((after) => {
        if (after === before) keep(key, before, result);
      }).finally(() => {
        if (flying.get(key) === landed) flying.delete(key);
      }).catch(() => undefined);
      return result;
    },
    refresh: () => {
      if (timer !== undefined) clearTimeout(timer);
      timer = setTimeout(() => {
        timer = undefined;
        const since = now() - REFRESH_WINDOW_MS;
        const recent = [...asked.values()].filter((one) => one.at >= since && !mapsFiles(one.args, one.how)).slice(-MAX_REFRESHED);
        for (const { args, how } of recent) void again(args, how).catch(() => undefined);
      }, deps.refreshDelayMs ?? REFRESH_DELAY_MS);
      // A refresh nobody waits for never keeps the process open.
      timer.unref?.();
    },
  };
}
