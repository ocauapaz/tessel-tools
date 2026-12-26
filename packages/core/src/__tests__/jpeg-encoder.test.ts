import { createHash } from 'node:crypto';
import { rgbaToJpeg } from '../jpeg-encoder.js';

/** A frame by name: every size class (a multiple of 8 or not, tiny, a screenshot's) and kind of content. */
function frame(width: number, height: number, kind: string): Buffer {
  const rgba = Buffer.alloc(width * height * 4);
  let seed = 0x1234567;
  const random = (): number => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed >>> 24;
  };
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      const at = (y * width + x) * 4;
      if (kind === 'noise') { rgba[at] = random(); rgba[at + 1] = random(); rgba[at + 2] = random(); }
      else if (kind === 'flat') { rgba[at] = 24; rgba[at + 1] = 26; rgba[at + 2] = 32; }
      else if (kind === 'white') { rgba[at] = 255; rgba[at + 1] = 255; rgba[at + 2] = 255; }
      else { rgba[at] = (x * 7 + y * 3) & 255; rgba[at + 1] = (x * 2 + (random() & 15)) & 255; rgba[at + 2] = (y * 5) & 255; }
      rgba[at + 3] = 255;
    }
  }
  return rgba;
}

/**
 * The encoder's bytes for 144 frames, as the encoder wrote them before its
 * bit writer and its tables were rewritten for speed (2026-11): the rewrite
 * changed how fast a screenshot is encoded and not one byte of it.
 */
const EVERY_CASE = '17aad14a0814faf7609288f277e4b1d81771c05bb34a40088ca442ce4cdb8aa4';
const SOME_CASES = [
  '1x1 scene q50 613 cb7cf3293c5791a8',
  '7x5 noise q92 735 a343751f7b45d03c',
  '33x17 scene q80 862 38b714ab5a48d460',
  '640x361 scene q92 170712 2a3f931e1f3974c6',
  '1568x733 noise q100 4737345 7cc60c3b9f4703f4',
];

describe('rgbaToJpeg', () => {
  it('writes the same bytes as it always did, for every size, content and quality', () => {
    const cases: string[] = [];
    for (const [width, height] of [[1, 1], [7, 5], [8, 8], [16, 24], [33, 17], [640, 361], [1568, 733]]) {
      for (const kind of ['scene', 'noise', 'flat', 'white']) {
        for (const quality of [1, 25, 50, 80, 92, 100]) {
          if (width * height > 100_000 && (kind === 'white' || quality === 1 || quality === 50)) continue;
          const out = rgbaToJpeg(frame(width, height, kind), width, height, quality);
          cases.push(`${width}x${height} ${kind} q${quality} ${out.length} ${createHash('sha256').update(out).digest('hex').slice(0, 16)}`);
        }
      }
    }
    // Named first, so a difference says where it is.
    for (const expected of SOME_CASES) expect(cases).toContain(expected);
    expect(cases).toHaveLength(144);
    expect(createHash('sha256').update(cases.join('\n')).digest('hex')).toBe(EVERY_CASE);
  });

  it('writes a JPEG: its markers at both ends, and a zero after every byte of ones in the scan', () => {
    const out = rgbaToJpeg(frame(64, 64, 'white'), 64, 64, 100);
    expect(out.subarray(0, 4).toString('hex')).toBe('ffd8ffe0');
    expect(out.subarray(out.length - 2).toString('hex')).toBe('ffd9');
    const scan = out.indexOf(Buffer.from([0xff, 0xda]));
    for (let at = scan + 14; at < out.length - 2; at += 1) {
      if (out[at] === 0xff) expect(out[at + 1]).toBe(0);
    }
  });

  it('gives each call a buffer of its own, of the image\'s size', () => {
    const first = rgbaToJpeg(frame(32, 32, 'scene'), 32, 32, 80);
    const copy = Buffer.from(first);
    rgbaToJpeg(frame(32, 32, 'noise'), 32, 32, 80);
    expect(first.equals(copy)).toBe(true);
    // A flat picture is a few KB, and the encoder's own buffer for it is 128 KB: Node keeps a small copy
    // in its shared pool, whose size changes with the version (8 KB, then 64 KB from 24.22).
    const flat = rgbaToJpeg(frame(512, 512, 'white'), 512, 512, 80);
    expect(flat.buffer.byteLength).toBeLessThanOrEqual(Math.max(flat.length, Buffer.poolSize));
  });

  it('refuses a size that is not one and pixels that are too few', () => {
    expect(() => rgbaToJpeg(Buffer.alloc(4), 0, 1)).toThrow('Invalid JPEG dimensions');
    expect(() => rgbaToJpeg(Buffer.alloc(4), 2, 2)).toThrow('Buffer too small');
  });
});
