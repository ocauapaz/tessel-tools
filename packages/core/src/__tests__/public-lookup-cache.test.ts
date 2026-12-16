import { BridgeService } from '../bridge-service.js';
import { RobloxStudioTools } from '../tools/index.js';
import { OpenCloudClient } from '../opencloud-client.js';
import { createTtlCache } from '../ttl-cache.js';

function replaceOpenCloudClient(tools: RobloxStudioTools, client: object): void {
  (tools as unknown as { openCloudClient: object }).openCloudClient = client;
}

const details = { asset: { id: 101, name: 'Smoke Burst', assetTypeId: 10 } };
const thumbnail = { base64: 'iVBORw0KGgo=', mimeType: 'image/png' };

describe('public Creator Store lookups', () => {
  test('a repeated search, detail read or thumbnail is answered from memory', async () => {
    const tools = new RobloxStudioTools(new BridgeService());
    const searchAssets = jest.fn(async () => ({ creatorStoreAssets: [{ asset: { id: 7, name: 'Coin' } }], totalResults: 1 }));
    const getAssetDetails = jest.fn(async () => details);
    const getAssetThumbnail = jest.fn(async () => thumbnail);
    replaceOpenCloudClient(tools, { searchAssets, getAssetDetails, getAssetThumbnail });

    const firstSearch = await tools.searchAssets('Model', 'coin', 5);
    expect(await tools.searchAssets('Model', 'coin', 5)).toEqual(firstSearch);
    await tools.searchAssets('Model', 'coin', 6);
    expect(searchAssets).toHaveBeenCalledTimes(2);

    const firstDetails = await tools.getAssetDetails(101);
    expect(await tools.getAssetDetails(101)).toEqual(firstDetails);
    expect(getAssetDetails).toHaveBeenCalledTimes(1);

    const firstThumbnail = await tools.getAssetThumbnail(101, '150x150');
    expect(await tools.getAssetThumbnail(101, '150x150')).toEqual(firstThumbnail);
    await tools.getAssetThumbnail(101, '420x420');
    expect(getAssetThumbnail).toHaveBeenCalledTimes(2);
  });

  test('a thumbnail not ready yet and a failed detail read are asked again', async () => {
    const tools = new RobloxStudioTools(new BridgeService());
    const getAssetThumbnail = jest.fn(async () => ({ unavailable: 'Roblox is still making it (state Pending): call again in a few seconds' }));
    const getAssetDetails = jest.fn()
      .mockRejectedValueOnce(new Error('Rate limit exceeded. Please try again later.'))
      .mockResolvedValueOnce(details);
    replaceOpenCloudClient(tools, { getAssetThumbnail, getAssetDetails });

    const pending = await tools.getAssetThumbnail(101);
    // The answer says why, so the model knows another try can work.
    const said = pending.content[0];
    expect(JSON.parse(said !== undefined && 'text' in said ? String(said.text) : '{}')).toEqual({
      error: 'Thumbnail not available for this asset: Roblox is still making it (state Pending): call again in a few seconds.',
    });
    await tools.getAssetThumbnail(101);
    expect(getAssetThumbnail).toHaveBeenCalledTimes(2);

    await expect(tools.getAssetDetails(101)).rejects.toThrow(/Rate limit/);
    await tools.getAssetDetails(101);
    expect(getAssetDetails).toHaveBeenCalledTimes(2);
  });

  test('the texture of a fresh decal upload is always read from Roblox, not from memory', async () => {
    const tools = new RobloxStudioTools(new BridgeService());
    const getAssetDetails = jest.fn()
      .mockResolvedValueOnce({ asset: { id: 55, name: 'Decal' } })
      .mockResolvedValueOnce({ asset: { id: 55, name: 'Decal', textureId: 56 } });
    replaceOpenCloudClient(tools, { getAssetDetails, hasApiKey: () => true });

    await tools.getAssetDetails(55);
    const resolve = (tools as unknown as { resolveUploadedReferenceImageId(id: string): Promise<number> })
      .resolveUploadedReferenceImageId.bind(tools);
    await expect(resolve('55')).resolves.toBe(56);
    expect(getAssetDetails).toHaveBeenCalledTimes(2);
  });

  test('the universe of a place is asked once, with a time limit', async () => {
    const tools = new RobloxStudioTools(new BridgeService());
    const fetchSpy = jest.spyOn(globalThis, 'fetch').mockImplementation(async () => new Response(JSON.stringify({ universeId: 42 })));
    try {
      const derive = (tools as unknown as { _deriveUniverseId(placeId: number): Promise<number> })._deriveUniverseId.bind(tools);
      expect(await derive(99)).toBe(42);
      expect(await derive(99)).toBe(42);
      expect(fetchSpy).toHaveBeenCalledTimes(1);
      expect(fetchSpy.mock.calls[0]?.[1]?.signal).toBeInstanceOf(AbortSignal);
    } finally {
      fetchSpy.mockRestore();
    }
  });

  test('a thumbnail download has a time limit on both requests', async () => {
    const fetchSpy = jest.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(new Response(JSON.stringify({ data: [{ targetId: 1, state: 'Completed', imageUrl: 'https://t0.rbxcdn.com/x' }] })))
      .mockResolvedValueOnce(new Response(Buffer.from('png')));
    try {
      expect(await new OpenCloudClient().getAssetThumbnail(1)).toEqual({ base64: Buffer.from('png').toString('base64'), mimeType: 'image/png' });
      expect(fetchSpy.mock.calls.map((call) => call[1]?.signal instanceof AbortSignal)).toEqual([true, true]);
    } finally {
      fetchSpy.mockRestore();
    }
  });

  test('a thumbnail Roblox does not give says why: its state, the HTTP answer, or the failed request', async () => {
    const fetchSpy = jest.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce(new Response(JSON.stringify({ data: [{ targetId: 1, state: 'Pending' }] })))
      .mockResolvedValueOnce(new Response(JSON.stringify({ data: [{ targetId: 1, state: 'Blocked' }] })))
      .mockResolvedValueOnce(new Response(JSON.stringify({ data: [] })))
      .mockResolvedValueOnce(new Response('', { status: 429 }))
      .mockRejectedValueOnce(new Error('The operation was aborted due to timeout'));
    try {
      const client = new OpenCloudClient();
      const reasons: string[] = [];
      for (let call = 0; call < 5; call += 1) {
        const thumbnail = await client.getAssetThumbnail(1);
        reasons.push('unavailable' in thumbnail ? thumbnail.unavailable : 'a picture');
      }
      expect(reasons[0]).toMatch(/still making it \(state Pending\): call again in a few seconds/);
      expect(reasons[1]).toMatch(/state Blocked/);
      expect(reasons[2]).toMatch(/lists no thumbnail for this id/);
      expect(reasons[3]).toMatch(/answered HTTP 429 \(too many requests: call again in a few seconds\)/);
      expect(reasons[4]).toMatch(/the request to Roblox failed \(The operation was aborted due to timeout\)/);
    } finally {
      fetchSpy.mockRestore();
    }
  });
});

describe('createTtlCache', () => {
  test('an entry expires after its time, and the least recently read goes first past the cap', async () => {
    let now = 0;
    const cache = createTtlCache<number>({ ttlMs: 100, maxEntries: 2, now: () => now });
    const load = jest.fn(async () => 1);
    await cache.get('a', load);
    now = 99;
    await cache.get('a', load);
    expect(load).toHaveBeenCalledTimes(1);
    now = 101;
    await cache.get('a', load);
    expect(load).toHaveBeenCalledTimes(2);

    await cache.get('b', async () => 2);
    await cache.get('a', load);
    await cache.get('c', async () => 3);
    expect(await cache.get('b', async () => 20)).toBe(20);
    expect(load).toHaveBeenCalledTimes(2);
  });
});
