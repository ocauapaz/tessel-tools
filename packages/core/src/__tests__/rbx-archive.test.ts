import { createHash } from 'node:crypto';
import { blake3 } from '@noble/hashes/blake3';
import { readModelArchive } from '../tools/rbx-archive.js';
import { RobloxStudioTools } from '../tools/index.js';
import { BridgeService } from '../bridge-service.js';

const model = Buffer.from('<roblox!binary fixture');
const sha = createHash('sha256').update(model).digest('hex');

function store(files: [string, Buffer][], zip64: boolean): Buffer {
  const locals: Buffer[] = [];
  const records: Buffer[] = [];
  let offset = 0;
  for (const [name, data] of files) {
    const path = Buffer.from(name);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50);
    local.writeUInt16LE(20, 4);
    let crc = -1;
    for (const byte of data) {
      crc ^= byte;
      for (let bit = 0; bit < 8; bit++) crc = (crc >>> 1) ^ ((crc & 1) ? 0xedb88320 : 0);
    }
    local.writeUInt32LE(~crc >>> 0, 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(path.length, 26);
    const record = Buffer.alloc(46);
    record.writeUInt32LE(0x02014b50);
    local.copy(record, 6, 4, 30);
    record.writeUInt32LE(offset, 42);
    locals.push(local, path, data);
    records.push(record, path);
    offset += local.length + path.length + data.length;
  }
  const directory = Buffer.concat(records);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50);
  end.writeUInt16LE(files.length, 8);
  end.writeUInt16LE(files.length, 10);
  end.writeUInt32LE(directory.length, 12);
  end.writeUInt32LE(offset, 16);
  const wide = Buffer.alloc(76);
  wide.writeUInt32LE(0x06064b50);
  wide.writeUInt32LE(44, 4);
  wide.writeUInt32LE(files.length, 24);
  wide.writeUInt32LE(files.length, 32);
  wide.writeUInt32LE(directory.length, 40);
  wide.writeUInt32LE(offset, 48);
  wide.writeUInt32LE(0x07064b50, 56);
  wide.writeUInt32LE(offset + directory.length, 64);
  wide.writeUInt32LE(1, 72);
  if (zip64) end.fill(255, 8, 20);
  return Buffer.concat([...locals, directory, ...(zip64 ? [wide] : []), end]);
}

function archive(content: Record<string, unknown> = {}, type = 'model', zip64 = false, digestAlgorithm = 'sha-256') {
  const objectDigest = digestAlgorithm === 'blake3-128' ? Buffer.from(blake3(model, { dkLen: 16 })).toString('hex') : sha;
  const manifest = [
    { kind: 'header', version: 1, digestAlgorithm },
    { kind: 'package', type },
    { kind: 'content', path: 'Model.rbxm', objectDigest, ...content },
  ].map(record => JSON.stringify(record)).join('\r\n');
  return store([['manifest.jsonl', Buffer.from(manifest)], ['objects/' + objectDigest, model]], zip64);
}

test('extracts only verified model bytes for ZIP and ZIP64', () => {
  expect(readModelArchive(archive())).toEqual(model);
  expect(readModelArchive(archive({}, 'model', true, 'blake3-128'))).toEqual(model);
});

test('rejects unsupported packages, missing objects, unsafe paths, corruption and compression', () => {
  const corrupt = archive();
  corrupt[corrupt.indexOf(model)] ^= 1;
  const compressed = archive();
  compressed.writeUInt16LE(8, 8);
  for (const bad of [archive({}, 'place'), archive({ path: '../a' }), archive({ asset: { id: 4 } }),
    archive({ objectDigest: 'missing' }), archive({}, 'model', false, 'md5'), archive().subarray(0, 38), corrupt, compressed]) {
    expect(readModelArchive(bad)).toMatch(/^Cannot import/);
  }
});

test('import routes only the model buffer to the selected Studio and rejects places before dispatch', async () => {
  const tools = new RobloxStudioTools(new BridgeService());
  const dispatch = jest.spyOn(tools as unknown as { _callSingle: (...args: unknown[]) => Promise<unknown> }, '_callSingle')
    .mockResolvedValue({ ok: true });
  const run = (bytes: Buffer) => tools.importRbxm({ base64: bytes.toString('base64') }, 'game.Workspace', 'edit', 'studio-a');
  expect((await run(archive({}, 'place'))).content[0].text).toContain('Cannot import');
  expect(dispatch).not.toHaveBeenCalled();
  await run(archive());
  await run(model);
  expect(dispatch).toHaveBeenCalledTimes(2);
  for (const call of dispatch.mock.calls) {
    expect(call.slice(0, 4)).toEqual(['/api/import-rbxm', expect.objectContaining({ base64: model.toString('base64') }), 'edit', 'studio-a']);
  }
});
