import * as fs from 'fs';
import * as path from 'path';
import * as vm from 'vm';
import { build as esbuildBuild } from 'esbuild';
import { beforeAll, describe, expect, test } from '@jest/globals';

/**
 * How interact_ui and inspect_ui read a live UI path, run outside Studio. Agents name an element from PlayerGui down
 * or through Players.LocalPlayer; both failed with ui_target_not_found on an element that was there.
 */

function repositoryRoot(): string {
  const cwd = process.cwd();
  return fs.existsSync(path.join(cwd, 'studio-plugin')) ? cwd : path.resolve(cwd, '../..');
}

class FakeInstance {
  Parent: FakeInstance | undefined;
  readonly children: FakeInstance[] = [];
  LocalPlayer?: FakeInstance;

  constructor(readonly ClassName: string, readonly Name: string, parent?: FakeInstance) {
    this.Parent = parent;
    parent?.children.push(this);
  }

  FindFirstChild(name: string) { return this.children.find((child) => child.Name === name); }
  GetChildren() { return [...this.children]; }
  IsA(className: string) { return className === this.ClassName || (className === 'GuiObject' && this.ClassName === 'TextButton'); }
  IsDescendantOf(ancestor: FakeInstance): boolean {
    return this.Parent !== undefined && (this.Parent === ancestor || this.Parent.IsDescendantOf(ancestor));
  }
}

type Context = { player: FakeInstance; playerGui: FakeInstance };
type Semantics = {
  getUiSelector(request: Record<string, unknown>): Record<string, unknown>;
  resolveUiSelector(context: Context, selector: Record<string, unknown>): FakeInstance[];
  resolveUiRoot(context: Context, request: { path?: string }): FakeInstance | { errorCode?: string };
};

async function loadSemantics(game: FakeInstance): Promise<Semantics> {
  const buildResult = await esbuildBuild({
    entryPoints: [path.join(repositoryRoot(), 'studio-plugin/src/modules/UISemantics.ts')],
    bundle: true,
    write: false,
    platform: 'node',
    format: 'cjs',
    target: 'node20',
    logLevel: 'silent',
    plugins: [{
      name: 'roblox-services',
      setup(build) {
        build.onResolve({ filter: /^@rbxts\/services$/ }, () => ({ path: 'services', namespace: 'stub' }));
        build.onLoad({ filter: /.*/, namespace: 'stub' }, () => ({
          contents: 'module.exports = new Proxy({}, { get: () => ({}) });',
        }));
      },
    }],
  });
  const commonJsModule = { exports: {} as Semantics };
  const context = vm.createContext({
    module: commonJsModule,
    exports: commonJsModule.exports,
    game: Object.assign(game, {
      GetService: (name: string) => {
        const service = game.FindFirstChild(name);
        if (service !== undefined) return service;
        if (name === 'HttpService') return { GenerateGUID: () => 'session' };
        if (name === 'ScriptEditorService') return {};
        throw new Error(`'${name}' is not a valid Service name`);
      },
    }),
    pcall: (callback: () => unknown) => {
      try {
        return [true, callback()];
      } catch (error) {
        return [false, error];
      }
    },
    typeIs: (value: unknown, kind: string) => (kind === 'table' ? typeof value === 'object' && value !== null : typeof value === kind),
  });
  vm.runInContext(`
    String.prototype.size = function() { return this.length; };
    String.prototype.sub = function(start, end) { return String(this).slice(start - 1, end); };
    String.prototype.gsub = function(search, replacement) { return [String(this).split(search).join(replacement), 0]; };
    String.prototype.match = function(pattern) {
      const found = new RegExp(pattern.replaceAll('%a', 'A-Za-z').replaceAll('%w', 'A-Za-z0-9')).exec(String(this));
      return [found === null ? undefined : found[0]];
    };
    Array.prototype.size = function() { return this.length; };
  `, context);
  vm.runInContext(buildResult.outputFiles[0].text, context);
  return commonJsModule.exports;
}

describe('live UI paths', () => {
  const game = new FakeInstance('DataModel', 'game');
  const players = new FakeInstance('Players', 'Players', game);
  const player = new FakeInstance('Player', 'Ana', players);
  players.LocalPlayer = player;
  const playerGui = new FakeInstance('PlayerGui', 'PlayerGui', player);
  const hud = new FakeInstance('TextButton', 'Hud', new FakeInstance('ScreenGui', 'Interface', playerGui));
  const shop = new FakeInstance('TextButton', 'Shop', hud);
  const odd = new FakeInstance('TextButton', 'Buy now', new FakeInstance('ScreenGui', 'My Shop', playerGui));
  // The place's own copy, which no playtest shows.
  const starterGui = new FakeInstance('StarterGui', 'StarterGui', game);
  new FakeInstance('TextButton', 'Shop', new FakeInstance('ScreenGui', 'Interface', starterGui));
  let semantics: Semantics;
  beforeAll(async () => { semantics = await loadSemantics(game); });

  const find = (selector: Record<string, unknown>) =>
    semantics.resolveUiSelector({ player, playerGui }, semantics.getUiSelector({ selector }));

  test.each([
    'game.Players.Ana.PlayerGui.Interface.Hud.Shop',
    'game.Players.LocalPlayer.PlayerGui.Interface.Hud.Shop',
    'Players.LocalPlayer.PlayerGui.Interface.Hud.Shop',
    'PlayerGui.Interface.Hud.Shop',
    'Interface.Hud.Shop',
  ])('a selector finds the element at %s', (uiPath) => {
    expect(find({ path: uiPath })).toEqual([shop]);
  });

  test('a path with quoted names is read from PlayerGui too', () => {
    expect(find({ path: '["My Shop"]["Buy now"]' })).toEqual([odd]);
  });

  test('the other fields of a selector still have to match, and a path outside PlayerGui finds nothing', () => {
    expect(find({ path: 'Interface.Hud.Shop', name: 'Hud' })).toEqual([]);
    expect(find({ path: 'game.StarterGui.Interface.Shop' })).toEqual([]);
    expect(find({ path: 'Interface.Hud.Missing' })).toEqual([]);
  });

  test('a ref and a path together name one element', () => {
    const { ref } = (semantics as unknown as { safeIdentity(instance: FakeInstance): { ref: string } }).safeIdentity(shop);
    expect(find({ ref, path: 'Interface.Hud.Shop' })).toEqual([shop]);
    expect(find({ ref, path: 'Interface.Hud' })).toEqual([]);
  });

  test('an inspection root is read the same way, and one outside PlayerGui says so', () => {
    const root = (uiPath: string) => semantics.resolveUiRoot({ player, playerGui }, { path: uiPath });
    expect(root('Interface.Hud')).toBe(hud);
    expect(root('PlayerGui')).toBe(playerGui);
    expect(root('game.StarterGui.Interface')).toMatchObject({ errorCode: 'invalid_ui_root' });
    expect(root('Interface.Missing')).toMatchObject({ errorCode: 'ui_root_not_found' });
  });
});
