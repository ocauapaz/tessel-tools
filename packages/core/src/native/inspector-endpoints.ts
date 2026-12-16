/**
 * What the read-only inspector edition answers. Its promise is that the
 * DataModel stays read-only. With no plugin of Tessel's in Studio, the server
 * is the only place that can keep it, so the native transport refuses every
 * other endpoint before it reaches Studio. An endpoint added later is refused
 * until it is listed here.
 *
 * `/api/execute-luau` is the exception that keeps this from being the whole
 * promise: the inspector's `get_simulation_state` and
 * `get_device_simulator_state` read through fixed Luau snippets, so it has to
 * be answered. Giving those two reads endpoints of their own would let it go.
 *
 * `core/src/__tests__/inspector-endpoints.test.ts` checks this list against
 * what the inspector's tools actually send.
 */
export const INSPECTOR_ENDPOINTS: ReadonlySet<string> = new Set([
  '/api/file-tree',
  '/api/search-files',
  '/api/place-info',
  '/api/search-objects',
  '/api/instance-properties',
  '/api/search-by-property',
  '/api/class-info',
  '/api/project-structure',
  '/api/grep-scripts',
  '/api/get-script-source',
  '/api/get-attributes',
  '/api/get-selection',
  '/api/set-selection',
  '/api/open-script',
  '/api/focus-viewport',
  '/api/execute-luau',
  '/api/multiplayer-test-state',
  '/api/preview-asset',
  '/api/capture-screenshot',
  '/api/capture-begin',
  '/api/capture-read',
  '/api/inspect-ui',
  '/api/get-runtime-logs',
  '/api/capture-script-profiler',
  '/api/capture-micro-profiler',
  '/api/export-rbxm',
  '/api/get-memory-breakdown',
  '/api/get-scene-analysis',
]);

/** The endpoints a server of this edition sends to Studio: all of them, or the inspector's. */
export function endpointFilter(pluginVariant: string): ((endpoint: string) => boolean) | undefined {
  return pluginVariant === 'inspector' ? (endpoint) => INSPECTOR_ENDPOINTS.has(endpoint) : undefined;
}
