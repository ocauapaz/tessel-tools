import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { clearRobloxDocCaches, fetchRobloxDoc, extractSection, getRobloxDoc, listSections, isDocCategory, docUrl, recommendRobloxDocs } from '../roblox-docs.js';
import { parseReferenceYaml } from '../roblox-reference.js';

const savedReferenceDir = process.env.ROBLOX_REFERENCE_DIR;
const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'roblox-reference-'));

// The module caches pages and the website's index: no test may depend on what another left there.
beforeEach(() => {
  clearRobloxDocCaches();
});

afterAll(() => {
  if (savedReferenceDir === undefined) delete process.env.ROBLOX_REFERENCE_DIR;
  else process.env.ROBLOX_REFERENCE_DIR = savedReferenceDir;
  fs.rmSync(scratch, { recursive: true, force: true });
});

const SAMPLE = [
  '# Class: ProximityPrompt',
  '',
  '> Summary line.',
  '',
  '## Description',
  '',
  'The **ProximityPrompt** instance lets you prompt players.',
  '',
  '## Properties',
  '',
  '### ActionText',
  '',
  'Action shown to the player.',
  '',
  '## Events',
  '',
  'Triggered when things happen.',
].join('\n');

describe('roblox-docs markdown helpers', () => {
  // These lookups exercise the website path, so no local copy may answer them.
  beforeEach(() => {
    process.env.ROBLOX_REFERENCE_DIR = path.join(scratch, 'missing');
  });

  test('a frequently read web page survives eviction beyond 512 pages', async () => {
    const request = jest.spyOn(globalThis, 'fetch').mockResolvedValue({
      status: 200, ok: true, text: async () => SAMPLE,
    } as Response);
    try {
      for (let i = 0; i < 512; i++) await fetchRobloxDoc('classes', 'Page' + i);
      await fetchRobloxDoc('classes', 'Page0');
      await fetchRobloxDoc('classes', 'Page512');
      await fetchRobloxDoc('classes', 'Page0');
      expect(request).toHaveBeenCalledTimes(513);
      await fetchRobloxDoc('classes', 'Page1');
      expect(request).toHaveBeenCalledTimes(514);
    } finally {
      request.mockRestore();
    }
  });

  test('listSections returns ##-level headings only', () => {
    expect(listSections(SAMPLE)).toEqual(['Description', 'Properties', 'Events']);
  });

  test('extractSection returns one section up to the next heading', () => {
    const section = extractSection(SAMPLE, 'Description');
    expect(section).toContain('## Description');
    expect(section).toContain('lets you prompt players');
    expect(section).not.toContain('## Properties');
  });

  test('extractSection keeps ###-level subsections inside their parent', () => {
    const section = extractSection(SAMPLE, 'properties');
    expect(section).toContain('### ActionText');
    expect(section).not.toContain('## Events');
  });

  test('extractSection returns undefined for a missing section', () => {
    expect(extractSection(SAMPLE, 'Methods')).toBeUndefined();
  });

  // Agents ask for a member by its name: one lookup, not a miss and a second call.
  const MEMBERS = [
    '# Class: Player',
    '',
    '## Properties',
    '',
    '### Player.Shape',
    '',
    'The shape.',
    '',
    '### Player.ShapeStyle',
    '',
    'The style.',
    '',
    '## Methods',
    '',
    '### Player:HasAppearanceLoaded',
    '',
    'Whether the appearance loaded.',
    '',
    '## Events',
  ].join('\n');

  test('extractSection finds a member by its name, up to the next member', () => {
    const member = extractSection(MEMBERS, 'shape');
    expect(member).toContain('### Player.Shape');
    expect(member).toContain('The shape.');
    expect(member).not.toContain('ShapeStyle');
  });

  test('extractSection finds a method and a member named with its class', () => {
    expect(extractSection(MEMBERS, 'HasAppearanceLoaded')).toContain('Whether the appearance loaded.');
    expect(extractSection(MEMBERS, 'Player:HasAppearanceLoaded')).toContain('Whether the appearance loaded.');
    expect(extractSection(MEMBERS, 'Player.ShapeStyle')).toContain('The style.');
    expect(extractSection(MEMBERS, 'Player.ShapeStyle')).not.toContain('## Methods');
  });

  test('extractSection prefers a ## section over a member of the same name', () => {
    expect(extractSection(MEMBERS, 'Methods')).toContain('### Player:HasAppearanceLoaded');
  });

  test('isDocCategory accepts known categories and rejects others', () => {
    expect(isDocCategory('classes')).toBe(true);
    expect(isDocCategory('enums')).toBe(true);
    expect(isDocCategory('bogus')).toBe(false);
  });

  test('docUrl builds the create.roblox.com markdown URL', () => {
    expect(docUrl('classes', 'ProximityPrompt'))
      .toBe('https://create.roblox.com/docs/reference/engine/classes/ProximityPrompt.md');
  });

  test('an unresolved lookup returns ranked recommendations from the official engine index', async () => {
    const fetchMock = jest.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce({ status: 404, ok: false } as Response)
      .mockResolvedValueOnce({
        status: 200,
        ok: true,
        text: async () => [
          'reference/engine/classes/Camera',
          'reference/engine/classes/ProximityPrompt',
          'reference/engine/datatypes/CFrame',
          'reference/engine/enums/KeyCode',
        ].join('\n'),
      } as Response);

    try {
      const result = await getRobloxDoc('classes', 'ProximtyPrompt');

      expect(result.recommendations?.[0]).toMatchObject({
        category: 'classes',
        name: 'ProximityPrompt',
      });
      expect(result.content).toContain('No exact Roblox documentation page found');
      expect(result.content).toContain('classes/ProximityPrompt');
      expect(result.content).toContain('datatypes/CFrame');
    } finally {
      fetchMock.mockRestore();
    }
  });

  // A client with a smaller result budget cuts the page again; the way to read
  // the rest must survive that cut, so it comes first.
  test('an oversized page leads with the section list, ahead of the cut content', async () => {
    const page = `${SAMPLE}\n\n${'A long line of the page.\n'.repeat(4_000)}`;
    const fetchMock = jest.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce({ status: 200, ok: true, text: async () => page } as Response);

    try {
      const result = await getRobloxDoc('classes', 'OversizedPagePrompt');

      expect(result.truncated).toBe(true);
      expect(result.content.startsWith(`[Truncated at 20000 of ${page.length} characters.`)).toBe(true);
      expect(result.content.slice(0, 400)).toContain('Available sections: Description, Properties, Events');
      expect(result.content).toContain('# Class: ProximityPrompt');
      expect(result.content.length).toBeLessThan(21_000);
    } finally {
      fetchMock.mockRestore();
    }
  });
});

const PART_YAML = `# This file is automatically generated. Please don't edit it manually.

name: Part
type: class
summary: |
  A common type of \`Class.BasePart\`.
description: |
  The Part object comes in five shapes.

  #### Shapes
  Ball, Block and the rest.
code_samples: []
inherits:
  - BasePart
tags: []
deprecation_message: ''
properties:
  - name: Part.Shape
    summary: |
      Sets the overall shape of the object.
    type: PartType
    tags: []
    deprecation_message: ''
    security:
      read: None
      write: None
  - name: Part.OldSize
    summary: |
      The old size.
    type: Vector3
    tags:
      - Deprecated
    deprecation_message: |
      Use \`Class.BasePart.Size\`
      instead.
methods:
  - name: Part:Spin
    summary: |
      Spins the part.
    parameters:
      - name: speed
        type: number
        default: 1
      - name: 'y'
        type: Vector3
        default:
    returns:
      - type: boolean
    tags:
      - Yields
    deprecation_message: ''
    security: PluginSecurity
events: []
`;

const PART_TYPE_YAML = `name: PartType
type: enum
summary: |
  Controls the shape.
tags: []
deprecation_message: ''
items:
  - name: Ball
    summary: |
      A spherical shape.
    value: 0
    tags: []
    deprecation_message: ''
  - name: Brick
    summary: |
      An old shape.
    value: 9
    tags: []
    deprecation_message: ''
`;

const API_DUMP = {
  Classes: [
    { Name: 'Instance', Superclass: '<<<ROOT>>>', Members: [
      { Name: 'Name', MemberType: 'Property' },
      { Name: 'Destroy', MemberType: 'Function' },
      { Name: 'Remove', MemberType: 'Function', Tags: ['Deprecated'] },
      { Name: 'Secret', MemberType: 'Function', Tags: ['NotScriptable'] },
    ] },
    { Name: 'BasePart', Superclass: 'Instance', Members: [
      { Name: 'Anchored', MemberType: 'Property' },
      { Name: 'Velocity', MemberType: 'Property', Tags: ['Hidden', 'Deprecated', { PreferredDescriptorName: 'AssemblyLinearVelocity' }] },
      { Name: 'Touched', MemberType: 'Event' },
    ] },
    { Name: 'Part', Superclass: 'BasePart', Members: [
      { Name: 'Shape', MemberType: 'Property' },
      { Name: 'OldSize', MemberType: 'Property', Tags: ['Deprecated'] },
      { Name: 'Spin', MemberType: 'Function' },
    ] },
  ],
  Enums: [
    { Name: 'PartType', Items: [{ Name: 'Ball', Value: 0 }, { Name: 'Brick', Value: 9, Tags: ['Deprecated'] }] },
  ],
};

describe('roblox-docs with a local reference', () => {
  const root = path.join(scratch, 'reference');

  beforeAll(() => {
    const engine = path.join(root, 'creator-docs', 'content', 'en-us', 'reference', 'engine');
    fs.mkdirSync(path.join(engine, 'classes'), { recursive: true });
    fs.mkdirSync(path.join(engine, 'enums'), { recursive: true });
    fs.writeFileSync(path.join(engine, 'classes', 'Part.yaml'), PART_YAML);
    fs.writeFileSync(path.join(engine, 'classes', 'ProximityPrompt.yaml'), 'name: ProximityPrompt\ntype: class\n');
    fs.writeFileSync(path.join(engine, 'enums', 'PartType.yaml'), PART_TYPE_YAML);
    fs.writeFileSync(path.join(root, 'API-Dump.json'), JSON.stringify(API_DUMP));
    fs.writeFileSync(path.join(root, 'version.txt'), '0.700.1\n');
  });

  beforeEach(() => {
    process.env.ROBLOX_REFERENCE_DIR = root;
  });

  test('the YAML parser reads maps, item maps, block scalars and quoted scalars', () => {
    const page = parseReferenceYaml(PART_YAML) as Record<string, any>;
    expect(page.name).toBe('Part');
    expect(page.inherits).toEqual(['BasePart']);
    expect(page.description).toBe('The Part object comes in five shapes.\n\n#### Shapes\nBall, Block and the rest.');
    expect(page.properties[0].security).toEqual({ read: 'None', write: 'None' });
    expect(page.properties[1].deprecation_message).toBe('Use `Class.BasePart.Size`\ninstead.');
    expect(page.methods[0].parameters[1]).toEqual({ name: 'y', type: 'Vector3', default: null });
    expect(page.events).toEqual([]);
  });

  test('a class page comes from the local copy, offline, with signatures and deprecations', async () => {
    const fetchMock = jest.spyOn(globalThis, 'fetch').mockRejectedValue(new Error('offline'));
    try {
      const result = await getRobloxDoc('classes', 'Part');

      expect(fetchMock).not.toHaveBeenCalled();
      expect(result.content).toContain('# Class: Part');
      expect(result.content).toContain('Local Roblox reference 0.700.1');
      expect(result.content).toContain('Inherits: BasePart → Instance');
      expect(result.content).toContain('#### Shapes');
      expect(result.content).toContain('`Part.Shape: PartType`');
      expect(result.content).toContain('**Deprecated.** Use `Class.BasePart.Size` instead.');
      expect(result.content).toContain('`Part:Spin(speed: number = 1, y: Vector3): boolean` · Yields · security PluginSecurity');
      expect(result.content).toContain('Properties: Anchored, Velocity (deprecated)');
      expect(result.content).toContain('Methods: Destroy, Remove (deprecated)');
      expect(result.content).not.toContain('Secret');
      expect(result.sections).toEqual(['Description', 'Properties', 'Methods', 'Inherited Members']);
      expect(extractSection(result.content, 'Methods')).toContain('Part:Spin');
    } finally {
      fetchMock.mockRestore();
    }
  });

  test('a local cache hit never hides a same-length edit or version change', async () => {
    const file = path.join(root, 'creator-docs', 'content', 'en-us', 'reference', 'engine', 'classes', 'Part.yaml');
    const version = path.join(root, 'version.txt');
    try {
      const first = await getRobloxDoc('classes', 'Part');
      expect(await getRobloxDoc('classes', 'Part')).toEqual(first);
      fs.writeFileSync(file, PART_YAML.replace('five shapes', 'nine shapes'));
      expect((await getRobloxDoc('classes', 'Part')).content).toContain('nine shapes');
      fs.writeFileSync(version, '0.700.2');
      expect((await getRobloxDoc('classes', 'Part')).content).toContain('Local Roblox reference 0.700.2');
    } finally {
      fs.writeFileSync(file, PART_YAML);
      fs.writeFileSync(version, '0.700.1\n');
    }
  });

  test('an enum item the API dump marks deprecated is flagged', async () => {
    const result = await getRobloxDoc('enums', 'PartType');

    expect(result.content).toContain('# Enum: PartType');
    expect(result.content).toContain('`Ball = 0`');
    expect(result.content).toMatch(/### Brick\n\*\*Deprecated\.\*\*\n`Brick = 9`/);
  });

  test('a misspelled name is answered from the local index without the website index', async () => {
    // Cache the website's index first, with no local copy: it names CFrame, the local one does not.
    process.env.ROBLOX_REFERENCE_DIR = path.join(scratch, 'missing');
    const indexMock = jest.spyOn(globalThis, 'fetch').mockResolvedValueOnce({
      status: 200,
      ok: true,
      text: async () => 'reference/engine/classes/ProximityPrompt\nreference/engine/datatypes/CFrame',
    } as Response);
    try {
      expect((await recommendRobloxDocs('classes', 'ProximtyPrompt')).map((page) => page.name)).toContain('CFrame');
    } finally {
      indexMock.mockRestore();
    }
    process.env.ROBLOX_REFERENCE_DIR = root;

    const fetchMock = jest.spyOn(globalThis, 'fetch')
      .mockResolvedValue({ status: 404, ok: false } as Response);
    try {
      const result = await getRobloxDoc('classes', 'ProximtyPrompt');

      expect(result.recommendations?.[0]).toMatchObject({ category: 'classes', name: 'ProximityPrompt' });
      expect(result.recommendations?.map((page) => page.name)).not.toContain('CFrame');
    } finally {
      fetchMock.mockRestore();
    }
  });

  test('a name that is not a plain identifier never reaches the file system', async () => {
    const fetchMock = jest.spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce({ status: 200, ok: true, text: async () => '# Web page' } as Response);
    try {
      const result = await getRobloxDoc('classes', '../Part');

      expect(result.content).toBe('# Web page');
    } finally {
      fetchMock.mockRestore();
    }
  });
});
