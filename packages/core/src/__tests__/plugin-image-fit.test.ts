import * as fs from 'fs';
import * as path from 'path';
import * as vm from 'vm';
import { build as esbuildBuild } from 'esbuild';
import { beforeAll, describe, expect, test } from '@jest/globals';
import { downscaleRgba } from '../image-fit.js';

/**
 * The runtime's image shrink, run outside Studio with Luau's `buffer`,
 * `bit32`, `math` and roblox-ts's `$range` stood in for: the quick path must
 * give the pixels of the plain path and of the bridge's own `downscaleRgba`,
 * which the capture's coordinate note and the model's view both rely on.
 */

function repositoryRoot(): string {
  const cwd = process.cwd();
  return fs.existsSync(path.join(cwd, 'studio-plugin')) ? cwd : path.resolve(cwd, '../..');
}

type Downscale = (rgba: Uint8Array, width: number, height: number, targetWidth: number, targetHeight: number) => Uint8Array;
type ImageFit = { boxDownscale: Downscale; boxDownscalePlain: Downscale; fittedSize: (w: number, h: number, edge: number, pixels: number) => [number, number] | undefined };

/** What ran in the quick loop: reads of a whole pixel, which the plain path never makes. */
const reads = { u32: 0, u8: 0 };

async function loadImageFit(): Promise<ImageFit> {
  const built = await esbuildBuild({
    entryPoints: [path.join(repositoryRoot(), 'studio-plugin/src/modules/ImageFit.ts')],
    bundle: true,
    write: false,
    platform: 'node',
    format: 'cjs',
    target: 'node20',
    logLevel: 'silent',
  });
  const commonJsModule = { exports: {} as ImageFit };
  const view = (data: Uint8Array) => new DataView(data.buffer, data.byteOffset, data.byteLength);
  const context = vm.createContext({
    module: commonJsModule,
    exports: commonJsModule.exports,
    // Luau rounds a half away from zero; every value here is positive.
    math: { floor: Math.floor, max: Math.max, min: Math.min, sqrt: Math.sqrt, round: Math.round },
    bit32: {
      band: (a: number, b: number) => (a & b) >>> 0,
      rshift: (a: number, by: number) => a >>> by,
    },
    buffer: {
      create: (size: number) => new Uint8Array(size),
      readu8: (data: Uint8Array, at: number) => { reads.u8 += 1; return data[at]; },
      writeu8: (data: Uint8Array, at: number, value: number) => { data[at] = value; },
      // Little-endian, as Luau's buffers are; out of range throws, as Luau's do.
      readu32: (data: Uint8Array, at: number) => { reads.u32 += 1; return view(data).getUint32(at, true); },
      writeu32: (data: Uint8Array, at: number, value: number) => {
        if (!Number.isInteger(value) || value < 0 || value > 0xffffffff) throw new Error(`writeu32 of ${value}`);
        view(data).setUint32(at, value, true);
      },
    },
    // roblox-ts's numeric for: both ends are in the range.
    $range: function* range(start: number, finish: number, step = 1) {
      for (let value = start; value <= finish; value += step) yield value;
    },
  });
  vm.runInContext(built.outputFiles[0].text, context);
  return commonJsModule.exports;
}

function noise(width: number, height: number, seed: number): Buffer {
  const rgba = Buffer.alloc(width * height * 4);
  let state = seed >>> 0;
  for (let at = 0; at < rgba.length; at += 1) {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    rgba[at] = state >>> 24;
  }
  return rgba;
}

describe('the runtime image shrink', () => {
  let fit: ImageFit;
  beforeAll(async () => {
    fit = await loadImageFit();
  });

  test.each([
    // A 2578x1205 viewport and a 1080p one, at a quarter of their pixels: the same block shapes.
    [1289, 603, 784, 366],
    [960, 540, 714, 402],
    [37, 23, 36, 22],
    [64, 64, 21, 13],
    [300, 200, 20, 15],
    [9, 9, 1, 1],
    [5, 3, 5, 3],
    [100, 1, 7, 1],
  ])('shrinks %ix%i to %ix%i to the pixels the bridge would make', (width, height, targetWidth, targetHeight) => {
    const rgba = noise(width, height, width * 31 + height);
    reads.u32 = 0;
    reads.u8 = 0;
    const quick = fit.boxDownscale(rgba, width, height, targetWidth, targetHeight);
    expect(reads.u32).toBeGreaterThan(0);
    expect(reads.u8).toBe(0);
    const plain = fit.boxDownscalePlain(rgba, width, height, targetWidth, targetHeight);
    const node = downscaleRgba(rgba, width, height, targetWidth, targetHeight);
    expect(Buffer.from(quick).equals(Buffer.from(plain))).toBe(true);
    expect(Buffer.from(quick).equals(node)).toBe(true);
  });

  test('keeps a white and a black frame as they are, at the sums\' limits', () => {
    for (const value of [0, 255]) {
      // Blocks of 14 and 15 pixels a side, the largest the quick path takes: up to 225 pixels of 255
      // in one 16-bit sum. (A 16x16 block fails the path's guard and goes the plain way.)
      const rgba = Buffer.alloc(145 * 145 * 4, value);
      reads.u32 = 0;
      const out = fit.boxDownscale(rgba, 145, 145, 10, 10);
      expect(reads.u32).toBeGreaterThan(0);
      expect(Buffer.from(out).equals(Buffer.alloc(10 * 10 * 4, value))).toBe(true);
    }
  });

  test('takes the plain path for a block the quick sums cannot hold', () => {
    const rgba = noise(400, 400, 9);
    reads.u32 = 0;
    reads.u8 = 0;
    const out = fit.boxDownscale(rgba, 400, 400, 10, 10);
    expect(reads.u32).toBe(0);
    expect(reads.u8).toBeGreaterThan(0);
    expect(Buffer.from(out).equals(downscaleRgba(rgba, 400, 400, 10, 10))).toBe(true);
  });

  test('names the size a model takes', () => {
    expect(fit.fittedSize(1568, 733, 1568, 1_150_000)).toBeUndefined();
    expect(fit.fittedSize(2578, 1205, 1568, 1_150_000)).toEqual([1568, 732]);
  });
});
