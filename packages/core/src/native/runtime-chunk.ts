import { existsSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';

/**
 * The Tessel runtime chunk: every Studio handler as one Luau source, built by
 * `scripts/build-runtime.mjs` into `studio-plugin/TesselRuntime.luau`. The
 * bridge sends it once to each DataModel through the built-in `execute_luau`,
 * and it leaves `_G.__TesselRuntime = { version, dispatch, stop, has, provide }` there.
 *
 * A module that one rare handler needs and that is most of the chunk's bytes
 * (LibMP, for the micro profiler) is a lazy module: the file holds it after the
 * boot source, and a DataModel gets it the first time that handler is called
 * there, so booting a DataModel sends a sixth of the text.
 */

/** The first line of the chunk: `-- tessel-runtime <version>`. Keep in step with scripts/build-runtime.mjs. */
export const RUNTIME_VERSION_LINE = /^-- tessel-runtime ([0-9a-f]{16})\r?\n/;
/**
 * The line that starts a module the chunk does not load at boot:
 * `-- tessel-lazy <module path> <endpoint>[,<endpoint>...]`, then the module's
 * source to the next such line or the end. Keep in step with scripts/build-runtime.mjs.
 */
const LAZY_LINE = /^-- tessel-lazy ([\w./@-]+) ((?:\/api\/[\w-]+)(?:,\/api\/[\w-]+)*)\r?$/;

/** A module of the runtime that is sent to a DataModel only when one of its endpoints is first called there. */
export interface RuntimeLazyModule {
  /** The module's path in the runtime, such as `include/LibMP`. */
  path: string;
  /** The endpoints whose handlers require it. */
  endpoints: string[];
  /** Luau that gives the booted runtime this module, and answers `provided <path>`. */
  source: string;
}

export interface RuntimeChunk {
  version: string;
  /** What boots the runtime in a DataModel: every module but the lazy ones. */
  source: string;
  path: string;
  lazy: RuntimeLazyModule[];
}

/**
 * The folder the search starts in: the bridge's entry script, whose package
 * (the staged `dist-bridge`, the npm package, or the repository) holds
 * `studio-plugin/` above it.
 */
function entryFolder(): string {
  const entry = process.argv[1];
  return entry === undefined || entry === '' ? process.cwd() : dirname(resolve(entry));
}

/** Where the chunk is: TESSEL_RUNTIME_CHUNK, else the first `studio-plugin/TesselRuntime.luau` above `from`. */
export function findRuntimeChunk(env: NodeJS.ProcessEnv = process.env, from: string = entryFolder()): string | undefined {
  const named = env.TESSEL_RUNTIME_CHUNK;
  if (named !== undefined && named !== '') return named;
  let dir = from;
  for (let depth = 0; depth < 8; depth += 1) {
    const candidate = join(dir, 'studio-plugin', 'TesselRuntime.luau');
    if (existsSync(candidate)) return candidate;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return undefined;
}

/** The answer of a lazy module's Luau when the DataModel holds no runtime of this version to give it to. */
export const LAZY_NEEDS_BOOT = '{"__tesselBoot":true}';

/** Luau that hands `source` to the booted runtime as the module at `path`. */
function provideLuau(version: string, path: string, source: string): string {
  return [
    'local rt = _G.__TesselRuntime',
    `if rt == nil or rt.version ~= "${version}" or rt.provide == nil then return '${LAZY_NEEDS_BOOT}' end`,
    `rt.provide("${path}", function(script, require)`,
    source,
    'end)',
    `return "provided ${path}"`,
  ].join('\n');
}

/** The chunk's version, from its first line, and its lazy modules, or throws when the text is not a chunk. */
export function parseRuntimeChunk(source: string, path: string): RuntimeChunk {
  const match = RUNTIME_VERSION_LINE.exec(source);
  if (match === null) throw new Error(`${path} is not a Tessel runtime chunk: its first line is not "-- tessel-runtime <version>"`);
  const version = match[1];
  const lines = source.split('\n');
  const starts = lines.flatMap((line, index) => (line.startsWith('-- tessel-lazy ') ? [index] : []));
  if (starts.length === 0) return { version, source, path, lazy: [] };
  const lazy = starts.map((start, index): RuntimeLazyModule => {
    const header = LAZY_LINE.exec(lines[start]);
    if (header === null) throw new Error(`${path} is not a Tessel runtime chunk: line ${start + 1} is not "-- tessel-lazy <module> <endpoints>"`);
    const body = lines.slice(start + 1, starts[index + 1] ?? lines.length).join('\n').replace(/\r?\n$/, '');
    return { path: header[1], endpoints: header[2].split(','), source: provideLuau(version, header[1], body) };
  });
  return { version, source: lines.slice(0, starts[0]).join('\n'), path, lazy };
}

export function loadRuntimeChunk(path: string | undefined = findRuntimeChunk()): RuntimeChunk {
  if (path === undefined) {
    throw new Error('The Tessel runtime chunk (studio-plugin/TesselRuntime.luau) is missing: run "npm run build:runtime" in the repository root');
  }
  return parseRuntimeChunk(readFileSync(path, 'utf8'), path);
}
