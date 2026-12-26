#!/usr/bin/env node
/**
 * Builds Tessel's Studio runtime: one Luau chunk that holds every compiled
 * module of studio-plugin (out/modules, include and node_modules/@rbxts) and,
 * when it runs, keeps the runtime in the DataModel's `_G` as
 * `_G.__TesselRuntime = { version, dispatch, stop, has, provide }`.
 *
 * The bridge sends this chunk to Studio's built-in MCP `execute_luau` once per
 * DataModel, and every request after that is a short call of `dispatch`. No
 * plugin is installed: the chunk is the only way Tessel's Studio code reaches
 * Studio.
 *
 * A lazy module (`LAZY_MODULES`) is left out of what boots the runtime: its
 * source follows the boot source in the file, after a `-- tessel-lazy` line,
 * and the bridge sends it to a DataModel the first time one of its endpoints
 * is called there. LibMP is 85% of the chunk's text and only the micro
 * profiler requires it, so a boot sends and compiles a sixth of the text.
 *
 * A module's source goes in unchanged, as a function of its own `script` and
 * `require`. The chunk's tail gives each module a small stand-in for its
 * ModuleScript, with the tree a plugin file would have had, so roblox-ts's
 * RuntimeLib and every `script.Parent` walk resolve as they did in the plugin.
 *
 * Writes, both generated and git-ignored:
 *   studio-plugin/TesselRuntime.luau          the chunk
 *   studio-plugin/TesselRuntime.modules.json  each module's source by path,
 *                                             for the desktop's own UI chunk
 */

import { createHash } from 'crypto';
import { existsSync, readFileSync, readdirSync, writeFileSync } from 'fs';
import { dirname, join, relative, sep } from 'path';
import { fileURLToPath } from 'url';
import { ensureLibMP } from './fetch-libmp.mjs';

const rootDir = join(dirname(fileURLToPath(import.meta.url)), '..');
const { version: VERSION } = JSON.parse(readFileSync(join(rootDir, 'package.json'), 'utf8'));
const pluginDir = join(rootDir, 'studio-plugin');
const outDir = join(pluginDir, 'out');
const chunkPath = join(pluginDir, 'TesselRuntime.luau');
const modulesPath = join(pluginDir, 'TesselRuntime.modules.json');

/** The name of the stand-in root every module path hangs from. */
export const RUNTIME_ROOT = 'TesselRuntime';
/** The first line of the chunk: `-- tessel-runtime <version>`, read by the bridge. */
export const VERSION_LINE = /^-- tessel-runtime ([0-9a-f]{16})\r?\n/;
/**
 * The modules a boot leaves out, each with the endpoints whose handlers
 * require it. A handler must require its lazy module where it runs, not at the
 * top of its file: the bridge sends the module before it dispatches one of
 * these endpoints, and at no other time.
 */
export const LAZY_MODULES = {
  'include/LibMP': ['/api/capture-micro-profiler'],
};
/** The line before a lazy module's source; packages/core/src/native/runtime-chunk.ts reads it. */
export const lazyLine = (path, endpoints) => `-- tessel-lazy ${path} ${endpoints.join(',')}`;

const INIT_FILENAMES = new Set(['init.luau', 'init.lua']);
const isLuaFile = (name) => name.endsWith('.luau') || name.endsWith('.lua');

function injectVersion(source) {
  return source.replace(/__VERSION__/g, VERSION).replace(/__PLUGIN_VARIANT__/g, 'main');
}

/** Every module under `dir`, by its path under the root: a folder with an init file is that module. */
function collect(dir, prefix, into) {
  if (!existsSync(dir)) return;
  const entries = readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name));
  for (const entry of entries) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      const init = ['init.luau', 'init.lua'].map((name) => join(full, name)).find((path) => existsSync(path));
      if (init !== undefined) into.set(`${prefix}${entry.name}`, injectVersion(readFileSync(init, 'utf8')));
      collect(full, `${prefix}${entry.name}/`, into);
    } else if (isLuaFile(entry.name) && !INIT_FILENAMES.has(entry.name) && !entry.name.includes('.server.') && !entry.name.includes('.client.')) {
      into.set(`${prefix}${entry.name.replace(/\.luau?$/, '')}`, injectVersion(readFileSync(full, 'utf8')));
    }
  }
}

/** The stand-in tree, the module loader and the boot: what runs once the module table is filled. */
const TAIL = String.raw`
local nodeMeta = {}
local methods = {}
local function isA(node, c)
	local cls = rawget(node, "__class")
	return c == cls or c == "Instance" or (c == "LuaSourceContainer" and cls ~= "Folder") or (c == "BaseScript" and cls == "Script")
end
methods.FindFirstChild = function(self, name) return rawget(self, "__children")[name] end
methods.WaitForChild = function(self, name)
	local child = rawget(self, "__children")[name]
	if child == nil then error("Tessel runtime: " .. rawget(self, "__path") .. " has no child " .. tostring(name), 2) end
	return child
end
methods.GetChildren = function(self) return table.clone(rawget(self, "__order")) end
methods.GetDescendants = function(self)
	local out = {}
	local function walk(node) for _, child in rawget(node, "__order") do table.insert(out, child) walk(child) end end
	walk(self)
	return out
end
methods.IsA = isA
methods.IsDescendantOf = function(self, other)
	local p = rawget(self, "__parent")
	while p do if p == other then return true end p = rawget(p, "__parent") end
	return false
end
methods.FindFirstAncestorWhichIsA = function(self, c)
	local p = rawget(self, "__parent")
	while p do if isA(p, c) then return p end p = rawget(p, "__parent") end
	return nil
end
methods.FindFirstAncestor = function(self, name)
	local p = rawget(self, "__parent")
	while p do if rawget(p, "__name") == name then return p end p = rawget(p, "__parent") end
	return nil
end
methods.GetFullName = function(self) return rawget(self, "__path") end
methods.GetAttribute = function() return nil end
nodeMeta.__index = function(self, key)
	if key == "Name" then return rawget(self, "__name") end
	if key == "ClassName" then return rawget(self, "__class") end
	if key == "Parent" then return rawget(self, "__parent") end
	local m = methods[key]
	if m then return m end
	local child = rawget(self, "__children")[key]
	if child then return child end
	error(tostring(key) .. " is not a valid member of " .. rawget(self, "__path"), 2)
end
nodeMeta.__tostring = function(self) return rawget(self, "__name") end
local function newNode(name, class, parent, path)
	local n = setmetatable({ __name = name, __class = class, __parent = parent, __children = {}, __order = {}, __path = path }, nodeMeta)
	if parent then rawget(parent, "__children")[name] = n table.insert(rawget(parent, "__order"), n) end
	return n
end
local ROOT = "${RUNTIME_ROOT}"
local root = newNode(ROOT, "Script", nil, ROOT)
local byPath = { [""] = root }
local paths = {}
for p in __src do table.insert(paths, p) end
for p in __lazy do table.insert(paths, p) end
table.sort(paths)
for _, p in paths do
	local parentPath, acc = "", ""
	for segment in p:gmatch("[^/]+") do
		acc = if acc == "" then segment else acc .. "/" .. segment
		if byPath[acc] == nil then
			byPath[acc] = newNode(segment, if __src[acc] or __lazy[acc] then "ModuleScript" else "Folder", byPath[parentPath], ROOT .. "/" .. acc)
		end
		parentPath = acc
	end
end
local loaded = {}
local realRequire = require
local function vrequire(target)
	if getmetatable(target) ~= nodeMeta then return realRequire(target) end
	local path = rawget(target, "__path"):sub(#ROOT + 2)
	local hit = loaded[path]
	if hit ~= nil then return hit end
	local factory = __src[path]
	if factory == nil and __lazy[path] then error("Tessel runtime: the module " .. path .. " was not sent to this DataModel yet", 2) end
	if factory == nil then error("Tessel runtime has no module " .. path, 2) end
	local value = factory(target, vrequire)
	loaded[path] = value
	return value
end
local settingsStore = _G.__TesselRuntimeSettings
if type(settingsStore) ~= "table" then settingsStore = {} _G.__TesselRuntimeSettings = settingsStore end
local settings = {
	GetSetting = function(_, key) return settingsStore[key] end,
	SetSetting = function(_, key, value) settingsStore[key] = value end,
}
local Runtime = vrequire(byPath["modules/Runtime"])
-- An older version of Tessel's runtime stays in an open Studio until this one replaces it: it stops listening, and
-- hands its log over. A version from before this had no stop.
local previous, kept = _G.__TesselRuntime, nil
if type(previous) == "table" and previous.stop then
	local stopped, log = pcall(previous.stop)
	if stopped then kept = log else warn("Tessel runtime: version " .. tostring(previous.version) .. " did not stop: " .. tostring(log)) end
end
Runtime.boot(settings, kept)
_G.__TesselRuntime = {
	version = __version,
	dispatch = Runtime.dispatch,
	stop = Runtime.stop,
	has = function(path) return __src[path] ~= nil end,
	provide = function(path, factory) __src[path] = factory end,
}
return "booted " .. __version
`;

/**
 * The chunk for these modules, and its version: the hash of everything but
 * the version itself. `lazy` names the modules a boot leaves out, with their
 * endpoints; a module it names that is not in `modules` is ignored.
 */
export function buildChunk(modules, lazy = LAZY_MODULES) {
  if (!modules.has('modules/Runtime')) throw new Error('studio-plugin/out has no modules/Runtime: compile the plugin first (npm run compile:plugin)');
  const lazyPaths = Object.keys(lazy).filter((path) => modules.has(path)).sort();
  for (const [path, source] of modules) {
    if (/^-- tessel-lazy /m.test(source)) throw new Error(`${path} has a line that starts with "-- tessel-lazy ", which the chunk keeps for itself`);
  }
  const body = [
    'local __src = {}',
    `local __lazy = { ${lazyPaths.map((path) => `["${path}"] = true`).join(', ')} }`,
    ...[...modules].filter(([path]) => !lazyPaths.includes(path)).map(([path, source]) => `__src["${path}"] = function(script, require)\n${source}\nend`),
    TAIL,
  ].join('\n');
  const tail = lazyPaths.map((path) => `${lazyLine(path, lazy[path])}\n${modules.get(path).replace(/\r?\n$/, '')}\n`).join('');
  const version = createHash('sha256').update(body).update(tail).digest('hex').slice(0, 16);
  const boot = `-- tessel-runtime ${version}\nlocal __version = "${version}"\n${body}`;
  return { version, source: `${boot}${boot.endsWith('\n') ? '' : '\n'}${tail}`, bootBytes: boot.length };
}

if (process.argv[1] && relative(process.argv[1], fileURLToPath(import.meta.url)) === '') {
  if (!existsSync(join(outDir, 'modules'))) {
    console.error(`No compiled modules in ${relative(rootDir, outDir)}${sep}modules. Run "npm run compile:plugin" first.`);
    process.exit(1);
  }
  // LibMP is fetched and checked rather than committed; see fetch-libmp.mjs.
  await ensureLibMP({ destination: join(pluginDir, 'include', 'LibMP.lua') });
  const modules = new Map();
  collect(join(outDir, 'modules'), 'modules/', modules);
  collect(join(pluginDir, 'include'), 'include/', modules);
  collect(join(pluginDir, 'node_modules', '@rbxts'), 'node_modules/@rbxts/', modules);
  const { version, source, bootBytes } = buildChunk(modules);
  writeFileSync(chunkPath, source, 'utf8');
  writeFileSync(modulesPath, `${JSON.stringify(Object.fromEntries(modules))}\n`, 'utf8');
  console.log(`Built studio-plugin/TesselRuntime.luau ${version} (${modules.size} modules, ${(source.length / 1024).toFixed(0)} KB, ${(bootBytes / 1024).toFixed(0)} KB of it sent at boot)`);
}
