import { PassThrough, type Readable, type Writable } from 'node:stream';
import { StringDecoder } from 'node:string_decoder';

import { fromJsonSchema } from '@modelcontextprotocol/server';

import { publicToolDefinition, runTool } from './mcp-runtime.js';
import type { ToolDefinition } from './tools/definitions.js';

/**
 * A short way for the code tools' calls on stdio: the line is read, the tool runs and the answer is written here,
 * without the MCP library, whose work on a call costs more than a file read or an indexed search. Every other
 * message goes on to the library unchanged, and so does a call it must refuse: one whose arguments do not fit the
 * tool's schema. Only a connection that opened with `initialize` takes the short way: the 2026 protocol answers in
 * another shape.
 */
export interface StdioLaneOptions {
  input: Readable;
  output: Writable;
  definitions: readonly ToolDefinition[];
  call: (name: string, args: Record<string, unknown>) => Promise<unknown>;
}

type Message = { id?: unknown; method?: unknown; params?: { name?: unknown; arguments?: unknown; requestId?: unknown } };

/** Returns the input the MCP library reads. */
export function stdioLane({ input, output, definitions, call }: StdioLaneOptions): Readable {
  const rest = new PassThrough();
  const schemas = new Map(definitions.map((definition) => [definition.name, fromJsonSchema<Record<string, unknown>>(publicToolDefinition(definition).inputSchema)['~standard']]));
  const running = new Set<unknown>();
  let opened = false;

  const answer = async (id: string | number, name: string, args: Record<string, unknown>): Promise<void> => {
    running.add(id);
    const result = await runTool(call, name, args, 'legacy');
    // A cancelled call gets no answer.
    if (running.delete(id)) output.write(`${JSON.stringify({ jsonrpc: '2.0', id, result })}\n`);
  };

  /** Whether the lane took the message. */
  const take = (line: string): boolean => {
    const about = /"(?:initialize|tools\/call|notifications\/cancelled)"/.exec(line);
    if (about === null) return false;
    let message: Message;
    try {
      message = JSON.parse(line) as Message;
    } catch {
      // The library answers a line it cannot read.
      return false;
    }
    if (message.method === 'initialize') opened = true;
    if (message.method === 'notifications/cancelled') return running.delete(message.params?.requestId);
    if (message.method !== 'tools/call' || !opened) return false;
    const { id, params } = message;
    const schema = typeof params?.name === 'string' ? schemas.get(params.name) : undefined;
    if (schema === undefined || (typeof id !== 'string' && typeof id !== 'number')) return false;
    const checked = schema.validate(params?.arguments ?? {});
    if (checked instanceof Promise || checked.issues !== undefined) return false;
    void answer(id, params?.name as string, checked.value);
    return true;
  };

  const decoder = new StringDecoder('utf8');
  let left = '';
  input.on('data', (chunk: Buffer) => {
    const lines = (left + decoder.write(chunk)).split('\n');
    left = lines.pop()!;
    for (const line of lines) if (!take(line)) rest.write(`${line}\n`);
  });
  input.on('end', () => rest.end());
  return rest;
}
