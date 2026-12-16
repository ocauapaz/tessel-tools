/**
 * Commands the `shell` tool refuses before anyone is asked to approve them,
 * in every mode, Full auto too: the git steps a shared checkout forbids
 * (a force push, staging everything in a checkout several sessions share,
 * skipping hooks), and the deletes that follow a junction or a link out of the
 * folder they were meant for (on Windows, `git worktree remove --force` and a
 * recursive PowerShell `Remove-Item` both do: a worktree's linked
 * `node_modules` once took the checkout's sources with it). A prompt can be
 * ignored; this cannot. Modelled on Codex's execpolicy `forbidden` rules: each
 * names the rule and what to do instead.
 *
 * They apply to every project.
 *
 * The check reads each part of a command line (split on `;`, `&&`, `||`, `|`
 * and new lines outside quotes) for a `git` call, skips git's own options,
 * and judges the subcommand's arguments. It is a guard against the model's
 * mistakes, not a sandbox: a command built to hide a git call is not caught.
 */

/** The parts of a command line, each as its words, quotes removed. */
export function commandParts(command: string): string[][] {
  const parts: string[][] = [];
  let words: string[] = [];
  let word = "";
  let quoted = false;
  let quote: "'" | "\"" | null = null;
  const endWord = (): void => {
    if (word !== "" || quoted) words.push(word);
    word = "";
    quoted = false;
  };
  const endPart = (): void => {
    endWord();
    if (words.length > 0) parts.push(words);
    words = [];
  };
  for (let index = 0; index < command.length; index += 1) {
    const char = command[index];
    if (quote !== null) {
      if (char === quote) quote = null;
      else word += char;
      continue;
    }
    if (char === "'" || char === "\"") {
      quote = char;
      quoted = true;
    } else if (char === "`" && index + 1 < command.length && command[index + 1] !== "\n") {
      // PowerShell's escape; a backslash stays literal, since Windows paths are full of them.
      word += command[index + 1];
      index += 1;
    } else if (char === ";" || char === "\n" || char === "\r" || char === "|" || char === "&") {
      // `&&`, `||` and `|` all end a part; PowerShell's call operator `&` before a word is harmless here.
      endPart();
    } else if (char === " " || char === "\t") {
      endWord();
    } else {
      word += char;
    }
  }
  endPart();
  return parts;
}

/** git's own options that take the next word as their value. */
const GIT_VALUE_OPTIONS = new Set(["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--exec-path", "--config-env"]);

/** The git subcommand and its arguments in one part, or null when the part calls no git. */
export function gitCall(words: readonly string[]): { subcommand: string; args: string[] } | null {
  const at = words.findIndex((word) => /^git(\.exe)?$/i.test(word.split(/[\\/]/).pop() ?? ""));
  if (at === -1) return null;
  let index = at + 1;
  while (index < words.length && words[index].startsWith("-")) {
    index += GIT_VALUE_OPTIONS.has(words[index]) ? 2 : 1;
  }
  if (index >= words.length) return null;
  return { subcommand: words[index].toLowerCase(), args: words.slice(index + 1) };
}

/** A cluster of short options (`-am`) holds `letter`. */
const shortHas = (arg: string, letter: string): boolean => /^-[a-zA-Z]+$/.test(arg) && arg.slice(1).includes(letter);

/** `action` is the first argument a subcommand with actions of its own must have (`git worktree remove`). */
type Rule = Readonly<{ subcommand: string; action?: string; matches: (arg: string) => boolean; why: string }>;

const NO_VERIFY = "Tessel never skips git hooks: fix what the hook reports instead.";

const RULES: readonly Rule[] = [
  {
    subcommand: "push",
    matches: (arg) => ["--force", "--force-with-lease", "--force-if-includes"].includes(arg.split("=")[0]) || shortHas(arg, "f") || /^\+./.test(arg),
    why: "Tessel never force-pushes. Pull with rebase (git pull --rebase), then push normally; if history must really be rewritten, the user does it themselves.",
  },
  { subcommand: "push", matches: (arg) => arg === "--no-verify", why: NO_VERIFY },
  {
    subcommand: "add",
    matches: (arg) => ["--all", ".", "./", ":/", "*", "-A"].includes(arg) || shortHas(arg, "A"),
    why: "other sessions may share this checkout, so stage files by explicit path: git add -- <paths>.",
  },
  {
    subcommand: "commit",
    matches: (arg) => arg === "--all" || shortHas(arg, "a"),
    why: "it commits every tracked change, other sessions' too: name the paths instead, git commit -m <message> -- <paths>.",
  },
  { subcommand: "commit", matches: (arg) => arg === "--no-verify" || shortHas(arg, "n"), why: NO_VERIFY },
  {
    subcommand: "worktree",
    action: "remove",
    matches: (arg) => arg === "--force" || shortHas(arg, "f"),
    why: "on Windows it follows the junctions in the worktree (a linked node_modules, an npm workspace link) and deletes the files they point to. Remove each link first (cmd /c rmdir <link>), then git worktree remove without --force; or delete the folder with cmd /c rmdir /s /q <folder>, which never enters a link, then git worktree prune.",
  },
];

/** PowerShell's `Remove-Item` and its aliases. */
const REMOVE_ITEM = new Set(["remove-item", "ri", "rm", "rmdir", "rd", "del", "erase"]);
/** `-Recurse` as PowerShell takes it: any prefix of it, with or without `:$true`. */
const RECURSE = /^-r(?:e|ec|ecu|ecur|ecurs|ecurse)?(?::\$true)?$/i;
const RECURSIVE_REMOVE =
  "Windows PowerShell 5.1 follows junctions and symbolic links (a linked node_modules, an npm workspace link) inside the folder and deletes the files they point to. Use cmd /c rmdir /s /q <folder>, which removes a link without entering it.";

/** Why a part that deletes a folder recursively in Windows PowerShell is refused, or null. */
function recursiveRemove(words: readonly string[]): string | null {
  if (!REMOVE_ITEM.has(words[0].toLowerCase())) return null;
  const hit = words.slice(1).find((word) => RECURSE.test(word));
  return hit === undefined ? null : `\`${words[0]} ${hit}\` is forbidden: ${RECURSIVE_REMOVE}`;
}

/**
 * Why the shell refuses `command`, or null when no rule forbids it. The
 * `Remove-Item` rule holds on Windows only, where the shell is PowerShell.
 */
export function forbiddenCommand(command: string, platform: NodeJS.Platform = process.platform): string | null {
  for (const words of commandParts(command)) {
    if (platform === "win32") {
      const removal = recursiveRemove(words);
      if (removal !== null) return removal;
    }
    const call = gitCall(words);
    if (call === null) continue;
    // A commit message or a pathspec after `--` is not an option.
    const end = call.args.indexOf("--");
    const options = end === -1 ? call.args : call.args.slice(0, end);
    for (const rule of RULES) {
      if (rule.subcommand !== call.subcommand) continue;
      if (rule.action !== undefined && options[0]?.toLowerCase() !== rule.action) continue;
      const hit = options.find((arg, index) => rule.matches(arg) && !takesValue(call.subcommand, options[index - 1]));
      if (hit !== undefined) return `\`git ${call.subcommand}${rule.action === undefined ? "" : ` ${rule.action}`} ${hit}\` is forbidden: ${rule.why}`;
    }
  }
  return null;
}

/** The word after these options is their value (a message, a file), never an option of its own. */
function takesValue(subcommand: string, previous: string | undefined): boolean {
  if (previous === undefined) return false;
  if (subcommand === "commit") return ["-m", "--message", "-F", "--file", "-C", "-c", "--author", "--date", "-t", "--template", "--fixup", "--squash"].includes(previous) || /^-[a-zA-Z]*m$/.test(previous);
  if (subcommand === "push") return ["-o", "--push-option", "--repo", "--receive-pack", "--exec"].includes(previous);
  return false;
}
