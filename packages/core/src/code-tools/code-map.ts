import { readFileSync, statSync } from "node:fs";
import path from "node:path";

import { whereNamed } from "./own-files.js";

/** What a git call answers: its exit code and both streams. */
export type RepoExec = { code: number; stdout: string; stderr: string };

/**
 * The code map of a repository: the top-level functions, methods,
 * types and classes of every Luau and TypeScript file, with what each file
 * requires, so a run finds where something lives without reading files to
 * hunt for it. The parsers and queries are pure; `createCodeMap` keeps the
 * outlines of one checkout and rereads only the files whose size or time
 * changed.
 */

export type SymbolKind = "function" | "method" | "type" | "class" | "const";
export type CodeSymbol = Readonly<{ name: string; kind: SymbolKind; line: number }>;
export type Outline = Readonly<{ symbols: readonly CodeSymbol[]; requires: readonly string[] }>;
export type MapFile = Readonly<{ path: string; symbols: readonly CodeSymbol[]; requires: readonly string[] }>;

const MAX_QUERY_LINES = 80;
const MAX_FILE_NAMES = 20;
const MAX_FOLDER_LINES = 300;
const MAX_MAPPED_BYTES = 512 * 1024;

const plural = (count: number, word: string): string => `${count} ${word}${count === 1 ? "" : "s"}`;

/**
 * A copy of a string that shares no memory with the text it was cut from. V8
 * keeps a substring of 13 characters or more as a slice of its parent, so one
 * symbol name kept a whole file's text alive, and one path git's whole output:
 * the map of a large monorepo held 59 MB that way, where it needs 10.
 */
export function ownString(text: string): string {
  return text.length < 13 ? text : (JSON.parse(JSON.stringify(text)) as string);
}

/** An outline whose strings hold nothing of the file they were read from. */
function ownOutline(outline: Outline): Outline {
  return {
    symbols: outline.symbols.map((symbol) => ({ name: ownString(symbol.name), kind: symbol.kind, line: symbol.line })),
    requires: outline.requires.map(ownString),
  };
}
const unique = (values: readonly string[]): string[] => [...new Set(values)];

// Top-level only (no indentation): a function nested in another is not a place anyone looks for.
const LUAU_TYPE = /^(?:export\s+)?type\s+([A-Za-z_]\w*)/;
const LUAU_LOCAL_FUNCTION = /^local\s+function\s+([A-Za-z_]\w*)\s*[(<]/;
const LUAU_FUNCTION = /^function\s+([A-Za-z_][\w.]*(?::[A-Za-z_]\w*)?)\s*[(<]/;
const LUAU_ASSIGNED_FUNCTION = /^(?:local\s+)?([A-Za-z_][\w.]*)\s*=\s*function\s*[(<]/;
/** Words of a require path that never name the module itself. */
const NOT_A_MODULE = new Set(["WaitForChild", "FindFirstChild", "script", "Parent", "game", "GetService"]);

/** The text inside each `require(...)` of a line, with nested calls kept whole. */
function requireArguments(line: string): string[] {
  const found: string[] = [];
  for (let at = line.indexOf("require("); at !== -1; at = line.indexOf("require(", at + 1)) {
    let depth = 0;
    for (let index = at + "require".length; index < line.length; index += 1) {
      if (line[index] === "(") depth += 1;
      else if (line[index] === ")" && --depth === 0) {
        found.push(line.slice(at + "require(".length, index));
        break;
      }
    }
  }
  return found;
}

/** The module a Luau require names: the last word of its path, such as Loader in `script.Parent.Loader` or `"../Shared/Loader" :: any`. */
function requiredModule(argument: string): string | null {
  const words = argument.replace(/::.*$/, "").split(/[^A-Za-z0-9_-]+/).filter((word) => word !== "" && !NOT_A_MODULE.has(word));
  return words[words.length - 1] ?? null;
}

const linesOf = (text: string): string[] => text.split(/\r?\n/);

/**
 * Whether a line starts with a letter or `_`, as every top-level declaration
 * the outlines look for does. Most lines of a file are indented, empty or a
 * closing bracket: they are told apart here, before any pattern runs on them.
 */
function startsLikeADeclaration(line: string): boolean {
  const first = line.charCodeAt(0);
  return (first >= 97 && first <= 122) || (first >= 65 && first <= 90) || first === 95;
}

export function luauOutline(text: string): Outline {
  const symbols: CodeSymbol[] = [];
  const requires: string[] = [];
  linesOf(text).forEach((line, index) => {
    if (/^\s*--/.test(line)) return;
    if (startsLikeADeclaration(line)) {
      const type = LUAU_TYPE.exec(line);
      const named = type !== null ? null : LUAU_LOCAL_FUNCTION.exec(line) ?? LUAU_FUNCTION.exec(line) ?? LUAU_ASSIGNED_FUNCTION.exec(line);
      if (type !== null) symbols.push({ name: type[1], kind: "type", line: index + 1 });
      else if (named !== null) symbols.push({ name: named[1], kind: named[1].includes(":") ? "method" : "function", line: index + 1 });
    }
    for (const argument of requireArguments(line)) {
      const module = requiredModule(argument);
      if (module !== null) requires.push(module);
    }
  });
  return { symbols, requires: unique(requires) };
}

const TS_FUNCTION = /^(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)/;
const TS_CLASS = /^(?:export\s+)?(?:default\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)/;
const TS_TYPE = /^(?:export\s+)?(?:declare\s+)?(?:type|interface)\s+([A-Za-z_$][\w$]*)/;
const TS_ARROW = /^(?:export\s+)?(?:const|let)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]*)?=\s*(?:async\s+)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*(?::[^=]*?)?=>/;
const TS_EXPORTED_CONST = /^export\s+(?:const|let)\s+([A-Za-z_$][\w$]*)/;
const TS_IMPORTS = [/\bfrom\s+["']([^"']+)["']/, /^import\s+["']([^"']+)["']/, /\brequire\(\s*["']([^"']+)["']\s*\)/];

export function tsOutline(text: string): Outline {
  const symbols: CodeSymbol[] = [];
  const requires: string[] = [];
  linesOf(text).forEach((line, index) => {
    const at = index + 1;
    if (startsLikeADeclaration(line)) {
      // In the order a line is named: a function before a class, a type, a constant.
      const fn = TS_FUNCTION.exec(line) ?? TS_ARROW.exec(line);
      const cls = fn !== null ? null : TS_CLASS.exec(line);
      const type = fn !== null || cls !== null ? null : TS_TYPE.exec(line);
      const constant = fn !== null || cls !== null || type !== null ? null : TS_EXPORTED_CONST.exec(line);
      if (fn !== null) symbols.push({ name: fn[1], kind: "function", line: at });
      else if (cls !== null) symbols.push({ name: cls[1], kind: "class", line: at });
      else if (type !== null) symbols.push({ name: type[1], kind: "type", line: at });
      else if (constant !== null) symbols.push({ name: constant[1], kind: "const", line: at });
    }
    // Each import pattern needs one of these words on the line.
    if (!line.includes("from") && !line.includes("require(") && !line.startsWith("import")) return;
    for (const pattern of TS_IMPORTS) {
      const imported = pattern.exec(line);
      if (imported !== null) requires.push(imported[1]);
    }
  });
  return { symbols, requires: unique(requires) };
}

const isLuau = (file: string): boolean => /\.luau?$/i.test(file);

export function outlineFor(file: string, text: string): Outline {
  return isLuau(file) ? luauOutline(text) : tsOutline(text);
}

/** The name other files require a file by: its base name, or its folder's for an init or index file. */
export function moduleName(file: string): string {
  const segments = file.split("/");
  const base = segments[segments.length - 1].replace(/\.(?:luau|lua|tsx?|mts|mjs|js)$/i, "").replace(/\.(?:server|client)$/i, "");
  return (base === "init" || base === "index") && segments.length > 1 ? segments[segments.length - 2] : base;
}

/** The project a path belongs to: `games/x`, `framework/core`, `tools/cli` in a monorepo, or its first folder. */
function projectOf(file: string): string {
  const segments = file.split("/");
  if (segments.length === 1) return "(root)";
  return ["framework", "games", "templates", "tools"].includes(segments[0]) && segments.length > 2 ? segments.slice(0, 2).join("/") : segments[0];
}

const RESOLVE_SUFFIXES = ["", ".ts", ".tsx", ".mts", ".mjs", ".js", "/index.ts", "/index.tsx", "/index.mjs", "/index.js"];

/** The mapped file a relative TypeScript import names, or null for a package or a file the map does not hold. */
function resolveImport(from: string, specifier: string, known: ReadonlySet<string>): string | null {
  if (!specifier.startsWith(".")) return null;
  const joined = path.posix.join(path.posix.dirname(from), specifier);
  const bases = unique([joined, joined.replace(/\.(?:mjs|js)$/, "")]);
  for (const base of bases) {
    for (const suffix of RESOLVE_SUFFIXES) {
      if (known.has(base + suffix)) return base + suffix;
    }
  }
  return null;
}

/** Every Luau file by the name other files require it by, in the files' order. */
function luauByModuleName(files: readonly MapFile[]): Map<string, string[]> {
  const byName = new Map<string, string[]>();
  for (const file of files) {
    if (!isLuau(file.path)) continue;
    const name = moduleName(file.path);
    const paths = byName.get(name);
    if (paths === undefined) byName.set(name, [file.path]);
    else paths.push(file.path);
  }
  return byName;
}

/** The files a Luau module name may mean, the same project's first. */
function filesNamed(byName: ReadonlyMap<string, readonly string[]>, name: string, near: string): readonly string[] {
  const named = byName.get(name) ?? [];
  const local = named.filter((file) => projectOf(file) === projectOf(near));
  return local.length > 0 ? local : named;
}

const listed = (paths: readonly string[], limit: number): string =>
  `${paths.slice(0, limit).join(", ")}${paths.length > limit ? ` and ${paths.length - limit} more` : ""}`;

// Unchanged files keep their identity across walks. Do not keep a file alive after it leaves the map.
type QueryNames = Readonly<{ file: MapFile; module: string; symbols: string }>;
const namesByMap = new WeakMap<readonly MapFile[], readonly QueryNames[]>();
const namesByFile = new WeakMap<MapFile, QueryNames>();

function queryNames(file: MapFile): QueryNames {
  const kept = namesByFile.get(file);
  if (kept !== undefined) return kept;
  const names = {
    file,
    module: moduleName(file.path).toLowerCase(),
    symbols: file.symbols.map((symbol) => symbol.name.toLowerCase()).join("\n"),
  };
  namesByFile.set(file, names);
  return names;
}

/**
 * How well a symbol name answers a query: 0 the name or its last part as
 * written, 1 the same in another case, 2 a prefix, 3 inside it; -1 not at all.
 * So `UpdateData` finds the `PlayerDataService:UpdateData` method before a
 * local `updateData` helper.
 */
function rank(name: string, query: string, wanted: string): number {
  const lower = name.toLowerCase();
  // Every rank below needs the query inside the name: most names end here, on one comparison.
  if (!lower.includes(wanted)) return -1;
  const last = name.split(/[.:]/).pop() ?? name;
  if (name === query || last === query) return 0;
  const lowerLast = last.toLowerCase();
  if (lower === wanted || lowerLast === wanted) return 1;
  if (lower.startsWith(wanted) || lowerLast.startsWith(wanted)) return 2;
  return lower.includes(wanted) ? 3 : -1;
}

/** The symbols and files a name query finds, best first, within `scope` when given. */
export function findSymbols(files: readonly MapFile[], query: string, scope?: string): string {
  const typed = query.trim();
  const wanted = typed.toLowerCase();
  const prefix = scope?.toLowerCase();
  const named: string[] = [];
  const hits: { file: string; symbol: CodeSymbol; rank: number }[] = [];
  let index = namesByMap.get(files);
  if (index === undefined) {
    index = files.map(queryNames);
    namesByMap.set(files, index);
  }
  for (const names of index) {
    const file = names.file;
    if (prefix !== undefined) {
      const lower = file.path.toLowerCase();
      if (lower !== prefix && !lower.startsWith(`${prefix}/`)) continue;
    }
    if (names.module.includes(wanted)) named.push(file.path);
    // A file with no such substring needs no per-symbol ranking or allocations.
    if (!names.symbols.includes(wanted)) continue;
    for (const symbol of file.symbols) {
      const ranked = rank(symbol.name, typed, wanted);
      if (ranked !== -1) hits.push({ file: file.path, symbol, rank: ranked });
    }
  }
  hits.sort((a, b) => a.rank - b.rank || a.file.length - b.file.length || a.file.localeCompare(b.file) || a.symbol.line - b.symbol.line);
  if (named.length === 0 && hits.length === 0) {
    return `No symbol or file matches ${query}${scope === undefined ? "" : ` in ${scope}`}. {action:'search'} finds text the map does not hold: strings, config keys, comments.`;
  }
  const lines = hits.slice(0, MAX_QUERY_LINES).map((hit) => `${hit.file}:${hit.symbol.line}  ${hit.symbol.kind}  ${hit.symbol.name}`);
  const more = hits.length > lines.length ? [`[${hits.length - lines.length} more symbols: add a path or a longer name.]`] : [];
  return [...(named.length > 0 ? [`Files: ${listed(named, MAX_FILE_NAMES)}`] : []), ...lines, ...more].join("\n");
}

/** What an outline looks up across the whole map, built once for each map. */
type OutlineIndex = Readonly<{
  known: ReadonlySet<string>;
  byName: ReadonlyMap<string, readonly string[]>;
  /** Luau files by each module name they require, in the files' order. */
  luauRequirers: ReadonlyMap<string, readonly string[]>;
  /** Files by each mapped file a relative import of theirs resolves to, in the files' order. */
  importers: ReadonlyMap<string, readonly string[]>;
}>;

// A map's answer is kept while nothing changes (createCodeMap), so its index is too: a WeakMap frees it with the map.
const outlineIndexes = new WeakMap<readonly MapFile[], OutlineIndex>();

const pushOnce = (into: Map<string, string[]>, key: string, value: string): void => {
  const values = into.get(key);
  if (values === undefined) into.set(key, [value]);
  else if (values[values.length - 1] !== value) values.push(value);
};

function outlineIndex(files: readonly MapFile[]): OutlineIndex {
  const kept = outlineIndexes.get(files);
  if (kept !== undefined) return kept;
  const known = new Set(files.map((entry) => entry.path));
  const luauRequirers = new Map<string, string[]>();
  const importers = new Map<string, string[]>();
  for (const file of files) {
    const luau = isLuau(file.path);
    for (const required of file.requires) {
      if (luau) pushOnce(luauRequirers, required, file.path);
      const target = resolveImport(file.path, required, known);
      if (target !== null) pushOnce(importers, target, file.path);
    }
  }
  const index: OutlineIndex = { known, byName: luauByModuleName(files), luauRequirers, importers };
  outlineIndexes.set(files, index);
  return index;
}

function fileOutline(files: readonly MapFile[], file: MapFile): string {
  const { known, byName, luauRequirers, importers } = outlineIndex(files);
  const luau = isLuau(file.path);
  const requires = file.requires.map((required) => {
    if (luau) {
      const found = filesNamed(byName, required, file.path);
      return found.length === 0 ? required : `${required} (${listed(found, 3)})`;
    }
    return resolveImport(file.path, required, known) ?? required;
  });
  const name = moduleName(file.path);
  const requiredBy = luau
    ? (luauRequirers.get(name) ?? []).filter((other) => other !== file.path)
    : (importers.get(file.path) ?? []);
  const near = requiredBy.filter((other) => projectOf(other) === projectOf(file.path));
  const ordered = [...near, ...requiredBy.filter((other) => !near.includes(other))];
  return [
    `${file.path}: ${plural(file.symbols.length, "symbol")}`,
    ...file.symbols.map((symbol) => `${symbol.line}  ${symbol.kind}  ${symbol.name}`),
    `Requires: ${requires.length === 0 ? "nothing" : requires.join(", ")}`,
    `${luau ? "May be required by (by module name)" : "Required by"}: ${ordered.length === 0 ? "no mapped file" : listed(ordered, MAX_FILE_NAMES)}`,
  ].join("\n");
}

/** A file's outline, a folder's mapped files, or what the map covers when the path holds neither. */
export function outlinePath(files: readonly MapFile[], target: string): string {
  const lower = target.toLowerCase().replace(/\/+$/, "");
  const prefix = `${lower}/`;
  const inside: MapFile[] = [];
  for (const entry of files) {
    const name = entry.path.toLowerCase();
    if (name === lower) return fileOutline(files, entry);
    if (name.startsWith(prefix)) inside.push(entry);
  }
  if (inside.length === 0) {
    return `No mapped file at ${target}. The map holds .luau, .lua, .ts, .tsx, .mjs and .js files that git tracks or would add, without Packages/ and build folders.`;
  }
  const lines = inside.slice(0, MAX_FOLDER_LINES).map((entry) => `${entry.path}  ${plural(entry.symbols.length, "symbol")}`);
  const more = inside.length > lines.length ? [`[${inside.length - lines.length} more files: name a deeper folder.]`] : [];
  return [`${target}: ${plural(inside.length, "mapped file")}`, ...lines, ...more].join("\n");
}

/** Files and symbols per project, and how to ask the map for more. */
export function mapOverview(files: readonly MapFile[]): string {
  const projects = new Map<string, { files: number; symbols: number }>();
  for (const file of files) {
    const key = projectOf(file.path);
    const counts = projects.get(key) ?? { files: 0, symbols: 0 };
    projects.set(key, { files: counts.files + 1, symbols: counts.symbols + file.symbols.length });
  }
  const total = files.reduce((sum, file) => sum + file.symbols.length, 0);
  return [
    `The code map: ${plural(files.length, "file")}, ${plural(total, "symbol")}.`,
    ...[...projects.entries()].sort(([a], [b]) => a.localeCompare(b)).map(([key, counts]) => `${key}  ${plural(counts.files, "file")}, ${plural(counts.symbols, "symbol")}`),
    "{action:'map', query} finds a symbol or a file by name; {action:'map', path} outlines a file or lists a folder.",
  ].join("\n");
}

/** Whether the map holds this path: Luau and TypeScript sources, without generated packages and builds. */
export function mappable(file: string): boolean {
  if (!/\.(?:luau|lua|tsx?|mts|mjs|js)$/i.test(file) || /\.(?:d\.ts|min\.js)$/i.test(file)) return false;
  const lower = file.toLowerCase().split("/");
  if (lower.some((segment) => segment === "node_modules" || segment === "target" || /^dist(?:[-_].*)?$/.test(segment))) return false;
  // A game project's Packages/ is Wally's output; a tools/<name>/packages folder is source.
  return !(["framework", "games", "templates"].includes(lower[0]) && lower[2] === "packages");
}

export type CodeMap = Readonly<{ files(signal?: AbortSignal): Promise<readonly MapFile[]> }>;

type Known = Readonly<{ mtimeMs: number; size: number; file: MapFile }>;

export type FileStat = Readonly<{ size: number; mtimeMs: number }>;

/** A list of files with the size and time of those its source already read: the map stats only the rest. */
export type MapListing = Readonly<{ files: readonly string[]; stats: ReadonlyMap<string, FileStat> }>;

/** The files a code map reads: POSIX paths relative to the checkout. */
export type FileLister = (signal?: AbortSignal) => Promise<readonly string[] | MapListing>;

/**
 * Reads and outlines files off this thread, all at once: the outline of each
 * one (in the order given), or null for a file deleted since it was listed.
 * Tessel's native addon gives one; without it the map reads them here.
 */
export type Outliner = (checkout: string, files: readonly string[]) => Promise<ReadonlyArray<Outline | null>>;

/** The files git tracks or would add. */
export function gitFiles(git: (args: readonly string[], signal?: AbortSignal) => Promise<RepoExec>): FileLister {
  return async (signal) => {
    const result = await git(["ls-files", "-z", "--cached", "--others", "--exclude-standard"], signal);
    if (result.code !== 0) throw new Error(`git ls-files failed: ${result.stderr.trim()}`);
    return result.stdout.split("\0");
  };
}

/** A path that changed. `made`: something was made, removed or renamed there; else a file's content changed, or a folder's time. */
export type PathChange = Readonly<{ path: string; made: boolean }>;

/** What git writes under `.git` that changes no list of files: the refs, and the notes about them. */
const REFS_ONLY = /^\.git\/(?:(?:HEAD|ORIG_HEAD|FETCH_HEAD|COMMIT_EDITMSG|packed-refs)$|refs\/|logs\/|refs$|logs$)/;

/**
 * `files`, a git checkout's map, brought up to date with every path that changed since it was made: those files are
 * read again and no other is looked at. Null where the changes can put a file on git's list or take one off it other
 * than by its own removal (a new file, a moved folder, the index, an ignore file): the list must then be asked again.
 */
export function mapAfter(checkout: string, files: readonly MapFile[], changes: readonly PathChange[]): readonly MapFile[] | null {
  const mapped = new Map(files.map((file) => [file.path, file]));
  let changed = false;
  for (const { path: file, made } of changes) {
    if (/(?:^|\/)\.git(?:\/|$)/.test(file)) {
      if (REFS_ONLY.test(file)) continue;
      return null;
    }
    if (/(?:^|\/)\.gitignore$/.test(file)) return null;
    const place = path.join(checkout, file);
    const stat = statSync(place, { throwIfNoEntry: false });
    if (stat === undefined) {
      // A folder that held a mapped file: its files went with it, and are named nowhere.
      if (!mapped.has(file) && files.some((other) => other.path.startsWith(`${file}/`))) return null;
      changed = mapped.delete(file) || changed;
    } else if (stat.isDirectory()) {
      if (made) return null;
    } else if (mappable(file)) {
      if (!mapped.has(file) || !stat.isFile() || stat.size > MAX_MAPPED_BYTES) return null;
      let text: string;
      try {
        text = readFileSync(place, "utf8");
      } catch (error) {
        // Deleted since the stat a moment ago: the next change says so.
        if ((error as NodeJS.ErrnoException).code === "ENOENT") return null;
        throw error;
      }
      mapped.set(file, { path: file, ...ownOutline(outlineFor(file, text)) });
      changed = true;
    }
  }
  // A Map keeps the place of a key that is set again, so the files stay sorted.
  return changed ? [...mapped.values()] : files;
}

/** What the disk says of one path: its size and time and whether it is a file, null when there is no such path, or why it could not be looked at. */
type Looked = Readonly<{ size: number; mtimeMs: number; file: boolean }> | null | Error;

/** The longest the scan holds the event loop before it lets other work run. */
const SCAN_SLICE_MS = 8;
const nextTurn = (): Promise<void> => new Promise((resolve) => setImmediate(resolve));

/**
 * Runs `each` over `items` on this thread, in slices of a few milliseconds
 * with the event loop in between. A stat or a small read through the promise
 * API costs more in its trip to the thread pool than in the call itself (17
 * times more for a stat, measured over 4,000 files), so the scan makes the
 * calls here and bounds how long it keeps the loop instead.
 */
async function inSlices<T>(items: readonly T[], each: (item: T) => void, signal?: AbortSignal): Promise<void> {
  let sliceStart = performance.now();
  for (let index = 0; index < items.length; index += 1) {
    each(items[index]);
    // Asked after every item: one large file to read and outline is a slice of its own.
    if (performance.now() - sliceStart >= SCAN_SLICE_MS) {
      await nextTurn();
      signal?.throwIfAborted();
      sliceStart = performance.now();
    }
  }
}

/**
 * The map of one checkout, kept between runs. Each call lists the files (git's,
 * or a folder scan outside git), looks at every one of them on the disk, and
 * reads only those that are new or changed since the last call. A list that
 * comes with sizes and times (the native walk's) spares the look at those
 * files; otherwise, while the list is on its way, it already looks at the
 * files the last call knew, which are nearly always the same ones.
 */
export function createCodeMap(checkout: string, list: FileLister, onRead?: (file: string) => void, outline?: Outliner): CodeMap {
  let known = new Map<string, Known>();
  /** Whether the last list came with stats: the next one most likely will too, so nothing is looked at early. */
  let listsStats = false;
  /** The last list as it came and the paths it gave: the same list again needs no second sift and sort. */
  let lastList: { listed: readonly string[]; paths: readonly string[] } | undefined;
  const mappedPaths = (listed: readonly string[]): readonly string[] => {
    const same = lastList !== undefined && lastList.listed.length === listed.length && lastList.listed.every((file, index) => file === listed[index]);
    if (!same) {
      // Kept until the next call: copies, so git's output can go.
      const owned = listed.map(ownString);
      lastList = { listed: owned, paths: unique(owned.filter((file) => file !== "" && mappable(file))).sort() };
    }
    return lastList!.paths;
  };
  /** Each file's place on the disk, joined once: over a few thousand files a call the join costs as much as the stat. */
  const places = new Map<string, string>();
  const absolute = (file: string): string => {
    let place = places.get(file);
    if (place === undefined) {
      place = path.join(checkout, ...file.split("/"));
      places.set(file, place);
    }
    return place;
  };
  /**
   * The last answer, and the listing it was made of, while the walk gave the size and time of every file on it: the
   * walk gives back the same listing until a file changes, so the same answer stands.
   */
  let lastAnswer: { listing: MapListing; files: MapFile[] } | undefined;
  return {
    async files(signal) {
      signal?.throwIfAborted();
      const looked = new Map<string, Looked>();
      const look = (file: string): void => {
        if (looked.has(file)) return;
        try {
          // git lists a tracked file that was deleted: it is not on the map.
          const stat = statSync(absolute(file), { throwIfNoEntry: false });
          looked.set(file, stat === undefined ? null : { size: stat.size, mtimeMs: stat.mtimeMs, file: stat.isFile() });
        } catch (error) {
          looked.set(file, error instanceof Error ? error : new Error(String(error)));
        }
      };
      const [listing] = await Promise.all([list(signal), listsStats ? undefined : inSlices([...known.keys()], look, signal)]);
      if (lastAnswer !== undefined && lastAnswer.listing === listing) return lastAnswer.files;
      const stats = "files" in listing ? listing.stats : undefined;
      listsStats = stats !== undefined;
      const paths = mappedPaths("files" in listing ? listing.files : listing);
      let walkedAll = stats !== undefined;
      await inSlices(paths, (file) => {
        const walked = stats?.get(file);
        if (walked === undefined) walkedAll = false;
        if (walked === undefined) look(file);
        else if (!looked.has(file)) looked.set(file, { size: walked.size, mtimeMs: walked.mtimeMs, file: true });
      }, signal);
      // git lists what a junction leads to as files of the checkout. The walk follows no link, so what it looked at is there.
      const unwalked = paths.filter((file) => stats?.get(file) === undefined && looked.get(file) !== null);
      const own = await whereNamed(checkout, unwalked);
      signal?.throwIfAborted();
      unwalked.forEach((file, index) => {
        if (!own[index]) looked.set(file, null);
      });
      const next = new Map<string, Known>();
      const stale: Array<{ file: string; stat: Readonly<{ size: number; mtimeMs: number }> }> = [];
      await inSlices(paths, (file) => {
        const stat = looked.get(file);
        // A file the list no longer names may fail to stat; one it names may not.
        if (stat instanceof Error) throw stat;
        if (stat === null || stat === undefined || !stat.file || stat.size > MAX_MAPPED_BYTES) return;
        const old = known.get(file);
        if (old !== undefined && old.mtimeMs === stat.mtimeMs && old.size === stat.size) {
          next.set(file, old);
          return;
        }
        if (outline !== undefined) {
          stale.push({ file, stat });
          return;
        }
        let text: string;
        try {
          text = readFileSync(absolute(file), "utf8");
        } catch (error) {
          // Deleted since the stat a moment ago.
          if ((error as NodeJS.ErrnoException).code === "ENOENT") return;
          throw error;
        }
        onRead?.(file);
        next.set(file, { mtimeMs: stat.mtimeMs, size: stat.size, file: { path: file, ...ownOutline(outlineFor(file, text)) } });
      }, signal);
      if (outline !== undefined && stale.length > 0) {
        const outlines = await outline(checkout, stale.map(({ file }) => file));
        signal?.throwIfAborted();
        stale.forEach(({ file, stat }, index) => {
          const found = outlines[index];
          if (found === null || found === undefined) return;
          onRead?.(file);
          next.set(file, { mtimeMs: stat.mtimeMs, size: stat.size, file: { path: file, symbols: found.symbols, requires: found.requires } });
        });
      }
      known = next;
      // Files that left the list leave here too, once they are as many as the list itself.
      if (places.size > paths.length * 2 + 64) places.clear();
      const files = paths.flatMap((file) => {
        const entry = next.get(file);
        return entry === undefined ? [] : [entry.file];
      });
      lastAnswer = walkedAll && "files" in listing ? { listing, files } : undefined;
      return files;
    },
  };
}
