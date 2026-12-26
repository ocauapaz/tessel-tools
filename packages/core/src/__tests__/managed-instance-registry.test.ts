import { spawn } from 'node:child_process';
import { once } from 'node:events';
import * as fs from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';
import { pathToFileURL } from 'node:url';

describe('ManagedInstanceRegistry lock lifecycle', () => {
  test('a lock retry does not keep an otherwise idle Node process alive', async () => {
    const registryDir = await fs.mkdtemp(path.join(os.tmpdir(), 'robloxstudio-mcp-lock-test-'));
    const lockDir = path.join(registryDir, '.lock');
    await fs.mkdir(lockDir);
    await fs.writeFile(path.join(lockDir, 'owner.json'), JSON.stringify({
      pid: process.pid,
      token: 'active-parent-test-lock',
      createdAt: Date.now(),
    }));

    const registryModuleUrl = pathToFileURL(path.resolve(process.cwd(), 'src/managed-instance-registry.ts')).href;
    // This subprocess loads the source module at runtime to exercise real process-exit behavior.
    const child = spawn(process.execPath, [
      '--import',
      'tsx',
      '--input-type=module',
      '--eval',
      [
        'const { ManagedInstanceRegistry } = await import(process.env.TEST_REGISTRY_MODULE_URL);',
        'void new ManagedInstanceRegistry(process.env.TEST_REGISTRY_DIR).listOpen({ currentBootId: "child-test" });',
      ].join('\n'),
    ], {
      env: {
        ...process.env,
        TEST_REGISTRY_DIR: registryDir,
        TEST_REGISTRY_MODULE_URL: registryModuleUrl,
      },
      stdio: 'ignore',
    });
    const exited = once(child, 'exit');

    try {
      // No limit in seconds, which a full PC would pass: a child that the retry keeps alive waits
      // for the lock until its own limit, throws and ends with code 1.
      expect(await exited).toEqual([0, null]);
    } finally {
      if (child.exitCode === null && child.signalCode === null) {
        child.kill();
        await exited;
      }
      await fs.rm(registryDir, { recursive: true, force: true });
    }
  });
});
