import * as fs from 'fs';
import * as path from 'path';
import * as vm from 'vm';
import { build as esbuildBuild } from 'esbuild';
import { describe, expect, test } from '@jest/globals';

/**
 * The plugin's place name, run outside Studio. GetProductInfo answers a name
 * Roblox's text filter hid as `########`, and Tessel showed that as the place.
 */

function repositoryRoot(): string {
  const cwd = process.cwd();
  return fs.existsSync(path.join(cwd, 'studio-plugin')) ? cwd : path.resolve(cwd, '../..');
}

type PlaceDisplayName = (publishedName: unknown, dataModelName: string, placeId: number) => string;

type PlaceNames = {
  placeDisplayName: PlaceDisplayName;
  publishedPlaceName: (id: number, now: number, lookup: (id: number) => string | undefined) => string | undefined;
};

async function loadPlaceNames(): Promise<PlaceNames> {
  const buildResult = await esbuildBuild({
    entryPoints: [path.join(repositoryRoot(), 'studio-plugin/src/modules/PlaceName.ts')],
    bundle: true,
    write: false,
    platform: 'node',
    format: 'cjs',
    target: 'node20',
    logLevel: 'silent',
  });
  const commonJsModule = { exports: {} as PlaceNames };
  const context = vm.createContext({
    module: commonJsModule,
    exports: commonJsModule.exports,
    typeIs: (value: unknown, kind: string) => typeof value === kind,
  });
  vm.runInContext(`
    String.prototype.size = function() { return String(this).length; };
    String.prototype.sub = function(start, end) { return String(this).slice(start - 1, end); };
  `, context);
  vm.runInContext(buildResult.outputFiles[0].text, context);
  return commonJsModule.exports;
}

async function loadPlaceDisplayName(): Promise<PlaceDisplayName> {
  return (await loadPlaceNames()).placeDisplayName;
}

describe('plugin place name', () => {
  test('only reuses a good name for the same published place for less than an hour', async () => {
    const { publishedPlaceName: read } = await loadPlaceNames();
    const calls: number[] = [];
    const lookup = (id: number) => {
      calls.push(id);
      return 'Place ' + calls.length;
    };
    expect(read(0, 1, lookup)).toBeUndefined();
    expect(read(7, 2, () => undefined)).toBeUndefined();
    expect(read(7, 3, () => '###')).toBeUndefined();
    expect(read(7, 4, lookup)).toBe('Place 1');
    expect(read(7, 3603.9, lookup)).toBe('Place 1');
    expect(read(7, 3604, lookup)).toBe('Place 2');
    expect(read(9, 3605, lookup)).toBe('Place 3');
    expect(calls).toEqual([7, 7, 9]);
  });

  test('a published name is used as it is, # signs inside it included', async () => {
    const placeDisplayName = await loadPlaceDisplayName();
    expect(placeDisplayName('Awaken Your Ego!', 'Awaken Your Ego!', 104628969529665)).toBe('Awaken Your Ego!');
    expect(placeDisplayName('Obby #1', 'Place1', 7)).toBe('Obby #1');
  });

  test('a filtered published name falls back to the place file, then the PlaceId', async () => {
    const placeDisplayName = await loadPlaceDisplayName();
    expect(placeDisplayName('########', 'Place1', 124737029844776)).toBe('Place1');
    expect(placeDisplayName('#### ###', '  ', 42)).toBe('PlaceId 42');
    expect(placeDisplayName(undefined, '', 42)).toBe('PlaceId 42');
  });

  test('an unpublished place is named by its file, else Unpublished place', async () => {
    const placeDisplayName = await loadPlaceDisplayName();
    expect(placeDisplayName(undefined, 'Baseplate', 0)).toBe('Baseplate');
    expect(placeDisplayName(undefined, '###', 0)).toBe('Unpublished place');
  });
});
