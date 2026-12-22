import * as fs from 'fs';
import * as path from 'path';
import * as vm from 'vm';
import { build as esbuildBuild } from 'esbuild';
import { beforeAll, describe, expect, test } from '@jest/globals';

import { BridgeService } from '../bridge-service.js';
import { RobloxStudioTools } from '../tools/index.js';

/**
 * The outline get_project_structure {properties: true} gives: each instance on one line with what it changed.
 * Run outside Studio, with the engine's reflection and IsPropertyModified faked.
 */

function repositoryRoot(): string {
  const cwd = process.cwd();
  return fs.existsSync(path.join(cwd, 'studio-plugin')) ? cwd : path.resolve(cwd, '../..');
}

/** A Roblox value as the fakes write it: `typeOf` reads `kind`. */
const typed = (kind: string, fields: Record<string, unknown>) => ({ kind, ...fields });
const vector2 = (X: number, Y: number) => typed('Vector2', { X, Y });
const udim = (Scale: number, Offset: number) => typed('UDim', { Scale, Offset });
const enumItem = (Name: string) => typed('EnumItem', { Name });

/** An array as roblox-ts reads one: its length is `size()`. */
const sized = <T>(values: T[]): T[] => Object.defineProperty(values, 'size', { value: () => values.length });

class FakeInstance {
  readonly children: FakeInstance[] = [];
  readonly kind = 'Instance';
  attributes = new Map<string, unknown>();
  tags: string[] = [];

  constructor(readonly ClassName: string, readonly Name: string, parent?: FakeInstance, readonly changed: Record<string, unknown> = {}) {
    Object.assign(this, changed);
    parent?.children.push(this);
  }

  GetChildren() { return sized([...this.children]); }
  GetDescendants(): FakeInstance[] { return sized(this.children.flatMap((child) => [child, ...child.GetDescendants()])); }
  GetAttributes() { return this.attributes; }
  GetTags() { return this.tags; }
  IsA(className: string) { return className === this.ClassName || (className === 'LuaSourceContainer' && /Script$/.test(this.ClassName)); }
  IsPropertyModified(name: string) {
    if (/^(?:TextBounds|ClassName)$/.test(name)) throw new Error('read-only');
    return name in this.changed;
  }
}

const readable = (Name: string, extra: Record<string, unknown> = {}) => ({ Name, Permits: { Read: {} }, Display: {}, ...extra });
const GUI = ['AnchorPoint', 'Position', 'Rotation', 'Size', 'ZIndex', 'Name', 'Parent', 'ClassName'].map((name) => readable(name));
const REFLECTED: Record<string, unknown[]> = {
  Frame: GUI,
  ImageLabel: [...GUI, readable('Image'), readable('ImageContent'), readable('SliceCenter')],
  Attachment: [readable('CFrame')],
  TextLabel: [...GUI, readable('Text'), readable('Font'), readable('FontFace'), readable('TextBounds'), readable('TextWrap', { Display: { DeprecationMessage: 'old' } }), { Name: 'Hidden' }],
  Part: ['CFrame', 'Position', 'Orientation', 'Rotation', 'AssemblyMass', 'Color', 'BrickColor'].map((name) => readable(name)),
  UIGradient: [readable('Transparency'), readable('Color'), readable('Rotation')],
  UIPadding: [readable('PaddingTop')],
  UICorner: ['BottomLeftRadius', 'CornerRadius', 'TopLeftRadius'].map((name) => readable(name)),
  LocalScript: [readable('Enabled'), readable('Source')],
};

type Outline = {
  outline(root: FakeInstance, maxDepth: number, maxChars: number, tools: Record<string, unknown>): { outline: string; instances: number; shown: number; truncated?: string };
  changedProperties(instance: FakeInstance, pathOf: (instance: FakeInstance) => string): Map<string, string>;
};

async function loadOutline(): Promise<Outline> {
  const built = await esbuildBuild({
    entryPoints: [path.join(repositoryRoot(), 'studio-plugin/src/modules/InstanceOutline.ts')],
    bundle: true, write: false, platform: 'node', format: 'cjs', target: 'node20', logLevel: 'silent',
  });
  const commonJsModule = { exports: {} as Outline };
  const context = vm.createContext({
    module: commonJsModule,
    exports: commonJsModule.exports,
    game: {
      GetService: (name: string) => (name === 'HttpService'
        ? { JSONEncode: (value: unknown) => JSON.stringify(value) }
        : { GetPropertiesOfClass: (className: string) => REFLECTED[className] }),
    },
    math: { abs: Math.abs, round: Math.round, deg: (radians: number) => (radians * 180) / Math.PI },
    string: {
      sub: (text: string, start: number, end: number) => text.slice(start - 1, end),
      rep: (text: string, count: number) => text.repeat(count),
      format: (_form: string, value: number) => String(Number(value.toPrecision(3))),
      match: (text: string, pattern: string) => [new RegExp(pattern.replaceAll('%.', '\\.')).exec(text)?.at(-1)],
    },
    tostring: String,
    pairs: (value: Map<string, unknown>) => [...value],
    pcall: (callback: () => unknown) => { try { return [true, callback()]; } catch (error) { return [false, error]; } },
    typeOf: (value: unknown) => (typeof value === 'object' && value !== null ? (value as { kind: string }).kind : typeof value),
  });
  vm.runInContext('String.prototype.size = function() { return this.length; }; Array.prototype.size = function() { return this.length; };', context);
  vm.runInContext(built.outputFiles[0].text, context);
  return commonJsModule.exports;
}

describe('get_project_structure with properties', () => {
  test('reads one named subtree, in the DataModel asked for', async () => {
    const tools = new RobloxStudioTools(new BridgeService());
    const calls: unknown[][] = [];
    // The plugin round trip, replaced.
    (tools as unknown as { _callSingle: unknown })._callSingle = async (...call: unknown[]) => { calls.push(call); return {}; };

    await expect(tools.getProjectStructure('game', undefined, undefined, 'place', undefined, true)).rejects.toThrow('properties reads one subtree');
    await tools.getProjectStructure('game.StarterGui.Shop', 4, undefined, 'place', undefined, true, 'client-1');
    await tools.getProjectStructure(undefined, undefined, undefined, 'place', 'ir:1', true);
    await tools.getProjectStructure('game.Workspace');

    expect(calls.map(([endpoint, data, target, instance]) => [endpoint, JSON.parse(JSON.stringify(data)), target, instance])).toEqual([
      ['/api/project-structure', { path: 'game.StarterGui.Shop', maxDepth: 4, properties: true }, 'client-1', 'place'],
      ['/api/project-structure', { instanceRef: 'ir:1', properties: true }, undefined, 'place'],
      ['/api/project-structure', { path: 'game.Workspace' }, undefined, undefined],
    ]);
  });
});

describe('the outline of an instance tree', () => {
  let module: Outline;
  beforeAll(async () => { module = await loadOutline(); });
  const tools = { pathOf: (instance: FakeInstance) => `game.${instance.Name}`, refOf: (instance: FakeInstance) => `ir:${instance.Name}`, linesOf: () => 12 };
  const outline = (root: FakeInstance, maxDepth = 50, maxChars = 22_000) => module.outline(root, maxDepth, maxChars, tools);

  test('each instance is one line with what it changed, in the form the write tools take', () => {
    const window = new FakeInstance('Frame', 'Window', undefined, {
      Size: typed('UDim2', { X: udim(0.200000003, 0), Y: udim(0.1, -4) }), AnchorPoint: vector2(0.5, 0.5), ZIndex: 3,
    });
    new FakeInstance('TextLabel', 'Title', window, {
      Text: 'Buy "now"\nopen', Font: enumItem('GothamBold'), TextWrap: true, Hidden: 1,
      FontFace: typed('Font', { Family: 'rbxasset://fonts/families/GothamSSm.json', Weight: enumItem('Bold'), Style: enumItem('Normal') }),
    });
    new FakeInstance('UIPadding', 'UIPadding', window, { PaddingTop: udim(0.00123456, 0) });
    new FakeInstance('UIGradient', 'Fade', window, {
      Transparency: typed('NumberSequence', { Keypoints: [{ Time: 0, Value: 1, Envelope: 0 }, { Time: 1, Value: 0, Envelope: 0.1 }] }),
      Color: typed('ColorSequence', { Keypoints: [{ Time: 0, Value: typed('Color3', { R: 1, G: 0.13725, B: 0 }) }, { Time: 1, Value: typed('Color3', { R: 0, G: 0, B: 0 }) }] }),
    });
    new FakeInstance('UIGradient', 'Plain', window, {
      Transparency: typed('NumberSequence', { Keypoints: [{ Time: 0, Value: 0.5, Envelope: 0 }, { Time: 1, Value: 0.5, Envelope: 0 }] }),
      Color: typed('ColorSequence', { Keypoints: [{ Time: 0, Value: typed('Color3', { R: 1, G: 0, B: 0 }) }, { Time: 1, Value: typed('Color3', { R: 1, G: 0, B: 0 }) }] }),
    });
    new FakeInstance('ImageLabel', 'Panel', window, { SliceCenter: typed('Rect', { Min: { X: 50, Y: 50 }, Max: { X: 226, Y: 226 } }) });
    new FakeInstance('Attachment', 'Grip', window, {
      CFrame: typed('CFrame', { X: 0, Y: 0, Z: 2.5, ToOrientation: () => [0, -Math.PI / 2, 0] }),
    });
    const script = new FakeInstance('LocalScript', 'Open', window);
    script.attributes.set('Speed', 2);
    script.tags.push('Shop');

    expect(outline(window).outline.split('\n')).toEqual([
      'Window : Frame AnchorPoint=[0.5,0.5] Size=[0.2,0,0.1,-4] ZIndex=3',
      '  Title : TextLabel Text="Buy \\"now\\"\\nopen" FontFace={Family:"GothamSSm",Weight:"Bold"}',
      '  UIPadding : UIPadding PaddingTop=[0.00123,0]',
      '  Fade : UIGradient Transparency=[{time:0,value:1},{time:1,value:0,envelope:0.1}] Color=[{time:0,value:[1,0.1373,0]},{time:1,value:[0,0,0]}]',
      '  Plain : UIGradient Transparency=0.5 Color=[1,0,0]',
      '  Panel : ImageLabel SliceCenter=[50,50,226,226]',
      '  Grip : Attachment CFrame={position:[0,0,2.5],rotation:[0,-90,0]}',
      '  Open : LocalScript @Speed=2 #Shop lines=12',
    ]);
  });

  test('a part says its place once, an image its id once and a corner its radius once', () => {
    const part = new FakeInstance('Part', 'Door', undefined, {
      CFrame: typed('CFrame', {}), Position: typed('Vector3', { X: 1, Y: -0, Z: -2.4e-7 }), Rotation: 1, AssemblyMass: 4,
      Color: typed('Color3', { R: 1, G: 0, B: 0 }), BrickColor: 'Really red',
    });
    new FakeInstance('ImageLabel', 'Icon', part, { Image: 'rbxassetid://1', ImageContent: typed('Content', { Uri: 'rbxassetid://1' }) });
    new FakeInstance('ImageLabel', 'Drawn', part, { Image: 'rbxassetid://1', ImageContent: typed('Content', { Uri: 'object' }) });
    new FakeInstance('UICorner', 'Corner', part, { CornerRadius: udim(0.1, 0), TopLeftRadius: udim(0.1, 0), BottomLeftRadius: udim(0, 0) });
    expect(outline(part).outline.split('\n')).toEqual([
      'Door : Part Position=[1,0,0] Color=[1,0,0]',
      '  Icon : ImageLabel Image="rbxassetid://1"',
      '  Drawn : ImageLabel Image="rbxassetid://1" ImageContent="object"',
      '  Corner : UICorner BottomLeftRadius=[0,0] CornerRadius=[0.1,0]',
    ]);
  });

  test('siblings of one name carry a ref, and a depth limit says how many children are below', () => {
    const root = new FakeInstance('Frame', 'List');
    new FakeInstance('Frame', 'Inner', new FakeInstance('Frame', 'Row', root));
    new FakeInstance('Frame', 'Row', root);
    expect(outline(root, 1).outline.split('\n')).toEqual(['List : Frame', '  Row : Frame ref=ir:Row (1 children below)', '  Row : Frame ref=ir:Row']);
  });

  test('a tree over the limit stops at a whole line and names the branches it left out', () => {
    const root = new FakeInstance('Frame', 'Root');
    for (const name of ['A', 'B', 'C', 'D']) new FakeInstance('Frame', 'Child', new FakeInstance('Frame', name, root));
    const cut = outline(root, 50, 50);
    expect(cut.outline.split('\n')).toEqual(['Root : Frame', '  A : Frame', '    Child : Frame']);
    expect(cut).toMatchObject({ instances: 9, shown: 3 });
    expect(cut.truncated).toMatch(/game\.B, game\.C, game\.D\. Pass one of these/);
  });
});
