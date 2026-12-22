import * as fs from 'fs';
import * as path from 'path';
import * as vm from 'vm';
import { build as esbuildBuild } from 'esbuild';

/**
 * The plugin's own property conversion, run outside Studio. A model sent
 * build_instances Color [107, 64, 31] meaning brown; Color3.new took it without
 * complaint and the cart came out pale blue, which only a screenshot showed.
 */

function repositoryRoot(): string {
  const cwd = process.cwd();
  return fs.existsSync(path.join(cwd, 'studio-plugin')) ? cwd : path.resolve(cwd, '../..');
}

class Color3 {
  constructor(readonly R: number, readonly G: number, readonly B: number) {}
}
class Vector3 {
  constructor(readonly X: number, readonly Y: number, readonly Z: number) {}
}
class UDim {
  constructor(readonly Scale: number, readonly Offset: number) {}
}
class PhysicalProperties {
  readonly values: number[];
  constructor(...values: number[]) { this.values = values; }
}

class Rect {
  readonly values: number[];
  constructor(...values: number[]) { this.values = values; }
}
class Font {
  constructor(readonly Family: string, readonly Weight = 'Regular', readonly Style = 'Normal') {}
  static fromEnum(item: string) { return new Font(`enum:${item}`); }
  static fromName(name: string, weight?: string, style?: string) { return new Font(`rbxasset://fonts/families/${name}.json`, weight, style); }
}
/** An Enum as Luau reads one: an item it does not have is an error. */
const enumOf = (type: string, ...names: string[]) => new Proxy({}, {
  get: (_target, name) => {
    if (names.includes(String(name))) return name;
    throw new Error(`${String(name)} is not a valid member of "Enum.${type}"`);
  },
});

type Convert = (instance: object, property: string, value: unknown) => unknown;

async function loadConvert(): Promise<Convert> {
  const buildResult = await esbuildBuild({
    entryPoints: [path.join(repositoryRoot(), 'studio-plugin/src/modules/Utils.ts')],
    bundle: true,
    write: false,
    platform: 'node',
    format: 'cjs',
    target: 'node20',
    logLevel: 'silent',
  });
  const commonJsModule = { exports: {} as unknown };
  const context = vm.createContext({
    module: commonJsModule,
    exports: commonJsModule.exports,
    console,
    Color3,
    Vector3,
    UDim,
    PhysicalProperties,
    Rect,
    Font,
    Enum: { Font: enumOf('Font', 'FredokaOne'), FontWeight: enumOf('FontWeight', 'Bold', 'Regular'), FontStyle: enumOf('FontStyle', 'Italic', 'Normal') },
    string: { find: (text: string, pattern: string) => { const at = text.indexOf(pattern); return at < 0 ? [undefined] : [at + 1]; } },
    math: Math,
    game: { GetService: () => ({ GenerateGUID: () => 'plugin-color3-session' }) },
    typeIs: (value: unknown, kind: string) => (kind === 'table' ? typeof value === 'object' && value !== null : typeof value === kind),
    typeOf: (value: unknown) =>
      value instanceof Color3 ? 'Color3' : value instanceof Vector3 ? 'Vector3' : value instanceof UDim ? 'UDim' : value instanceof Rect ? 'Rect' : value instanceof Font ? 'Font' : typeof value,
    tostring: (value: unknown) => String(value),
    pcall: (callback: (...args: unknown[]) => unknown, ...args: unknown[]) => {
      try {
        return [true, callback(...args)];
      } catch (error) {
        return [false, error instanceof Error ? error.message : error];
      }
    },
    error: (message: unknown) => {
      throw new Error(String(message));
    },
    warn: () => undefined,
  });
  vm.runInContext(`
    Array.prototype.size = function() { return this.length; };
    String.prototype.lower = function() { return String(this).toLowerCase(); };
    String.prototype.gsub = function(search, replacement) {
      const parts = String(this).split(search);
      return [parts.join(replacement), parts.length - 1];
    };
    String.prototype.size = function() { return String(this).length; };
    String.prototype.sub = function(start, end) { return String(this).slice(start - 1, end); };
  `, context);
  vm.runInContext(buildResult.outputFiles[0].text, context);
  const exported = commonJsModule.exports as { default?: { convertPropertyValue?: Convert }; convertPropertyValue?: Convert };
  const convert = exported.default?.convertPropertyValue ?? exported.convertPropertyValue;
  if (!convert) throw new Error('Utils does not export convertPropertyValue');
  return convert;
}

describe('plugin Color3 conversion', () => {
  const part = { Color: new Color3(0.5, 0.5, 0.5) };

  // The values under test are made in this realm, not the module's, so they
  // need roblox-ts's size() here too: Luau's # of an array, and 0 for a table
  // with only named keys, such as { R, G, B }.
  beforeAll(() => {
    Object.defineProperty(Object.prototype, 'size', {
      configurable: true,
      value(this: unknown) {
        return Array.isArray(this) ? this.length : 0;
      },
    });
  });
  afterAll(() => {
    delete (Object.prototype as unknown as { size?: unknown }).size;
  });

  test('0-1 components become a Color3, as arrays or R/G/B objects', async () => {
    const convert = await loadConvert();
    expect(convert(part, 'Color', [0.42, 0.25, 0.12])).toEqual(new Color3(0.42, 0.25, 0.12));
    expect(convert(part, 'Color', { R: 0, G: 1, B: 0.5 })).toEqual(new Color3(0, 1, 0.5));
  });

  test('0-255 components are refused with the fix, not stored as another colour', async () => {
    const convert = await loadConvert();
    expect(() => convert(part, 'Color', [107, 64, 31])).toThrow(/0 to 1, got \[107, 64, 31\]; divide 0-255 values by 255/);
    expect(() => convert(part, 'Color', { R: 107, G: 64, B: 31 })).toThrow(/0 to 1/);
    expect(() => convert(part, 'Color', [-0.1, 0, 0])).toThrow(/0 to 1/);
  });

  test('a Color3-typed property under another name is checked the same way', async () => {
    const convert = await loadConvert();
    const light = { Ambient: new Color3(0, 0, 0) };
    expect(() => convert(light, 'Ambient', [200, 200, 200])).toThrow(/0 to 1/);
    expect(convert(light, 'Ambient', [0.2, 0.2, 0.2])).toEqual(new Color3(0.2, 0.2, 0.2));
  });
});

// A run stopped a 60-part build, after 27,000 tokens of reasoning, to find out how a part's physics are passed.
describe('plugin PhysicalProperties conversion', () => {
  beforeAll(() => {
    Object.defineProperty(Object.prototype, 'size', {
      configurable: true,
      value(this: unknown) {
        return Array.isArray(this) ? this.length : 0;
      },
    });
  });
  afterAll(() => {
    delete (Object.prototype as unknown as { size?: unknown }).size;
  });

  test('CustomPhysicalProperties takes three or five numbers, or the named fields, on a part that has none yet', async () => {
    const convert = await loadConvert();
    const part = { CustomPhysicalProperties: undefined };
    expect(convert(part, 'CustomPhysicalProperties', [2.6, 0.55, 0.3])).toEqual(new PhysicalProperties(2.6, 0.55, 0.3));
    expect(convert(part, 'CustomPhysicalProperties', [2.6, 0.55, 0.3, 1, 2])).toEqual(new PhysicalProperties(2.6, 0.55, 0.3, 1, 2));
    expect(convert(part, 'CustomPhysicalProperties', { Density: 1, Friction: 0.4, Elasticity: 0.2 })).toEqual(new PhysicalProperties(1, 0.4, 0.2));
    expect(convert(part, 'CustomPhysicalProperties', { Density: 1, Friction: 0.4, Elasticity: 0.2, ElasticityWeight: 3 }))
      .toEqual(new PhysicalProperties(1, 0.4, 0.2, 1, 3));
  });

  test('a value in another form is refused with the form to send', async () => {
    const convert = await loadConvert();
    const part = { CustomPhysicalProperties: undefined };
    expect(() => convert(part, 'CustomPhysicalProperties', [1, 2])).toThrow(/CustomPhysicalProperties is \[density, friction, elasticity\]/);
    expect(() => convert(part, 'CustomPhysicalProperties', { Density: 'heavy', Friction: 1, Elasticity: 1 })).toThrow(/CustomPhysicalProperties is/);
  });
});

// UIPadding.PaddingLeft [0, 8] once reached Studio as a table: "Unable to assign property".
describe('plugin UDim conversion', () => {
  beforeAll(() => {
    Object.defineProperty(Object.prototype, 'size', {
      configurable: true,
      value(this: unknown) {
        return Array.isArray(this) ? this.length : 0;
      },
    });
  });
  afterAll(() => {
    delete (Object.prototype as unknown as { size?: unknown }).size;
  });

  test('a UDim property takes [scale, offset] or {Scale, Offset}', async () => {
    const convert = await loadConvert();
    const padding = { PaddingLeft: new UDim(0, 0) };
    expect(convert(padding, 'PaddingLeft', [0, 8])).toEqual(new UDim(0, 8));
    expect(convert(padding, 'PaddingLeft', { Scale: 0.1 })).toEqual(new UDim(0.1, 0));
    expect(convert({ CornerRadius: new UDim(0, 0) }, 'CornerRadius', { Scale: 0, Offset: 12 })).toEqual(new UDim(0, 12));
  });

  test('another shape is refused with the UDim format', async () => {
    const convert = await loadConvert();
    const corner = { CornerRadius: new UDim(0, 0) };
    expect(() => convert(corner, 'CornerRadius', [0, 8, 1])).toThrow(/UDim is \[scale, offset\] or \{Scale, Offset\}/);
    expect(() => convert(corner, 'CornerRadius', 8)).toThrow(/UDim is/);
  });
});

// Four SliceCenter and six FontFace values of real runs reached Studio as a table or a string: "Rect2D expected, got table".
describe('plugin Rect and Font conversion', () => {
  beforeAll(() => {
    Object.defineProperty(Object.prototype, 'size', {
      configurable: true,
      value(this: unknown) {
        return Array.isArray(this) ? this.length : 0;
      },
    });
  });
  afterAll(() => {
    delete (Object.prototype as unknown as { size?: unknown }).size;
  });

  test('a Rect takes four numbers or its two corners', async () => {
    const convert = await loadConvert();
    const image = { SliceCenter: new Rect(0, 0, 0, 0) };
    expect(convert(image, 'SliceCenter', [50, 50, 226, 226])).toEqual(new Rect(50, 50, 226, 226));
    expect(convert(image, 'SliceCenter', { min: [50, 50], max: [226, 226] })).toEqual(new Rect(50, 50, 226, 226));
    expect(() => convert(image, 'SliceCenter', [50, 50])).toThrow(/Rect is \[minX, minY, maxX, maxY\]/);
  });

  test('a Font takes the name of an Enum.Font item or of a family, an asset path, or a family with its weight and style', async () => {
    const convert = await loadConvert();
    const label = { FontFace: new Font('rbxasset://fonts/families/SourceSansPro.json') };
    expect(convert(label, 'FontFace', 'FredokaOne')).toEqual(new Font('enum:FredokaOne'));
    expect(convert(label, 'FontFace', 'GothamSSm')).toEqual(new Font('rbxasset://fonts/families/GothamSSm.json'));
    expect(convert(label, 'FontFace', 'rbxassetid://12187365364')).toEqual(new Font('rbxassetid://12187365364'));
    expect(convert(label, 'FontFace', { Family: 'GothamSSm', Weight: 'Bold' })).toEqual(new Font('rbxasset://fonts/families/GothamSSm.json', 'Bold'));
    expect(convert(label, 'FontFace', { Family: 'rbxassetid://12187365364', Style: 'Italic' })).toEqual(new Font('rbxassetid://12187365364', 'Regular', 'Italic'));
    expect(() => convert(label, 'FontFace', { Family: 'GothamSSm', Weight: 'Fat' })).toThrow(/Fat is not a valid member/);
    expect(() => convert(label, 'FontFace', { Weight: 'Bold' })).toThrow(/Font is a name/);
  });
});
