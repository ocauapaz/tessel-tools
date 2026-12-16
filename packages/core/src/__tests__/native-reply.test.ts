import { zstdStore } from './zstd-store.js';
import {
  fullReply, MAX_REPLY_BYTES, PACK_PROBE_TEXT, PACKED_PART_BYTES, packProbeLuau, readPackProbe, REPLY_LUAU, REPLY_PART_BYTES, replyRangeLuau,
} from '../native/native-reply.js';

/** A DataModel that keeps one long answer and serves its parts as `replyPartLuau` would, quoted again as the built-in does. */
function keptAnswer(text: string, key = '0f3c-key') {
  const bytes = Buffer.from(text, 'utf8');
  let reads = 0;
  const read = async (code: string): Promise<string> => {
    reads += 1;
    const from = Number(/local first = (\d+)/.exec(code)?.[1]);
    let last = Math.min(from + REPLY_PART_BYTES - 1, bytes.length);
    while (last < bytes.length && bytes[last] >= 0x80 && bytes[last] < 0xc0) last -= 1;
    return JSON.stringify(JSON.stringify({ part: bytes.subarray(from - 1, last).toString('utf8'), nextByte: last + 1, done: last >= bytes.length }));
  };
  const note = JSON.stringify({ __tesselLongReply: key, bytes: bytes.length });
  return { read, note, reads: () => reads };
}

describe('fullReply', () => {
  it('reads back a 1080p screenshot, longer than the 200 parts it once stopped at', async () => {
    // 1920x1080 RGBA pixels in base64: about 11 MB, 246 parts.
    const text = JSON.stringify({ success: true, data: 'A'.repeat(Math.ceil((1920 * 1080 * 4) / 3) * 4) });
    const kept = keptAnswer(text);
    await expect(fullReply(kept.note, kept.read)).resolves.toBe(text);
    expect(kept.reads()).toBeGreaterThan(200);
  });

  it('refuses an answer over the limit before reading any part', async () => {
    const read = jest.fn(async () => '');
    const note = JSON.stringify({ __tesselLongReply: 'k', bytes: MAX_REPLY_BYTES + 1 });
    await expect(fullReply(note, read)).rejects.toThrow(/over the 64\.0 MB Tessel reads back/);
    expect(read).not.toHaveBeenCalled();
  });

  it('stops a read that runs past the length its note gave', async () => {
    const note = JSON.stringify({ __tesselLongReply: 'k', bytes: 200_000 });
    let from = 1;
    const read = jest.fn(async () => {
      from += 1;
      return JSON.stringify({ part: 'x', nextByte: from, done: false });
    });
    await expect(fullReply(note, read)).rejects.toThrow(/longer than \d+ parts/);
    expect(read.mock.calls.length).toBeLessThan(10);
  });
});

describe('a packed answer', () => {
  /** A DataModel that keeps one packed answer and serves the ranges `replyRangeLuau` asks for. */
  function keptPacked(packed: string, key = '0f3c-key') {
    const asked: string[] = [];
    const read = async (code: string): Promise<string> => {
      asked.push(code);
      const range = /string\.sub\(text, (\d+), (\d+)\)/.exec(code)!;
      return `{"range":"${packed.slice(Number(range[1]) - 1, Number(range[2]))}"}`;
    };
    return { read, asked, note: (packing: string) => JSON.stringify({ __tesselLongReply: key, bytes: packed.length, packed: packing }) };
  }
  const text = JSON.stringify({ rows: 'ação '.repeat(60_000) });

  it('is unpacked from zstd or from base64 alone to the text Studio kept', async () => {
    const zstd = keptPacked(zstdStore(Buffer.from(text, 'utf8')).toString('base64'));
    await expect(fullReply(zstd.note('zstd'), zstd.read)).resolves.toBe(text);
    expect(zstd.asked[zstd.asked.length - 1]).toContain('kept["0f3c-key"] = nil');

    const base64 = keptPacked(Buffer.from(text, 'utf8').toString('base64'));
    await expect(fullReply(base64.note('base64'), base64.read)).resolves.toBe(text);
    expect(base64.asked).toHaveLength(Math.ceil((Buffer.byteLength(text) * 4) / 3 / PACKED_PART_BYTES));
    expect(base64.asked.filter((code) => code.includes('= nil\n'))).toHaveLength(1);
  });

  it('fails, with nothing sent again, when a part is lost, short, or does not unpack', async () => {
    const kept = keptPacked(Buffer.from(text, 'utf8').toString('base64'));
    await expect(fullReply(kept.note('base64'), async () => '{"missing":true}')).rejects.toThrow(/no longer kept in Studio/);
    await expect(fullReply(kept.note('base64'), async () => '{"range":"QUJD"}')).rejects.toThrow(/could not read back part/);
    await expect(fullReply(kept.note('zstd'), kept.read)).rejects.toThrow(/could not unpack.*not a zstd frame/);
    await expect(fullReply(JSON.stringify({ __tesselLongReply: 'k', packed: 'zstd' }), kept.read)).rejects.toThrow(/without its length/);
    await expect(fullReply(JSON.stringify({ __tesselLongReply: 'k', bytes: MAX_REPLY_BYTES + 1, packed: 'zstd' }), kept.read)).rejects.toThrow(/over the 64\.0 MB/);
  });

  it('counts a packing only when the probe comes back as the probe text', () => {
    const sample = Buffer.from(PACK_PROBE_TEXT, 'utf8');
    const both = { booted: true, base64: sample.toString('base64'), zstd: zstdStore(sample).toString('base64') };
    expect(readPackProbe(JSON.stringify(both))).toEqual({ booted: true, packing: 'zstd' });
    // Quoted again by the built-in, as a live Studio does.
    expect(readPackProbe(JSON.stringify(JSON.stringify(both)))).toEqual({ booted: true, packing: 'zstd' });
    expect(readPackProbe(JSON.stringify({ booted: false, base64: both.base64 }))).toEqual({ booted: false, packing: 'base64' });
    // A service that answers, but not with zstd of the text: not trusted.
    expect(readPackProbe(JSON.stringify({ ...both, zstd: both.base64 }))).toEqual({ booted: true, packing: 'base64' });
    expect(readPackProbe(JSON.stringify({ booted: true, base64: Buffer.from('something else').toString('base64') }))).toEqual({ booted: true, packing: undefined });
    expect(readPackProbe('nil')).toEqual({ booted: false, packing: undefined });
  });

  it('writes Luau that packs only when asked, and keeps the plain text when packing fails', () => {
    expect(REPLY_LUAU).toContain('local function __tessel_reply(text, pack)');
    expect(REPLY_LUAU).toContain('encoding:CompressBuffer(bytes, Enum.CompressionAlgorithm.Zstd)');
    expect(REPLY_LUAU.indexOf('kept[key] = packed')).toBeLessThan(REPLY_LUAU.lastIndexOf('kept[key] = text'));
    expect(packProbeLuau('0123456789abcdef')).toContain('out.booted = rt ~= nil and rt.version == "0123456789abcdef"');
    expect(() => packProbeLuau('nope')).toThrow('not a runtime version');
    expect(() => replyRangeLuau('k"] = nil --', 1, 2, false)).toThrow('not a kept reply range');
    expect(() => replyRangeLuau('k', 0, 2, false)).toThrow('not a kept reply range');
    expect(() => replyRangeLuau('k', 5, 4, true)).toThrow('not a kept reply range');
  });
});
