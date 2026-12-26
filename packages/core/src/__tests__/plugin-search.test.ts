import * as fs from 'fs';
import * as path from 'path';
import * as vm from 'vm';
import { build as esbuildBuild, type Plugin } from 'esbuild';
import { afterAll, beforeAll, describe, expect, test } from '@jest/globals';
import { compilePoseAnimation } from '../animation/pose-compiler.js';

/** The plugin's handlers over a small tree, run outside Studio: its searches, and what execute_luau answers. */

function repositoryRoot(): string {
  const cwd = process.cwd();
  return fs.existsSync(path.join(cwd, 'studio-plugin')) ? cwd : path.resolve(cwd, '../..');
}

class FakeInstance {
  readonly children: FakeInstance[] = [];

  constructor(readonly ClassName: string, readonly Name: string, readonly Parent?: FakeInstance, public Source = '') {
    Parent?.children.push(this);
  }

  IsA(className: string): boolean {
    return className === this.ClassName || (className === 'LuaSourceContainer' && this.ClassName.endsWith('Script'));
  }
  GetChildren() { return [...this.children]; }
  GetDescendants(): FakeInstance[] { return this.children.flatMap((child) => [child, ...child.GetDescendants()]); }
  FindFirstChildWhichIsA(className: string) { return this.GetDescendants().find((item) => item.IsA(className)); }
  GetService() { return {}; }
  IsDescendantOf(ancestor: FakeInstance): boolean {
    return this.Parent !== undefined && (this.Parent === ancestor || this.Parent.IsDescendantOf(ancestor));
  }
}

/** Only what a Lua pattern of these tests uses, and the error Luau raises on one that is not well formed. */
function find(text: string, needle: string, init = 1, plain = false): [number | undefined, number | undefined] {
  if (plain) {
    const at = text.indexOf(needle, init - 1);
    return at < 0 ? [undefined, undefined] : [at + 1, at + needle.length];
  }
  const found = new RegExp(needle.replace(/(?<!%)-/g, '*?').replace(/%(.)/g, '\\$1')).exec(text);
  return found === null ? [undefined, undefined] : [found.index + 1, found.index + found[0].length];
}

type Handlers = Record<string, (request: Record<string, unknown>) => Record<string, unknown>>;

/** `file` is a source under studio-plugin/src/modules; what it imports is a stub of the same name. */
async function load<Exports = Handlers>(file: string, game = new FakeInstance('DataModel', 'game'), globals: { utils?: object } & Record<string, unknown> = {}): Promise<Exports> {
  const stubs: Plugin = {
    name: 'search-stubs',
    setup(build) {
      build.onResolve({ filter: /^\.\.?\// }, (args) => ({ path: args.path.replace(/^\.+\//, ''), namespace: 'stub' }));
      build.onResolve({ filter: /^@rbxts\/services$/ }, () => ({ path: 'services', namespace: 'stub' }));
      build.onLoad({ filter: /.*/, namespace: 'stub' }, (args) => ({ contents: `module.exports = globalThis.stubs["${args.path}"];` }));
    },
  };
  const built = await esbuildBuild({
    entryPoints: [path.join(repositoryRoot(), 'studio-plugin/src/modules', file)],
    bundle: true, write: false, platform: 'node', format: 'cjs', target: 'node20', logLevel: 'silent', plugins: [stubs],
  });
  const pathOf = (instance: FakeInstance): string => (instance.Parent ? `${pathOf(instance.Parent)}.${instance.Name}` : 'game');
  const commonJsModule = { exports: {} as Exports };
  const context = vm.createContext({
    module: commonJsModule,
    exports: commonJsModule.exports,
    game,
    stubs: {
      services: globals.services,
      Utils: {
        scanPaths: () => pathOf,
        getInstancePath: pathOf,
        getInstanceReference: (instance: FakeInstance) => `ref:${instance.Name}`,
        readScriptSource: (script: FakeInstance) => script.Source,
        applyScriptSource: (script: FakeInstance, source: string) => {
          script.Source = source;
          return { success: true };
        },
        splitLines: (text: string) => [text.split('\n')],
        ...globals.utils,
      },
      Recording: { beginRecording: () => 'recording', finishRecording: () => undefined },
      ScriptSyntax: { checkSyntax: () => ({}) },
      ScriptSync: { scriptSyncField: () => ({}) },
      SourceRevision: { sourceRevision: () => 'rev' },
      ScatterPlanner: {},
      RojoPlan: {},
      InstanceOutline: {},
      PlaceName: {},
    },
    string: { find, sub: (text: string, from: number, to?: number) => text.slice(from - 1, to), gsub: (text: string) => [text, 0] },
    pcall: (callback: () => unknown): [boolean, unknown] => {
      try {
        return [true, callback()];
      } catch (error) {
        return [false, error];
      }
    },
    tostring: String,
    pairs: (value: object) => (value instanceof Map ? [...value] : Object.entries(value)),
    typeIs: (value: unknown, kind: string) => (kind === 'table' ? typeof value === 'object' && value !== null : typeof value === kind),
    error: (message: unknown) => { throw new Error(String(message)); },
    math: { rad: (degrees: number) => degrees, huge: Infinity },
    ...globals,
  });
  Object.assign(context, { luauFind: find });
  vm.runInContext(`
    String.prototype.size = function() { return this.length; };
    String.prototype.lower = function() { return this.toLowerCase(); };
    String.prototype.sub = function(from, to) { return this.slice(from - 1, to); };
    String.prototype.find = function(needle, init, plain) { return luauFind(String(this), needle, init, plain); };
    Array.prototype.size = function() { return this.length; };
  `, context);
  vm.runInContext(built.outputFiles[0].text, context);
  return commonJsModule.exports;
}

// The requests and the tree are arrays of this realm, so roblox-ts's size() has to be here too.
beforeAll(() => { Object.defineProperty(Array.prototype, 'size', { value(this: unknown[]) { return this.length; }, configurable: true }); });
afterAll(() => { delete (Array.prototype as { size?: unknown }).size; });

/** A ModuleScript under a LocalScript under a Script, each with the same text. */
function scripts() {
  const game = new FakeInstance('DataModel', 'game');
  const main = new FakeInstance('Script', 'Main', game, 'Coins');
  const local = new FakeInstance('LocalScript', 'Local', main, 'Coins');
  const module = new FakeInstance('ModuleScript', 'Module', local, 'Coins');
  return { game, main, local, module };
}

describe('classFilter', () => {
  test.each([
    ['Script', ['game.Main']],
    ['LocalScript', ['game.Main.Local']],
    ['ModuleScript', ['game.Main.Local.Module']],
  ])('grep_scripts with %s reads that class alone, also under a script of another class', async (classFilter, paths) => {
    const { grepScripts } = await load('handlers/QueryHandlers.ts', scripts().game);
    const answer = grepScripts({ pattern: 'coins', classFilter });
    expect([...(answer.results as { instancePath: string }[])].map((entry) => entry.instancePath)).toEqual(paths);
    expect(answer.scriptsSearched).toBe(1);
  });

  test.each(['Script', 'LocalScript', 'ModuleScript'])('find_and_replace_in_scripts with %s writes that class alone', async (classFilter) => {
    const { game, main, local, module } = scripts();
    const { findAndReplaceInScripts } = await load('handlers/ScriptHandlers.ts', game);
    expect(findAndReplaceInScripts({ pattern: 'Coins', replacement: 'Gems', classFilter })).toMatchObject({ scriptsSearched: 1 });
    const written = [main, local, module].filter((script) => script.Source === 'Gems').map((script) => script.ClassName);
    expect(written).toEqual([classFilter]);
  });
});

describe('search_objects', () => {
  const game = new FakeInstance('DataModel', 'game');
  for (const name of ['Item-1', 'Rock (1)', 'Boss [Elite]', '100%', 'NestedModule', 'Other']) new FakeInstance('Part', name, game, '5 (max)');

  test.each([
    ['Item-1', ['Item-1']],
    ['rock (1)', ['Rock (1)']],
    ['Boss [Elite]', ['Boss [Elite]']],
    ['100%', ['100%']],
    // Not a well formed pattern: plain text, and no error.
    ['(', ['Rock (1)']],
    // A pattern still works.
    ['^nestEDmodule$', ['NestedModule']],
    ['^o.*r$', ['Other']],
  ])('finds %s as it is written, or as a pattern', async (query, names) => {
    const { searchObjects } = await load('handlers/QueryHandlers.ts', game);
    const { results } = searchObjects({ query }) as { results: { name: string }[] };
    expect([...results].map((entry) => entry.name)).toEqual(names);
  });

  test('a property value is found as it is written too', async () => {
    const { searchObjects } = await load('handlers/QueryHandlers.ts', game);
    expect(searchObjects({ query: '5 (max)', searchType: 'property', propertyName: 'Source' }).count).toBe(6);
  });
});

describe('a newer runtime in the same DataModel', () => {
  type Buffer = { install(kept?: unknown): void; stop(): unknown; query(options: { since?: number }, peer: string): { entries: { seq: number; message: string }[]; nextSince: number } };
  type Print = (message: string, kind: string) => void;

  test('takes over the log of the one before it, whose listener stops, so a cursor stays good', async () => {
    const listeners = new Set<Print>();
    const services = {
      RunService: { IsStudio: () => true, IsRunning: () => true },
      LogService: {
        GetLogHistory: () => [{ message: 'before Tessel', messageType: 'out', timestamp: 1 }],
        MessageOut: { Connect: (listener: Print) => { listeners.add(listener); return { Disconnect: () => listeners.delete(listener) }; } },
      },
    };
    const boot = () => load<Buffer>('RuntimeLogBuffer.ts', undefined, { services, Enum: { MessageType: {} }, DateTime: { now: () => ({ UnixTimestampMillis: 0 }) }, os: { clock: () => 0 }, utf8: { len: (text: string) => [text.length] } });
    const print: Print = (message, kind) => listeners.forEach((listener) => listener(message, kind));

    const first = await boot();
    first.install();
    print('one', 'out');
    const cursor = first.query({}, 'edit').nextSince;
    const second = await boot();
    second.install(first.stop());
    print('two', 'out');

    expect(listeners.size).toBe(1);
    expect([...second.query({ since: cursor }, 'edit').entries].map((entry) => entry.message)).toEqual(['two']);
    expect([...second.query({}, 'edit').entries].map((entry) => entry.message)).toEqual(['before Tessel', 'one', 'two']);
  });
});

test('a UI search builds no path to order siblings of one name: they all have the same', async () => {
  const playerGui = new FakeInstance('PlayerGui', 'PlayerGui');
  for (let row = 0; row < 50; row += 1) new FakeInstance('Frame', 'Row', playerGui);
  let paths = 0;
  const { resolveUiSelector } = await load<{ resolveUiSelector(context: object, selector: object): unknown[] }>('UISemantics.ts', undefined, {
    services: {}, utils: { getInstancePath: () => { paths += 1; return 'game.Row'; } },
  });
  expect(resolveUiSelector({ playerGui }, { name: 'Shop' })).toHaveLength(0);
  expect(paths).toBe(0);
});

describe('set_properties', () => {
  async function weld() {
    const game = new FakeInstance('DataModel', 'game');
    const knob = new FakeInstance('Part', 'Knob', game);
    const target = Object.assign(new FakeInstance('Weld', 'Weld', game), { Part0: knob as unknown, Part1: undefined as unknown, Note: 'old' });
    const { setProperties } = await load('handlers/PropertyHandlers.ts', game, {
      typeIs: (value: unknown, kind: string) => (kind === 'Instance' ? value instanceof FakeInstance : kind === 'table' ? typeof value === 'object' : typeof value === kind),
      utils: {
        resolveInstance: (name: string) => ({ 'game.Weld': target, 'game.Knob': knob })[name],
        convertPropertyValue: (_instance: unknown, _property: string, value: unknown) => value,
        samePropertyValue: (actual: unknown, requested: unknown) => actual === requested,
      },
    });
    return { knob, target, set: (properties: object) => setProperties({ instancePath: 'game.Weld', properties }) };
  }

  test('a path names the instance of a property that holds one, set or not', async () => {
    const { knob, target, set } = await weld();
    target.Part0 = target;
    expect(set({ Part0: 'game.Knob', Part1: 'game.Knob', Note: 'game.Knob' }).error).toBeUndefined();
    expect([target.Part0, target.Part1]).toEqual([knob, knob]);
    // A text property keeps the text.
    expect(target.Note).toBe('game.Knob');
  });

  test('a path to nothing changes nothing, and says which property', async () => {
    const { target, set } = await weld();
    expect(set({ Note: 'new', Part1: 'game.Gone' }).error).toContain('Part1 reference not found: game.Gone');
    expect(target.Note).toBe('old');
  });

  test('no value to set is an error, not a success of nothing: a null never reaches Studio', async () => {
    const { set } = await weld();
    expect(set({}).error).toContain('no value to set');
  });
});

describe('build_instances set on live instances', () => {
  /** A position and a turn: enough to see which of the two a step keeps. */
  class Frame {
    constructor(readonly at: number[] = [0, 0, 0], readonly turn = 0) {}
    static fromOrientation(_x: number, y: number) { return new Frame([0, 0, 0], y); }
    get Position() { return this.at; }
    get Rotation() { return new Frame([0, 0, 0], this.turn); }
    mul(other: Frame) { return new Frame(this.at.map((value, axis) => value + other.at[axis]), this.turn + other.turn); }
  }
  class Model extends FakeInstance {
    pivot = new Frame();
    GetPivot() { return this.pivot; }
    /** A model takes its children along. */
    PivotTo(next: Frame) {
      const moved = next.at.map((value, axis) => value - this.pivot.at[axis]);
      for (const child of this.children as Model[]) child.PivotTo(new Frame(child.pivot.at.map((value, axis) => value + moved[axis]), child.pivot.turn));
      this.pivot = next;
    }
    get placed() { return [...this.pivot.at, this.pivot.turn]; }
  }

  async function village() {
    const game = new FakeInstance('DataModel', 'game');
    const root = new Model('Model', 'Village', new FakeInstance('Workspace', 'Workspace', game));
    const house = new Model('Model', 'House', root);
    const door = new Model('Model', 'Door', house);
    door.pivot = new Frame([3, 0, 0]);
    const named: Record<string, FakeInstance> = { root, house, door, notes: new Model('Folder', 'Notes', root) };
    const { buildInstances } = await load('handlers/BuildHandlers.ts', game, {
      CFrame: class extends Frame {
        constructor(x: number | number[], y = 0, z = 0) { super(typeof x === 'number' ? [x, y, z] : x); }
      },
      utils: {
        resolveInstance: (name: string) => named[name],
        convertPropertyValue: (_instance: unknown, _property: string, value: unknown) => value,
        samePropertyValue: (actual: unknown, requested: unknown) => actual === requested && requested !== 'refused',
      },
    });
    return { house, door, build: (operations: object[]) => buildInstances({ path: 'root', operations }) };
  }

  test('a step keeps what the steps before it did', async () => {
    const { house, door, build } = await village();
    expect(build([
      { op: 'set', target: 'house', position: [200, 0, 0] },
      { op: 'set', target: 'door', rotation: [0, 90, 0] },
      { op: 'set', target: 'house', rotation: [0, 45, 0] },
    ]).error).toBeUndefined();
    expect(house.placed).toEqual([200, 0, 0, 45]);
    expect(door.placed).toEqual([203, 0, 0, 90]);
  });

  test('a later failure puts every placement back', async () => {
    const { house, door, build } = await village();
    expect(build([
      { op: 'set', target: 'house', position: [200, 0, 0] },
      { op: 'set', target: 'door', rotation: [0, 90, 0] },
      { op: 'set', target: 'door', properties: { Color: 'refused' } },
    ])).toMatchObject({ rolledBack: true });
    expect([house.placed, door.placed]).toEqual([[0, 0, 0, 0], [3, 0, 0, 0]]);
  });

  test('a target that has no placement is refused before anything changes', async () => {
    const { house, build } = await village();
    expect(build([{ op: 'set', target: 'house', position: [1, 0, 0] }, { op: 'set', target: 'notes', position: [1, 0, 0] }]).error)
      .toContain('apply to parts and models, not Folder. Nothing was changed');
    expect(house.placed).toEqual([0, 0, 0, 0]);
  });
});

test('a character build that fails takes the half-built character out', () => {
  // Plain Luau, which nothing here can run: the order is what matters.
  const source = fs.readFileSync(path.join(repositoryRoot(), 'studio-plugin/src/modules/avatar/CharacterBuilder.lua'), 'utf8');
  expect(source).toMatch(/onCreated\(character\)\n\tcharacter\.Parent = parent/);
  expect(source.slice(source.indexOf('function CharacterBuilder.build('))).toMatch(/pcall\(buildAndDescribe[\s\S]*if not built then[\s\S]*character:Destroy\(\)[\s\S]*error\(result, 0\)/);
});

describe('execute_luau', () => {
  test('print and warn keep what follows a nil, and the code stays on the line errors are counted from', async () => {
    const { buildWrapper } = await load<{ buildWrapper: (code: string) => string }>('LuauExec.ts');
    const lines = buildWrapper('print("hp", nil, "alive")').split('\n');
    // ipairs stops at the first nil; table.pack counts them.
    expect(lines.filter((line) => line.includes('for i, a in ipairs(args)'))).toEqual([]);
    expect(lines.filter((line) => line.includes('for i = 1, args.n do parts[i] = tostring(args[i]) end'))).toHaveLength(2);
    const offset = Number(/__mcp_LINE_OFFSET = (\d+)/.exec(lines.join('\n'))![1]);
    expect(lines[offset]).toBe('print("hp", nil, "alive")');
  });

  describe('a returned table', () => {
    class Vector3 {
      constructor(readonly text: string) {}
      toString() { return this.text; }
    }
    const kinds: [string, (value: unknown) => boolean][] = [['nil', (value) => value === undefined], ['table', (value) => value instanceof Map], ['Instance', (value) => value instanceof FakeInstance], ['Vector3', (value) => value instanceof Vector3]];
    const typeOf = (value: unknown) => kinds.find(([, is]) => is(value))?.[0] ?? typeof value;
    /** The engine's encoder: null for what JSON has no form for, and an error for a table inside itself. */
    const plain = (value: unknown, above: unknown[] = []): unknown => {
      if (!(value instanceof Map)) return typeof value === 'object' ? null : value;
      if (above.includes(value)) throw new Error('cyclic');
      const entries = [...value].map(([key, item]) => [key, plain(item, [...above, value])] as const);
      return entries.every(([key], index) => key === index + 1) ? entries.map(([, item]) => item) : Object.fromEntries(entries);
    };
    const HttpService = { JSONEncode: (value: unknown) => JSON.stringify(plain(value)) };
    const door = new FakeInstance('Model', 'Door', new FakeInstance('DataModel', 'game'));
    const format = async (value: unknown) => {
      const game = Object.assign(new FakeInstance('DataModel', 'game'), { GetService: () => HttpService });
      const { formatReturnValue } = await load<{ formatReturnValue: (value: unknown) => string }>('LuauExec.ts', game, {
        typeOf, typeIs: (item: unknown, kind: string) => typeOf(item) === kind, table: { clone: (source: Map<unknown, unknown>) => new Map(source) },
      });
      return formatReturnValue(value);
    };
    const table = (entries: Record<string, unknown>) => new Map(Object.entries(entries));
    const list = (...items: unknown[]) => new Map(items.map((item, index) => [index + 1, item]));

    test('says each value the engine has no JSON for, at any depth, and is itself unchanged', async () => {
      const given = table({ at: new Vector3('1, 2, 3'), seats: list(door, 'free'), hp: 100, alive: true });
      expect(JSON.parse(await format(given))).toEqual({ at: '1, 2, 3', seats: ['game.Door', 'free'], hp: 100, alive: true });
      expect(given.get('at')).toBeInstanceOf(Vector3);
    });

    test('keeps every entry of a table keyed by instances of one name', async () => {
      const twin = new FakeInstance('Model', 'Door', door.Parent);
      expect(JSON.parse(await format(new Map<unknown, unknown>([[door, 1], [twin, 2]])))).toEqual({ 'game.Door': 1, 'game.Door (2)': 2 });
    });

    test('one table in two places is written twice, and a cycle is still its address', async () => {
      const shared = list(new Vector3('0, 1, 0'));
      expect(JSON.parse(await format(table({ a: shared, b: shared })))).toEqual({ a: ['0, 1, 0'], b: ['0, 1, 0'] });
      const cyclic = table({ name: 'loop' });
      cyclic.set('self', cyclic);
      expect(await format(cyclic)).toBe(String(cyclic));
    });
  });
});

describe('held limbs and the keyframe cap', () => {
  const guard = (duration: number, middle = 0.5) => ({
    name: 'Guard', rig: 'R15', loop: true,
    keyframes: [0, duration / 2, duration].map((time, index) => ({
      time, joints: { Root: { position: [0, index === 1 ? -0.05 : 0, 0] }, RightShoulder: { aimAt: [-0.2, index === 1 ? middle : 0.5, 0.8] }, LeftShoulder: { grip: 0.45 }, Weapon: {} },
    })),
  });
  const planted = (duration: number, last = {}) => ({
    name: 'Idle', rig: 'R15', loop: true,
    keyframes: [0, duration / 2, duration].map((time, index) => ({
      time, joints: { Root: { position: [0, index === 1 ? -0.1 : 0, 0] }, LeftHip: { aimAt: [-0.6, -2.8, 0.2] }, RightHip: { aimAt: [0.6, -2.8, -0.2] }, ...(index === 2 ? last : {}) },
    })),
  });
  const keys = (input: object) => {
    const result = compilePoseAnimation(input);
    return result.ok ? result.sequence.keyframes.length : result.errors;
  };

  test('a grip is solved on the same times as a planted hand, so a 3.5 s guard compiles', () => {
    expect(keys(guard(2))).toBe(121);
    expect(keys(guard(3.5))).toBe(213);
    // With no planted limb beside it, a grip keeps its own grid.
    expect(keys(guard(3.95, 0.55))).toBe(239);
  });

  test('a hold that is too long is refused for its own keys, not for turns nothing makes', () => {
    expect(keys(planted(10))).toEqual([
      'keyframes: it would have 301 keyframes; at most 240. 298 of them hold a planted limb (solved every 1/30 s) or a grip (every 1/60 s): hold for a shorter time, or make the animation shorter',
    ]);
  });
});
