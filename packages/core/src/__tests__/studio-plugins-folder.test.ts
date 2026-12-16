import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { removeRetiredPlugins, RETIRED_PLUGIN_FILES } from '../studio-plugins-folder.js';

describe('removeRetiredPlugins', () => {
  let folder: string;

  beforeEach(() => {
    folder = fs.mkdtempSync(path.join(os.tmpdir(), 'tessel-plugins-'));
  });

  afterEach(() => {
    fs.rmSync(folder, { recursive: true, force: true });
  });

  test('removes the plugin files Tessel installed and leaves every other plugin', () => {
    for (const file of RETIRED_PLUGIN_FILES) fs.writeFileSync(path.join(folder, file), '<roblox/>');
    fs.writeFileSync(path.join(folder, 'RojoManagedPlugin.rbxm'), 'rojo');

    const result = removeRetiredPlugins(folder);

    expect(result).toEqual({ folder, removed: [...RETIRED_PLUGIN_FILES], failed: [] });
    expect(fs.readdirSync(folder)).toEqual(['RojoManagedPlugin.rbxm']);
  });

  test('removes nothing when the files are not there, or the folder is not', () => {
    expect(removeRetiredPlugins(folder)).toEqual({ folder, removed: [], failed: [] });
    const missing = path.join(folder, 'missing');
    expect(removeRetiredPlugins(missing)).toEqual({ folder: missing, removed: [], failed: [] });
  });

  test('names a file it could not remove, with the reason', () => {
    // A folder by the plugin's name cannot be unlinked.
    fs.mkdirSync(path.join(folder, RETIRED_PLUGIN_FILES[0]));

    const result = removeRetiredPlugins(folder);

    expect(result.removed).toEqual([]);
    expect(result.failed).toEqual([{ file: RETIRED_PLUGIN_FILES[0], reason: expect.any(String) }]);
  });
});
