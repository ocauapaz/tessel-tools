import * as fs from 'fs';
import * as path from 'path';

/**
 * The Studio plugin carries the Catalog Character Builder's character code as a
 * plain Luau module that roblox-ts copies beside the compiled handlers. Nothing
 * compiles or type-checks it, so this reads its source for the mistakes a port
 * makes: a require left pointing at a module that stayed behind, or the old
 * plugin's globals.
 */

function repositoryRoot(): string {
  const cwd = process.cwd();
  return fs.existsSync(path.join(cwd, 'apps', 'desktop')) ? cwd : path.resolve(cwd, '../..');
}

const source = () => fs.readFileSync(
  path.join(repositoryRoot(), 'studio-plugin/src/modules/avatar/CharacterBuilder.lua'),
  'utf8',
);

test('upgraded R15 accessories retain the native body anchor until flattening', () => {
  const text = source();
  expect(text).toContain('character:FindFirstChildWhichIsA("AnimationConstraint", true)');
  expect(text).toContain('if not upgraded and weldAccessoryWithAttachments');
  expect(text).toContain('handle:FindFirstChild("AccessoryRigidConstraint")');
  expect(text).toContain('joint.Attachment0, joint.Attachment1');
  expect(text).toContain('or rigidAccessoryAnchor(handle, character) then');
  const unwrap = text.slice(text.indexOf('local function unwrapAccessory'));
  expect(unwrap).toMatch(/getAccessoryAnchorPart[\s\S]*?removeAccessoryJoints[\s\S]*?AccessoryHandleWeld/);
});

test('the module requires nothing: everything it needs is inlined', () => {
  expect(source()).not.toMatch(/\brequire\s*\(/);
});

test('the module uses no plugin global and no Fusion', () => {
  expect(source()).not.toMatch(/\bplugin\s*[:.]/);
  expect(source()).not.toMatch(/Fusion/);
});

test('the module writes the recipe and sets classic scale', () => {
  const text = source();
  expect(text).toContain('"AvatarRecipe"');
  expect(text).toContain('BodyTypeScale');
  expect(text).toContain('ProportionScale');
  expect(text).toContain('HttpService:JSONEncode');
});

test('the module returns its table', () => {
  expect(source().trimEnd().split('\n').pop()).toBe('return CharacterBuilder');
});

test('a bundle id is read as a bundle when the asset of that number is nothing to wear', () => {
  // Bundle and asset ids are numbered apart, so an old asset can share a bundle's id.
  expect(source()).toMatch(/if info and isWearable\(info\) then/);
});

const handlerSource = () => fs.readFileSync(
  path.join(repositoryRoot(), 'studio-plugin/src/modules/handlers/AvatarHandlers.ts'),
  'utf8',
);

test('building again under the same name replaces the model build_character made before', () => {
  const text = handlerSource();
  expect(text).toMatch(/GetAttribute\("AvatarRecipe"\)/);
  expect(text).toMatch(/previous\??\.Destroy\(\)/);
});

test('the declaration makes roblox-ts call build with a dot, as the module defines it', () => {
  // A method signature compiles to CharacterBuilder:build(options), which hands the
  // module its own table as options: every argument then reads as missing.
  const declaration = fs.readFileSync(path.join(repositoryRoot(), 'studio-plugin/src/modules/avatar/CharacterBuilder.d.ts'), 'utf8');
  expect(declaration).toMatch(/build\(this: void, options: BuildOptions\)/);
  expect(source()).toMatch(/^function CharacterBuilder\.build\(options\)/m);
});

test('a layered item replaces the copy the description put on, whatever type that copy reads', () => {
  // A loaded asset's accessory can read AccessoryType Unknown while the
  // description's copy reads Jacket: Unknown matches any type, or both stay on
  // and the description's copy floats where it loaded.
  const text = source();
  expect(text).toMatch(/accessoryType\.Name ~= "Unknown"/);
  expect(text).toMatch(/removeMatchingAccessory\(character, clone, assetId\)/);
});

test('every item is loaded from its asset, so one the description drops still goes on', () => {
  // On R15 the description silently left out both of Yomitsu's arm pieces; a
  // piece the description did put on matches by name and the clone is dropped.
  const text = source();
  expect(text).not.toMatch(/not descriptionApplied or not handledIds\[id\]/);
  expect(text).toMatch(/not cloneIsLayered and characterHasMatchingAccessory\(character, clone, assetId\)/);
});

test('two pieces with the same accessory name but different meshes are both worn', () => {
  // Yomitsu names its torso and both arms "Accessory (asdt32_11412_autosave)".
  const text = source();
  expect(text).toMatch(/local function handleMeshId\(accessory\)/);
  expect(text).toMatch(/handleMeshId\(candidate\) ~= handleMeshId\(accessory\)/);
});
