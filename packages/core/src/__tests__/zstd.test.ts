import { randomBytes } from 'node:crypto';
import * as zlib from 'node:zlib';
import { decompress as decompressJs } from 'fzstd';
import { zstdDecompress } from '../zstd.js';
import { zstdStore } from './zstd-store.js';

describe('zstdDecompress', () => {
  it('reads a frame, of any size, as the bytes it holds', () => {
    for (const size of [0, 1, 99_999, 100_000, 100_001, 350_000]) {
      const data = randomBytes(size);
      expect(zstdDecompress(zstdStore(data), size + 1).equals(data)).toBe(true);
      // The reader a Node before 22.15 falls back to takes the same frame.
      expect(Buffer.from(decompressJs(zstdStore(data))).equals(data)).toBe(true);
    }
  });

  it('reads what a real compressor wrote, where this Node has one', () => {
    const compress = (zlib as { zstdCompressSync?: (data: Uint8Array) => Buffer }).zstdCompressSync;
    if (compress === undefined) return;
    const data = Buffer.from('ação '.repeat(50_000), 'utf8');
    const packed = compress(data);
    expect(packed.length).toBeLessThan(data.length / 10);
    expect(zstdDecompress(packed, data.length).equals(data)).toBe(true);
  });

  it('refuses what is not a zstd frame, and a frame that holds more than the caller takes', () => {
    expect(() => zstdDecompress(Buffer.from('not zstd at all'), 1_000)).toThrow('not a zstd frame');
    expect(() => zstdDecompress(Buffer.alloc(0), 1_000)).toThrow('not a zstd frame');
    expect(() => zstdDecompress(zstdStore(randomBytes(5_000)), 1_000)).toThrow();
  });
});
