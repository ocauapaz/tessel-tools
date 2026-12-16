import assert from 'node:assert/strict';
import test from 'node:test';

import { buildChunk, lazyLine, LAZY_MODULES, VERSION_LINE } from './build-runtime.mjs';

const modules = () => new Map([
  ['modules/Runtime', 'return { boot = function() end, dispatch = function() return "{}" end }'],
  ['modules/handlers/Small', 'return {}'],
  ['include/LibMP', 'return { big = true }\n'],
]);
const LAZY = { 'include/LibMP': ['/api/capture-micro-profiler'] };

test('a lazy module follows the boot source, after its own line, and is not in what boots', () => {
  const { version, source, bootBytes } = buildChunk(modules(), LAZY);
  assert.match(source, VERSION_LINE);
  assert.equal(VERSION_LINE.exec(source)[1], version);
  const line = `\n${lazyLine('include/LibMP', LAZY['include/LibMP'])}\n`;
  const at = source.indexOf(line);
  assert.ok(at > 0, 'the lazy line is in the chunk');
  const boot = source.slice(0, at + 1);
  assert.equal(boot.length, bootBytes);
  assert.ok(boot.trimEnd().endsWith('return "booted " .. __version'), 'the boot source ends with its own return');
  assert.ok(!boot.includes('big = true'), 'the lazy module is not sent at boot');
  assert.ok(boot.includes('local __lazy = { ["include/LibMP"] = true }'));
  assert.ok(boot.includes('__src["modules/handlers/Small"] = function(script, require)'));
  assert.ok(!boot.includes('__src["include/LibMP"] = function'));
  assert.equal(source.slice(at + line.length), 'return { big = true }\n');
});

test('the runtime a boot leaves can say which modules it has and take one later', () => {
  const { source } = buildChunk(modules(), LAZY);
  assert.ok(source.includes('has = function(path) return __src[path] ~= nil end'));
  assert.ok(source.includes('provide = function(path, factory) __src[path] = factory end'));
  // A lazy module that is required before it was sent says so, not that it does not exist.
  assert.ok(source.includes('was not sent to this DataModel yet'));
});

test('the version covers the lazy module, and a chunk with none has no lazy line', () => {
  const first = buildChunk(modules(), LAZY);
  const changed = modules();
  changed.set('include/LibMP', 'return { big = false }\n');
  assert.notEqual(buildChunk(changed, LAZY).version, first.version);
  assert.equal(buildChunk(modules(), LAZY).version, first.version);

  const plain = buildChunk(modules(), {});
  assert.ok(!plain.source.includes('-- tessel-lazy '));
  assert.ok(plain.source.includes('__src["include/LibMP"] = function'));
  // A lazy module the build does not have is left out, not a failure.
  const without = modules();
  without.delete('include/LibMP');
  assert.ok(!buildChunk(without, LAZY).source.includes('-- tessel-lazy '));
});

test('a module with a line the chunk keeps for itself is refused', () => {
  const bad = modules();
  bad.set('modules/handlers/Small', 'local x = 1\n-- tessel-lazy include/Other /api/x\nreturn x');
  assert.throws(() => buildChunk(bad, LAZY), /keeps for itself/);
});

test('LibMP is the lazy module, for the micro profiler alone', () => {
  assert.deepEqual(LAZY_MODULES, { 'include/LibMP': ['/api/capture-micro-profiler'] });
});
