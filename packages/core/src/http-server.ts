import express from 'express';
import type { Express } from 'express';
import http from 'http';
import { toNodeHandler } from '@modelcontextprotocol/node';
import { RobloxStudioTools } from './tools/index.js';
import { BridgeService, MAX_REQUEST_TIMEOUT_MS, RoutingFailure, toPublic } from './bridge-service.js';
import type { ToolDefinition } from './tools/definitions.js';
import { TOOL_CATALOG_DIGEST } from './tools/catalog-digest.js';
import { createToolHttpHandler, normalizeToolResult, publicToolErrorBody } from './mcp-runtime.js';
import { tokensMatch } from './auth.js';
import { StudioLaunchPreDispatchError } from './studio-instance-manager.js';
import type { PluginVariant } from './studio-plugins-folder.js';
import { RojoPlaytestGuard } from './rojo/playtest-guard.js';
import { RojoPrimaryService, ROJO_DELEGATE_PROTOCOL } from './rojo/primary-service.js';
import { rememberIdentities, currentStudioOwner } from './rojo/identity-history.js';
import { NativeStudioTransport } from './native/native-transport.js';
import { connectBuiltinClient } from './native/builtin-client.js';
import { loadRuntimeChunk, type RuntimeChunk } from './native/runtime-chunk.js';
import { endpointFilter } from './native/inspector-endpoints.js';

export interface HttpSecurityOptions {
  /** When set, tool-invoking endpoints require this token. */
  authToken?: string;
  /** Where the token came from — used to build a helpful 401 message. */
  authTokenHint?: string;
  /** Origins allowed to make cross-origin (browser) requests. Default: none. */
  allowedOrigins?: string[];
}

export interface RobloxStudioHttpApp extends Express {
  isPluginConnected(): boolean;
  setMCPServerActive(active: boolean): void;
  isMCPServerActive(): boolean;
  trackMCPActivity(): void;
  closeMcpHandler(): Promise<void> | undefined;
  /** Starts reaching Studio through its built-in MCP, once this app owns the bridge port. A no-op unless the config asks for it. */
  startStudioLink(): void;
  cleanup(): Promise<void>;
}

interface StreamableHttpConfig {
  name: string;
  version: string;
  tools: ToolDefinition[];
  /** The plugin build this server pairs with; see ServerConfig.pluginVariant. */
  pluginVariant?: PluginVariant;
  /** Reach Studio through its built-in MCP; see ServerConfig.nativeStudio. */
  nativeStudio?: boolean;
}

export type ToolHandler = (tools: RobloxStudioTools, body: any) => Promise<any>;

type ParsedLineRange = {
  startLine?: number;
  endLine?: number;
};

/**
 * Normalize a line_range string into internal [startLine, endLine] coordinates.
 * Accepts "100-200", "100:200", open-ended "100-" / "-200", or a single "42".
 * Returns undefined when nothing usable is present.
 */
export function parseLineRange(lineRange: unknown): ParsedLineRange | undefined {
  const validLine = (line: number | undefined) => line === undefined || line >= 1;
  if (typeof lineRange === 'string') {
    const ranged = lineRange.match(/^\s*(\d+)?\s*[-:]\s*(\d+)?\s*$/);
    if (ranged) {
      const s = ranged[1] !== undefined ? parseInt(ranged[1], 10) : undefined;
      const e = ranged[2] !== undefined ? parseInt(ranged[2], 10) : undefined;
      if (!validLine(s) || !validLine(e)) return undefined;
      if (s !== undefined && e !== undefined && s > e) return undefined;
      if (s !== undefined || e !== undefined) return { startLine: s, endLine: e };
    }
    const single = lineRange.match(/^\s*(\d+)\s*$/);
    if (single) {
      const n = parseInt(single[1], 10);
      if (n < 1) return undefined;
      return { startLine: n, endLine: n };
    }
  }
  return undefined;
}

function optionalLineRange(body: any, toolName: string): ParsedLineRange {
  if (body.line_range === undefined) return {};
  const parsed = parseLineRange(body.line_range);
  if (!parsed) throw new Error(`${toolName} line_range must be a string like "42", "10-20", "10-", or "-20"`);
  return parsed;
}

/**
 * An edit anchors on the line where old_string begins; where it ends is implied
 * by old_string itself, so a single "42" is the natural shape. A closed "N-M" is
 * accepted as well, because the sibling line tools take a range and a caller
 * reaches for the same shape here — but M is checked against the span old_string
 * covers rather than quietly discarded, so a range that means something else is
 * still refused.
 */
function optionalLineAnchor(body: any, toolName: string): number | undefined {
  const { startLine, endLine } = optionalLineRange(body, toolName);
  if (startLine === undefined && endLine === undefined) return undefined;
  if (startLine === undefined || endLine === undefined) {
    throw new Error(`${toolName} line_range must be a single line like "42" or a closed range like "42-48"`);
  }
  if (endLine === startLine) return startLine;

  const oldString = body.old_string;
  // A missing old_string is the tool's own required-argument error to report.
  if (typeof oldString !== 'string') return startLine;

  const lastLine = startLine + oldString.split('\n').length - 1;
  // A trailing newline reads either way: for text ending after line 47, both
  // "40-47" and "40-48" describe the same edit.
  const trailingNewline = oldString.endsWith('\n');
  if (endLine === lastLine || (trailingNewline && endLine === lastLine - 1)) return startLine;

  const covered = trailingNewline ? lastLine - 1 : lastLine;
  throw new Error(
    `${toolName} line_range "${startLine}-${endLine}" disagrees with old_string, which covers lines ${startLine}-${covered}. `
    + `Pass "${startLine}" to anchor on the first line of old_string, or correct the range.`
  );
}

/**
 * Normalize a batch's per-edit line anchors with the same rule a single edit
 * uses, so `edit_script_batch` and `edit_script_lines` cannot disagree about
 * what a `line_range` on an edit means.
 */
function batchEdits(body: any, toolName: string): unknown {
  if (!Array.isArray(body.edits)) return body.edits;
  return body.edits.map((entry: any, index: number) => {
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) return entry;
    const startLine = optionalLineAnchor(entry, `${toolName} edit ${index + 1}`);
    // `line_range` has been resolved into `startLine`; carrying both to the
    // plugin would leave two spellings of the same anchor to disagree.
    const normalized: Record<string, unknown> = { ...entry };
    delete normalized.line_range;
    if (startLine !== undefined) normalized.startLine = startLine;
    return normalized;
  });
}

function requiredClosedLineRange(body: any, toolName: string): { startLine: number; endLine: number } {
  const parsed = optionalLineRange(body, toolName);
  if (parsed.startLine === undefined || parsed.endLine === undefined) {
    throw new Error(`${toolName} requires line_range as "start-end" or a single line like "42"`);
  }
  return { startLine: parsed.startLine, endLine: parsed.endLine };
}

export const TOOL_HANDLERS: Record<string, ToolHandler> = {
  get_roblox_skills: (tools, body) => tools.getRobloxSkills(body.action, body.name),
  get_roblox_docs: (tools, body) => tools.getRobloxDocs(body.name, body.doc_type, body.section),
  get_place_info: (tools, body) => tools.getPlaceInfo(body.instance_id),
  search_objects: (tools, body) => tools.searchObjects(body.query, body.searchType, body.propertyName, body.instance_id),
  get_instance_properties: (tools, body) => tools.getInstanceProperties(body.instancePath, body.excludeSource, body.instance_id, body.instanceRef),
  get_project_structure: (tools, body) => tools.getProjectStructure(body.path, body.maxDepth, body.scriptsOnly, body.instance_id, body.instanceRef, body.properties, body.target),
  set_properties: (tools, body) => tools.setProperties(body.instancePath, body.properties, body.instance_id, body.instanceRef),
  build_instances: (tools, body) => tools.buildInstances(body.path, body.operations, body.instance_id),
  build_character: (tools, body) => tools.buildCharacter(body, body.instance_id),
  animation: (tools, body) => tools.animation(body, body.instance_id),
  grep_scripts: (tools, body) => tools.grepScripts(body.pattern, {
    caseSensitive: body.caseSensitive,
    usePattern: body.usePattern,
    contextLines: body.contextLines,
    maxResults: body.maxResults,
    maxResultsPerScript: body.maxResultsPerScript,
    filesOnly: body.filesOnly,
    path: body.path,
    classFilter: body.classFilter,
  }, body.instance_id),
  get_script_source: (tools, body) => {
    const { startLine, endLine } = optionalLineRange(body, 'get_script_source');
    return tools.getScriptSource(body.instancePath, startLine, endLine, body.instance_id, body.instanceRef);
  },
  set_script_source: (tools, body) => tools.setScriptSource(body.instancePath, body.source, body.instance_id, body.expectedRevision, body.instanceRef),
  edit_script_lines: (tools, body) => tools.editScriptLines(body.instancePath, body.old_string, body.new_string, optionalLineAnchor(body, 'edit_script_lines'), body.instance_id, body.instanceRef),
  edit_script_batch: (tools, body) => tools.editScriptBatch(body.instancePath, batchEdits(body, 'edit_script_batch'), body.instance_id, body.expectedRevision, body.instanceRef),
  insert_script_lines: (tools, body) => tools.insertScriptLines(body.instancePath, body.afterLine, body.newContent, body.instance_id, body.instanceRef, body.expectedRevision),
  delete_script_lines: (tools, body) => {
    const { startLine, endLine } = requiredClosedLineRange(body, 'delete_script_lines');
    return tools.deleteScriptLines(body.instancePath, startLine, endLine, body.instance_id, body.instanceRef, body.expectedRevision);
  },
  get_attributes: (tools, body) => tools.getAttributes(body.instancePath, body.instance_id),
  selection: (tools, body) => tools.selection(body.action, body, body.instance_id),
  execute_luau: (tools, body) => tools.executeLuau(body.code, body.target, body.instance_id),
  eval_server_runtime: (tools, body) => tools.evalServerRuntime(body.code, body.instance_id),
  eval_client_runtime: (tools, body) => tools.evalClientRuntime(body.code, body.target, body.instance_id),
  set_network_profile: (tools, body) => tools.setNetworkProfile(body.profile, body.target, body.overrides, body.instance_id),
  get_simulation_state: (tools, body) => tools.getSimulationState(body.include, body.target, body.instance_id),
  reset_simulation_state: (tools, body) => tools.resetSimulationState(body.target, body.network, body.deviceSimulator, body.instance_id),
  get_device_simulator_state: (tools, body) => tools.getDeviceSimulatorState(body.target, body.deviceId, body.includeDeviceList, body.instance_id),
  set_device_simulator: (tools, body) => tools.setDeviceSimulator(body.target, body.deviceId, body.orientation, body.resolution, body.pixelDensity, body.scalingMode, body.stopSimulation, body.instance_id),
  capture_device_matrix: (tools, body) => tools.captureDeviceMatrix(body.entries, body.target, body.format, body.quality, body.settleSeconds, body.restoreAfter, body.instance_id),
  manage_instance: (tools, body) => tools.manageInstance(body),
  solo_playtest: (tools, body) => tools.soloPlaytest(body.action, body.mode, body.timeout, body.instance_id),
  multiplayer_playtest: (tools, body) => tools.multiplayerPlaytest(body.action, body.numPlayers, body.target, body.testArgs, body.value, body.timeout, body.instance_id),
  get_runtime_logs: (tools, body) => tools.getRuntimeLogs(body.target, body.since, body.tail, body.filter, body.instance_id),
  capture_script_profiler: (tools, body) => tools.captureScriptProfiler(body.target, {
    duration_ms: body.duration_ms,
    frequency: body.frequency,
    max_functions: body.max_functions,
    min_total_us: body.min_total_us,
    filter: body.filter,
    include_native: body.include_native,
    include_plugin: body.include_plugin,
    output_path: body.output_path,
  }, body.instance_id),
  capture_micro_profiler: (tools, body) => tools.captureMicroProfiler(body.target, {
    duration_ms: body.duration_ms,
    focus: body.focus,
    filter: body.filter,
    max_timers: body.max_timers,
    min_total_us: body.min_total_us,
    include_idle: body.include_idle,
    include_gpu: body.include_gpu,
    max_events: body.max_events,
    frame_window: body.frame_window,
    max_groups: body.max_groups,
    max_timers_per_group: body.max_timers_per_group,
    max_related_timers: body.max_related_timers,
    summary_output_path: body.summary_output_path,
    baseline_path: body.baseline_path,
    baseline: body.baseline,
    baseline_label: body.baseline_label,
    current_label: body.current_label,
    max_comparison_rows: body.max_comparison_rows,
    include_comparison_index: body.include_comparison_index,
    output_path: body.output_path,
  }, body.instance_id),
  breakpoints: (tools, body) => tools.breakpoints(body.action, body, body.target, body.instance_id),
  get_connected_instances: (tools) => tools.getConnectedInstances(),
  search_catalog: (tools, body) => tools.searchCatalog(body),
  search_assets: (tools, body) => tools.searchAssets(body.assetType, body.query, body.maxResults, body.sortBy, body.robloxCreatedOnly),
  get_asset_details: (tools, body) => tools.getAssetDetails(body.assetId),
  get_asset_thumbnail: (tools, body) => tools.getAssetThumbnail(body.assetId, body.size),
  insert_asset: (tools, body) => tools.insertAsset(body.assetId, body.parentPath, body.position, body.instance_id),
  generate_model: (tools, body) => tools.generateModel(body, body.instance_id),
  preview_asset: (tools, body) => tools.previewAsset(
    body.assetId,
    body.includeProperties,
    body.maxDepth,
    body.instance_id,
    body.includeAudio,
    body.maxAudioPreviews,
  ),
  upload_asset: (tools, body) => tools.uploadAsset(
    body.filePath,
    body.assetType,
    body.displayName,
    body.description,
    body.userId,
    body.groupId,
    body.action,
    body.operationId,
    body.instance_id,
  ),
  capture_screenshot: (tools, body) => tools.captureScreenshot(body.instance_id, body.format, body.quality, body.capture_id, body.target),
  inspect_ui: (tools, body) => tools.inspectUi(
    body.mode,
    body.root,
    body.visible_only,
    body.max_depth,
    body.max_nodes,
    body.include_text,
    body.include_styles,
    body.target,
    body.instance_id,
  ),
  interact_ui: (tools, body) => tools.interactUi(
    body.action,
    body.selector,
    body.text,
    body.canvas_position,
    body.target,
    body.instance_id,
  ),
  simulate_mouse_input: (tools, body) => tools.simulateMouseInput(body.action, body.x, body.y, body.button, body.scrollDirection, body.target, body.instance_id),
  simulate_keyboard_input: (tools, body) => tools.simulateKeyboardInput(body.keyCode, body.action, body.duration, body.text, body.target, body.instance_id),
  get_memory_breakdown: (tools, body) => tools.getMemoryBreakdown(body.target, body.tags, body.instance_id),
  get_scene_analysis: (tools, body) => tools.getSceneAnalysis(body.mode, body.target, body.topN, body.raw, body.instance_id),
  export_rbxm: (tools, body) => tools.exportRbxm(body.instance_paths, body.output_path, body.target, body.instance_id),
  import_rbxm: (tools, body) => tools.importRbxm(body.source, body.parent_path, body.target, body.instance_id),
  find_and_replace_in_scripts: (tools, body) => tools.findAndReplaceInScripts(body.pattern, body.replacement, {
    caseSensitive: body.caseSensitive,
    usePattern: body.usePattern,
    path: body.path,
    classFilter: body.classFilter,
    dryRun: body.dryRun,
    maxReplacements: body.maxReplacements,
  }, body.instance_id),
};

/** A socket peer on this machine: 127.0.0.0/8 or ::1, including IPv4-mapped IPv6. */
export function isLoopbackAddress(address: string | undefined): boolean {
  if (!address) return false;
  const v4 = address.toLowerCase().startsWith('::ffff:') ? address.slice(7) : address;
  return v4 === '::1' || /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(v4);
}

export function createHttpServer(tools: RobloxStudioTools, bridge: BridgeService, allowedTools?: Set<string>, serverConfig?: StreamableHttpConfig, security?: HttpSecurityOptions): RobloxStudioHttpApp {
  // Express cannot know about the lifecycle controls attached below.
  const app = express() as unknown as RobloxStudioHttpApp;
  const rojoGuard = new RojoPlaytestGuard({ equivalentIds: (id) => bridge.getEquivalentInstanceIds(id), liveInstanceIds: () => bridge.getInstances().map(peer => peer.instanceId),
    currentStudioOwner: owner => currentStudioOwner(bridge.getInstances(), owner),
    resolveInstanceId: id => { const target = bridge.resolveTarget({ instance_id: id, target: 'edit' }); return target.ok && target.mode === 'single' ? target.targetInstanceId : undefined; } });
  const detachGuard = tools.attachRojoPlaytestGuard(rojoGuard);
  const detachAdmission = bridge.setRequestAdmission((endpoint, instanceId) => rojoGuard.beforeRequest(endpoint, instanceId));
  const rojoOwner = new RojoPrimaryService(bridge, (name, args) => TOOL_HANDLERS[name](tools, args), serverConfig?.pluginVariant ?? 'main', allowedTools);
  const detachIdentities = bridge.onInstanceAliases((ids, transition) => {
    rojoGuard.rememberInstanceIds(ids);
    rojoOwner.rememberInstanceIds(ids);
    rememberIdentities(tools.getLocalRojoScope().identities, ids);
    if (transition) {
      rojoGuard.rememberStudioOwner(transition);
      rojoOwner.rememberStudioOwner(transition);
      tools.getLocalRojoScope().rojo.followStudioIdentity(transition);
    }
  });
  const studioLifecycleCallable = !allowedTools || allowedTools.has('manage_instance');
  const studioLifecycleCapabilities = studioLifecycleCallable
    ? tools.getStudioLifecycleCapabilities()
    : undefined;
  let mcpServerActive = false;
  let lastMCPActivity = 0;
  let mcpServerStartTime = 0;
  const proxyInstances = new Set<string>();
  let runtimeChunk: RuntimeChunk | undefined;
  const nativeTransport = serverConfig?.nativeStudio === true && serverConfig.version
    ? new NativeStudioTransport({
      bridge,
      connect: () => connectBuiltinClient(),
      chunk: () => (runtimeChunk ??= loadRuntimeChunk()),
      serverVersion: serverConfig.version,
      pluginVariant: serverConfig.pluginVariant ?? 'main',
      allowEndpoint: endpointFilter(serverConfig.pluginVariant ?? 'main'),
      expecting: () => tools.studioLaunching,
      log: (line) => console.error(line),
    })
    : undefined;

  const setMCPServerActive = (active: boolean) => {
    mcpServerActive = active;
    if (active) {
      mcpServerStartTime = Date.now();
      lastMCPActivity = Date.now();
    } else {
      mcpServerStartTime = 0;
      lastMCPActivity = 0;
    }
  };

  const trackMCPActivity = () => {
    if (mcpServerActive) lastMCPActivity = Date.now();
  };

  const isMCPServerActive = () => {
    if (!mcpServerActive) return false;
    return (Date.now() - lastMCPActivity) < 30000;
  };

  const isPluginConnected = () => {
    return bridge.getInstances().length > 0;
  };

  // -- Origin policy --
  // Tessel and the MCP clients are native HTTP clients and never send an
  // Origin header. Any request that DOES carry one comes from a browser context; we
  // reject it unless the origin is explicitly allowlisted. This replaces the
  // previous blanket `cors()` (allow-all), which let any web page drive the
  // API via the victim's browser.
  const allowedOrigins = new Set(security?.allowedOrigins ?? []);
  app.use((req, res, next) => {
    const origin = req.headers.origin;
    if (typeof origin !== 'string' || origin === '') {
      next();
      return;
    }
    if (!allowedOrigins.has(origin)) {
      res.status(403).json({
        error: 'forbidden_origin',
        message: `Cross-origin requests are not allowed from ${origin}. ` +
          'Set ROBLOX_STUDIO_ALLOWED_ORIGINS to allowlist specific origins.',
      });
      return;
    }
    res.setHeader('Access-Control-Allow-Origin', origin);
    res.setHeader('Vary', 'Origin');
    res.setHeader('Access-Control-Allow-Methods', 'GET, POST, DELETE, OPTIONS');
    res.setHeader('Access-Control-Allow-Headers', 'Content-Type, Authorization, X-MCP-Auth, Mcp-Protocol-Version, Mcp-Method, Mcp-Name');
    if (req.method === 'OPTIONS') {
      res.status(204).end();
      return;
    }
    next();
  });

  // -- Shared-secret auth --
  // Every path requires the token but the passive status endpoints (/health,
  // /status), which cannot invoke tools. Studio is reached through its built-in
  // MCP server, so no Studio-facing route exists. The open paths are the ones
  // listed, not the closed ones: Express also matches /MCP/execute_luau and
  // /proxy/, which a list of closed paths let through with no token.
  const authToken = security?.authToken;
  const authRequired = (path: string) => !/^\/(?:health|status)\/?$/i.test(path);
  app.use((req, res, next) => {
    if (!authToken || !authRequired(req.path)) {
      next();
      return;
    }
    const headerToken = req.headers['x-mcp-auth'];
    const bearer = typeof req.headers.authorization === 'string' && req.headers.authorization.startsWith('Bearer ')
      ? req.headers.authorization.slice('Bearer '.length)
      : undefined;
    const provided = typeof headerToken === 'string' && headerToken !== '' ? headerToken : bearer;
    if (provided !== undefined && tokensMatch(provided, authToken)) {
      next();
      return;
    }
    res.status(401).json({
      error: 'unauthorized',
      message: 'Missing or invalid auth token. Send it as "X-MCP-Auth: <token>" or "Authorization: Bearer <token>". ' +
        (security?.authTokenHint ?? 'The token is in ~/.tessel-mcp/auth-token (or ROBLOX_STUDIO_AUTH_TOKEN).'),
    });
  });

  app.use(express.json({ limit: '50mb' }));
  app.use(express.urlencoded({ limit: '50mb', extended: true }));


  app.get('/health', (req, res) => {
    const instances = bridge.getInstances();
    const publicInstances = instances.map(toPublic);
    res.json({
      status: 'ok',
      service: 'robloxstudio-mcp',
      serverName: serverConfig?.name ?? 'robloxstudio-mcp',
      version: serverConfig?.version,
      serverVersion: serverConfig?.version,
      toolCatalogDigest: TOOL_CATALOG_DIGEST,
      capabilities: studioLifecycleCallable ? {
        studioLifecycle: {
          protocolVersion: 3,
          endpoint: '/mcp/manage_instance',
          hostPlatform: studioLifecycleCapabilities?.hostPlatform,
          windowsInteropAvailable: studioLifecycleCapabilities?.windowsInteropAvailable,
          processIdentity: studioLifecycleCapabilities?.processIdentity,
        },
      } : {},
      pluginConnected: instances.length > 0,
      instanceCount: instances.length,
      instances: publicInstances,
      ...(nativeTransport?.studioProblem === undefined ? {} : { studioProblem: nativeTransport.studioProblem }),
      mcpServerActive: isMCPServerActive(),
      uptime: mcpServerActive ? Date.now() - mcpServerStartTime : 0,
      pendingRequests: bridge.getPendingRequestCount(),
      proxyInstanceCount: proxyInstances.size,
      streamableHttp: !!serverConfig,
    });
  });


  app.post('/unregister-instance-id', (req, res) => {
    const { instanceId } = req.body;
    if (typeof instanceId !== 'string' || instanceId.length === 0) {
      res.status(400).json({ error: 'instanceId is required' });
      return;
    }

    const removed = bridge.unregisterInstanceId(instanceId);
    res.json({ success: true, removed });
  });


  app.get('/status', (req, res) => {
    const instances = bridge.getInstances();
    const publicInstances = instances.map(toPublic);
    res.json({
      pluginConnected: instances.length > 0,
      instanceCount: instances.length,
      instances: publicInstances,
      serverVersion: serverConfig?.version,
      mcpServerActive: isMCPServerActive(),
      lastMCPActivity,
      uptime: mcpServerActive ? Date.now() - mcpServerStartTime : 0
    });
  });


  app.get('/instances', (req, res) => {
    // Includes internal logical and physical transport session IDs so
    // proxy-mode subprocesses can reproduce PluginInstance for bookkeeping.
    // Neither identifier is exposed through MCP tools.
    const instances = bridge.getInstances();
    res.json({
      instances,
      serverVersion: serverConfig?.version,
    });
  });

  // Source delegation runs Rojo and Git on this host with the caller's cwd and
  // environment. Followers always reach the primary at localhost, so a caller
  // from another machine (ROBLOX_STUDIO_HOST beyond loopback) is refused even
  // with a valid token: the token drives Studio, never this host's processes.
  app.use('/proxy-rojo', (req, res, next) => {
    if (isLoopbackAddress(req.socket.remoteAddress)) { next(); return; }
    res.status(403).json({ error: 'loopback_required', message: 'Source delegation is only accepted from this machine.' });
  });

  app.get('/proxy-rojo', (_req, res) => {
    res.json({ protocol: ROJO_DELEGATE_PROTOCOL, epoch: rojoOwner.epoch });
  });

  app.post('/proxy-rojo', async (req, res) => {
    const expected = serverConfig?.pluginVariant ?? 'main';
    if (req.body?.pluginVariant !== expected) {
      res.status(409).json({ error: 'edition_mismatch', message: 'Source delegation requires the same MCP edition.' });
      return;
    }
    const aborted = new AbortController();
    const abort = () => { if (!res.writableEnded) aborted.abort(); };
    req.once('aborted', abort);
    res.once('close', abort);
    try { res.json(await rojoOwner.handle(req.body, aborted.signal)); }
    finally { req.off('aborted', abort); res.off('close', abort); }
  });

  app.post('/proxy', async (req, res) => {
    const { endpoint, data, targetInstanceId, targetRole, proxyInstanceId, pluginVariant, timeoutMs } = req.body;

    if (!endpoint || !targetInstanceId || !targetRole) {
      res.status(400).json({ error: 'endpoint, targetInstanceId, and targetRole are required' });
      return;
    }
    // The wait the proxy's tool asked for, such as generate_model's, so a slow
    // call gets as long through a proxy as on the primary.
    if (
      timeoutMs !== undefined
      && !(Number.isSafeInteger(timeoutMs) && timeoutMs >= 1 && timeoutMs <= MAX_REQUEST_TIMEOUT_MS)
    ) {
      res.status(400).json({ error: `timeoutMs must be a whole number of milliseconds from 1 to ${MAX_REQUEST_TIMEOUT_MS}` });
      return;
    }
    // A proxy forwards raw plugin endpoints, past this server's own tool list.
    // Only a server of the same edition may do that, so an inspector primary
    // never carries a full server's writes. A proxy that does not say is the
    // full edition, which is what every server was before editions were named.
    const expectedVariant = serverConfig?.pluginVariant;
    const callerVariant = typeof pluginVariant === 'string' ? pluginVariant : 'main';
    if (expectedVariant !== undefined && callerVariant !== expectedVariant) {
      res.status(409).json({
        error: 'edition_mismatch',
        message: `The ${expectedVariant} MCP server already owns this port and will not forward requests for the `
          + `${callerVariant} edition. Run the editions on different ports with ROBLOX_STUDIO_PORT.`,
      });
      return;
    }

    if (proxyInstanceId) {
      proxyInstances.add(proxyInstanceId);
    }

    try {
      const response = await bridge.sendRequest(endpoint, data, targetInstanceId, targetRole, timeoutMs);
      res.json({ response });
    } catch (err: any) {
      res.status(500).json({ error: err.message || 'Proxy request failed' });
    }
  });


  // One v2 protocol boundary serves modern 2026-07-28 requests and the
  // stateless 2025 compatibility path from the same tool factory.
  const mcpHandler = serverConfig
    ? createToolHttpHandler({
        config: serverConfig,
        getTools: () => tools,
        allowedTools,
        invoke: async (currentTools, name, args) => {
          const handler = TOOL_HANDLERS[name];
          if (!handler) throw new Error(`Unknown tool: ${name}`);
          return handler(currentTools, args);
        },
      })
    : undefined;
  const nodeMcpHandler = mcpHandler ? toNodeHandler(mcpHandler) : undefined;

  if (nodeMcpHandler) {
    app.all('/mcp', async (req, res) => {
      trackMCPActivity();
      await nodeMcpHandler(req, res, req.body);
    });
  }

  app.use('/mcp/*', (req, res, next) => {
    trackMCPActivity();
    next();
  });

  // Register /mcp/* routes dynamically based on allowedTools
  for (const [toolName, handler] of Object.entries(TOOL_HANDLERS)) {
    if (allowedTools && !allowedTools.has(toolName)) continue;

    app.post(`/mcp/${toolName}`, async (req, res) => {
      try {
        // Tessel's desktop is the only caller of this surface, so it also gets
        // the files meant for its own viewer, which MCP clients never see.
        const result = normalizeToolResult(await handler(tools, req.body), 'modern', { keepHostOnly: true });
        // The bare object carries no isError, so a failure keeps its envelope:
        // unwrapped, an upload Roblox refused read as a successful call.
        if (result.structuredContent && result.content.length === 0 && !result.isError) {
          res.json(result.structuredContent);
        } else {
          res.json(result);
        }
      } catch (error) {
        const status = error instanceof StudioLaunchPreDispatchError
          ? error.statusCode
          : error instanceof RoutingFailure ? 400 : 500;
        res.status(status).json(publicToolErrorBody(toolName, error));
      }
    });
  }


  app.isPluginConnected = isPluginConnected;
  app.setMCPServerActive = setMCPServerActive;
  app.isMCPServerActive = isMCPServerActive;
  app.trackMCPActivity = trackMCPActivity;
  app.closeMcpHandler = () => mcpHandler?.close();
  app.startStudioLink = () => nativeTransport?.start();
  app.cleanup = async () => {
    nativeTransport?.close();
    detachIdentities();
    rojoOwner.close();
    detachGuard();
    detachAdmission();
    await mcpHandler?.close();
  };

  return app;
}

/**
 * Attempt to bind an Express app to a port, using an explicit http.Server
 * so that EADDRINUSE errors are properly caught.
 */
export async function listenWithRetry(
  app: express.Express,
  host: string,
  startPort: number,
  maxAttempts: number = 5
): Promise<{ server: http.Server; port: number }> {
  for (let i = 0; i < maxAttempts; i++) {
    const port = startPort + i;
    try {
      return { server: await bindPort(app, host, port), port };
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code !== 'EADDRINUSE') throw err;
      console.error(`Port ${port} in use, trying next...`);
    }
  }
  throw new Error(`All ports ${startPort}-${startPort + maxAttempts - 1} are in use. Stop some MCP server instances and retry.`);
}

function bindPort(app: express.Express, host: string, port: number): Promise<http.Server> {
  return new Promise((resolve, reject) => {
    const server = http.createServer(app);
    // Node's 5 s runs out while a loaded PC holds this process up: a caller's next request then meets a closed connection.
    server.keepAliveTimeout = 65_000;
    const onError = (err: NodeJS.ErrnoException) => {
      server.removeListener('error', onError);
      reject(err);
    };
    server.once('error', onError);
    server.listen(port, host, () => {
      server.removeListener('error', onError);
      resolve(server);
    });
  });
}
