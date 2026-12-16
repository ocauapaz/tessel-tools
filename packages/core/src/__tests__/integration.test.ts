import request from 'supertest';
import { createHttpServer, type RobloxStudioHttpApp } from '../http-server.js';
import { RobloxStudioTools } from '../tools/index.js';
import { BridgeService } from '../bridge-service.js';

interface PeerOverrides {
  pluginSessionId?: string;
  physicalSessionId?: string;
  instanceId?: string;
  role?: string;
}

// The fields a Studio peer registers with; the native transport registers it
// on the bridge itself, so the tests do the same.
function peer(overrides: PeerOverrides = {}) {
  const pluginSessionId = overrides.pluginSessionId ?? 'session-1';
  return {
    pluginSessionId,
    physicalSessionId: overrides.physicalSessionId ?? pluginSessionId,
    instanceId: 'place:test',
    role: 'edit',
    placeId: 0,
    placeName: 'TestPlace',
    dataModelName: 'TestPlace',
    isRunning: false,
    pluginVersion: 'test-version',
    pluginVariant: 'main',
    ...overrides,
  };
}

const TEST_SERVER_CONFIG = {
  name: 'robloxstudio-mcp',
  version: 'test-version',
  tools: [],
};

describe('Integration', () => {
  let app: RobloxStudioHttpApp;
  let bridge: BridgeService;
  let tools: RobloxStudioTools;

  beforeEach(() => {
    bridge = new BridgeService();
    tools = new RobloxStudioTools(bridge);
    app = createHttpServer(tools, bridge, undefined, TEST_SERVER_CONFIG);
  });

  afterEach(async () => {
    bridge.clearAllPendingRequests();
    await app.cleanup();
  });

  describe('Full Connection Flow', () => {
    test('complete connection lifecycle', async () => {
      let status = await request(app).get('/status').expect(200);
      expect(status.body.pluginConnected).toBe(false);
      expect(status.body.mcpServerActive).toBe(false);

      expect(bridge.registerInstance(peer()).ok).toBe(true);
      status = await request(app).get('/status').expect(200);
      expect(status.body.pluginConnected).toBe(true);

      app.setMCPServerActive(true);
      status = await request(app).get('/status').expect(200);
      expect(status.body.mcpServerActive).toBe(true);

      bridge.unregisterInstance('session-1');
      status = await request(app).get('/status').expect(200);
      expect(status.body.pluginConnected).toBe(false);
    });
  });

  describe('Request/Response Flow', () => {
    test('complete request/response cycle', async () => {
      bridge.registerInstance(peer());
      app.setMCPServerActive(true);

      const responsePromise = bridge.sendRequest(
        '/api/test-endpoint',
        { testData: 'hello', value: 123 },
        'place:test',
        'edit',
      );
      const delivery = bridge.claimNextRequestForPhysical('session-1', 'integration-stream');
      expect(delivery).toMatchObject({
        endpoint: '/api/test-endpoint',
        data: { testData: 'hello', value: 123 },
      });

      expect(bridge.resolveRequest(delivery!.requestId, { success: true, result: 'processed', echo: 'hello' }))
        .toBe('accepted');
      await expect(responsePromise).resolves.toEqual({
        success: true,
        result: 'processed',
        echo: 'hello',
      });
    });

    test('error responses propagate', async () => {
      bridge.registerInstance(peer());
      const responsePromise = bridge.sendRequest('/api/failing', {}, 'place:test', 'edit');
      responsePromise.catch(() => {});
      const delivery = bridge.claimNextRequestForPhysical('session-1', 'integration-stream');

      expect(bridge.rejectRequest(delivery!.requestId, 'Operation failed: Invalid input')).toBe('accepted');
      await expect(responsePromise).rejects.toEqual('Operation failed: Invalid input');
    });
  });

  describe('Disconnect Recovery', () => {
    test('disconnect rejects pending requests and a new physical session resumes', async () => {
      bridge.registerInstance(peer());
      const first = bridge.sendRequest('/api/test1', {}, 'place:test', 'edit');
      const second = bridge.sendRequest('/api/test2', {}, 'place:test', 'edit');
      first.catch(() => {});
      second.catch(() => {});
      bridge.claimNextRequestForPhysical('session-1', 'old-stream');

      bridge.unregisterInstance('session-1');
      await expect(first).rejects.toThrow(/disconnected/);
      await expect(second).rejects.toThrow(/disconnected/);

      bridge.registerInstance(peer({ pluginSessionId: 'session-2' }));
      const resumed = bridge.sendRequest('/api/test3', {}, 'place:test', 'edit');
      const delivery = bridge.claimNextRequestForPhysical('session-2', 'new-stream');
      expect(delivery?.endpoint).toBe('/api/test3');

      bridge.resolveRequest(delivery!.requestId, { success: true });
      await expect(resumed).resolves.toEqual({ success: true });
    });
  });

  describe('Timeout Handling', () => {
    test('request times out after 30s', async () => {
      jest.useFakeTimers();
      bridge.registerInstance(peer());
      const responsePromise = bridge.sendRequest('/api/slow', {}, 'place:test', 'edit');
      bridge.claimNextRequestForPhysical('session-1', 'integration-stream');

      jest.advanceTimersByTime(31_000);
      await expect(responsePromise).rejects.toThrow('Request timeout');
      jest.useRealTimers();
    });
  });

  describe('Multi-instance routing', () => {
    test('two distinct physical sessions receive only their own requests', async () => {
      bridge.registerInstance(peer({ pluginSessionId: 's-a', instanceId: 'place:A' }));
      bridge.registerInstance(peer({ pluginSessionId: 's-b', instanceId: 'place:B' }));

      const responseA = bridge.sendRequest('/api/test', { who: 'A' }, 'place:A', 'edit');
      const responseB = bridge.sendRequest('/api/test', { who: 'B' }, 'place:B', 'edit');
      const deliveryA = bridge.claimNextRequestForPhysical('s-a', 'stream-a');
      const deliveryB = bridge.claimNextRequestForPhysical('s-b', 'stream-b');
      expect(deliveryA?.data).toEqual({ who: 'A' });
      expect(deliveryB?.data).toEqual({ who: 'B' });

      bridge.resolveRequest(deliveryA!.requestId, { ok: 'A' });
      bridge.resolveRequest(deliveryB!.requestId, { ok: 'B' });
      await expect(responseA).resolves.toEqual({ ok: 'A' });
      await expect(responseB).resolves.toEqual({ ok: 'B' });
    });
  });
});
