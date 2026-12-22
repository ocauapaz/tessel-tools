import os from "node:os";
import path from "node:path";

/**
 * Commands the `shell` tool refuses before anyone is asked to approve them,
 * in every mode, Full auto too: the git steps a shared checkout forbids
 * (a force push, staging everything in a checkout several sessions share,
 * skipping hooks), and the deletes that follow a junction or a link out of the
 * folder they were meant for (on Windows, `git worktree remove --force` and a
 * recursive PowerShell `Remove-Item` both do: a worktree's linked
 * `node_modules` once took the checkout's sources with it), and a recursive
 * delete of the home folder, a whole drive or a system folder. A prompt can be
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

/** What a command's paths are read against: the home folder, the variables, and the folder it starts in, when known. */
export type CommandHost = Readonly<{ home: string; env: Readonly<Record<string, string | undefined>>; cwd?: string }>;

export const commandHost = (cwd?: string): CommandHost => ({ home: os.homedir(), env: process.env, ...(cwd === undefined ? {} : { cwd }) });

type ShellKind = "powershell" | "cmd" | "sh";

const CRITICAL_DELETE =
  "it deletes the user's home folder, a whole drive or a system folder, and nothing brings that back. Name the exact folder inside it that should go; if this one must really go, the user deletes it themselves.";
const POSIX_SYSTEM = ["/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/opt", "/proc", "/root", "/sbin", "/sys", "/usr", "/var", "/Applications", "/Library", "/System"];
const CHANGES_FOLDER = new Set(["cd", "chdir", "pushd", "set-location", "sl"]);

const programOf = (word: string): string => (word.split(/[\\/]/).pop() ?? "").toLowerCase().replace(/\.exe$/, "");

/** An environment variable by name; Windows does not tell cases apart. */
function variable(name: string, platform: NodeJS.Platform, host: CommandHost): string | undefined {
  if (name.toUpperCase() === "HOME") return host.home;
  if (platform !== "win32") return host.env[name];
  return Object.entries(host.env).find(([key]) => key.toUpperCase() === name.toUpperCase())?.[1];
}

/** The absolute path a word names, a trailing `*` read as its folder; null when a variable or the start folder is unknown. */
function namedPath(word: string, shell: ShellKind, platform: NodeJS.Platform, host: CommandHost, cwd: string | undefined): string | null {
  const paths = platform === "win32" ? path.win32 : path.posix;
  let known = true;
  let text = word
    .replace(/^~(?=$|[\\/])/, () => host.home)
    .replace(/\$env:(\w+)|\$\{(?:env:)?([^}]+)\}|\$(\w+)|%([^%]+)%/gi, (_all, ...names: (string | undefined)[]) => {
      const value = variable(names.slice(0, 4).find((name) => name !== undefined) ?? "", platform, host);
      if (value === undefined) known = false;
      return value ?? "";
    })
    .replace(/(^|[\\/])\*(?:\.\*)?$/, "$1");
  if (!known) return null;
  // Git Bash writes a drive as a folder: /c/Users.
  if (platform === "win32" && shell === "sh") text = text.replace(/^\/([a-z])(?=\/|$)/i, "$1:");
  if (/^[a-z]:$/i.test(text)) text += "\\";
  if (paths.isAbsolute(text)) return paths.resolve(text);
  return cwd === undefined ? null : paths.resolve(cwd, text);
}

/** `target` is a drive's root, a folder nobody deletes whole, or a folder that holds one. */
function isCritical(target: string, platform: NodeJS.Platform, host: CommandHost): boolean {
  const windows = platform === "win32";
  const paths = windows ? path.win32 : path.posix;
  if (paths.parse(target).root === target) return true;
  const systemRoot = windows ? variable("SystemRoot", platform, host) : undefined;
  const folders = windows
    ? [systemRoot === undefined ? undefined : paths.join(systemRoot, "System32"), ...["ProgramFiles", "ProgramFiles(x86)", "ProgramData"].map((name) => variable(name, platform, host))]
    : POSIX_SYSTEM;
  const plain = (folder: string): string => (windows ? folder.toLowerCase() : folder);
  return [host.home, ...folders].some((folder) => {
    if (folder === undefined || folder === "") return false;
    const kept = plain(paths.resolve(folder));
    return kept === plain(target) || kept.startsWith(plain(target) + paths.sep);
  });
}

/** What a part deletes with everything in it: `rd /s` and `del /s` in cmd, `rm -r` in a POSIX shell. */
function recursiveTargets(words: readonly string[], shell: ShellKind): string[] {
  const program = programOf(words[0]);
  const rest = words.slice(1);
  if (shell === "cmd") {
    const flags = /^(?:\/[a-z](?::\S*)?)+$/i;
    const recursive = ["rd", "rmdir", "del", "erase"].includes(program) && rest.some((word) => flags.test(word) && /\/s/i.test(word));
    return recursive ? rest.filter((word) => !flags.test(word)) : [];
  }
  if (shell !== "sh" || program !== "rm") return [];
  const end = rest.indexOf("--");
  const options = end === -1 ? rest : rest.slice(0, end);
  if (!options.some((word) => word === "--recursive" || shortHas(word, "r") || shortHas(word, "R"))) return [];
  return [...options.filter((word) => !word.startsWith("-")), ...(end === -1 ? [] : rest.slice(end + 1))];
}

/** What a part hands to another shell (`cmd /c ...`, `bash -c '...'`), or null. */
function handedOver(words: readonly string[]): { shell: ShellKind; parts: string[][] } | null {
  const program = programOf(words[0]);
  const shell = program === "cmd" ? "cmd" : ["sh", "bash", "zsh", "dash"].includes(program) ? "sh" : null;
  if (shell === null) return null;
  const at = words.findIndex((word, index) => index > 0 && (shell === "cmd" ? /^\/[ck]$/i : /^-[a-z]*c$/).test(word));
  const rest = at === -1 ? [] : words.slice(at + 1);
  if (rest.length === 0) return { shell, parts: [] };
  // One word is a quoted command line; several are the command's own words, which only cmd takes.
  return { shell, parts: shell === "sh" || rest.length === 1 ? commandParts(rest[0]) : [rest] };
}

/**
 * Why a recursive delete of the home folder, a drive or a system folder is refused, or null. A path is judged only when
 * it can be read here: one built from a variable the command sets itself is not.
 */
function criticalDelete(parts: readonly (readonly string[])[], shell: ShellKind, platform: NodeJS.Platform, host: CommandHost): string | null {
  let cwd = host.cwd;
  for (const part of parts) {
    const words = part[0] === "sudo" ? part.slice(1) : part;
    if (words.length === 0) continue;
    const inner = handedOver(words);
    if (inner !== null) {
      const refused = criticalDelete(inner.parts, inner.shell, platform, { ...host, cwd });
      if (refused !== null) return refused;
    } else if (CHANGES_FOLDER.has(programOf(words[0]))) {
      cwd = (words.length === 1 ? null : namedPath(words[words.length - 1], shell, platform, host, cwd)) ?? undefined;
    } else {
      const hit = recursiveTargets(words, shell).find((word) => {
        const target = namedPath(word, shell, platform, host, cwd);
        return target !== null && isCritical(target, platform, host);
      });
      if (hit !== undefined) return `\`${words[0]} ${hit}\` is forbidden: ${CRITICAL_DELETE}`;
    }
  }
  return null;
}


/**
 * Why the shell refuses `command`, or null when no rule forbids it. The
 * `Remove-Item` rule holds on Windows only, where the shell is PowerShell.
 */
export function forbiddenCommand(command: string, platform: NodeJS.Platform = process.platform, host: CommandHost = commandHost()): string | null {
  const parts = commandParts(command);
  const critical = criticalDelete(parts, platform === "win32" ? "powershell" : "sh", platform, host);
  if (critical !== null) return critical;
  for (const words of parts) {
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
