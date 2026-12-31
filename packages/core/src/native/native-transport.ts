import type { RegisterInstanceInput, RegisterInstanceResult, SettlementDisposition } from '../bridge-service.js';
import type { StudioQueuedRequest, StudioTransportQueue } from '../studio-transport.js';
import type { BuiltinClient, BuiltinStudio, BuiltinToolResult } from './builtin-client.js';
import { INSPECTOR_ENDPOINTS } from './inspector-endpoints.js';
import { fullReply, packProbeLuau, readPackProbe, REPLY_LUAU, type ReplyPacking } from './native-reply.js';
import type { RuntimeChunk, RuntimeLazyModule } from './runtime-chunk.js';

/**
 * The bridge's only way into Studio: Studio's built-in MCP. There is no Studio
 * plugin. Each poll lists the open Studios and the DataModels each one has
 * (Edit, Server, Client), and registers every DataModel with the bridge as the
 * plugin's `/ready` did, one physical session each. Each request the bridge
 * queues for a session runs as Luau in that DataModel through `execute_luau`:
 * the runtime chunk, sent once per DataModel, answers it with the handler the
 * plugin used to run.
 *
 * What keeps a call short:
 * - While a run is using Studio, a DataModel gets the chunk when it registers,
 *   not when its first request comes, so the first call into a new Play test
 *   does not wait for it.
 * - The same first call checks the DataModel's `EncodingService`, and a long
 *   answer then comes back packed, a few parts at a time (native-reply.ts).
 * - A Play test opens and closes DataModels between polls. After a request
 *   that starts or ends one, the poll runs at once and then quickly until the
 *   DataModels have changed, so the new peers register in a fraction of a
 *   second, not at the next 1.5 s poll. The poll is as quick while a launch
 *   waits for its Studio, and a read that Studio left unanswered as it loaded
 *   is then asked again beside the first.
 * - The Studios are read side by side, and a poll waits for none that does not
 *   answer (a test window that is closing, a Studio busy with heavy code).
 *
 * While a Play test runs, a Studio since 2026-12-16 still runs Luau in the Edit
 * DataModel, and its state says so; an older one does not. The Edit session stays
 * registered either way: its requests run where Studio reaches Edit, and are
 * answered with that reason where it does not. The play controls are this
 * transport's own, through the built-in `start_stop_play`.
 */

export type DataModelType = 'Edit' | 'Server' | 'Client';

export interface NativeBridge extends StudioTransportQueue {
  registerInstance(input: RegisterInstanceInput): RegisterInstanceResult;
  unregisterInstance(pluginSessionId: string): void;
  resolveRequest(requestId: string, response: unknown): SettlementDisposition;
  rejectRequest(requestId: string, error: unknown): SettlementDisposition;
  takeImportPayload(id: string): string | undefined;
}

export interface NativeTransportOptions {
  bridge: NativeBridge;
  connect: () => Promise<BuiltinClient>;
  chunk: () => RuntimeChunk;
  serverVersion: string;
  pluginVariant: string;
  /** Whether this edition may run an endpoint; the inspector edition runs only its read-only list. */
  allowEndpoint?: (endpoint: string) => boolean;
  pollMs?: number;
  /** Whether a launch waits for its Studio's first session: the poll is quick while it says so. */
  expecting?: () => boolean;
  log?: (line: string) => void;
}

const DEFAULT_POLL_MS = 1_500;
/** The poll while Studio is opening or closing a test's DataModels. */
const FAST_POLL_MS = 150;
/** How long the poll stays quick after a request that starts or ends a test, and after the DataModels it was waiting for changed. */
const FAST_WINDOW_MS = 20_000;
const FAST_SETTLE_MS = 2_500;
/** A DataModel that registers this soon after a request gets the runtime at once: a run is using Studio. */
const WARM_AFTER_REQUEST_MS = 10 * 60_000;
/** The endpoints that open or close DataModels, and the calls that do it in Luau, as the hub's multiplayer tools do. */
const TEST_LIFECYCLE = /^\/api\/(?:start-playtest|stop-playtest|multiplayer-test-(?:start|end|add-players|leave-client))$/;
const TEST_LIFECYCLE_LUAU = /\b(?:ExecuteMultiplayerTestAsync|EndTest|AddPlayers|LeaveTest)\b/;
/** How long a poll waits for its Studios. A slower one is read on, beside the next polls. */
const POLL_WAIT_MS = 500;
/** Studio's state once the place of a window closed: the window itself may stay, or take seconds to go. */
const PLACE_CLOSED = /^Place is not open/;
const IDENTITY_REFRESH_MS = 15_000;
const QUICK_TIMEOUT_MS = 10_000;
/** The same for a Studio with no session yet: a read that reaches a window as it loads can stay unanswered for good. */
const LOADING_TIMEOUT_MS = 5_000;
/** How long a launch waits for such a read before it sends another one beside it. */
const LOADING_RETRY_MS = 750;
/** One of the two calls that close a headless place: its save, then its close. */
const HEADLESS_CALL_TIMEOUT_MS = 45_000;
/** The statuses of Studio's `save_place` after which closing the place loses nothing. */
const SAVED_STATUS = /\b(Saved|NotNeeded)\b/;
const BOOT_TIMEOUT_MS = 120_000;
/** A request's own deadline is the bridge's; this only bounds a call the built-in never answers. */
const CALL_TIMEOUT_MS = 300_000;
/** Studio's text when a DataModel stops taking calls; in Edit the known cause is code that froze Studio. */
const TARGET_UNREACHABLE = /Target is not reachable/;
const EDIT_FROZEN_HINT = 'Studio stopped answering in Edit, most often because the code was too heavy and froze it. The code may have run: read the target back before you run it again, and split a long scan or loop with task.wait() or a narrower root.';
/**
 * A change at Edit during a Play test, in a Studio that still reaches Edit then: the running test keeps the place it
 * started from.
 */
export const EDIT_CHANGE_DURING_PLAY = 'A Play test runs, so Tessel changes nothing in the Edit DataModel: the running test would not see the change. Stop the playtest first, then call again; to change the live game meanwhile, use eval_server_runtime or eval_client_runtime.';
const RAN_IN_EDIT_DURING_PLAY = 'Code executed in the Edit DataModel while a playtest runs: the running test does not see what it changed.';
/**
 * What still runs at Edit during a Play test: the inspector's list, which is every endpoint a read tool sends and
 * Luau, and what the `animation` tool reads there. Its verify runs in the playtest and reads the model's rig at Edit.
 */
const EDIT_READS_DURING_PLAY: ReadonlySet<string> = new Set([
  ...INSPECTOR_ENDPOINTS,
  '/api/animation-read-rig',
  '/api/animation-read-meshes',
  '/api/animation-read-pieces',
  '/api/animation-rig-meshes',
  '/api/animation-publish-info',
  '/api/animation-read-back',
]);
/** The Edit capture during a Play test: CaptureService takes what Studio shows, which is the test. */
export const EDIT_NOT_SHOWN = 'Studio shows the playtest, not the Edit view, while a Play test runs, so Edit cannot be captured. Capture the client, or stop the playtest first.';
export const EDIT_UNREACHABLE = "Studio's built-in MCP cannot reach the Edit DataModel while a Play test runs. Stop the playtest first, then call again; to read or change the live game meanwhile, use eval_server_runtime or eval_client_runtime.";

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);
const errorText = (error: unknown): string => (error instanceof Error ? error.message : String(error));

export interface StudioState {
  mode: string;
  dataModels: DataModelType[];
  /** A Studio with no window ("- This is a headless session: the place has no window."). */
  headless: boolean;
}

/** The answer of `/api/headless-session` and `/api/close-headless-place` for a Studio that has a window. */
export const NOT_HEADLESS = 'This Studio is not a headless session: it has a window.';

/**
 * The answer of a capture in a headless Studio, of Edit or of a playtest's client. CaptureService never calls back
 * there (it waited 10 s for nothing, then blamed a minimized window), while Studio's built-in `screen_capture` takes
 * the frame.
 */
export const HEADLESS_NO_CAPTURE = 'A headless Studio has no window, so this capture does not run in it. Studio\'s built-in MCP takes the frame: call its screen_capture.';

/** The line of a Play test's state in a Studio whose `execute_luau` still reaches Edit; the list of DataModels leaves Edit out. */
const EDIT_DURING_PLAY = /Edit is also available during this playtest/;
const HEADLESS_NO_CAPTURE_ENDPOINTS: ReadonlySet<string> = new Set(['/api/capture-screenshot', '/api/capture-begin']);

/** The mode and DataModels of `get_studio_state`'s text ("- Current Studio Mode: Play", "- Available DataModels: Client, Server"). */
export function parseStudioState(text: string): StudioState | undefined {
  const mode = /Current Studio Mode:\s*([A-Za-z]+)/.exec(text)?.[1];
  const listed = /Available DataModels:\s*([^\r\n]*)/.exec(text)?.[1];
  if (mode === undefined || listed === undefined) return undefined;
  const dataModels = listed
    .split(',')
    .map((name) => name.trim())
    .filter((name): name is DataModelType => name === 'Edit' || name === 'Server' || name === 'Client');
  if (EDIT_DURING_PLAY.test(text) && !dataModels.includes('Edit')) dataModels.unshift('Edit');
  return { mode, dataModels, headless: /This is a headless session/.test(text) };
}

/** A Luau long-bracket literal of `text` whose closing bracket the text never holds. */
export function longString(text: string): string {
  let level = 0;
  while (text.includes(`]${'='.repeat(level)}]`)) level += 1;
  const equals = '='.repeat(level);
  // A newline right after the opening bracket is dropped by Luau; JSON never starts with one, but a newline keeps that true for any text.
  return `[${equals}[\n${text}]${equals}]`;
}

const BOOT_MARKER = '__tesselBoot';
const NEED_MARKER = '__tesselNeed';

export interface DispatchOptions {
  /** How this DataModel packs a long answer, once the bridge has checked it can. */
  packing?: ReplyPacking;
  /** The lazy modules the endpoint's handler requires; the call answers which one is missing before it runs anything. */
  needs?: readonly string[];
}

/** The Luau that runs one request through the booted runtime, or answers that it needs the chunk, or a lazy module, first. */
export function dispatchLuau(version: string, endpoint: string, data: unknown, options: DispatchOptions = {}): string {
  if (!/^\/api\/[\w-]+$/.test(endpoint)) throw new Error(`not a bridge endpoint: ${endpoint}`);
  if (!/^[0-9a-f]{16}$/.test(version)) throw new Error(`not a runtime version: ${version}`);
  const needs = options.needs ?? [];
  for (const path of needs) if (!/^[\w./@-]+$/.test(path)) throw new Error(`not a runtime module: ${path}`);
  const body = JSON.stringify(data === undefined || data === null ? {} : data);
  const packing = options.packing === undefined ? 'nil' : `"${options.packing}"`;
  return [
    REPLY_LUAU,
    'local rt = _G.__TesselRuntime',
    `if rt == nil or rt.version ~= "${version}" then return '{"${BOOT_MARKER}":true}' end`,
    ...needs.map((path) => `if not rt.has("${path}") then return '{"${NEED_MARKER}":"${path}"}' end`),
    // The handlers read it to pack what they send themselves, such as a screenshot's pixels.
    `rt.packing = ${packing}`,
    `return __tessel_reply(rt.dispatch("${endpoint}", ${longString(body)}), ${packing})`,
  ].join('\n');
}

/** The handler's answer from the built-in's text: the JSON the chunk returned, which the built-in may quote again. */
export function parseAnswer(text: string): unknown {
  let value: unknown = text.trim();
  for (let depth = 0; depth < 2 && typeof value === 'string'; depth += 1) {
    try {
      value = JSON.parse(value);
    } catch {
      return undefined;
    }
  }
  if (Array.isArray(value) && value.length === 0) return {};
  return typeof value === 'string' ? undefined : value;
}

export const isBootReply = (text: string): boolean => {
  // The marker is a short text; a megabyte answer is not parsed twice to find that it is not one.
  if (text.length > 200) return false;
  const value = parseAnswer(text);
  return isRecord(value) && value[BOOT_MARKER] === true;
};

/** The lazy module a dispatch answered it needs first, or undefined. */
export const neededModule = (text: string): string | undefined => {
  if (text.length > 400) return undefined;
  const value = parseAnswer(text);
  return isRecord(value) && typeof value[NEED_MARKER] === 'string' ? value[NEED_MARKER] : undefined;
};

/**
 * The DataModel's place identity. In Edit it also gives an unpublished place
 * its `__TesselPlaceId`, which travels with the .rbxl, as the plugin did.
 */
export function identityLuau(createAnon: boolean): string {
  return [
    'local HttpService = game:GetService("HttpService")',
    'local anon = nil',
    'local ok, storage = pcall(function() return game:GetService("ServerStorage") end)',
    'if ok and storage then',
    '\tanon = storage:GetAttribute("__TesselPlaceId")',
    // A place Broger saw first keeps the id it gave it.
    '\tif type(anon) ~= "string" or anon == "" then',
    '\t\tanon = storage:GetAttribute("__BrogerPlaceId")',
    ...(createAnon ? ['\t\tif type(anon) == "string" and anon ~= "" then storage:SetAttribute("__TesselPlaceId", anon) end'] : []),
    '\tend',
    ...(createAnon
      ? [
        '\tif game.PlaceId == 0 and (type(anon) ~= "string" or anon == "") then',
        '\t\tanon = HttpService:GenerateGUID(false)',
        '\t\tstorage:SetAttribute("__TesselPlaceId", anon)',
        '\tend',
      ]
      : []),
    'end',
    'if type(anon) ~= "string" or anon == "" then anon = nil end',
    'return HttpService:JSONEncode({ placeId = game.PlaceId, name = game.Name, anon = anon, running = game:GetService("RunService"):IsRunning() })',
  ].join('\n');
}

/**
 * Gives an unpublished place a new `__TesselPlaceId`: a copy of a place file carries the id saved in it, and two
 * open Studios cannot share one.
 */
export const NEW_ANON_LUAU = [
  '-- tessel-copy',
  'local storage = game:GetService("ServerStorage")',
  'storage:SetAttribute("__TesselPlaceId", game:GetService("HttpService"):GenerateGUID(false))',
  'return "{}"',
].join('\n');

export interface PlaceIdentity {
  placeId: number;
  name: string;
  anon?: string;
  running: boolean;
}

export function parseIdentity(text: string): PlaceIdentity | undefined {
  const value = parseAnswer(text);
  if (!isRecord(value) || typeof value.placeId !== 'number') return undefined;
  return {
    placeId: value.placeId,
    name: typeof value.name === 'string' ? value.name : '',
    ...(typeof value.anon === 'string' && value.anon !== '' ? { anon: value.anon } : {}),
    running: value.running === true,
  };
}

/**
 * The bridge's instance id of a place: `place:<PlaceId>` once published, else `anon:<guid>`. A headless Studio of a
 * published place is `headless:<PlaceId>`, so it and a Studio with a window on the same place are two instances.
 */
export function instanceIdOf(identity: PlaceIdentity, headless = false): string | undefined {
  if (identity.placeId > 0) return `${headless ? 'headless' : 'place'}:${Math.trunc(identity.placeId)}`;
  return identity.anon === undefined ? undefined : `anon:${identity.anon}`;
}

const roleOf = (type: DataModelType): string => (type === 'Edit' ? 'edit' : type === 'Server' ? 'server' : 'client');

interface DataModelSession {
  studioId: string;
  type: DataModelType;
  sessionId: string;
  claimOwner: string;
  instanceId: string;
  identity: PlaceIdentity;
  identityAt: number;
  boot?: Promise<void>;
  bootedVersion?: string;
  /** The boot that finished: a request that finds no runtime after it boots again. */
  bootSettled?: Promise<void>;
  /** The check of this DataModel's EncodingService, once: `packing` holds what it proved. */
  probe?: Promise<void>;
  packing?: ReplyPacking;
  /** Lazy modules being sent, or sent, to this DataModel, by path. */
  provided: Map<string, Promise<void>>;
}

interface StudioRecord {
  id: string;
  name?: string;
  file?: string;
  state: StudioState;
  lastPlayStartAt?: number;
  lastPlayModeError?: string;
}

export class NativeStudioTransport {
  private readonly sessions = new Map<string, DataModelSession>();
  private readonly studios = new Map<string, StudioRecord>();
  /** The Studios of the last list. */
  private open: ReadonlySet<string> = new Set();
  private client: BuiltinClient | undefined;
  private connecting: Promise<BuiltinClient> | undefined;
  private timer: NodeJS.Timeout | undefined;
  private started = false;
  private ticking = false;
  /** A poll was asked for while one ran: another follows it at once. */
  private tickAgain = false;
  /** The poll is quick until this time. */
  private fastUntil = 0;
  /** The DataModels as they were when the quick poll was asked for; it ends soon after they differ. */
  private fastFrom: string | undefined;
  private lastRequestAt = 0;
  /** Requests Studio is running now. */
  private running = 0;
  private closed = false;
  private epoch = 0;
  private lastProblem: string | undefined;
  /**
   * Failed reads in a row, by `studioId/type`, or `studioId/state`: a DataModel the built-in lists but cannot
   * reach (a test window, a play session that closes) and a Studio with no place fail every poll, so only the
   * first is logged.
   */
  private readonly readFailures = new Map<string, number>();
  /** The headless Studios whose place is closing for a request: a poll keeps their sessions until that request is answered. */
  private readonly closing = new Set<string>();
  /** When each read that waits for Studio was sent, by the same key: a later poll sends none of them again, but for a launch (`read`). */
  private readonly reading = new Map<string, number>();
  /** The number of the last read sent, and of the newest one answered by key: an older answer that comes after it is old news. */
  private reads = 0;
  private readonly answered = new Map<string, number>();
  private readonly unsubscribe: () => void;

  constructor(private readonly options: NativeTransportOptions) {
    this.unsubscribe = options.bridge.onRequestAvailable((physicalSessionId) => {
      const session = this.sessions.get(physicalSessionId);
      if (session) this.pump(session);
    });
  }

  start(): void {
    if (this.started || this.closed) return;
    this.started = true;
    void this.poll();
  }

  /** One poll, then the next one: after the quick delay while a test's DataModels are changing, else the usual one. */
  private async poll(): Promise<void> {
    clearTimeout(this.timer);
    this.timer = undefined;
    await this.tick();
    if (this.closed || !this.started) return;
    if (this.tickAgain) {
      this.tickAgain = false;
      void this.poll();
      return;
    }
    const fast = Date.now() < this.fastUntil || this.launching;
    this.timer = setTimeout(() => void this.poll(), fast ? Math.min(FAST_POLL_MS, this.options.pollMs ?? DEFAULT_POLL_MS) : this.options.pollMs ?? DEFAULT_POLL_MS);
    this.timer.unref();
  }

  private get launching(): boolean {
    return this.options.expecting?.() === true;
  }

  /** The DataModels of every Studio, as one text to compare. */
  private shape(): string {
    return [...this.studios.values()].map((studio) => `${studio.id}:${studio.state.mode}:${studio.state.dataModels.join(',')}`).sort().join('|');
  }

  /**
   * A request just started or ended a test: poll now, and quickly until the
   * DataModels have changed and settled. Without it the new peers register
   * at the next usual poll, up to 1.5 s after Studio opened them.
   */
  private expectDataModelChange(): void {
    if (this.closed || !this.started) return;
    this.fastFrom = this.shape();
    this.fastUntil = Date.now() + FAST_WINDOW_MS;
    if (this.ticking) {
      this.tickAgain = true;
      return;
    }
    void this.poll();
  }

  close(): void {
    this.closed = true;
    clearTimeout(this.timer);
    this.timer = undefined;
    this.unsubscribe();
    for (const session of [...this.sessions.values()]) this.drop(session);
    this.client?.close();
    this.client = undefined;
  }

  /** Why the last poll reached no Studio, or undefined once one answered; /health reports it. */
  get studioProblem(): string | undefined {
    return this.lastProblem;
  }

  get sessionCount(): number {
    return this.sessions.size;
  }

  /** One poll: the open Studios, their DataModels, and each DataModel's registration. Never two at once. */
  async tick(): Promise<void> {
    if (this.ticking || this.closed) return;
    this.ticking = true;
    try {
      const client = await this.ensureClient();
      const studios = await client.listStudios({ timeoutMs: QUICK_TIMEOUT_MS });
      const open = new Set(studios.map((studio) => studio.id));
      for (const session of [...this.sessions.values()]) {
        if (!open.has(session.studioId)) this.drop(session);
      }
      for (const id of [...this.studios.keys()]) if (!open.has(id)) this.studios.delete(id);
      for (const reads of [this.readFailures, this.answered]) {
        for (const key of [...reads.keys()]) if (!open.has(key.slice(0, key.lastIndexOf('/')))) reads.delete(key);
      }
      this.open = open;
      await this.withinPollWait(studios.map((studio) => this.refreshStudio(client, studio)));
      this.problem(undefined);
      if (this.fastFrom !== undefined && this.shape() !== this.fastFrom) {
        // Changed: a multi-client test may still be opening windows, so the quick poll goes on a little.
        this.fastFrom = undefined;
        this.fastUntil = Math.min(this.fastUntil, Date.now() + FAST_SETTLE_MS);
      }
    } catch (error) {
      // Heavy code in a running request keeps Studio from answering the poll. Dropping the link here would fail that
      // request. A link that really closed has failed its requests by itself, so a later poll finds none running.
      if (this.running > 0) {
        this.options.log?.(`[studio-native] a poll failed while ${this.running} request(s) run, so the sessions stay: ${errorText(error).slice(0, 200)}`);
        return;
      }
      this.problem(errorText(error));
      this.client?.close();
      this.client = undefined;
      for (const session of [...this.sessions.values()]) this.drop(session);
      this.studios.clear();
      this.open = new Set();
      this.readFailures.clear();
    } finally {
      this.ticking = false;
    }
  }

  private async ensureClient(): Promise<BuiltinClient> {
    if (this.client !== undefined) return this.client;
    this.connecting ??= this.options.connect().finally(() => {
      this.connecting = undefined;
    });
    this.client = await this.connecting;
    return this.client;
  }

  private problem(message: string | undefined): void {
    if (message === this.lastProblem) return;
    this.lastProblem = message;
    if (message !== undefined) this.options.log?.(`[studio-native] Studio is not reachable through its built-in MCP: ${message}`);
  }

  /** Waits for the reads of one poll, but not for one that Studio leaves unanswered. */
  private async withinPollWait(reads: Promise<void>[]): Promise<void> {
    let timer: NodeJS.Timeout | undefined;
    const all = Promise.all(reads.map((read) => read.catch((error: unknown) => {
      this.options.log?.(`[studio-native] a Studio's poll failed: ${errorText(error).slice(0, 300)}`);
    })));
    await Promise.race([all, new Promise<void>((resolve) => { timer = setTimeout(resolve, POLL_WAIT_MS); })]);
    clearTimeout(timer);
  }

  /**
   * One short read of a Studio, with a call that failed as an answer that failed: what it means is that Studio's
   * alone. Undefined while the same read of an earlier poll still waits, and once the Studio is gone. While a launch
   * waits, a Studio with no session yet is asked again beside a read it holds: one that reached it as it loaded may
   * never be answered.
   */
  private async read(client: BuiltinClient, key: string, studioId: string, tool: string, args: Record<string, unknown>): Promise<BuiltinToolResult | undefined> {
    const registered = [...this.sessions.values()].some((session) => session.studioId === studioId);
    const sentAt = this.reading.get(key);
    if (sentAt !== undefined && (registered || !this.launching || Date.now() - sentAt < LOADING_RETRY_MS)) return undefined;
    this.reading.set(key, Date.now());
    const id = ++this.reads;
    const answer = await client.callTool(tool, { studio_id: studioId, ...args }, { timeoutMs: registered ? QUICK_TIMEOUT_MS : LOADING_TIMEOUT_MS })
      .catch((error: unknown) => ({ text: errorText(error), isError: true }))
      .finally(() => this.reading.delete(key));
    if (this.closed || !this.open.has(studioId) || (this.answered.get(key) ?? 0) > id) return undefined;
    this.answered.set(key, id);
    return answer;
  }

  private async refreshStudio(client: BuiltinClient, studio: BuiltinStudio): Promise<void> {
    const key = `${studio.id}/state`;
    const stateText = await this.read(client, key, studio.id, 'get_studio_state', {});
    if (stateText === undefined) return;
    const state = parseStudioState(stateText.text);
    if (stateText.isError || state === undefined) {
      const failures = this.readFailures.get(key) ?? 0;
      this.readFailures.set(key, failures + 1);
      if (failures === 0) this.options.log?.(`[studio-native] ${studio.id}: get_studio_state gave no mode: ${stateText.text.slice(0, 200)}`);
      // Any other failure keeps its sessions: Studio lists it, so it is open, and a call waits for it as it would.
      if (PLACE_CLOSED.test(stateText.text)) {
        for (const session of [...this.sessions.values()]) if (session.studioId === studio.id) this.drop(session);
        this.studios.delete(studio.id);
      }
      return;
    }
    this.readFailures.delete(key);
    const record = this.studios.get(studio.id) ?? { id: studio.id, state };
    record.state = state;
    if (studio.name !== undefined) record.name = studio.name;
    record.file = studio.file;
    this.studios.set(studio.id, record);

    const present = new Set(state.dataModels);
    for (const session of [...this.sessions.values()]) {
      if (session.studioId !== studio.id) continue;
      // Edit stays registered through a Play test, which the built-in cannot see past.
      const keep = present.has(session.type) || (session.type === 'Edit' && state.mode !== 'Edit');
      if (!keep) this.drop(session);
    }
    // Side by side: a test window lists DataModels it does not reach, and takes seconds to say so of each.
    const server = present.has('Server') ? this.refreshDataModel(client, studio.id, 'Server') : undefined;
    await Promise.all([
      server,
      present.has('Edit') ? this.refreshDataModel(client, studio.id, 'Edit') : undefined,
      present.has('Client') ? this.refreshDataModel(client, studio.id, 'Client', server) : undefined,
    ]);
  }

  /**
   * The id for the client window of a Server & Clients test in an unpublished place, which only the test's server can
   * read: that of the one Studio that runs a server alone. With two such tests at once nothing says which is this one's.
   */
  private testServerId(studioId: string): string | undefined {
    if (!this.readFailures.has(`${studioId}/Server`)) return undefined;
    const servers = [...this.sessions.values()].filter((session) => session.type === 'Server' && this.sessionOf(session.studioId, 'Client') === undefined);
    return servers.length === 1 ? servers[0].instanceId : undefined;
  }

  private sessionOf(studioId: string, type: DataModelType): DataModelSession | undefined {
    for (const session of this.sessions.values()) {
      if (session.studioId === studioId && session.type === type) return session;
    }
    return undefined;
  }

  /** `server` is the Server's refresh of the same poll: a Client of an unpublished place takes the Server's id. */
  private async refreshDataModel(client: BuiltinClient, studioId: string, type: DataModelType, server?: Promise<void>): Promise<void> {
    const existing = this.sessionOf(studioId, type);
    const now = Date.now();
    // The bridge can forget a Studio that stays open, as a close that did not end it does: the session it had is registered again.
    const known = existing !== undefined && this.options.bridge.updateInstanceActivity(existing.sessionId);
    if (known && now - existing.identityAt < IDENTITY_REFRESH_MS) return;
    const key = `${studioId}/${type}`;
    const answer = await this.read(client, key, studioId, 'execute_luau', { datamodel_type: type, code: identityLuau(type === 'Edit') });
    if (answer === undefined) return;
    const identity = answer.isError ? undefined : parseIdentity(answer.text);
    if (identity !== undefined && instanceIdOf(identity) === undefined) await server;
    // A slow answer can come after the DataModel, or its session, went.
    if (this.studios.get(studioId)?.state.dataModels.includes(type) !== true || this.sessionOf(studioId, type) !== existing) return;
    const failures = this.readFailures.get(key) ?? 0;
    if (identity === undefined) {
      if (failures === 0) this.options.log?.(`[studio-native] ${key}: the place identity could not be read: ${answer.text.slice(0, 200)}`);
      this.readFailures.set(key, failures + 1);
      // A registered session keeps its usual refresh pace instead of a read on every poll.
      if (existing !== undefined) existing.identityAt = now;
      return;
    }
    if (failures > 0) {
      this.readFailures.delete(key);
      this.options.log?.(`[studio-native] ${key}: the place identity was read again after ${failures} failed reads.`);
    }
    const headless = this.studios.get(studioId)?.state.headless === true;
    const instanceId = instanceIdOf(identity, headless) ?? this.sessionOf(studioId, 'Server')?.instanceId ?? this.sessionOf(studioId, 'Edit')?.instanceId
      ?? (type === 'Client' ? this.testServerId(studioId) : undefined);
    if (instanceId === undefined) return;

    if (known && existing.instanceId === instanceId) {
      existing.identity = identity;
      existing.identityAt = now;
      return;
    }

    const sessionId = existing?.sessionId ?? `native:${studioId}:${type}:${++this.epoch}`;
    const result = this.options.bridge.registerInstance({
      pluginSessionId: sessionId,
      physicalSessionId: sessionId,
      instanceId,
      role: roleOf(type),
      placeId: identity.placeId,
      placeName: identity.name,
      dataModelName: identity.name,
      isRunning: identity.running,
      pluginVersion: this.options.serverVersion,
      pluginVariant: this.options.pluginVariant,
      serverVersion: this.options.serverVersion,
      headless,
    });
    if (!result.ok) {
      this.options.log?.(`[studio-native] ${studioId}/${type}: ${result.error.message}`);
      // A headless Studio of a copied file: the next poll registers it under the id it gets here.
      const taken = [...this.sessions.values()].some((other) => other.studioId !== studioId && other.type === 'Edit' && other.instanceId === instanceId);
      if (headless && type === 'Edit' && identity.placeId === 0 && taken) {
        const renamed = await this.read(client, key, studioId, 'execute_luau', { datamodel_type: type, code: NEW_ANON_LUAU });
        if (renamed?.isError === true) this.options.log?.(`[studio-native] ${key}: the copied place kept its id: ${renamed.text.slice(0, 200)}`);
      }
      return;
    }
    const session: DataModelSession = existing ?? {
      studioId,
      type,
      sessionId,
      claimOwner: `native:${sessionId}`,
      instanceId: result.instanceId,
      identity,
      identityAt: now,
      provided: new Map(),
    };
    session.instanceId = result.instanceId;
    session.identity = identity;
    session.identityAt = now;
    if (!known) {
      this.sessions.set(sessionId, session);
      this.options.bridge.setDeliveryActive(sessionId, session.claimOwner, true);
      this.options.log?.(`[studio-peer] ${result.instanceId}/${result.assignedRole} registered (Studio ${studioId}, ${type} DataModel, built-in MCP)`);
      // A run is using Studio: this DataModel gets the runtime now, while the model is still reading its last answer.
      if (now - this.lastRequestAt < WARM_AFTER_REQUEST_MS) void this.warm(client, session);
    }
    this.pump(session);
  }

  private runIn(client: BuiltinClient, session: DataModelSession): (code: string, timeoutMs?: number) => Promise<string> {
    return async (code, timeoutMs = CALL_TIMEOUT_MS) => {
      const answer = await client.callTool('execute_luau', { studio_id: session.studioId, datamodel_type: session.type, code }, { timeoutMs });
      if (answer.isError) {
        const hint = session.type === 'Edit' && TARGET_UNREACHABLE.test(answer.text) ? ` ${EDIT_FROZEN_HINT}` : '';
        throw new Error(`Studio's execute_luau failed in the ${session.type} DataModel: ${answer.text.slice(0, 2000)}${hint}`);
      }
      return answer.text;
    };
  }

  /**
   * One short call that says whether the DataModel holds the runtime and which
   * packing its EncodingService gives the bridge, then the chunk when it does
   * not hold it. Run once per DataModel; a failure leaves the DataModel as a
   * request finds it today (plain answers, the chunk on the first request).
   */
  private probe(client: BuiltinClient, session: DataModelSession, chunk: RuntimeChunk): Promise<void> {
    if (session.probe !== undefined) return session.probe;
    session.probe = (async () => {
      const run = this.runIn(client, session);
      const probe = readPackProbe(await run(packProbeLuau(chunk.version), QUICK_TIMEOUT_MS));
      session.packing = probe.packing;
      if (!probe.booted) await this.boot(session, chunk, run);
    })().catch((error: unknown) => {
      // Tried again by the next request, which fails by itself when Studio does not answer.
      session.probe = undefined;
      this.options.log?.(`[studio-native] ${session.studioId}/${session.type}: the runtime was not loaded ahead of its first request: ${errorText(error).slice(0, 300)}`);
    });
    return session.probe;
  }

  private async warm(client: BuiltinClient, session: DataModelSession): Promise<void> {
    try {
      await this.probe(client, session, this.options.chunk());
    } catch (error) {
      // The chunk file is missing: the first request says so.
      this.options.log?.(`[studio-native] ${session.studioId}/${session.type}: ${errorText(error).slice(0, 300)}`);
    }
  }

  private drop(session: DataModelSession): void {
    if (this.sessions.get(session.sessionId) !== session || (this.closing.has(session.studioId) && !this.closed)) return;
    this.sessions.delete(session.sessionId);
    this.options.bridge.setDeliveryActive(session.sessionId, session.claimOwner, false);
    this.options.bridge.releaseDeliveryClaims(session.claimOwner);
    this.options.bridge.unregisterInstance(session.sessionId);
  }

  private pump(session: DataModelSession): void {
    for (;;) {
      if (this.sessions.get(session.sessionId) !== session) return;
      const request = this.options.bridge.claimNextRequestForPhysical(session.sessionId, session.claimOwner);
      if (request === null) return;
      void this.handle(session, request);
    }
  }

  private async handle(session: DataModelSession, request: StudioQueuedRequest): Promise<void> {
    this.lastRequestAt = Date.now();
    const code = isRecord(request.data) ? request.data.code : undefined;
    const lifecycle = TEST_LIFECYCLE.test(request.endpoint) || (typeof code === 'string' && TEST_LIFECYCLE_LUAU.test(code));
    this.running += 1;
    try {
      const answer = await this.answer(session, request);
      // Before the caller is answered: its wait for the new peers starts with the poll already running.
      if (lifecycle) this.expectDataModelChange();
      this.options.bridge.resolveRequest(request.requestId, answer);
    } catch (error) {
      if (lifecycle) this.expectDataModelChange();
      this.options.bridge.rejectRequest(request.requestId, error instanceof Error ? error : new Error(String(error)));
    } finally {
      this.running -= 1;
    }
  }

  private async answer(session: DataModelSession, request: StudioQueuedRequest): Promise<unknown> {
    const { endpoint } = request;
    if (this.options.allowEndpoint !== undefined && !this.options.allowEndpoint(endpoint)) {
      return { error: `The read-only Tessel Inspector does not run ${endpoint}.` };
    }
    const client = await this.ensureClient();
    const studio = this.studios.get(session.studioId);
    const data = isRecord(request.data) ? { ...request.data } : {};

    if (studio?.state.headless === true && HEADLESS_NO_CAPTURE_ENDPOINTS.has(endpoint)) return { error: HEADLESS_NO_CAPTURE };
    if (session.type === 'Edit') {
      if (endpoint === '/api/runtime-peer-report') return this.peerReport(studio);
      if (endpoint === '/api/start-playtest' && data.mode === 'play') return this.startPlay(client, session, studio, data);
      if (endpoint === '/api/stop-playtest') return this.stopPlay(client, session, studio);
      if (endpoint === '/api/headless-session') {
        return { success: true, headless: studio?.state.headless === true, studio_id: session.studioId, ...(studio?.file === undefined ? {} : { file: studio.file }) };
      }
      if (endpoint === '/api/close-headless-place') return this.closeHeadlessPlace(client, session, studio);
      if (studio !== undefined && !studio.state.dataModels.includes('Edit')) return { error: EDIT_UNREACHABLE };
      if (studio !== undefined && studio.state.mode !== 'Edit') {
        if (endpoint === '/api/capture-screenshot') return { error: EDIT_NOT_SHOWN };
        if (endpoint === '/api/start-playtest' || endpoint === '/api/multiplayer-test-start') return { error: 'A test is already running' };
        if (!EDIT_READS_DURING_PLAY.has(endpoint)) return { error: EDIT_CHANGE_DURING_PLAY };
        const answer = await this.dispatch(client, session.studioId, session.type, session, endpoint, data);
        return endpoint === '/api/execute-luau' && isRecord(answer) && answer.success === true ? { ...answer, message: RAN_IN_EDIT_DURING_PLAY } : answer;
      }
    }
    if (endpoint === '/api/import-rbxm' && typeof data.payload_id === 'string') {
      const base64 = this.options.bridge.takeImportPayload(data.payload_id);
      if (base64 === undefined) return { error: 'The import payload is unknown or already collected.' };
      delete data.payload_id;
      data.base64 = base64;
    }
    const answer = await this.dispatch(client, session.studioId, session.type, session, endpoint, data);
    if (session.type === 'Edit' && endpoint === '/api/start-playtest' && studio !== undefined) {
      studio.lastPlayStartAt = Date.now();
      studio.lastPlayModeError = isRecord(answer) && typeof answer.error === 'string' ? answer.error : undefined;
    }
    return answer;
  }

  private peerReport(studio: StudioRecord | undefined): Record<string, unknown> {
    if (studio?.lastPlayStartAt === undefined) return { success: true, playStartRequested: false };
    return {
      success: true,
      playStartRequested: true,
      playtestRunning: studio.state.mode !== 'Edit',
      ...(studio.lastPlayModeError === undefined ? {} : { playModeError: studio.lastPlayModeError }),
    };
  }

  private async startPlay(client: BuiltinClient, session: DataModelSession, studio: StudioRecord | undefined, data: Record<string, unknown>): Promise<unknown> {
    if (data.numPlayers !== undefined) {
      return { error: 'start_playtest is single-player only. Use multiplayer_test_start for multi-client StudioTestService sessions.' };
    }
    if (studio !== undefined && studio.state.mode !== 'Edit') return { error: 'A test is already running' };
    const answer = await client.callTool('start_stop_play', { studio_id: session.studioId, is_start: true }, { timeoutMs: QUICK_TIMEOUT_MS * 3 });
    if (studio !== undefined) {
      studio.lastPlayStartAt = Date.now();
      studio.lastPlayModeError = answer.isError ? answer.text : undefined;
    }
    if (answer.isError) return { error: `Studio did not start the playtest: ${answer.text}` };
    return { success: true, message: 'Playtest started in play mode.' };
  }

  private async stopPlay(client: BuiltinClient, session: DataModelSession, studio: StudioRecord | undefined): Promise<unknown> {
    const mode = studio?.state.mode ?? 'Edit';
    if (mode === 'Edit') return { error: 'No active playtest to stop.' };
    if (mode === 'Play') {
      const answer = await client.callTool('start_stop_play', { studio_id: session.studioId, is_start: false }, { timeoutMs: QUICK_TIMEOUT_MS * 3 });
      if (answer.isError) return { error: `Studio did not end the playtest: ${answer.text}` };
      return { success: true, message: 'Playtest stopped.' };
    }
    // Run mode: StudioTestService:EndTest is legal only in the server DataModel.
    const server = this.sessionOf(session.studioId, 'Server');
    if (server === undefined) return { error: `The ${mode} test has no Server DataModel to end it in.` };
    return this.dispatch(client, server.studioId, 'Server', server, '/api/stop-playtest', {});
  }

  /**
   * Saves a headless Studio's place and closes it, both with Studio's own tools; the process then exits by itself.
   * A save that fails, or whose status is neither Saved nor NotNeeded, leaves the place open, so nothing is lost.
   * Both calls and the wait for the exit fit the 150 s a `manage_instance` call gets.
   */
  private async closeHeadlessPlace(client: BuiltinClient, session: DataModelSession, studio: StudioRecord | undefined): Promise<unknown> {
    if (studio?.state.headless !== true) return { error: NOT_HEADLESS };
    if (studio.state.mode !== 'Edit') return { error: 'A test is running in the headless Studio. Stop the playtest, then close again.' };
    const options = { timeoutMs: HEADLESS_CALL_TIMEOUT_MS };
    const saved = await client.callTool('save_place', { studio_id: session.studioId }, options);
    if (saved.isError || !SAVED_STATUS.test(saved.text)) {
      return { error: `The headless Studio did not save its place, so the place stays open: ${saved.text.slice(0, 400)}` };
    }
    this.closing.add(session.studioId);
    const closed = await client.callTool('close_place', { studio_id: session.studioId }, options)
      .finally(() => this.closing.delete(session.studioId));
    if (closed.isError) return { error: `The headless Studio saved its place but did not close it: ${closed.text}` };
    return { success: true, saved: SAVED_STATUS.exec(saved.text)?.[1] ?? "" };
  }

  /** Runs one endpoint in a DataModel, sending the runtime chunk first when the DataModel has none or an older one. */
  private async dispatch(client: BuiltinClient, studioId: string, type: DataModelType, session: DataModelSession, endpoint: string, data: unknown): Promise<unknown> {
    const run = this.runIn(client, session);
    const chunk = this.options.chunk();
    // The first request into a DataModel waits for its check, which is one short call; the chunk it may send is the one this request needs anyway.
    await this.probe(client, session, chunk);
    const needs = chunk.lazy.filter((module) => module.endpoints.includes(endpoint));
    const code = (): string => dispatchLuau(chunk.version, endpoint, data, {
      ...(session.packing === undefined ? {} : { packing: session.packing }),
      needs: needs.map((module) => module.path),
    });
    let text = await run(code());
    // The chunk at most once more, and each lazy module the handler needs.
    let boots = 0;
    let provides = 0;
    for (;;) {
      if (isBootReply(text)) {
        if (boots >= 1) throw new Error(`The Tessel runtime did not stay loaded in the ${type} DataModel.`);
        boots += 1;
        await this.boot(session, chunk, run, true);
      } else {
        const needed = neededModule(text);
        if (needed === undefined) break;
        const module = needs.find((candidate) => candidate.path === needed);
        if (module === undefined || provides >= needs.length * 2) {
          throw new Error(`The Tessel runtime in the ${type} DataModel asked for the module ${needed}, which the bridge could not give it.`);
        }
        provides += 1;
        await this.provide(session, module, run);
      }
      text = await run(code());
    }
    const whole = await fullReply(text, (part) => run(part, QUICK_TIMEOUT_MS * 3));
    const answer = parseAnswer(whole);
    if (answer === undefined) throw new Error(`Studio answered ${endpoint} with text that is not JSON: ${whole.slice(0, 300)}`);
    return answer;
  }

  /**
   * Sends the chunk, once per DataModel and version. `again` is a request that
   * found no runtime after a boot that had finished: the DataModel is a new one
   * under the same session (the place was closed and opened again), so the
   * chunk goes in again, and so do the lazy modules it had.
   */
  private boot(session: DataModelSession, chunk: RuntimeChunk, run: (code: string, timeoutMs?: number) => Promise<string>, again = false): Promise<void> {
    if (session.boot !== undefined && session.bootedVersion === chunk.version && !(again && session.bootSettled === session.boot)) return session.boot;
    session.bootedVersion = chunk.version;
    session.provided.clear();
    const boot = run(chunk.source, BOOT_TIMEOUT_MS).then((text) => {
      if (!text.includes(`booted ${chunk.version}`)) throw new Error(`The Tessel runtime did not load in the ${session.type} DataModel: ${text.slice(0, 500)}`);
    });
    session.boot = boot;
    boot.then(() => {
      session.bootSettled = boot;
    }, () => {
      if (session.boot !== boot) return;
      session.boot = undefined;
      session.bootedVersion = undefined;
    });
    return boot;
  }

  /** Sends a lazy module to the DataModel, once. */
  private provide(session: DataModelSession, module: RuntimeLazyModule, run: (code: string, timeoutMs?: number) => Promise<string>): Promise<void> {
    const sent = session.provided.get(module.path);
    if (sent !== undefined) return sent;
    const sending = run(module.source, BOOT_TIMEOUT_MS).then((text) => {
      if (isBootReply(text)) {
        session.provided.delete(module.path);
        return;
      }
      if (!text.includes(`provided ${module.path}`)) throw new Error(`The Tessel runtime did not take the module ${module.path} in the ${session.type} DataModel: ${text.slice(0, 500)}`);
    });
    session.provided.set(module.path, sending);
    sending.catch(() => {
      if (session.provided.get(module.path) === sending) session.provided.delete(module.path);
    });
    return sending;
  }
}
