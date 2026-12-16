import * as fs from 'fs';
import * as path from 'path';
import * as vm from 'vm';
import { build as esbuildBuild } from 'esbuild';
import { beforeAll, describe, expect, test } from '@jest/globals';
import { sourceRevision } from '../rojo/source-revision.js';

function repositoryRoot(): string {
  const cwd = process.cwd();
  return fs.existsSync(path.join(cwd, 'studio-plugin')) ? cwd : path.resolve(cwd, '../..');
}

async function loadSourceRevision(): Promise<(source: string) => string> {
  const buildResult = await esbuildBuild({
    entryPoints: [path.join(repositoryRoot(), 'studio-plugin/src/modules/SourceRevision.ts')],
    bundle: true,
    write: false,
    platform: 'node',
    format: 'cjs',
    target: 'node20',
    logLevel: 'silent',
  });
  const commonJsModule = { exports: {} as { sourceRevision: (source: string) => string } };
  // The plugin reads one byte per call: encoding the whole source on every call made the
  // 200 KB sample quadratic (about 100 s), so the stub keeps the last encoding.
  let encoded = { source: '', bytes: Buffer.alloc(0) };
  const context = vm.createContext({
    module: commonJsModule,
    exports: commonJsModule.exports,
    Buffer,
    string: {
      // Luau's string.byte: the bytes from `index` to `last`, as many values.
      byte: (source: string, index: number, last = index): number[] => {
        if (encoded.source !== source) encoded = { source, bytes: Buffer.from(source) };
        return [...encoded.bytes.subarray(index - 1, last)];
      },
      format: (_format: string, value: number): string => value.toString(16).padStart(8, '0'),
    },
    tostring: (value: unknown): string => String(value),
    // roblox-ts's numeric for: both ends are in the range.
    $range: function* range(start: number, finish: number, step = 1) {
      for (let value = start; value <= finish; value += step) yield value;
    },
  });
  vm.runInContext(`String.prototype.size = function() { return Buffer.from(String(this)).length; };`, context);
  vm.runInContext(buildResult.outputFiles[0].text, context);
  return commonJsModule.exports.sourceRevision;
}

const samples = [
  '',
  'print("hi")',
  'local s = "— em dash, ünïcödé, 日本語"\n',
  'line one\r\nline two\r\n',
  'x'.repeat(200_000),
  // Every length around the eight bytes the plugin takes at a call, with bytes over 127 in each position.
  ...Array.from({ length: 26 }, (_, length) => 'aé日z'.repeat(8).slice(0, length)),
];

describe('the host hash matches the plugin hash', () => {
  let plugin: (source: string) => string;
  beforeAll(async () => {
    plugin = await loadSourceRevision();
  });

  test.each(samples.map((sample, index) => [`${index}: ${sample.slice(0, 20)}`, sample]))('%s', (_label, sample) => {
    expect(sourceRevision(sample)).toBe(plugin(sample));
    expect(sourceRevision(Buffer.from(sample, 'utf8'))).toBe(plugin(sample));
  });
});
