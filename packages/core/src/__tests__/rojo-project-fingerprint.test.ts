import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, describe, expect, test } from '@jest/globals';
import { projectFingerprint } from '../rojo/project-fingerprint.js';

const roots: string[] = [];
afterEach(() => { for (const root of roots.splice(0)) fs.rmSync(root, { recursive: true, force: true }); });

function project(files: Record<string, string>): string {
  const root = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'tessel fingerprint ')));
  roots.push(root);
  for (const [file, text] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
    fs.writeFileSync(path.join(root, file), text);
  }
  return root;
}

const PLACE = '{"name":"Game","tree":{"$className":"DataModel","ServerScriptService":{"$path":"src/server"},"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}';
const files = (): Record<string, string> => ({
  'default.project.json': PLACE,
  'src/server/Main.server.luau': 'print(1)\n',
  'src/server/Systems/Combat.luau': 'return {}\n',
  'src/shared/Config.luau': 'return {}\n',
  'src/shared/Config.meta.json': '{"properties":{}}',
  'notes/todo.txt': 'outside every $path',
});
const print = (root: string) => projectFingerprint(path.join(root, 'default.project.json'));

describe('projectFingerprint', () => {
  test('is the same after a script is edited, however it is saved', async () => {
    const root = project(files());
    const before = await print(root);
    expect(before).toMatch(/^[0-9a-f]{40}$/);
    fs.writeFileSync(path.join(root, 'src/server/Main.server.luau'), 'print("a much longer script than before")\n');
    expect(await print(root)).toBe(before);
    // As Tessel saves a script: a temporary file beside it, renamed over it.
    const target = path.join(root, 'src/server/Systems/Combat.luau');
    const temporary = path.join(root, 'src/server/Systems/.Combat.luau.tessel-abc123.tmp');
    fs.writeFileSync(temporary, 'return { edited = true }\n');
    expect(await print(root)).toBe(before);
    fs.renameSync(temporary, target);
    expect(await print(root)).toBe(before);
    // A file no `$path` reaches is not the project's.
    fs.writeFileSync(path.join(root, 'notes/more.txt'), 'x');
    expect(await print(root)).toBe(before);
  });

  test.each([
    ['a script is added', (root: string) => fs.writeFileSync(path.join(root, 'src/shared/New.luau'), 'return 1\n')],
    ['a script is removed', (root: string) => fs.rmSync(path.join(root, 'src/server/Systems/Combat.luau'))],
    ['a script is renamed to another class', (root: string) => fs.renameSync(path.join(root, 'src/server/Main.server.luau'), path.join(root, 'src/server/Main.client.luau'))],
    ['a folder is added', (root: string) => fs.mkdirSync(path.join(root, 'src/server/Empty'))],
    ['a file is added to a folder that had none', (root: string) => { fs.mkdirSync(path.join(root, 'src/server/Systems/Deep')); fs.writeFileSync(path.join(root, 'src/server/Systems/Deep/A.luau'), ''); }],
    ['a meta file is saved', (root: string) => fs.writeFileSync(path.join(root, 'src/shared/Config.meta.json'), '{"properties":{"Disabled":true}}')],
    ['a model file is added', (root: string) => fs.writeFileSync(path.join(root, 'src/shared/Thing.model.json'), '{"className":"Folder"}')],
    ['the project file is saved', (root: string) => fs.writeFileSync(path.join(root, 'default.project.json'), PLACE.replace('"Game"', '"Game2"'))],
    ['a nested project appears', (root: string) => fs.writeFileSync(path.join(root, 'src/shared/default.project.json'), '{"name":"Shared","tree":{"$path":"."}}')],
  ])('changes when %s', async (_what, change) => {
    const root = project(files());
    const before = await print(root);
    change(root);
    const after = await print(root);
    expect(after).toMatch(/^[0-9a-f]{40}$/);
    expect(after).not.toBe(before);
  });

  test('follows a nested project to the folders it maps, and a `$path` to one file to that file\'s folder', async () => {
    const root = project({
      'default.project.json': '{"name":"Game","tree":{"$className":"DataModel","ReplicatedStorage":{"Lib":{"$path":"lib"},"One":{"$path":"single/One.luau"},"Gone":{"$path":{"optional":"missing"}}}}}',
      'lib/default.project.json': '{"name":"Lib","tree":{"$path":"../elsewhere"}}',
      'elsewhere/A.luau': '',
      'single/One.luau': '',
    });
    const before = await print(root);
    fs.writeFileSync(path.join(root, 'elsewhere/B.luau'), '');
    const second = await print(root);
    expect(second).not.toBe(before);
    fs.writeFileSync(path.join(root, 'single/One.meta.json'), '{}');
    const third = await print(root);
    expect(third).not.toBe(second);
    // An optional path that appears is a change too.
    fs.mkdirSync(path.join(root, 'missing'));
    expect(await print(root)).not.toBe(third);
  });

  test('is the same hash every time for a folder mapped twice, whole and by one of its files', async () => {
    const root = project({
      'default.project.json': '{"name":"Game","tree":{"$className":"DataModel","ReplicatedStorage":{"All":{"$path":"lib"},"One":{"$path":"lib/One.luau"},"Two":{"$path":"lib/Two.luau"}}}}',
      'lib/One.luau': '', 'lib/One.meta.json': '{}', 'lib/Two.luau': '', 'lib/Deep/Three.luau': '',
    });
    const prints = await Promise.all(Array.from({ length: 20 }, () => print(root)));
    expect(new Set(prints).size).toBe(1);
    expect(prints[0]).toMatch(/^[0-9a-f]{40}$/);
  });

  test('answers undefined where only Rojo can say what the tree is', async () => {
    expect(await print(project({ 'default.project.json': '{"name":"Game","syncRules":[{"pattern":"*.script","use":"serverScript"}],"tree":{"$path":"src"}}', 'src/A.luau': '' }))).toBeUndefined();
    expect(await print(project({ 'default.project.json': '{ // a comment\n"name":"Game","tree":{"$path":"src"}}', 'src/A.luau': '' }))).toBeUndefined();
    expect(await print(project({ 'default.project.json': '[]' }))).toBeUndefined();
    // A nested project that cannot be read makes the whole answer unknown.
    expect(await print(project({ 'default.project.json': '{"name":"Game","tree":{"$path":"src"}}', 'src/inner.project.json': 'not json' }))).toBeUndefined();
    expect(await projectFingerprint(path.join(os.tmpdir(), 'tessel-no-such-project', 'default.project.json'))).toBeUndefined();
  });

  test('ends on a folder link that points back up the tree', async () => {
    const root = project({ 'default.project.json': '{"name":"Game","tree":{"$path":"src"}}', 'src/A.luau': '' });
    try {
      fs.symlinkSync(path.join(root, 'src'), path.join(root, 'src', 'loop'), 'junction');
    } catch {
      return; // No links on this machine.
    }
    expect(await print(root)).toMatch(/^[0-9a-f]{40}$/);
  });
});
