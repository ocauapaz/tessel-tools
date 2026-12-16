import { BridgeService } from '../bridge-service.js';
import { RobloxStudioTools } from '../tools/index.js';

type Payload = Record<string, unknown>;

function toolsWith(response: unknown = { path: 'Workspace.Gojo', items: [], warnings: [], errors: [], recipe: '{}' }) {
  const tools = new RobloxStudioTools(new BridgeService());
  const calls: { endpoint: string; data: Payload }[] = [];
  // The plugin round trip, replaced: every call answers `response`.
  (tools as unknown as { _callSingle: unknown })._callSingle = async (endpoint: string, data: Payload) => {
    calls.push({ endpoint, data });
    return response;
  };
  return { tools, calls };
}

const valid = { rig: 'R15', ids: [135935689184996], bodyColor: { r: 238, g: 194, b: 156 }, name: 'Itadori' };

describe('RobloxStudioTools.buildCharacter', () => {
  test('rejects no ids', async () => {
    const { tools, calls } = toolsWith();
    await expect(tools.buildCharacter({ ...valid, ids: [] })).rejects.toThrow('ids must hold 1 to 30 catalog ids for build_character');
    expect(calls).toEqual([]);
  });

  test('rejects more than 30 ids', async () => {
    const { tools } = toolsWith();
    const ids = Array.from({ length: 31 }, (_, index) => index + 1);
    await expect(tools.buildCharacter({ ...valid, ids })).rejects.toThrow('ids must hold 1 to 30 catalog ids for build_character');
  });

  test('rejects a bad rig', async () => {
    const { tools } = toolsWith();
    await expect(tools.buildCharacter({ ...valid, rig: 'R5' })).rejects.toThrow('rig must be R15 or R6');
  });

  test('rejects a colour channel over 255', async () => {
    const { tools } = toolsWith();
    await expect(tools.buildCharacter({ ...valid, bodyColor: { r: 256, g: 0, b: 0 } }))
      .rejects.toThrow('bodyColor must be {r, g, b} with whole numbers from 0 to 255');
  });

  test('rejects a head that is neither normal nor transparent', async () => {
    const { tools } = toolsWith();
    await expect(tools.buildCharacter({ ...valid, head: 'hidden' })).rejects.toThrow('head must be normal or transparent');
  });

  test('defaults head and parent', async () => {
    const { tools, calls } = toolsWith();
    await tools.buildCharacter(valid);
    expect(calls).toEqual([{
      endpoint: '/api/build-character',
      data: { rig: 'R15', ids: [135935689184996], bodyColor: { r: 238, g: 194, b: 156 }, head: 'transparent', name: 'Itadori', parent: 'Workspace' },
    }]);
  });

  test('passes the plugin answer back as JSON', async () => {
    const answer = { path: 'Workspace.Itadori', items: [{ id: 1, applied: false, reason: 'Could not load' }], warnings: [], errors: ['Could not load'], recipe: '{}' };
    const { tools } = toolsWith(answer);
    const result = await tools.buildCharacter(valid);
    expect(JSON.parse(result.content[0].text)).toEqual(answer);
  });
});
