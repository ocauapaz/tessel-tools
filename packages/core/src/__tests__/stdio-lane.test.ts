import { PassThrough } from 'node:stream';

import { stdioLane } from '../stdio-lane.js';

const definition = {
  name: 'read_file', category: 'read' as const, description: 'Read.',
  inputSchema: { type: 'object', properties: { path: { type: 'string' } }, required: ['path'], additionalProperties: false },
};

function open(call: (name: string, args: Record<string, unknown>) => Promise<unknown> = async (_name, args) => ({ content: [{ type: 'text', text: `read ${args.path}` }] })) {
  const input = new PassThrough();
  const output = new PassThrough();
  const rest = stdioLane({ input, output, definitions: [definition], call });
  let forwarded = '';
  let answered = '';
  rest.on('data', (chunk) => { forwarded += chunk; });
  output.on('data', (chunk) => { answered += chunk; });
  const settle = () => new Promise((resolve) => setTimeout(resolve, 20));
  return {
    input, rest, settle,
    send: (message: unknown) => { input.write(`${JSON.stringify(message)}\n`); return settle(); },
    forwarded: () => forwarded.split('\n').filter(Boolean).map((line) => JSON.parse(line)),
    answered: () => answered.split('\n').filter(Boolean).map((line) => JSON.parse(line)),
  };
}

const initialize = { jsonrpc: '2.0', id: 0, method: 'initialize', params: { protocolVersion: '2025-06-18' } };
const callOf = (id: number | string, args: unknown = { path: 'a' }, name = 'read_file') => ({ jsonrpc: '2.0', id, method: 'tools/call', params: { name, arguments: args } });

describe('stdioLane', () => {
  test('answers a code tool itself and passes everything else on, unchanged', async () => {
    const lane = open();
    await lane.send(initialize);
    await lane.send(callOf(1));
    await lane.send(callOf('two', {}, 'get_script_source'));
    await lane.send({ jsonrpc: '2.0', id: 3, method: 'tools/list' });
    expect(lane.answered()).toEqual([{ jsonrpc: '2.0', id: 1, result: { content: [{ type: 'text', text: 'read a' }] } }]);
    expect(lane.forwarded()).toEqual([initialize, callOf('two', {}, 'get_script_source'), { jsonrpc: '2.0', id: 3, method: 'tools/list' }]);
  });

  test('passes a call on when the connection did not open with initialize, or the arguments do not fit', async () => {
    const modern = open();
    await modern.send(callOf(1));
    expect(modern.answered()).toEqual([]);
    expect(modern.forwarded()).toEqual([callOf(1)]);
    const lane = open();
    await lane.send(initialize);
    for (const args of [{}, { path: 1 }, { path: 'a', extra: true }, 'text']) await lane.send(callOf(5, args));
    expect(lane.answered()).toEqual([]);
    expect(lane.forwarded()).toHaveLength(5);
  });

  test('reads a message cut anywhere, also inside a character, and passes a line that is not JSON on', async () => {
    const lane = open();
    await lane.send(initialize);
    const bytes = Buffer.from(`not json "tools/call"\n${JSON.stringify(callOf(1, { path: '\u00e9\u2603' }))}\r\n`);
    for (const byte of bytes) lane.input.write(Buffer.from([byte]));
    await lane.settle();
    expect(lane.answered()[0].result.content[0].text).toBe('read \u00e9\u2603');
  });

  test('a cancelled call gets no answer, and a tool that throws gets an error one', async () => {
    let finish = (): void => undefined;
    const lane = open(async (_name, args) => {
      if (args.path === 'throw') throw new Error('broken');
      await new Promise<void>((resolve) => { finish = resolve; });
      return { content: [{ type: 'text', text: 'late' }] };
    });
    await lane.send(initialize);
    await lane.send(callOf(1));
    await lane.send({ jsonrpc: '2.0', method: 'notifications/cancelled', params: { requestId: 1 } });
    finish();
    await lane.send(callOf(2, { path: 'throw' }));
    expect(lane.answered().map((message) => [message.id, message.result.isError])).toEqual([[2, true]]);
    expect(JSON.stringify(lane.answered())).toContain('broken');
    // The server knows nothing of a call the lane took.
    expect(lane.forwarded()).toEqual([initialize]);
  });

  test('ends the server input with its own', async () => {
    const lane = open();
    const ended = new Promise((resolve) => lane.rest.on('end', resolve));
    lane.input.end();
    await ended;
  });
});
