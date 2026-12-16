import { createHash } from 'node:crypto';
import { blake3 } from '@noble/hashes/blake3';

// https://create.roblox.com/docs/format/rbx
// Studio deserializes a single model buffer. Never drop companion files or
// resolve external assets on the host to make a package appear self-contained.
const MAX_BYTES = 50 * 1024 * 1024;
const utf8 = new TextDecoder('utf-8', { fatal: true });

function check(ok: unknown, message: string): asserts ok {
  if (!ok) throw new Error(message);
}

function number64(data: Buffer, offset: number): number {
  const value = Number(data.readBigUInt64LE(offset));
  check(Number.isSafeInteger(value), 'Invalid ZIP64 value.');
  return value;
}

function directory(data: Buffer) {
  const end = data.length - 22;
  check(data.readUInt32LE(end) === 0x06054b50 && data.readUInt16LE(end + 20) === 0,
    'Expected a ZIP archive without a comment.');
  check(data.readUInt32LE(end + 4) === 0, 'Multi-disk ZIP is not supported.');
  if (end >= 20 && data.readUInt32LE(end - 20) === 0x07064b50) {
    const pos = number64(data, end - 12);
    check(data.readUInt32LE(end - 16) === 0 && data.readUInt32LE(end - 4) === 1 &&
      data.readUInt32LE(pos) === 0x06064b50 && pos + 12 + number64(data, pos + 4) === end - 20 &&
      data.readUInt32LE(pos + 16) === 0 && data.readUInt32LE(pos + 20) === 0 &&
      number64(data, pos + 24) === number64(data, pos + 32), 'Invalid ZIP64 directory.');
    return { offset: number64(data, pos + 48), size: number64(data, pos + 40), count: number64(data, pos + 32), end: pos };
  }
  check(data.readUInt16LE(end + 8) === data.readUInt16LE(end + 10), 'Invalid ZIP entry count.');
  return { offset: data.readUInt32LE(end + 16), size: data.readUInt32LE(end + 12), count: data.readUInt16LE(end + 10), end };
}

function zipFields(extra: Buffer, fields: number[]): number[] {
  if (!fields.includes(0xffffffff)) return fields;
  for (let pos = 0; pos < extra.length;) {
    const size = extra.readUInt16LE(pos + 2);
    if (extra.readUInt16LE(pos) === 1) {
      const values = extra.subarray(pos + 4, pos + 4 + size);
      let index = 0;
      return fields.map(value => value === 0xffffffff ? number64(values, index++ * 8) : value);
    }
    pos += 4 + size;
  }
  throw new Error('Missing ZIP64 fields.');
}

const crcTable = Array.from({ length: 256 }, (_, index) => {
  let value = index;
  for (let bit = 0; bit < 8; bit++) value = (value >>> 1) ^ ((value & 1) ? 0xedb88320 : 0);
  return value;
});

function crc32(bytes: Buffer): number {
  let crc = -1;
  for (const byte of bytes) crc = (crc >>> 8) ^ crcTable[(crc ^ byte) & 255];
  return (crc ^ -1) >>> 0;
}

// Only STORE entries. No extraction to disk and no decompressor.
function entries(data: Buffer): Map<string, Buffer> {
  check(data.length <= MAX_BYTES, 'Model archive exceeds 50 MiB.');
  const dir = directory(data);
  check(dir.count <= 3 && dir.offset + dir.size === dir.end,
    'Expected one embedded model and its manifest.');
  const files = new Map<string, Buffer>();
  let pos = dir.offset;
  const ranges: [number, number][] = [];
  for (let i = 0; i < dir.count; i++) {
    check(data.readUInt32LE(pos) === 0x02014b50 && data.readUInt16LE(pos + 34) === 0, 'Invalid ZIP entry.');
    const flags = data.readUInt16LE(pos + 8);
    check((flags & ~0x808) === 0 && data.readUInt16LE(pos + 10) === 0, 'Expected unencrypted ZIP STORE entries.');
    const nameEnd = pos + 46 + data.readUInt16LE(pos + 28);
    const extraEnd = nameEnd + data.readUInt16LE(pos + 30);
    const name = utf8.decode(data.subarray(pos + 46, nameEnd));
    check(!files.has(name) && /^(manifest\.jsonl|objects\/(?:[0-9a-f]{32}|[0-9a-f]{64})?)$/.test(name),
      'Invalid or duplicate archive entry.');
    const [size, packed, local] = zipFields(data.subarray(nameEnd, extraEnd),
      [data.readUInt32LE(pos + 24), data.readUInt32LE(pos + 20), data.readUInt32LE(pos + 42)]);
    check(size === packed && data.readUInt32LE(local) === 0x04034b50 &&
      data.readUInt16LE(local + 6) === flags && data.readUInt16LE(local + 8) === 0, 'Invalid local ZIP header.');
    const localEnd = local + 30 + data.readUInt16LE(local + 26);
    const start = localEnd + data.readUInt16LE(local + 28);
    check(data.subarray(local + 30, localEnd).equals(data.subarray(pos + 46, nameEnd)) &&
      start + size <= dir.offset && (name !== 'objects/' || !size), 'Invalid ZIP range or name.');
    const crc = data.readUInt32LE(pos + 16);
    if (!(flags & 8)) {
      const lengths = zipFields(data.subarray(localEnd, start), [data.readUInt32LE(local + 22), data.readUInt32LE(local + 18)]);
      check(data.readUInt32LE(local + 14) === crc && lengths.every(length => length === size), 'Inconsistent ZIP headers.');
    }
    const bytes = data.subarray(start, start + size);
    check(crc32(bytes) === crc, 'Archive checksum mismatch.');
    let end = start + size;
    if (flags & 8) {
      if (data.readUInt32LE(end) === 0x08074b50) end += 4;
      check(data.readUInt32LE(end) === crc, 'Invalid ZIP data descriptor.');
      const wide = data.readUInt32LE(pos + 24) === 0xffffffff || data.readUInt32LE(local + 22) === 0xffffffff;
      const lengths = wide ? [number64(data, end + 4), number64(data, end + 12)]
        : [data.readUInt32LE(end + 4), data.readUInt32LE(end + 8)];
      check(lengths.every(length => length === size), 'Invalid ZIP descriptor lengths.');
      end += wide ? 20 : 12;
    }
    ranges.push([local, end]);
    files.set(name, bytes);
    pos = extraEnd + data.readUInt16LE(pos + 32);
  }
  ranges.sort(([a], [b]) => a - b);
  check(pos === dir.end && ranges.at(-1)?.[1] === dir.offset &&
    ranges.every(([start], i) => start === (i === 0 ? 0 : ranges[i - 1][1])),
    'Invalid ZIP directory or overlapping entries.');
  return files;
}

function model(data: Buffer): Buffer {
  const files = entries(data);
  const manifest = files.get('manifest.jsonl');
  check(manifest && manifest.length <= 64 * 1024, 'Missing or oversized manifest.');
  const lines = utf8.decode(manifest).replace(/\r?\n$/, '').split(/\r?\n/);
  check(lines.length === 3, 'Only self-contained models with one content record are supported.');
  const [header, pkg, content] = lines.map(line => JSON.parse(line));
  check(header?.kind === 'header' && header.version === 1, 'Expected archive version 1.');
  check(pkg?.kind === 'package' && pkg.type === 'model', 'Expected a model, not a place.');
  check(content?.kind === 'content' && !('asset' in content) && typeof content.objectDigest === 'string',
    'Expected embedded model data without external references.');
  if ('path' in content) {
    check(typeof content.path === 'string' && !/[\\:\p{Cc}]/u.test(content.path) &&
      content.path.split('/').every((part: string) => part && part !== '.' && part !== '..'), 'Invalid content path.');
  }
  const bytes = files.get('objects/' + content.objectDigest);
  check(bytes && files.size === (files.has('objects/') ? 3 : 2), 'Missing or extra model object.');
  const algorithm = header.digestAlgorithm;
  check(algorithm === 'sha-256' || algorithm === 'blake3-128', 'Unsupported digest algorithm.');
  const hash = algorithm === 'sha-256' ? createHash('sha256').update(bytes).digest('hex')
    : Buffer.from(blake3(bytes, { dkLen: 16 })).toString('hex');
  check(hash === content.objectDigest, 'Model digest mismatch.');
  check(bytes.subarray(0, 8).toString('latin1') === '<roblox!', 'Expected an embedded binary Roblox model.');
  return bytes;
}

export function readModelArchive(data: Buffer): Buffer | string {
  try {
    return model(data);
  } catch (error) {
    const detail = error instanceof Error && error.constructor === Error ? error.message : 'Malformed ZIP or manifest.';
    return 'Cannot import .rbx: ' + detail;
  }
}
