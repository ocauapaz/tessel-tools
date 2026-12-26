// Every test file gets a registry of managed Studio processes of its own.
//
// Left to the default, the suite used the real per-user registry
// (~/.local/state/robloxstudio-mcp on Linux, %LOCALAPPDATA% on Windows): it
// wrote into a contributor's own records of the Studio processes their MCP
// launched, and parallel workers waited on one lock until they timed out and
// logged after their tests had finished, which Jest counts as a failure when
// it runs every file in one process. Setup files run once per test file, and
// a registry keeps the directory it was created with, so work a file left
// running cannot hold the lock a later file needs.
const { mkdtempSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');

process.env.ROBLOXSTUDIO_MCP_MANAGED_INSTANCE_REGISTRY_DIR =
  mkdtempSync(join(tmpdir(), 'tessel-test-registry-'));

// Jest's timers leave `timers/promises` real, and a module takes its functions when it loads. A wait asks here, each
// time, whether a test moves the clock (src/__tests__/auto-clock.ts): a real wait beside that clock comes hours late.
const timers = require('node:timers/promises');
const REAL_WAIT = Symbol.for('tessel.real-wait');
// The worker keeps this module for the test files after this one.
const realWait = timers[REAL_WAIT] ?? timers.setTimeout;
Object.defineProperty(timers, REAL_WAIT, { value: realWait, configurable: true });
timers.setTimeout = (...args) => (globalThis[Symbol.for('tessel.clock-wait')] ?? realWait)(...args);
