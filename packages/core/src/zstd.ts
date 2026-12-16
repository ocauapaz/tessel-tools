import * as zlib from 'node:zlib';
import { decompress as decompressJs } from 'fzstd';

/** zstd is in `node:zlib` from Node 22.15; the bridge runs on the user's Node 20 or newer, where fzstd reads it. */
const native = (zlib as { zstdDecompressSync?: (data: Uint8Array, options?: { maxOutputLength?: number }) => Buffer }).zstdDecompressSync;

/** The bytes a zstd frame holds, or throws when `data` is not one or holds more than `maxBytes`. */
export function zstdDecompress(data: Uint8Array, maxBytes: number): Buffer {
  if (data.length < 4 || data[0] !== 0x28 || data[1] !== 0xb5 || data[2] !== 0x2f || data[3] !== 0xfd) {
    throw new Error('the data is not a zstd frame');
  }
  if (native !== undefined) return native(data, { maxOutputLength: maxBytes });
  const out = decompressJs(data);
  if (out.length > maxBytes) throw new Error(`the zstd frame holds more than ${maxBytes} bytes`);
  return Buffer.from(out.buffer, out.byteOffset, out.byteLength);
}
