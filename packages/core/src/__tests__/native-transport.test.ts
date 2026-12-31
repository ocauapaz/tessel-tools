import { autoClock } from './auto-clock.js';
import { zstdStore } from './zstd-store.js';
import { randomBytes } from 'node:crypto';
import { BridgeService } from '../bridge-service.js';
import type { BuiltinClient, BuiltinStudio, BuiltinToolResult } from '../native/builtin-client.js';
import {
  dispatchLuau,
  EDIT_CHANGE_DURING_PLAY,
  identityLuau,
  instanceIdOf,
  isBootReply,
  longString,
  neededModule,
  NativeStudioTransport,
  parseAnswer,
  parseIdentity,
  parseStudioState,
} from '../native/native-transport.js';
import { INLINE_REPLY_BYTES, PACKED_PART_BYTES, REPLY_PART_BYTES } from '../native/native-reply.js';
import { parseRuntimeChunk } from '../native/runtime-chunk.js';

const VERSION = '0123456789abcdef';
const BOOT = `-- tessel-runtime ${VERSION}\nlocal __version = "${VERSION}"\nreturn "booted " .. __version\n`;
const CHUNK = parseRuntimeChunk(BOOT, 'test.luau');
/** The same runtime with a module only /api/capture-micro-profiler needs. */
const LAZY_CHUNK = parseRuntimeChunk(`${BOOT}-- tessel-lazy include/LibMP /api/capture-micro-profiler\nreturn { big = true }\n`, 'test.luau');

interface Call {
  name: string;
  args: Record<string, unknown>;
}

/**
 * A built-in MCP that answers like a live Studio: one Studio, one place, a
 * runtime that must be booted once per DataModel, lazy modules that must be
 * given to it, and an EncodingService that packs a long answer when the
 * bridge asks (`encoding` is what the service can do).
 */
class FakeStudio implements BuiltinClient {
  calls: Call[] = [];
  mode = 'Edit';
  dataModels = ['Edit'];
  booted = new Set<string>();
  modules = new Map<string, Set<string>>();
  kept = new Map<string, string>();
  /** What `EncodingService` does in this Studio: both packings, base64 alone, or neither. */
  encoding: 'zstd' | 'base64' | 'none' = 'zstd';
  placeId = 0;
  /** A Studio with no window, and what its save_place answers. */
  headless = false;
  /** Whether `execute_luau` reaches Edit during a playtest, which Studio's state says since 2026-12-16. */
  editDuringPlay = false;
  saveFails = false;
  saveStatus = 'Saved';
  /** What happens after close_place closed the place and before its answer arrives, as a poll that sees it closed. */
  whileClosing: (() => Promise<void>) | undefined;
  placeClosed = false;
  anon: string | undefined = 'guid-1';
  /** The place file, as the built-in lists it for a Studio that opened one. */
  file: string | undefined;
  handler: (endpoint: string, body: unknown, type: string) => unknown = () => ({ success: true });

  toolNames = () => ['execute_luau', 'get_studio_state', 'start_stop_play'];

  async listStudios(): Promise<BuiltinStudio[]> {
    return [{ id: 'studio-a', name: 'Place1', ...(this.file === undefined ? {} : { file: this.file }) }];
  }

  /** The calls that carried this kind of Luau. */
  count(kind: 'boot' | 'probe' | 'dispatch' | 'lazy' | 'range' | 'part'): number {
    const is = (code: string): boolean => {
      if (kind === 'boot') return code.startsWith('-- tessel-runtime');
      if (kind === 'probe') return code.includes('out.booted = ');
      if (kind === 'lazy') return code.includes('rt.provide("');
      if (kind === 'range') return code.includes('"range":"');
      if (kind === 'part') return code.includes('nextByte = ');
      return code.includes('rt.dispatch("');
    };
    return this.calls.filter((call) => is(String(call.args.code ?? ''))).length;
  }

  async callTool(name: string, args: Record<string, unknown>): Promise<BuiltinToolResult> {
    this.calls.push({ name, args });
    if (name === 'close_place') {
      this.placeClosed = true;
      await this.whileClosing?.();
    }
    if (name === 'get_studio_state' && this.placeClosed) return { text: 'Place is not open', isError: true };
    if (name === 'get_studio_state') {
      const window = this.headless ? '- This is a headless session: the place has no window.\n' : '';
      const edit = this.editDuringPlay && this.mode !== 'Edit' ? '- Edit is also available during this playtest to tools whose description says so\n' : '';
      return { text: `- Current Studio Mode: ${this.mode}\n- Available DataModels: ${this.dataModels.join(', ')}\n${edit}${window}`, isError: false };
    }
    if (name === 'save_place') return this.saveFails ? { text: 'the file is locked', isError: true } : { text: this.saveStatus, isError: false };
    if (name === 'close_place') return { text: 'closed', isError: false };
    if (name === 'start_stop_play') {
      this.mode = args.is_start === true ? 'Play' : 'Edit';
      this.dataModels = args.is_start === true ? ['Client', 'Server'] : ['Edit'];
      return { text: 'ok', isError: false };
    }
    const type = String(args.datamodel_type);
    const code = String(args.code);
    if (code.startsWith('-- tessel-runtime')) {
      this.booted.add(type);
      this.modules.set(type, new Set());
      return { text: `booted ${VERSION}`, isError: false };
    }
    if (code.includes('__TesselPlaceId')) {
      const anon = type === 'Client' ? undefined : this.anon;
      return { text: JSON.stringify({ placeId: this.placeId, name: 'Place1', ...(anon ? { anon } : {}), running: type !== 'Edit' }), isError: false };
    }
    const probe = /^local HttpService = game:GetService\("HttpService"\)\nlocal text = ("(?:[^"\\]|\\.)*")\n/.exec(code);
    if (probe !== null && code.includes('out.booted = ')) {
      const sample = Buffer.from(JSON.parse(probe[1]) as string, 'utf8');
      return {
        text: JSON.stringify({
          booted: this.booted.has(type),
          ...(this.encoding === 'none' ? {} : { base64: sample.toString('base64') }),
          ...(this.encoding === 'zstd' ? { zstd: zstdStore(sample).toString('base64') } : {}),
        }),
        isError: false,
      };
    }
    const provide = /^local rt = _G\.__TesselRuntime\n[^\n]*\nrt\.provide\("([^"]+)", function/.exec(code);
    if (provide !== null) {
      if (!this.booted.has(type)) return { text: '{"__tesselBoot":true}', isError: false };
      this.modules.get(type)?.add(provide[1]);
      return { text: `provided ${provide[1]}`, isError: false };
    }
    const range = /kept\["([\w-]+)"\] or nil[\s\S]*string\.sub\(text, (\d+), (\d+)\)/.exec(code);
    if (range !== null && code.includes('"range":"')) {
      const whole = this.kept.get(range[1]);
      if (whole === undefined) return { text: '{"missing":true}', isError: false };
      if (code.includes(`kept["${range[1]}"] = nil`)) this.kept.delete(range[1]);
      return { text: `{"range":"${whole.slice(Number(range[2]) - 1, Number(range[3]))}"}`, isError: false };
    }
    const part = /kept\["([\w-]+)"\] or nil[\s\S]*local first = (\d+)/.exec(code);
    if (part !== null) {
      const whole = Buffer.from(this.kept.get(part[1]) ?? '', 'utf8');
      if (!this.kept.has(part[1])) return { text: JSON.stringify({ missing: true }), isError: false };
      const first = Number(part[2]);
      let last = Math.min(first + REPLY_PART_BYTES - 1, whole.length);
      while (last < whole.length && whole[last] >= 0x80 && whole[last] < 0xc0) last -= 1;
      const done = last >= whole.length;
      if (done) this.kept.delete(part[1]);
      return { text: JSON.stringify({ part: whole.subarray(first - 1, last).toString('utf8'), nextByte: last + 1, done }), isError: false };
    }
    if (!this.booted.has(type)) return { text: '{"__tesselBoot":true}', isError: false };
    const match = /rt\.dispatch\("([^"]+)", \[(=*)\[\n([\s\S]*)\]\2\]\), (nil|"zstd"|"base64")\)$/.exec(code);
    if (!match) return { text: `unexpected code: ${code.slice(0, 80)}`, isError: true };
    for (const need of code.matchAll(/if not rt\.has\("([^"]+)"\)/g)) {
      if (!this.modules.get(type)?.has(need[1])) return { text: JSON.stringify({ __tesselNeed: need[1] }), isError: false };
    }
    const reply = JSON.stringify(this.handler(match[1], JSON.parse(match[3]), type));
    if (Buffer.byteLength(reply, 'utf8') <= INLINE_REPLY_BYTES) return { text: JSON.stringify(reply), isError: false };
    const key = `kept-${this.calls.length}`;
    const packing = match[4] === 'nil' ? undefined : match[4].slice(1, -1);
    if (packing !== undefined) {
      const bytes = Buffer.from(reply, 'utf8');
      const packed = (packing === 'zstd' ? zstdStore(bytes) : bytes).toString('base64');
      this.kept.set(key, packed);
      return { text: JSON.stringify({ __tesselLongReply: key, bytes: packed.length, packed: packing }), isError: false };
    }
    this.kept.set(key, reply);
    return { text: JSON.stringify({ __tesselLongReply: key, bytes: Buffer.byteLength(reply, 'utf8') }), isError: false };
  }

  close(): void {}
}

function setup(studio = new FakeStudio(), allowEndpoint?: (endpoint: string) => boolean, chunk = CHUNK) {
  const bridge = new BridgeService();
  const transport = new NativeStudioTransport({
    bridge,
    connect: async () => studio,
    chunk: () => chunk,
    serverVersion: '3.0.3',
    pluginVariant: 'main',
    allowEndpoint,
    pollMs: 60_000,
  });
  return { bridge, transport, studio };
}

describe('native transport helpers', () => {
  it('reads the mode and the DataModels of get_studio_state', () => {
    expect(parseStudioState('- Current Studio Mode: Play\n- Available DataModels: Client, Server\n- Focused DataModel: Client'))
      .toEqual({ mode: 'Play', dataModels: ['Client', 'Server'], headless: false });
    expect(parseStudioState('- Current Studio Mode: Edit\n- Available DataModels: Edit\n- This is a headless session: the place has no window.'))
      .toEqual({ mode: 'Edit', dataModels: ['Edit'], headless: true });
    expect(parseStudioState('- Current Studio Mode: Play\n- Available DataModels: Client, Server\n- Focused DataModel: Client\n- Edit is also available during this playtest to tools whose description says so'))
      .toEqual({ mode: 'Play', dataModels: ['Edit', 'Client', 'Server'], headless: false });
    expect(parseStudioState('nothing here')).toBeUndefined();
  });

  it('quotes a body in a long bracket its text never closes', () => {
    expect(longString('a]]b')).toBe('[=[\na]]b]=]');
    expect(longString('a]=]b]]')).toBe('[==[\na]=]b]]]==]');
  });

  it('refuses an endpoint or a version that is not one', () => {
    expect(() => dispatchLuau(VERSION, '/api/x"); os.exit()', {})).toThrow('not a bridge endpoint');
    expect(() => dispatchLuau('nope', '/api/place-info', {})).toThrow('not a runtime version');
  });

  it('reads an answer the built-in quoted again, and a boot request', () => {
    expect(parseAnswer(JSON.stringify(JSON.stringify({ a: 1 })))).toEqual({ a: 1 });
    expect(parseAnswer('[]')).toEqual({});
    expect(parseAnswer('not json')).toBeUndefined();
    expect(isBootReply('{"__tesselBoot":true}')).toBe(true);
    expect(isBootReply('{"success":true}')).toBe(false);
  });

  it('asks for a lazy module before it runs a handler that needs one, and says which', () => {
    const code = dispatchLuau(VERSION, '/api/capture-micro-profiler', {}, { needs: ['include/LibMP'], packing: 'zstd' });
    const check = code.indexOf('if not rt.has("include/LibMP") then return \'{"__tesselNeed":"include/LibMP"}\' end');
    expect(check).toBeGreaterThan(-1);
    expect(check).toBeLessThan(code.indexOf('rt.dispatch('));
    expect(code).toContain('rt.packing = "zstd"');
    expect(code.endsWith(', "zstd")')).toBe(true);
    expect(dispatchLuau(VERSION, '/api/place-info', {})).toContain('rt.packing = nil');
    expect(() => dispatchLuau(VERSION, '/api/place-info', {}, { needs: ['x") os.exit() --'] })).toThrow('not a runtime module');
    expect(neededModule('{"__tesselNeed":"include/LibMP"}')).toBe('include/LibMP');
    expect(neededModule('{"success":true}')).toBeUndefined();
  });

  it('names a place by its PlaceId once published, else by its anon id', () => {
    expect(instanceIdOf(parseIdentity('{"placeId":42,"name":"P","running":false}')!)).toBe('place:42');
    expect(instanceIdOf(parseIdentity('{"placeId":0,"name":"P","anon":"g","running":false}')!)).toBe('anon:g');
    expect(instanceIdOf(parseIdentity('{"placeId":0,"name":"P","running":false}')!)).toBeUndefined();
    // A headless Studio of a published place is an instance of its own, beside a Studio with a window on that place.
    expect(instanceIdOf(parseIdentity('{"placeId":42,"name":"P","running":false}')!, true)).toBe('headless:42');
    expect(instanceIdOf(parseIdentity('{"placeId":0,"name":"P","anon":"g","running":false}')!, true)).toBe('anon:g');
  });

  it('gives an unpublished place an anon id only in Edit', () => {
    expect(identityLuau(true)).toContain('SetAttribute("__TesselPlaceId"');
    expect(identityLuau(false)).not.toContain('SetAttribute');
  });
});

describe('NativeStudioTransport', () => {
  it('registers a Studio again that the bridge forgot while it stayed open', async () => {
    const { bridge, transport } = setup();
    await transport.tick();
    const [before] = bridge.getInstances();
    expect(before).toMatchObject({ role: 'edit', instanceId: 'anon:guid-1' });

    bridge.unregisterInstanceId('anon:guid-1');
    await transport.tick();
    expect(bridge.getInstances()).toEqual([expect.objectContaining({ role: 'edit', instanceId: 'anon:guid-1', pluginSessionId: before.pluginSessionId })]);
    await expect(bridge.sendRequest('/api/place-info', {}, 'anon:guid-1', 'edit', 5_000)).resolves.toEqual({ success: true });
    transport.close();
  });

  it('keeps why it reached no Studio until one answers', async () => {
    const bridge = new BridgeService();
    let refuse = true;
    const studio = new FakeStudio();
    const transport = new NativeStudioTransport({
      bridge,
      connect: async () => {
        if (refuse) throw new Error('nothing listens on 127.0.0.1:13469: open Studio and turn on its MCP server in the Assistant settings');
        return studio;
      },
      chunk: () => CHUNK,
      serverVersion: '3.0.3',
      pluginVariant: 'main',
      pollMs: 60_000,
    });
    await transport.tick();
    expect(transport.studioProblem).toMatch(/^nothing listens on 127.0.0.1:13469/);
    refuse = false;
    await transport.tick();
    expect(transport.studioProblem).toBeUndefined();
    transport.close();
  });

  it('registers the Edit DataModel and answers a request through the booted runtime', async () => {
    const { bridge, transport, studio } = setup();
    studio.handler = (endpoint, body) => ({ endpoint, body });
    await transport.tick();
    expect(bridge.getPublicInstances()).toEqual([expect.objectContaining({ instanceId: 'anon:guid-1', role: 'edit', pluginVersion: '3.0.3' })]);

    const answer = await bridge.sendRequest('/api/get-place-info', { path: 'a]]b' }, 'anon:guid-1', 'edit');
    expect(answer).toEqual({ endpoint: '/api/get-place-info', body: { path: 'a]]b' } });
    // Sent once: the second request finds the runtime loaded.
    await bridge.sendRequest('/api/get-place-info', {}, 'anon:guid-1', 'edit');
    expect(studio.calls.filter((call) => String(call.args.code ?? '').startsWith('-- tessel-runtime'))).toHaveLength(1);
    transport.close();
  });

  it('inlines a stashed import payload', async () => {
    const { bridge, transport, studio } = setup();
    studio.handler = (_endpoint, body) => body;
    await transport.tick();
    const id = bridge.stashImportPayload('QUJD');
    const answer = await bridge.sendRequest('/api/import-rbxm', { payload_id: id, parent_path: 'game.Workspace' }, 'anon:guid-1', 'edit');
    expect(answer).toEqual({ base64: 'QUJD', parent_path: 'game.Workspace' });
    transport.close();
  });

  it('starts and stops Play with the built-in play control and registers the play DataModels', async () => {
    const { bridge, transport, studio } = setup();
    studio.placeId = 99;
    await transport.tick();
    const started = await bridge.sendRequest('/api/start-playtest', { mode: 'play' }, 'place:99', 'edit');
    expect(started).toEqual({ success: true, message: 'Playtest started in play mode.' });
    await transport.tick();
    const roles = bridge.getPublicInstances().map((peer) => peer.role).sort();
    expect(roles).toEqual(['client-1', 'edit', 'server']);

    expect(await bridge.sendRequest('/api/runtime-peer-report', {}, 'place:99', 'edit'))
      .toEqual({ success: true, playStartRequested: true, playtestRunning: true });
    // The built-in cannot reach Edit while Play runs.
    expect(await bridge.sendRequest('/api/get-place-info', {}, 'place:99', 'edit'))
      .toEqual({ error: expect.stringContaining('cannot reach the Edit DataModel') });

    expect(await bridge.sendRequest('/api/stop-playtest', {}, 'place:99', 'edit')).toEqual({ success: true, message: 'Playtest stopped.' });
    await transport.tick();
    expect(bridge.getPublicInstances().map((peer) => peer.role)).toEqual(['edit']);
    transport.close();
  });

  it('reads Edit during a playtest when Studio says it can, and refuses a change, a second test and the Edit capture', async () => {
    const { bridge, transport, studio } = setup();
    studio.placeId = 99;
    studio.editDuringPlay = true;
    studio.handler = (endpoint, _body, type) => ({ success: true, endpoint, type });
    await transport.tick();
    await bridge.sendRequest('/api/start-playtest', { mode: 'play' }, 'place:99', 'edit');
    await transport.tick();
    expect(bridge.getPublicInstances().map((peer) => peer.role).sort()).toEqual(['client-1', 'edit', 'server']);
    const ran = async (endpoint: string) => await bridge.sendRequest(endpoint, {}, 'place:99', 'edit') as Record<string, unknown>;
    // The animation tool's verify runs in the playtest, and reads the model's rig at Edit first.
    const animationReads = ['read-rig', 'read-meshes', 'read-pieces', 'rig-meshes', 'publish-info', 'read-back'].map((name) => `/api/animation-${name}`);
    for (const endpoint of ['/api/place-info', '/api/grep-scripts', '/api/get-script-source', '/api/capture-read', ...animationReads]) {
      expect(await ran(endpoint)).toEqual({ success: true, endpoint, type: 'Edit' });
    }
    // Luau can read or change, so it runs, and its answer says what the running test does not see.
    expect(await ran('/api/execute-luau')).toMatchObject({ success: true, message: expect.stringContaining('running test does not see') });
    // The running test would not see a change made now.
    for (const endpoint of ['/api/set-script-source', '/api/build-instances', '/api/set-properties', '/api/animation-build-rig', '/api/animation-wire']) {
      expect(await ran(endpoint)).toEqual({ error: EDIT_CHANGE_DURING_PLAY });
    }
    for (const endpoint of ['/api/start-playtest', '/api/multiplayer-test-start']) {
      expect(await ran(endpoint)).toEqual({ error: 'A test is already running' });
    }
    // Studio shows the playtest, so a capture of the Edit view has nothing to draw.
    expect(await bridge.sendRequest('/api/capture-screenshot', {}, 'place:99', 'edit'))
      .toEqual({ error: expect.stringContaining('shows the playtest') });
    transport.close();
  });

  it('refuses the capture of a headless playtest client at once, with nothing run in the client', async () => {
    const { bridge, transport, studio } = setup();
    studio.placeId = 99;
    studio.headless = true;
    await transport.tick();
    await bridge.sendRequest('/api/start-playtest', { mode: 'play' }, 'headless:99', 'edit');
    await transport.tick();
    const ran = studio.calls.length;
    const refused = await bridge.sendRequest('/api/capture-begin', {}, 'headless:99', 'client-1');
    expect(refused).toEqual({ error: expect.stringContaining('no window') });
    // This server also runs without the Tessel app, so it does not say what the app does.
    expect(refused).toEqual({ error: expect.not.stringContaining('app') });
    expect(studio.calls.length).toBe(ran);
    transport.close();
  });

  it('answers the close of a headless place that a poll saw closed first, then lets its session go', async () => {
    const { bridge, transport, studio } = setup();
    studio.placeId = 99;
    studio.headless = true;
    await transport.tick();
    studio.whileClosing = () => transport.tick();
    expect(await bridge.sendRequest('/api/close-headless-place', {}, 'headless:99', 'edit')).toEqual({ success: true, saved: 'Saved' });
    await transport.tick();
    expect(bridge.getInstances()).toEqual([]);
    transport.close();
  });

  it('tells a headless Studio from one with a window, and saves before it closes a headless place', async () => {
    const { bridge, transport, studio } = setup();
    studio.placeId = 99;
    await transport.tick();
    const names = () => studio.calls.map((call) => call.name).filter((name) => name === 'save_place' || name === 'close_place');
    expect(await bridge.sendRequest('/api/headless-session', {}, 'place:99', 'edit')).toEqual({ success: true, headless: false, studio_id: expect.any(String) });
    // A Studio with a window is never closed this way.
    expect(await bridge.sendRequest('/api/close-headless-place', {}, 'place:99', 'edit')).toEqual({ error: expect.stringContaining('not a headless session') });
    expect(names()).toEqual([]);

    studio.headless = true;
    await transport.tick();
    expect(await bridge.sendRequest('/api/headless-session', {}, 'place:99', 'edit')).toEqual({ success: true, headless: true, studio_id: expect.any(String) });
    // The Edit capture never calls back with no window: it says so at once.
    expect(await bridge.sendRequest('/api/capture-screenshot', {}, 'place:99', 'edit')).toEqual({ error: expect.stringContaining('no window') });
    // A save that fails leaves the place open.
    studio.saveFails = true;
    expect(await bridge.sendRequest('/api/close-headless-place', {}, 'place:99', 'edit')).toEqual({ error: expect.stringContaining('the file is locked') });
    expect(names()).toEqual(['save_place']);
    studio.saveFails = false;
    // So does a save Studio answered without an error but did not make.
    studio.saveStatus = 'NeedsUserAction';
    expect(await bridge.sendRequest('/api/close-headless-place', {}, 'place:99', 'edit')).toEqual({ error: expect.stringContaining('NeedsUserAction') });
    expect(names()).toEqual(['save_place', 'save_place']);
    studio.saveStatus = 'Saved';
    expect(await bridge.sendRequest('/api/close-headless-place', {}, 'place:99', 'edit')).toEqual({ success: true, saved: 'Saved' });
    expect(names()).toEqual(['save_place', 'save_place', 'save_place', 'close_place']);
    transport.close();
  });

  it('says which file a headless Studio opened', async () => {
    const { bridge, transport, studio } = setup();
    studio.headless = true;
    studio.file = 'game-a.rbxl';
    await transport.tick();
    expect(await bridge.sendRequest('/api/headless-session', {}, 'anon:guid-1', 'edit')).toEqual({ success: true, headless: true, studio_id: expect.any(String), file: 'game-a.rbxl' });
    transport.close();
  });

  it('gives a headless copy of an open place file an id of its own, so both are reached', async () => {
    // The place id is saved in the file, so a copy carries the id of the place it was copied from.
    const ids = new Map([['studio-a', 'guid-1'], ['studio-b', 'guid-1']]);
    const studio = new FakeStudio();
    studio.headless = true;
    const callTool = studio.callTool.bind(studio);
    studio.listStudios = async () => [...ids.keys()].map((id) => ({ id, name: 'Game' }));
    studio.callTool = async (name, args) => {
      const id = String(args.studio_id);
      if (String(args.code).includes('GenerateGUID') && String(args.code).startsWith('-- tessel-copy')) {
        ids.set(id, 'guid-2');
        return { text: '{}', isError: false };
      }
      studio.anon = ids.get(id);
      return callTool(name, args);
    };
    const { bridge, transport } = setup(studio);
    await transport.tick();
    await transport.tick();
    expect(bridge.getPublicInstances().map((instance) => instance.instanceId).sort()).toEqual(['anon:guid-1', 'anon:guid-2']);
    transport.close();
  });

  it('lists a headless Studio as headless, and a Studio with a window with no such mark', async () => {
    const windowed = setup();
    windowed.studio.placeId = 98;
    await windowed.transport.tick();
    expect(windowed.bridge.getPublicInstances()[0]).not.toHaveProperty('headless');
    windowed.transport.close();
    const { bridge, transport, studio } = setup();
    studio.placeId = 99;
    studio.headless = true;
    await transport.tick();
    expect(bridge.getPublicInstances()[0]).toMatchObject({ instanceId: 'headless:99', placeId: 99, headless: true });
    transport.close();
  });

  it('checks a DataModel once, then reads a long answer back packed, several parts at a time', async () => {
    const { bridge, transport, studio } = setup();
    // Text that zstd cannot shrink much, so the packed answer is several parts.
    const noise = randomBytes(300_000).toString('base64');
    const long = { rows: noise, accent: 'ação' };
    studio.handler = () => long;
    await transport.tick();
    expect(await bridge.sendRequest('/api/project-structure', {}, 'anon:guid-1', 'edit')).toEqual(long);
    expect(studio.count('probe')).toBe(1);
    expect(studio.count('range')).toBeGreaterThan(1);
    expect(studio.count('part')).toBe(0);
    // Every range is whole, and nothing is left in the DataModel.
    const ranges = studio.calls.map((call) => String(call.args.code ?? '')).filter((code) => code.includes('"range":"'));
    expect(ranges.every((code) => /string\.sub\(text, \d+, \d+\)/.test(code))).toBe(true);
    expect(ranges.filter((code) => code.includes('] = nil')).length).toBe(1);
    expect(ranges[ranges.length - 1]).toContain('] = nil');
    expect(studio.kept.size).toBe(0);
    const first = /string\.sub\(text, (\d+), (\d+)\)/.exec(ranges[0])!;
    expect(Number(first[2]) - Number(first[1]) + 1).toBe(PACKED_PART_BYTES);

    await bridge.sendRequest('/api/project-structure', {}, 'anon:guid-1', 'edit');
    expect(studio.count('probe')).toBe(1);
    transport.close();
  });

  it('packs with base64 alone, or reads the plain text in order, in a Studio whose service does less', async () => {
    const long = { rows: 'ação '.repeat(40_000) };
    for (const [encoding, ranges, parts] of [['base64', true, false], ['none', false, true]] as const) {
      const { bridge, transport, studio } = setup();
      studio.encoding = encoding;
      studio.handler = () => long;
      await transport.tick();
      expect(await bridge.sendRequest('/api/project-structure', {}, 'anon:guid-1', 'edit')).toEqual(long);
      expect(studio.count('range') > 0).toBe(ranges);
      expect(studio.count('part') > 0).toBe(parts);
      transport.close();
    }
  });

  it('sends a lazy module the first time its endpoint is called, and not at boot', async () => {
    const { bridge, transport, studio } = setup(new FakeStudio(), undefined, LAZY_CHUNK);
    expect(LAZY_CHUNK.source).toBe(BOOT.trimEnd());
    expect(LAZY_CHUNK.lazy).toEqual([expect.objectContaining({ path: 'include/LibMP', endpoints: ['/api/capture-micro-profiler'] })]);
    await transport.tick();
    await bridge.sendRequest('/api/place-info', {}, 'anon:guid-1', 'edit');
    expect(studio.count('boot')).toBe(1);
    expect(studio.count('lazy')).toBe(0);
    const boot = studio.calls.find((call) => String(call.args.code ?? '').startsWith('-- tessel-runtime'))!;
    expect(String(boot.args.code)).not.toContain('big = true');

    expect(await bridge.sendRequest('/api/capture-micro-profiler', {}, 'anon:guid-1', 'edit')).toEqual({ success: true });
    await bridge.sendRequest('/api/capture-micro-profiler', {}, 'anon:guid-1', 'edit');
    expect(studio.count('lazy')).toBe(1);
    const lazy = studio.calls.find((call) => String(call.args.code ?? '').includes('rt.provide("'))!;
    expect(String(lazy.args.code)).toContain('rt.provide("include/LibMP", function(script, require)\nreturn { big = true }\nend)');
    transport.close();
  });

  it('boots again when the DataModel under a session is a new one', async () => {
    const { bridge, transport, studio } = setup(new FakeStudio(), undefined, LAZY_CHUNK);
    await transport.tick();
    await bridge.sendRequest('/api/capture-micro-profiler', {}, 'anon:guid-1', 'edit');
    // The place was closed and opened again between two polls: same identity, an empty `_G`.
    studio.booted.clear();
    studio.modules.clear();
    expect(await bridge.sendRequest('/api/capture-micro-profiler', {}, 'anon:guid-1', 'edit')).toEqual({ success: true });
    expect(studio.count('boot')).toBe(2);
    expect(studio.count('lazy')).toBe(2);
    transport.close();
  });

  it('loads the runtime into a DataModel that registers while a run is using Studio, before any request for it', async () => {
    const { bridge, transport, studio } = setup();
    studio.placeId = 99;
    await transport.tick();
    // No request yet: a Studio nobody is working in gets nothing ahead of time.
    expect(studio.count('boot')).toBe(0);
    await bridge.sendRequest('/api/start-playtest', { mode: 'play' }, 'place:99', 'edit');
    await transport.tick();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(studio.booted.has('Server')).toBe(true);
    expect(studio.booted.has('Client')).toBe(true);
    const dispatched = studio.count('dispatch');
    await bridge.sendRequest('/api/eval-runtime', {}, 'place:99', 'server');
    // The first request is the dispatch alone: no check and no chunk in its way.
    expect(studio.count('dispatch')).toBe(dispatched + 1);
    expect(studio.count('boot')).toBe(2);
    transport.close();
  });

  it('polls at once after a request that starts or ends a test, so the peers register without waiting for the usual poll', async () => {
    const { bridge, transport, studio } = setup();
    studio.placeId = 99;
    transport.start();
    const until = async (test: () => boolean): Promise<void> => {
      const deadline = Date.now() + 30_000;
      while (!test()) {
        if (Date.now() > deadline) throw new Error('the peers did not change within 30 s of a 60 s poll');
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
    };
    const roles = () => bridge.getPublicInstances().map((peer) => peer.role).sort().join(',');
    await until(() => roles() === 'edit');
    await bridge.sendRequest('/api/start-playtest', { mode: 'play' }, 'place:99', 'edit');
    await until(() => roles() === 'client-1,edit,server');
    await bridge.sendRequest('/api/stop-playtest', {}, 'place:99', 'edit');
    await until(() => roles() === 'edit');
    transport.close();
  });

  it('polls quickly while a launch waits for its Studio, and at its usual pace once none does', async () => {
    autoClock();
    const studio = new FakeStudio();
    let lists = 0;
    let launching = true;
    studio.listStudios = async () => { lists += 1; return []; };
    const transport = new NativeStudioTransport({
      bridge: new BridgeService(), connect: async () => studio, chunk: () => CHUNK, serverVersion: '3.0.3', pluginVariant: 'main', pollMs: 60_000,
      expecting: () => launching,
    });
    transport.start();
    const until = Date.now() + 5_000;
    while (lists < 3 && Date.now() < until) await new Promise((resolve) => setTimeout(resolve, 10));
    expect(lists).toBeGreaterThanOrEqual(3);
    launching = false;
    await new Promise((resolve) => setTimeout(resolve, 400));
    const settled = lists;
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(lists).toBe(settled);
    transport.close();
  });

  // Seen in each of three headless launches of a published place: the first read reached Studio as it loaded and was
  // never answered, and the launch waited out its 5 s before it asked again.
  it('asks a launched Studio again beside a read it left unanswered, and an answer that comes late changes nothing', async () => {
    autoClock();
    const studio = new FakeStudio();
    const bridge = new BridgeService();
    const answer = studio.callTool.bind(studio);
    const late: Array<(reply: BuiltinToolResult) => void> = [];
    let launching = true;
    studio.callTool = async (name, args) => (name === 'get_studio_state' && late.length === 0
      ? new Promise<BuiltinToolResult>((resolve) => { late.push(resolve); })
      : answer(name, args));
    const transport = new NativeStudioTransport({
      bridge, connect: async () => studio, chunk: () => CHUNK, serverVersion: '3.0.3', pluginVariant: 'main', pollMs: 60_000,
      expecting: () => launching,
    });
    const started = Date.now();
    transport.start();
    while (bridge.getPublicInstances().length === 0 && Date.now() - started < 4_500) await new Promise((resolve) => setTimeout(resolve, 10));
    expect(bridge.getPublicInstances()).toEqual([expect.objectContaining({ instanceId: 'anon:guid-1', role: 'edit' })]);
    launching = false;
    late[0]({ text: 'Place is not open', isError: true });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(bridge.getPublicInstances()).toHaveLength(1);
    transport.close();
  });

  it('polls at once after Luau that starts or ends a Server & Clients test, as the hub does it', async () => {
    const { bridge, transport, studio } = setup();
    studio.placeId = 99;
    transport.start();
    const until = async (test: () => boolean): Promise<void> => {
      const deadline = Date.now() + 30_000;
      while (!test()) {
        if (Date.now() > deadline) throw new Error('the peers did not change within 30 s of a 60 s poll');
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
    };
    const roles = () => bridge.getPublicInstances().map((peer) => peer.role).sort().join(',');
    await until(() => roles() === 'edit');
    studio.handler = (_endpoint, body) => {
      const starts = String((body as { code?: string }).code).includes('ExecuteMultiplayerTestAsync');
      studio.mode = starts ? 'Play' : 'Edit';
      studio.dataModels = starts ? ['Client', 'Server'] : ['Edit'];
      return { success: true };
    };
    await bridge.sendRequest('/api/execute-luau', { code: 'sts.ExecuteMultiplayerTestAsync(sts, 2)' }, 'place:99', 'edit');
    await until(() => roles() === 'client-1,edit,server');
    await bridge.sendRequest('/api/eval-runtime', { code: 'game:GetService("StudioTestService"):EndTest(1)' }, 'place:99', 'server');
    await until(() => roles() === 'edit');
    transport.close();
  });

  it('gives a Client of an unpublished place the Server id', async () => {
    const { bridge, transport, studio } = setup();
    studio.mode = 'Play';
    studio.dataModels = ['Client', 'Server'];
    await transport.tick();
    expect(bridge.getPublicInstances().map((peer) => `${peer.instanceId}/${peer.role}`).sort()).toEqual(['anon:guid-1/client-1', 'anon:guid-1/server']);
    transport.close();
  });

  it('refuses an endpoint the edition does not run', async () => {
    const { bridge, transport } = setup(new FakeStudio(), (endpoint) => endpoint === '/api/get-place-info');
    await transport.tick();
    expect(await bridge.sendRequest('/api/set-property', {}, 'anon:guid-1', 'edit'))
      .toEqual({ error: 'The read-only Tessel Inspector does not run /api/set-property.' });
    transport.close();
  });

  it('logs one line per stretch of failed identity reads, and keeps a registered session to its usual refresh pace', async () => {
    const studio = new FakeStudio();
    const logs: string[] = [];
    const bridge = new BridgeService();
    const transport = new NativeStudioTransport({
      bridge,
      connect: async () => studio,
      chunk: () => CHUNK,
      serverVersion: '3.0.3',
      pluginVariant: 'main',
      pollMs: 60_000,
      log: (line) => logs.push(line),
    });
    const realNow = Date.now;
    let clock = realNow();
    Date.now = () => clock;
    try {
      await transport.tick();
      expect(bridge.getPublicInstances()).toHaveLength(1);
      const answer = studio.callTool.bind(studio);
      let reachable = false;
      studio.callTool = async (name, args) => (!reachable && String(args.code ?? '').includes('__TesselPlaceId')
        ? (studio.calls.push({ name, args }), { text: 'Target is not reachable (ExecuteLuau.loadCode, DMN_ID_EDIT)', isError: true })
        : answer(name, args));
      const reads = () => studio.calls.filter((call) => String(call.args.code ?? '').includes('__TesselPlaceId')).length;
      const failed = () => logs.filter((line) => line.includes('could not be read')).length;
      const before = reads();
      clock += 16_000;
      await transport.tick();
      await transport.tick();
      await transport.tick();
      expect(reads()).toBe(before + 1);
      clock += 16_000;
      await transport.tick();
      expect(reads()).toBe(before + 2);
      expect(failed()).toBe(1);
      expect(bridge.getPublicInstances()).toHaveLength(1);
      reachable = true;
      clock += 16_000;
      await transport.tick();
      expect(logs.filter((line) => line.includes('read again after 2 failed reads'))).toHaveLength(1);
      studio.callTool = answer;
      reachable = false;
    } finally {
      Date.now = realNow;
      transport.close();
    }
  });

  it('keeps a running request when the list of Studios does not come, and drops the sessions once none runs', async () => {
    const { bridge, transport, studio } = setup();
    let closes = 0;
    studio.close = () => { closes += 1; };
    await transport.tick();
    const answer = studio.callTool.bind(studio);
    let release = (): void => undefined;
    const frozen = new Promise<void>((resolve) => { release = resolve; });
    let dispatched = false;
    studio.listStudios = async () => { throw new Error("Studio's MCP host did not answer within 10 s"); };
    studio.callTool = async (name, args) => {
      if (String(args.code ?? '').includes('rt.dispatch("')) {
        dispatched = true;
        await frozen;
      }
      return answer(name, args);
    };
    const running = bridge.sendRequest('/api/execute-luau', { code: 'return 1' }, 'anon:guid-1', 'edit');
    while (!dispatched) await new Promise((resolve) => setTimeout(resolve, 5));
    await transport.tick();
    expect(bridge.getPublicInstances()).toHaveLength(1);
    expect(closes).toBe(0);
    release();
    expect(await running).toEqual({ success: true });

    await transport.tick();
    expect(bridge.getPublicInstances()).toHaveLength(0);
    expect(closes).toBe(1);
    transport.close();
  });

  // A test window that closed left its read unanswered for 10 s: the bridge then dropped every Studio, and the next
  // multiplayer_start failed with "instance_id is not connected" (3 of 13 starts in ten days).
  it('waits for no Studio that does not answer: the others register, and none of them is dropped', async () => {
    autoClock();
    const { bridge, transport, studio } = setup();
    let closes = 0;
    studio.close = () => { closes += 1; };
    studio.placeId = 7;
    await transport.tick();
    const answer = studio.callTool.bind(studio);
    let fail: (error: Error) => void = () => undefined;
    let asked = 0;
    const open = ['studio-a', 'closing'];
    studio.listStudios = async () => open.map((id) => ({ id }));
    studio.callTool = async (name, args) => {
      if (args.studio_id === 'closing') {
        asked += 1;
        return new Promise((_resolve, reject) => { fail = reject; });
      }
      if (args.studio_id === 'studio-b' && String(args.code ?? '').includes('__TesselPlaceId')) {
        return { text: JSON.stringify({ placeId: 8, name: 'Other', running: false }), isError: false };
      }
      return answer(name, args);
    };
    const began = Date.now();
    await transport.tick();
    open.push('studio-b');
    await transport.tick();
    expect(Date.now() - began).toBeLessThan(2_000);
    expect(bridge.getPublicInstances().map((peer) => peer.instanceId).sort()).toEqual(['place:7', 'place:8']);
    // Its first read still waits, so no poll sends it another.
    expect(asked).toBe(1);
    open.splice(1, 1);
    await transport.tick();
    fail(new Error("Studio's get_studio_state did not answer within 10 s"));
    await transport.tick();
    expect(bridge.getPublicInstances().map((peer) => peer.instanceId).sort()).toEqual(['place:7', 'place:8']);
    expect(closes).toBe(0);
    transport.close();
  });

  // Each window of a Server & Clients test is a Studio of its own that lists both DataModels and reaches one. In a place
  // that was never published only the server can read the place's id: every such test failed after 90 s with no client.
  it('gives the client window of an unpublished place the id of the one test server that has no client', async () => {
    const { bridge, transport, studio } = setup();
    await transport.tick();
    const answer = studio.callTool.bind(studio);
    const reads: Record<string, string> = { srv: 'Server', cli: 'Client' };
    const open = ['studio-a', 'srv', 'cli'];
    studio.listStudios = async () => open.map((id) => ({ id }));
    studio.callTool = async (name, args) => {
      const own = reads[String(args.studio_id)];
      if (own === undefined) return answer(name, args);
      if (name === 'get_studio_state') return { text: '- Current Studio Mode: Play\n- Available DataModels: Client, Server', isError: false };
      if (args.datamodel_type !== own) return { text: 'Target is not reachable', isError: true };
      return { text: JSON.stringify({ placeId: 0, name: 'Game', running: true, ...(own === 'Server' ? { anon: 'guid-1' } : {}) }), isError: false };
    };
    await transport.tick();
    await transport.tick();
    expect(bridge.getPublicInstances().map((peer) => `${peer.instanceId}/${peer.role}`).sort()).toEqual(['anon:guid-1/client-1', 'anon:guid-1/edit', 'anon:guid-1/server']);
    transport.close();
  });

  // A test window lists the DataModels it does not reach, and took 1 to 3 s to say so of each: read one after the other,
  // the window's own registered 4 to 6 s after it had opened (2026-12-22).
  it('waits for no DataModel that a window cannot reach, and registers the client of an unpublished place after its server', async () => {
    autoClock();
    const { bridge, transport, studio } = setup();
    studio.mode = 'Play';
    studio.dataModels = ['Client', 'Server'];
    studio.editDuringPlay = true;
    const answer = studio.callTool.bind(studio);
    studio.callTool = async (name, args) => {
      if (args.datamodel_type === 'Edit') return new Promise(() => undefined);
      if (args.datamodel_type === 'Server') await new Promise((resolve) => setTimeout(resolve, 50));
      return answer(name, args);
    };
    await transport.tick();
    expect(bridge.getPublicInstances().map((peer) => `${peer.instanceId}/${peer.role}`).sort()).toEqual(['anon:guid-1/client-1', 'anon:guid-1/server']);
    transport.close();
  });

  it('keeps a Studio that is open but busy, and drops one whose place closed, with one log line for each', async () => {
    const studio = new FakeStudio();
    const logs: string[] = [];
    const bridge = new BridgeService();
    const transport = new NativeStudioTransport({
      bridge, connect: async () => studio, chunk: () => CHUNK, serverVersion: '3.0.3', pluginVariant: 'main', pollMs: 60_000, log: (line) => logs.push(line),
    });
    await transport.tick();
    const answer = studio.callTool.bind(studio);
    const count = (text: string) => logs.filter((line) => line.includes(text)).length;
    studio.callTool = async (name, args) => {
      if (name === 'get_studio_state') throw new Error("Studio's get_studio_state did not answer within 10 s");
      return answer(name, args);
    };
    for (let poll = 0; poll < 3; poll += 1) await transport.tick();
    expect(bridge.getPublicInstances()).toHaveLength(1);
    expect(count('did not answer within 10 s')).toBe(1);
    studio.callTool = answer;
    await transport.tick();

    studio.callTool = async (name, args) => (name === 'get_studio_state' ? { text: 'Place is not open', isError: true } : answer(name, args));
    for (let poll = 0; poll < 3; poll += 1) await transport.tick();
    expect(bridge.getPublicInstances()).toHaveLength(0);
    expect(count('Place is not open')).toBe(1);

    studio.callTool = answer;
    await transport.tick();
    expect(bridge.getPublicInstances()).toHaveLength(1);
    transport.close();
  });

  it('says what an unreachable Edit DataModel means for the code it ran, and leaves the other DataModels alone', async () => {
    const { bridge, transport, studio } = setup();
    studio.placeId = 99;
    await transport.tick();
    const answer = studio.callTool.bind(studio);
    const unreachable = 'Network action ExecuteLuau.runCode sent to DMN_ID_EDIT failed - Target is not reachable (ExecuteLuau.runCode, DMN_ID_EDIT).';
    studio.callTool = async (name, args) => (String(args.code ?? '').includes('rt.dispatch("')
      ? { text: unreachable, isError: true }
      : answer(name, args));
    const edit = bridge.sendRequest('/api/execute-luau', {}, 'place:99', 'edit');
    await expect(edit).rejects.toThrow(/Target is not reachable[\s\S]*may have run[\s\S]*task\.wait\(\)/);

    await bridge.sendRequest('/api/start-playtest', { mode: 'play' }, 'place:99', 'edit');
    await transport.tick();
    const server = bridge.sendRequest('/api/eval-runtime', {}, 'place:99', 'server');
    await expect(server).rejects.toThrow(/Target is not reachable/);
    await expect(server).rejects.not.toThrow(/may have run/);
    transport.close();
  });

  it('drops every session when the built-in MCP cannot be reached', async () => {
    const studio = new FakeStudio();
    let reachable = true;
    const bridge = new BridgeService();
    const transport = new NativeStudioTransport({
      bridge,
      connect: async () => {
        if (!reachable) throw new Error('nothing listens');
        return studio;
      },
      chunk: () => CHUNK,
      serverVersion: '3.0.3',
      pluginVariant: 'main',
      pollMs: 60_000,
    });
    await transport.tick();
    expect(bridge.getPublicInstances()).toHaveLength(1);
    studio.listStudios = async () => { throw new Error('socket closed'); };
    reachable = false;
    await transport.tick();
    expect(bridge.getPublicInstances()).toHaveLength(0);
    transport.close();
  });
});
