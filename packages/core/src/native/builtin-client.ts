import fs from 'node:fs';
import path from 'node:path';

import WebSocket from 'ws';

/**
 * A client of Studio's built-in MCP host: the local WebSocket that
 * StudioMCP.exe itself talks to, `ws://127.0.0.1:<port>/proxy`, with the bearer
 * token Studio writes for it. The bridge reaches Studio only through this
 * socket: every request runs as Luau in a DataModel through `execute_luau`.
 *
 * The protocol is Roblox's own and undocumented. What is relied on, each shape
 * checked against a live Studio:
 *
 * - The host speaks first: a `tools_updated` control frame. The client is ready
 *   only once it has that frame.
 * - The open Studios come from the `list_studios` control frame, which carries
 *   a `request_id` that the answer echoes.
 * - A call is a `json_rpc` frame with the JSON-RPC members at its top level and
 *   a string id unique on the socket.
 * - A call that was sent is never sent again: a socket that closes fails every
 *   call waiting on it, because the work may have half landed. The next call
 *   opens a new socket, with the token read again (Studio rotates it).
 */

export const BUILTIN_DEFAULT_PORT = 13469;
const HANDSHAKE_TIMEOUT_MS = 5_000;

export interface BuiltinStudio {
  id: string;
  name?: string;
  /** The name of the place file it opened, with no folder; absent for a published place. */
  file?: string;
}

export interface BuiltinCallOptions {
  timeoutMs: number;
  signal?: AbortSignal;
}

/** A tool's answer as text, and whether the tool said it failed. */
export interface BuiltinToolResult {
  text: string;
  isError: boolean;
}

export interface BuiltinClient {
  listStudios(options: BuiltinCallOptions): Promise<BuiltinStudio[]>;
  callTool(name: string, args: Record<string, unknown>, options: BuiltinCallOptions): Promise<BuiltinToolResult>;
  readonly toolNames: () => string[];
  close(): void;
}

export interface BuiltinClientDeps {
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  tokenFile?: string;
  port?: number;
  handshakeTimeoutMs?: number;
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

const errorText = (error: unknown): string => (error instanceof Error ? error.message : String(error));

/** The token file Studio's MCP host writes, or nothing where it is not known (only Windows is checked against a live Studio). */
export function builtinTokenFile(platform: NodeJS.Platform, env: NodeJS.ProcessEnv): string | undefined {
  if (platform !== 'win32' || env.LOCALAPPDATA === undefined || env.LOCALAPPDATA === '') return undefined;
  return path.win32.join(env.LOCALAPPDATA, 'Roblox', 'StudioMCP', 'auth.token');
}

export function builtinPort(env: NodeJS.ProcessEnv): number {
  const named = Number(env.MCP_PROXY_HTTP_PORT);
  return Number.isInteger(named) && named > 0 && named < 65_536 ? named : BUILTIN_DEFAULT_PORT;
}

/** The token, read again for every socket. Its text never goes into a message. */
function readToken(file: string): string {
  let token: string;
  try {
    token = fs.readFileSync(file, 'utf8').trim();
  } catch (error) {
    const missing = isRecord(error) && error.code === 'ENOENT';
    throw new Error(missing
      ? `Studio's MCP token file ${file} does not exist: turn on Studio's MCP server in the Assistant settings`
      : `Studio's MCP token file ${file} could not be read: ${errorText(error)}`);
  }
  if (token === '') throw new Error(`Studio's MCP token file ${file} is empty`);
  return token;
}

function cancelError(signal: AbortSignal): Error {
  const reason: unknown = signal.reason;
  return reason instanceof Error ? reason : new Error(reason === undefined ? 'cancelled' : String(reason));
}

function parseFrame(text: string): Record<string, unknown> | undefined {
  try {
    const value: unknown = JSON.parse(text);
    return isRecord(value) ? value : undefined;
  } catch {
    return undefined;
  }
}

function toolNamesOf(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((entry) => (isRecord(entry) && typeof entry.name === 'string' && entry.name !== '' ? [entry.name] : []));
}

/** The text of a `tools/call` result: its text blocks joined. */
export function resultText(value: unknown): BuiltinToolResult {
  if (!isRecord(value) || !Array.isArray(value.content)) {
    throw new Error(`Studio's MCP answered a call with no result: ${JSON.stringify(value)?.slice(0, 300)}`);
  }
  const text = value.content
    .flatMap((item) => (isRecord(item) && item.type === 'text' && typeof item.text === 'string' ? [item.text] : []))
    .join('\n');
  return { text, isError: value.isError === true };
}

function socketProblem(error: unknown, port: number): string {
  if (isRecord(error) && error.code === 'ECONNREFUSED') {
    return `nothing listens on 127.0.0.1:${port}: open Studio and turn on its MCP server in the Assistant settings`;
  }
  return errorText(error);
}

interface Waiting {
  resolve(frame: Record<string, unknown>): void;
  reject(error: Error): void;
}

class Socket {
  tools: string[] = [];
  open = false;
  private readonly waiting = new Map<string, Waiting>();

  private constructor(private readonly ws: WebSocket) {}

  static connect(url: string, token: string, port: number, timeoutMs: number): Promise<Socket> {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(url, { headers: { Authorization: `Bearer ${token}` } });
      const socket = new Socket(ws);
      let settled = false;
      const settle = (error?: Error) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        if (error === undefined) {
          resolve(socket);
          return;
        }
        ws.removeAllListeners();
        ws.on('error', () => undefined);
        ws.terminate();
        reject(error);
      };
      const timer = setTimeout(
        () => settle(new Error(`Studio's MCP host on port ${port} sent no tool list within ${Math.round(timeoutMs / 1000)} s`)),
        timeoutMs,
      );
      ws.on('unexpected-response', (_request, response) => {
        settle(new Error(`Studio's MCP host on port ${port} refused the connection (HTTP ${response.statusCode}): its token file may be stale or another program holds the port`));
      });
      ws.on('error', (error) => {
        socket.failAll(new Error(`the connection to Studio's MCP failed: ${socketProblem(error, port)}`));
        settle(new Error(socketProblem(error, port)));
      });
      ws.on('open', () => {
        socket.open = true;
      });
      ws.on('close', (code, reason) => {
        socket.open = false;
        const said = reason.toString();
        const closed = new Error(`Studio's MCP host closed the connection (${code}${said === '' ? '' : `: ${said}`}); a call it had is not sent again`);
        socket.failAll(closed);
        settle(closed);
      });
      ws.on('message', (raw: WebSocket.RawData) => {
        const frame = parseFrame(raw.toString());
        if (frame === undefined) return;
        if (frame.type === 'control') {
          if (frame.control_type === 'tools_updated') {
            socket.tools = toolNamesOf(frame.tools);
            settle();
            return;
          }
          if (typeof frame.request_id === 'string') socket.waiting.get(frame.request_id)?.resolve(frame);
          return;
        }
        if (frame.type === 'json_rpc' && typeof frame.id === 'string') socket.waiting.get(frame.id)?.resolve(frame);
      });
    });
  }

  request(frame: Record<string, unknown>, id: string, what: string, options: BuiltinCallOptions): Promise<Record<string, unknown>> {
    const { signal, timeoutMs } = options;
    if (signal?.aborted) return Promise.reject(cancelError(signal));
    return new Promise((resolve, reject) => {
      const finish = () => {
        clearTimeout(timer);
        signal?.removeEventListener('abort', onAbort);
        this.waiting.delete(id);
      };
      const onAbort = () => {
        finish();
        reject(cancelError(signal as AbortSignal));
      };
      const timer = setTimeout(() => {
        finish();
        reject(new Error(`${what} did not answer within ${Math.round(timeoutMs / 1000)} s`));
      }, timeoutMs);
      signal?.addEventListener('abort', onAbort, { once: true });
      this.waiting.set(id, {
        resolve: (answer) => {
          finish();
          resolve(answer);
        },
        reject: (error) => {
          finish();
          reject(error);
        },
      });
      this.ws.send(JSON.stringify(frame), (error) => {
        if (error !== undefined && error !== null) this.waiting.get(id)?.reject(new Error(`${what} could not be sent: ${errorText(error)}`));
      });
    });
  }

  failAll(error: Error): void {
    for (const waiting of [...this.waiting.values()]) waiting.reject(error);
  }

  close(): void {
    this.failAll(new Error("the link to Studio's MCP was closed"));
    this.ws.removeAllListeners();
    this.ws.on('error', () => undefined);
    this.ws.close();
    this.open = false;
  }
}

/** Connects to Studio's MCP host, or throws why it cannot. Nothing is retried here. */
export async function connectBuiltinClient(deps: BuiltinClientDeps = {}): Promise<BuiltinClient> {
  const env = deps.env ?? process.env;
  const tokenFile = deps.tokenFile ?? builtinTokenFile(deps.platform ?? process.platform, env);
  if (tokenFile === undefined) throw new Error("Tessel reaches Studio through Studio's built-in MCP, which it knows only on Windows");
  const port = deps.port ?? builtinPort(env);
  const url = `ws://127.0.0.1:${port}/proxy`;
  const handshake = deps.handshakeTimeoutMs ?? HANDSHAKE_TIMEOUT_MS;

  let socket = await Socket.connect(url, readToken(tokenFile), port, handshake);
  let closed = false;
  let sequence = 0;

  async function live(): Promise<Socket> {
    if (closed) throw new Error("the link to Studio's MCP was closed");
    if (socket.open) return socket;
    socket = await Socket.connect(url, readToken(tokenFile as string), port, handshake);
    return socket;
  }

  return {
    toolNames: () => [...socket.tools],
    async listStudios(options) {
      const current = await live();
      sequence += 1;
      const id = `tessel-studios-${sequence}`;
      const answer = await current.request({ type: 'control', control_type: 'list_studios', request_id: id }, id, "Studio's MCP host", options);
      const studios = Array.isArray(answer.studios) ? answer.studios : [];
      return studios.flatMap((studio): BuiltinStudio[] => {
        if (!isRecord(studio) || typeof studio.id !== 'string' || studio.id === '') return [];
        return [{
          id: studio.id,
          ...(typeof studio.name === 'string' ? { name: studio.name } : {}),
          ...(typeof studio.file === 'string' && studio.file !== '' ? { file: studio.file } : {}),
        }];
      });
    },
    async callTool(name, args, options) {
      const current = await live();
      sequence += 1;
      const id = `tessel-${sequence}`;
      const frame = { type: 'json_rpc', jsonrpc: '2.0', id, method: 'tools/call', params: { name, arguments: args } };
      const answer = await current.request(frame, id, `Studio's ${name}`, options);
      if (isRecord(answer.error)) {
        const { message } = answer.error;
        throw new Error(typeof message === 'string' ? message : JSON.stringify(answer.error));
      }
      return resultText(answer.result);
    },
    close() {
      closed = true;
      socket.close();
    },
  };
}
