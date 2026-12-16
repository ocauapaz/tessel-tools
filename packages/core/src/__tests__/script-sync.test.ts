import { describe, expect, test } from '@jest/globals';
import { BridgeService } from '../bridge-service.js';
import { SCRIPT_SYNC_ERRORED_NOTE, SCRIPT_SYNC_SKIPPED_NOTE, scriptSyncPersistence, withScriptSync } from '../script-sync.js';
import { RobloxStudioTools } from '../tools/index.js';

const body = (result: { content: { text?: string }[] }) => JSON.parse(result.content[0].text!);

function toolsAnswering(answers: Record<string, (data: Record<string, unknown>) => unknown>) {
  const tools = new RobloxStudioTools(new BridgeService());
  const calls: string[] = [];
  (tools as unknown as { _callSingle: unknown })._callSingle = async (endpoint: string, data: Record<string, unknown>) => {
    calls.push(endpoint);
    return answers[endpoint](data);
  };
  (tools as unknown as { _resolveInstanceId: unknown })._resolveInstanceId = () => 'place:1';
  return { tools, calls };
}

describe('Script Sync persistence', () => {
  test('maps each runtime state to the persistence a Rojo-linked place uses', () => {
    expect(scriptSyncPersistence('synced')).toEqual({ persistence: 'script_sync' });
    expect(scriptSyncPersistence('skipped')).toEqual({ persistence: 'studio_only', persistenceNote: SCRIPT_SYNC_SKIPPED_NOTE });
    expect(scriptSyncPersistence('errored')).toEqual({ persistence: 'studio_only', persistenceNote: SCRIPT_SYNC_ERRORED_NOTE });
    expect(scriptSyncPersistence(undefined)).toEqual({});
    expect(scriptSyncPersistence('something new')).toEqual({});
  });

  test('a failed write says nothing about where the edit would have gone', () => {
    expect(withScriptSync({ error: 'boom', scriptSync: 'synced' })).toEqual({ error: 'boom' });
    expect(withScriptSync({ success: true })).toEqual({ success: true });
  });

  test('get_script_source on a place with no Rojo link reports a synced script', async () => {
    const { tools } = toolsAnswering({
      '/api/get-script-source': () => ({ instancePath: 'game.ServerScriptService.Main', className: 'Script', revision: 'r1', source: 'print(1)', lineCount: 1, scriptSync: 'synced' }),
    });
    const result = body(await tools.getScriptSource('game.ServerScriptService.Main'));
    expect(result.persistence).toBe('script_sync');
    expect(result).not.toHaveProperty('scriptSync');
  });

  test('get_script_source leaves persistence out for a script nothing syncs', async () => {
    const { tools } = toolsAnswering({
      '/api/get-script-source': () => ({ instancePath: 'game.ServerScriptService.Main', className: 'Script', revision: 'r1', source: 'print(1)', lineCount: 1 }),
    });
    const result = body(await tools.getScriptSource('game.ServerScriptService.Main'));
    expect(result).not.toHaveProperty('persistence');
  });

  test('an edit of a synced script is one Studio write, reported as saved by Script Sync', async () => {
    const { tools, calls } = toolsAnswering({
      '/api/edit-script-lines': (data) => {
        expect(data.planOnly).toBeUndefined();
        return { success: true, instancePath: 'game.ServerScriptService.Main', revision: 'r2', readBackRevision: 'r2', scriptSync: 'synced' };
      },
    });
    const result = body(await tools.editScriptLines('game.ServerScriptService.Main', 'print(1)', 'print(2)'));
    expect(calls).toEqual(['/api/edit-script-lines']);
    expect(result).toMatchObject({ success: true, persistence: 'script_sync' });
    expect(result).not.toHaveProperty('scriptSync');
  });

  test('an edit of a script the sync skips says the change stays in Studio', async () => {
    const { tools } = toolsAnswering({
      '/api/set-script-source': () => ({ success: true, instancePath: 'game.ServerScriptService.Main', revision: 'r2', scriptSync: 'skipped' }),
    });
    const result = body(await tools.setScriptSource('game.ServerScriptService.Main', 'print(2)', undefined, 'r1'));
    expect(result).toMatchObject({ persistence: 'studio_only', persistenceNote: SCRIPT_SYNC_SKIPPED_NOTE });
  });
});
