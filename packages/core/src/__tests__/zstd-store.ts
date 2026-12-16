/**
 * A zstd frame that holds `data` as it is, in raw blocks (RFC 8878): what a
 * test stands in for Studio's `EncodingService:CompressBuffer` with. Node has
 * a zstd compressor only from 22.15, and the bridge runs on Node 20 too.
 */
export function zstdStore(data: Uint8Array): Buffer {
  const BLOCK = 100_000;
  const parts: Buffer[] = [];
  // Magic, then a header that says: one segment, content size in four bytes.
  const header = Buffer.alloc(9);
  header.writeUInt32LE(0xfd2fb528, 0);
  header[4] = 0xa0;
  header.writeUInt32LE(data.length, 5);
  parts.push(header);
  for (let from = 0; from === 0 || from < data.length; from += BLOCK) {
    const block = data.subarray(from, Math.min(data.length, from + BLOCK));
    const last = from + BLOCK >= data.length ? 1 : 0;
    const blockHeader = (block.length << 3) | last;
    parts.push(Buffer.from([blockHeader & 0xff, (blockHeader >> 8) & 0xff, (blockHeader >> 16) & 0xff]), Buffer.from(block));
  }
  return Buffer.concat(parts);
}
