import { gitCall } from './command-rules.js';

/**
 * Command lines the `shell` tool runs on Windows without PowerShell: git reads and echoes, alone or joined by `;`,
 * `&&` and `||`. PowerShell adds nothing to them but its own time. Only a line whose every word PowerShell would
 * hand on as it stands is taken; any other line is PowerShell's to read.
 */

export type PlainStep = Readonly<{
  /** How the step hangs on the one before it. */
  join: ';' | '&&' | '||';
  run: 'echo' | 'git';
  args: readonly string[];
}>;

/** git commands that only read: no hook, no editor, no credential window. */
const GIT_READS = new Set([
  'blame', 'cat-file', 'describe', 'diff', 'for-each-ref', 'grep', 'log', 'ls-files', 'ls-tree', 'merge-base', 'name-rev', 'rev-list', 'rev-parse', 'shortlog', 'show', 'status',
]);

type Word = Readonly<{ text: string; quoted: boolean }>;

/** A word at the start of `rest`, with the characters it takes, or null when PowerShell must read it. */
function wordAt(rest: string): { word: Word; length: number } | null {
  // A quoted word ends at its quote: PowerShell makes two words of "a"b.
  const whole = /^(?:"([^"$`]+)"|'([^']+)')(?=[ \t;&|]|$)/.exec(rest);
  if (whole !== null) return { word: { text: whole[1] ?? whole[2], quoted: true }, length: whole[0].length };
  // One bare character a round: with a + here, a word that does not end well takes 2^length steps to refuse.
  const bare = /^(?:[\w./\\:=+%^~-](?:"[^"$`]+"(?!["'])|'[^']+'(?!["']))?)+(?=[ \t;&|]|$)/.exec(rest);
  if (bare === null) return null;
  const raw = bare[0];
  // ~ is the home folder, % an alias, --% stops the parser, and PowerShell cuts -a.b and -a:b in two.
  if (/^[~%]|^-$|^--%|^-[^=]*[.:]/.test(raw)) return null;
  return { word: { text: raw.replace(/["']/g, ''), quoted: false }, length: raw.length };
}

function stepOf(join: PlainStep['join'], [program, ...rest]: readonly Word[]): PlainStep | null {
  if (program.quoted) return null;
  // PowerShell's own quoting of a word that holds a quote, or a space and a last backslash, differs by version.
  if (rest.some(({ text }) => text.includes('"') || (/\s/.test(text) && text.endsWith('\\')))) return null;
  const args = rest.map(({ text }) => text);
  if (program.text === 'git') {
    const call = gitCall(['git', ...args]);
    return call !== null && GIT_READS.has(call.subcommand) ? { join, run: 'git', args } : null;
  }
  // An echoed word with a dash can be a parameter, and one with a digit a number.
  if (program.text !== 'echo' || rest.length === 0) return null;
  return rest.every(({ text, quoted }) => quoted || !/^[-\d]/.test(text) || /^-{3,}$/.test(text)) ? { join, run: 'echo', args } : null;
}

/** The steps of a plain command line, or null when PowerShell must run it. `chains`: this PowerShell has && and ||. */
export function plainCommand(command: string, options: { chains: boolean }): PlainStep[] | null {
  if (/[^\x20-\x7e\t]/.test(command)) return null;
  const steps: PlainStep[] = [];
  let join: PlainStep['join'] = ';';
  let words: Word[] = [];
  let rest = command.trim();
  while (rest !== '') {
    const between = /^(&&|\|\||;)?[ \t]*/.exec(rest)!;
    if (between[1] === undefined) {
      const next = wordAt(rest);
      if (next === null) return null;
      words.push(next.word);
      rest = rest.slice(next.length).replace(/^[ \t]+/, '');
      continue;
    }
    if (words.length === 0 || (between[1] !== ';' && !options.chains)) return null;
    const step = stepOf(join, words);
    if (step === null) return null;
    steps.push(step);
    words = [];
    join = between[1] as PlainStep['join'];
    rest = rest.slice(between[0].length);
  }
  // A last `;` ends the line; a last && or || waits for more.
  if (words.length === 0) return steps.length > 0 && join === ';' ? steps : null;
  const step = stepOf(join, words);
  return step === null ? null : [...steps, step];
}

/** git reads whose answer is the checkout's alone. `shortlog` reads stdin; `name-rev` and `for-each-ref` are too rare to keep. */
const STEADY_READS = new Set(['blame', 'cat-file', 'describe', 'diff', 'grep', 'log', 'ls-files', 'ls-tree', 'merge-base', 'rev-list', 'rev-parse', 'show', 'status']);

const STEADY_OPTION = new RegExp(`^(?:--|-\\d+|-[nsbpw]|-sb|-u(?:no|normal|all)?|-U\\d+|--(?:${[
  'abbrev', 'abbrev-commit', 'abbrev-ref', 'all', 'branch', 'branches', 'cached', 'count', 'decorate', 'first-parent', 'follow', 'full-name', 'graph',
  'is-inside-work-tree', 'left-right', 'max-count', 'merges', 'name-only', 'name-status', 'no-color', 'no-merges', 'no-patch', 'no-renames', 'numstat',
  'oneline', 'others', 'patch', 'porcelain', 'remotes', 'reverse', 'short', 'shortstat', 'show-toplevel', 'staged', 'stat', 'summary', 'tags', 'unified',
  'untracked-files', 'verify',
].join('|')})(?:=[\\w.]*)?)$`);

/**
 * Whether a git call's answer stays the same while nothing in the checkout changes. Only options known to hold to that
 * are taken: a date such as `--since=yesterday` or `%ar` moves with the clock, and `-C` reads another folder.
 */
export function steadyGitRead(args: readonly string[]): boolean {
  const [subcommand, ...rest] = args;
  if (!STEADY_READS.has(subcommand)) return false;
  return rest.every((arg) => !arg.startsWith('-') || STEADY_OPTION.test(arg) || (/^--(?:format|pretty)=/.test(arg) && !/%[acg][rhd]|%C|human|relative/.test(arg)));
}
