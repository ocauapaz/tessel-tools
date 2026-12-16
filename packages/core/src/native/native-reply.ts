import { zstdDecompress } from '../zstd.js';

/**
 * Long answers from Studio's built-in `execute_luau`, which cuts what a call
 * returns at 100,000 characters (seen on a live Studio): Luau that returns
 * more through `REPLY_LUAU`'s `__tessel_reply` leaves the text in the
 * DataModel's `_G` and answers a short note instead, and `fullReply` reads the
 * text back in parts.
 *
 * A DataModel whose `EncodingService` the bridge has checked (`PACK_PROBE_LUAU`)
 * keeps the answer packed: zstd, then base64. A packed answer is a fraction of
 * the text, a part of it is 90,000 characters that no quoting lengthens, and a
 * part is a byte range the bridge can name before it reads any, so the parts
 * are read several at a time. A megabyte of JSON is then one or two calls
 * where the plain text is 23, each waiting for the one before.
 *
 * A DataModel that is not checked, or whose packing fails, keeps the plain
 * text, read back in order, each part well under the cut once it is quoted
 * again.
 */

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

/** A JSON object from the built-in's text, which may come back quoted as a Luau string. */
export function replyObject(text: string): Record<string, unknown> | undefined {
  let value: unknown = text.trim();
  for (let depth = 0; depth < 2 && typeof value === 'string'; depth += 1) {
    try {
      value = JSON.parse(value);
    } catch {
      return undefined;
    }
  }
  return isRecord(value) ? value : undefined;
}

/** The most one call returns at once; the cut is 100,000 characters, and a byte is never more than one. */
export const INLINE_REPLY_BYTES = 90_000;
/** One part of a plain answer: JSON quoting at most doubles it. */
export const REPLY_PART_BYTES = 45_000;
/** One part of a packed answer: base64, which quoting leaves as it is. */
export const PACKED_PART_BYTES = 90_000;
/** Parts of a packed answer read at once. */
export const PACKED_PARALLEL_READS = 6;
const KEPT_REPLIES = 4;
const LONG_KEY = '__tesselLongReply';
/**
 * The longest answer read back. A screenshot travels as raw RGBA pixels in
 * base64, up to the runtime's 36 MiB of pixels (48 MiB of text): a 1080p
 * viewport alone is 11 MB, past the 200 parts (9 MB) this once allowed.
 */
export const MAX_REPLY_BYTES = 64 * 1024 * 1024;
/** Parts a reply of `bytes` takes: a part may end up to three bytes short so it never cuts a UTF-8 character. */
const partsFor = (bytes: number): number => Math.ceil(bytes / (REPLY_PART_BYTES - 3)) + 1;
const megabytes = (bytes: number): string => (bytes / 1_048_576).toFixed(1);

/** How a DataModel keeps a long answer: zstd then base64, base64 alone, or the plain text. */
export type ReplyPacking = 'zstd' | 'base64';

/**
 * Luau that defines `__tessel_reply(text, pack)`: the text itself when it
 * fits, else a note naming where it waits. `pack` is "zstd" or "base64" in a
 * DataModel the bridge checked, and nil elsewhere; packing that fails keeps
 * the plain text.
 */
export const REPLY_LUAU = [
  'local function __tessel_reply(text, pack)',
  `\tif #text <= ${INLINE_REPLY_BYTES} then return text end`,
  '\tlocal kept = _G.__TesselReplies',
  '\tif type(kept) ~= "table" then kept = {} _G.__TesselReplies = kept end',
  '\tlocal count = 0',
  '\tfor _ in pairs(kept) do count += 1 end',
  `\tif count >= ${KEPT_REPLIES} then table.clear(kept) end`,
  '\tlocal HttpService = game:GetService("HttpService")',
  '\tlocal key = HttpService:GenerateGUID(false)',
  '\tif pack == "zstd" or pack == "base64" then',
  '\t\tlocal ok, packed = pcall(function()',
  '\t\t\tlocal encoding = game:GetService("EncodingService")',
  '\t\t\tlocal bytes = buffer.fromstring(text)',
  '\t\t\tif pack == "zstd" then bytes = encoding:CompressBuffer(bytes, Enum.CompressionAlgorithm.Zstd) end',
  '\t\t\treturn buffer.tostring(encoding:Base64Encode(bytes))',
  '\t\tend)',
  '\t\tif ok and type(packed) == "string" and #packed > 0 then',
  '\t\t\tkept[key] = packed',
  `\t\t\treturn HttpService:JSONEncode({ ${LONG_KEY} = key, bytes = #packed, packed = pack })`,
  '\t\tend',
  '\tend',
  '\tkept[key] = text',
  `\treturn HttpService:JSONEncode({ ${LONG_KEY} = key, bytes = #text })`,
  'end',
].join('\n');

/** The text the probe packs; its bytes are what the bridge must read back. */
export const PACK_PROBE_TEXT = 'tessel pack probe: zstd, then base64 éçã 0123456789 0123456789 0123456789';

/**
 * Luau that packs `PACK_PROBE_TEXT` both ways with the DataModel's
 * `EncodingService`, and says whether the runtime is loaded. Each packing is
 * absent when the service refuses it.
 */
export function packProbeLuau(version: string): string {
  if (!/^[0-9a-f]{16}$/.test(version)) throw new Error(`not a runtime version: ${version}`);
  return [
    'local HttpService = game:GetService("HttpService")',
    `local text = ${JSON.stringify(PACK_PROBE_TEXT)}`,
    'local out = {}',
    'local rt = _G.__TesselRuntime',
    `out.booted = rt ~= nil and rt.version == "${version}"`,
    'pcall(function()',
    '\tlocal encoding = game:GetService("EncodingService")',
    '\tout.base64 = buffer.tostring(encoding:Base64Encode(buffer.fromstring(text)))',
    '\tout.zstd = buffer.tostring(encoding:Base64Encode(encoding:CompressBuffer(buffer.fromstring(text), Enum.CompressionAlgorithm.Zstd)))',
    'end)',
    'return HttpService:JSONEncode(out)',
  ].join('\n');
}

export interface PackProbe {
  /** Whether the DataModel already holds the runtime of the version asked about. */
  booted: boolean;
  /** The packing the bridge read back as the probe's text, best first; undefined when none did. */
  packing: ReplyPacking | undefined;
}

/** What the probe's answer proves: a packing counts only when the bridge unpacks it to the probe's own text. */
export function readPackProbe(text: string): PackProbe {
  const answer = replyObject(text);
  const unpacked = (kind: ReplyPacking): boolean => {
    const value = answer?.[kind];
    if (typeof value !== 'string' || value === '') return false;
    try {
      return unpack(value, kind) === PACK_PROBE_TEXT;
    } catch {
      return false;
    }
  };
  return { booted: answer?.booted === true, packing: unpacked('zstd') ? 'zstd' : unpacked('base64') ? 'base64' : undefined };
}

/** The text a packed answer holds. */
function unpack(packed: string, packing: ReplyPacking): string {
  if (!/^[A-Za-z0-9+/]*={0,2}$/.test(packed) || packed.length % 4 !== 0) throw new Error('the packed answer is not base64');
  const bytes = Buffer.from(packed, 'base64');
  return (packing === 'zstd' ? zstdDecompress(bytes, MAX_REPLY_BYTES) : bytes).toString('utf8');
}

/** Luau that returns the part of a kept answer from byte `from`, never cutting a UTF-8 character, and forgets it after the last part. */
export function replyPartLuau(key: string, from: number): string {
  if (!/^[\w-]+$/.test(key) || !Number.isInteger(from) || from < 1) throw new Error(`not a kept reply: ${key} at ${from}`);
  return [
    'local HttpService = game:GetService("HttpService")',
    'local kept = _G.__TesselReplies',
    `local text = type(kept) == "table" and kept["${key}"] or nil`,
    'if text == nil then return HttpService:JSONEncode({ missing = true }) end',
    `local first = ${from}`,
    `local last = math.min(first + ${REPLY_PART_BYTES} - 1, #text)`,
    'while last < #text do',
    '\tlocal byte = string.byte(text, last + 1)',
    '\tif byte >= 0x80 and byte < 0xC0 then last -= 1 else break end',
    'end',
    'local done = last >= #text',
    `if done then kept["${key}"] = nil end`,
    'return HttpService:JSONEncode({ part = string.sub(text, first, last), nextByte = last + 1, done = done })',
  ].join('\n');
}

/**
 * Luau that returns bytes `from` to `to` of a packed answer, and forgets the
 * answer when `forget` is set. The answer is base64, so the part goes into
 * the JSON as it is.
 */
export function replyRangeLuau(key: string, from: number, to: number, forget: boolean): string {
  if (!/^[\w-]+$/.test(key) || !Number.isInteger(from) || !Number.isInteger(to) || from < 1 || to < from) {
    throw new Error(`not a kept reply range: ${key} from ${from} to ${to}`);
  }
  return [
    'local kept = _G.__TesselReplies',
    `local text = type(kept) == "table" and kept["${key}"] or nil`,
    'if text == nil then return \'{"missing":true}\' end',
    ...(forget ? [`kept["${key}"] = nil`] : []),
    `return '{"range":"' .. string.sub(text, ${from}, ${to}) .. '"}'`,
  ].join('\n');
}

/** Runs Luau in the DataModel the first call ran in and answers its text, or throws. */
export type ReplyReader = (code: string) => Promise<string>;

const LOST = 'The long answer was no longer kept in Studio when Tessel read it back, so it is lost; run the call again.';

/** Every range of a packed answer but the last, several at a time, then the last, which forgets the answer. */
async function readPacked(key: string, bytes: number, packing: ReplyPacking, read: ReplyReader): Promise<string> {
  const count = Math.ceil(bytes / PACKED_PART_BYTES);
  const parts = new Array<string>(count);
  const readRange = async (index: number): Promise<void> => {
    const from = index * PACKED_PART_BYTES + 1;
    const to = Math.min(bytes, from + PACKED_PART_BYTES - 1);
    const answer = await read(replyRangeLuau(key, from, to, index === count - 1));
    const part = replyObject(answer);
    if (part?.missing === true) throw new Error(LOST);
    if (typeof part?.range !== 'string' || part.range.length !== to - from + 1) {
      throw new Error(`Tessel could not read back part of a long answer from Studio: ${answer.slice(0, 300)}`);
    }
    parts[index] = part.range;
  };
  let next = 0;
  const worker = async (): Promise<void> => {
    while (next < count - 1) {
      const index = next;
      next += 1;
      await readRange(index);
    }
  };
  await Promise.all(Array.from({ length: Math.min(PACKED_PARALLEL_READS, count - 1) }, worker));
  await readRange(count - 1);
  try {
    return unpack(parts.join(''), packing);
  } catch (error) {
    throw new Error(`Tessel could not unpack a long answer from Studio (${error instanceof Error ? error.message : String(error)}); run the call again.`);
  }
}

/**
 * The whole text: the call's own when it fitted, else every kept part. A
 * failed read throws: the call already ran, so nothing is sent again.
 */
export async function fullReply(text: string, read: ReplyReader): Promise<string> {
  const note = replyObject(text);
  const key = note?.[LONG_KEY];
  if (typeof key !== 'string') return text;
  const bytes = typeof note?.bytes === 'number' && Number.isFinite(note.bytes) && note.bytes > 0 ? note.bytes : undefined;
  // Refused before any read, so an answer too long to take costs no round trips.
  if (bytes !== undefined && bytes > MAX_REPLY_BYTES) {
    throw new Error(`Studio's answer is ${megabytes(bytes)} MB, over the ${megabytes(MAX_REPLY_BYTES)} MB Tessel reads back, so it was not read.`);
  }
  if (note?.packed === 'zstd' || note?.packed === 'base64') {
    if (bytes === undefined || !Number.isInteger(bytes)) throw new Error(`Studio kept a packed answer without its length, so Tessel did not read it: ${text.slice(0, 300)}`);
    return readPacked(key, bytes, note.packed, read);
  }
  const maxParts = partsFor(bytes ?? MAX_REPLY_BYTES);
  let joined = '';
  let from = 1;
  for (let parts = 0; parts < maxParts; parts += 1) {
    const answer = await read(replyPartLuau(key, from));
    const part = replyObject(answer);
    if (part?.missing === true) throw new Error(LOST);
    if (typeof part?.part !== 'string' || typeof part.nextByte !== 'number') {
      throw new Error(`Tessel could not read back part of a long answer from Studio: ${answer.slice(0, 300)}`);
    }
    joined += part.part;
    if (part.done === true) return joined;
    if (part.nextByte <= from) throw new Error('Studio read back no progress in a long answer, so Tessel stopped reading it.');
    from = part.nextByte;
  }
  throw new Error(`Studio's answer was longer than ${maxParts} parts, so Tessel stopped reading it back.`);
}
