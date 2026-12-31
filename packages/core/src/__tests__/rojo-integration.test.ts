import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { afterEach, describe, expect, test } from '@jest/globals';
import { ignoreSignature, RojoIntegration } from '../rojo/index.js';
import type { RojoRunner } from '../rojo/sourcemap.js';

function project(files: Record<string, string>) {
  const root = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'tessel link ')));
  for (const [file, text] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
    fs.writeFileSync(path.join(root, file), text);
  }
  return root;
}
const sourcemap = { name: 'Game', className: 'DataModel', children: [
  { name: 'ServerScriptService', className: 'ServerScriptService', children: [
    { name: 'Main', className: 'Script', filePaths: ['src/Main.server.luau'] },
  ] },
] };
const runner = (map: unknown = sourcemap, version = 'Rojo 7.6.1'): RojoRunner => async (args) => (args[0] === '--version' ? version : JSON.stringify(map));
const deps = (run: RojoRunner) => ({ run, ignored: async () => new Set<string>(), probe: async () => ({ reachable: false }) });

const roots: string[] = [];
afterEach(() => { for (const root of roots.splice(0)) fs.rmSync(root, { recursive: true, force: true }); });

describe('RojoIntegration', () => {
  test('links a place project and summarises it', async () => {
    const root = project({ 'default.project.json': '{"name":"Foo","servePort":40000,"tree":{"$className":"DataModel"}}', 'src/Main.server.luau': 'print(1)\n' });
    roots.push(root);
    const rojo = new RojoIntegration(deps(runner()));
    const summary = await rojo.link('place:1', path.join(root, 'default.project.json'));
    expect(summary).toMatchObject({ rojoVersion: '7.6.1', scripts: { file: 1, studio_only: 0, generated: 0, unsupported: 0 }, rojoServer: { port: 40000, reachable: false } });
    expect(rojo.hasLinks()).toBe(true);
    expect(rojo.linkFor('place:1')?.projectName).toBe('Foo');
  });
  test('links a project with no script, and the first script made in a mapped folder is saved to its file', async () => {
    const root = project({
      'default.project.json': '{"name":"Empty","tree":{"$className":"DataModel","ServerScriptService":{"$path":"src/server"}}}',
      'src/server/.gitkeep': '',
    });
    roots.push(root);
    const file = path.join(root, 'src', 'server', 'Main.server.luau');
    // As Rojo 7.8.1 prints it: null for the scripts of a project that has none, and the services with --include-non-scripts.
    const run: RojoRunner = async (args) => {
      if (args[0] === '--version') return 'Rojo 7.8.1';
      const made = fs.existsSync(file);
      if (!made && !args.includes('--include-non-scripts')) return 'null\n';
      return JSON.stringify({ name: 'Empty', className: 'DataModel', filePaths: ['default.project.json'], children: [
        { name: 'ServerScriptService', className: 'ServerScriptService', ...(made ? { children: [{ name: 'Main', className: 'Script', filePaths: ['src/server/Main.server.luau'] }] } : {}) },
      ] });
    };
    const rojo = new RojoIntegration(deps(run));
    const summary = await rojo.link('place:1', path.join(root, 'default.project.json'));
    expect(summary).toMatchObject({ scripts: { file: 0, studio_only: 0, generated: 0, unsupported: 0 }, problems: [] });
    const link = rojo.linkFor('place:1')!;
    const resolve = () => rojo.resolve(link, ['ServerScriptService', 'Main'], 'Script', true, { fresh: true });
    expect(await resolve()).toMatchObject({ persistence: 'studio_only' });
    const plan = await rojo.planStructure(link, [{
      parentPath: 'game.ServerScriptService', parentUnique: true, nameTaken: false,
      node: { name: 'Main', className: 'Script', source: 'print(1)\n' },
    }], []);
    if (plan.kind !== 'files') throw new Error(`the first script was not planned as a file: ${JSON.stringify(plan)}`);
    await rojo.applyStructure(link, plan.change);
    expect(fs.readFileSync(file, 'utf8')).toBe('print(1)\n');
    expect(await resolve()).toMatchObject({ persistence: 'file', file });
  });
  test('a script the project maps from a folder outside its own is refused for edits but is not a problem', async () => {
    const root = project({
      'games/g/default.project.json': '{"name":"G","tree":{"$className":"DataModel"}}',
      'games/g/src/Main.server.luau': '',
      'lib/shared/Calc.luau': 'return {}\n',
    });
    roots.push(root);
    const map = { name: 'G', className: 'DataModel', children: [
      { name: 'ServerScriptService', className: 'ServerScriptService', children: [
        { name: 'Main', className: 'Script', filePaths: ['src/Main.server.luau'] },
        { name: 'Calc', className: 'ModuleScript', filePaths: ['../../lib/shared/Calc.luau'] },
        { name: 'Gone', className: 'ModuleScript', filePaths: ['../../lib/shared/Gone.luau'] },
      ] },
    ] };
    const rojo = new RojoIntegration(deps(runner(map)));
    const summary = await rojo.link('place:1', path.join(root, 'games', 'g', 'default.project.json'));
    expect(summary.scripts).toMatchObject({ file: 1, unsupported: 2 });
    expect(summary.problems).toEqual([`${path.normalize('../../lib/shared/Gone.luau')} is missing on disk; check the project file`]);
  });
  test('a port the caller gives wins over the project file servePort', async () => {
    const root = project({ 'default.project.json': '{"name":"Foo","servePort":40000,"tree":{"$className":"DataModel"}}', 'src/Main.server.luau': '' });
    roots.push(root);
    const rojo = new RojoIntegration(deps(runner()));
    const summary = await rojo.link('place:1', path.join(root, 'default.project.json'), [], undefined, undefined, 34820);
    expect(summary.rojoServer.port).toBe(34820);
    expect(rojo.linkFor('place:1')?.port).toBe(34820);
  });
  test('refuses a port outside 1-65535', async () => {
    const root = project({ 'default.project.json': '{"name":"Foo","tree":{"$className":"DataModel"}}', 'src/Main.server.luau': '' });
    roots.push(root);
    const rojo = new RojoIntegration(deps(runner()));
    for (const port of [0, 65536, 1.5]) {
      await expect(rojo.link('place:1', path.join(root, 'default.project.json'), [], undefined, undefined, port)).rejects.toMatchObject({ code: 'rojo_link_invalid' });
    }
    expect(rojo.hasLinks()).toBe(false);
  });
  test('refuses a path that is not an existing *.project.json file', async () => {
    const root = project({ 'notes.json': '{}' });
    roots.push(root);
    const rojo = new RojoIntegration(deps(runner()));
    await expect(rojo.link('place:1', path.join(root, 'notes.json'))).rejects.toMatchObject({ code: 'rojo_link_invalid' });
    await expect(rojo.link('place:1', path.join(root, 'missing.project.json'))).rejects.toMatchObject({ code: 'rojo_link_invalid' });
  });
  test('refuses one project for two places', async () => {
    const root = project({ 'default.project.json': '{"name":"Foo","tree":{"$className":"DataModel"}}', 'src/Main.server.luau': '' });
    roots.push(root);
    const rojo = new RojoIntegration(deps(runner()));
    await rojo.link('place:1', path.join(root, 'default.project.json'));
    await expect(rojo.link('anon:2', path.join(root, 'default.project.json'))).rejects.toMatchObject({ code: 'rojo_link_invalid', message: expect.stringMatching(/already linked/) });
  });
  test('a project held by a place whose Studio closed moves to the new place', async () => {
    const root = project({ 'default.project.json': '{"name":"Foo","tree":{"$className":"DataModel"}}', 'src/Main.server.luau': '' });
    roots.push(root);
    const rojo = new RojoIntegration(deps(runner()));
    const file = path.join(root, 'default.project.json');
    await rojo.link('place:1', file, [], { instanceId: 'place:1', physicalSessionId: 'old' });
    const asked: string[] = [];
    await rojo.link('place:2', file, [], { instanceId: 'place:2', physicalSessionId: 'new' }, undefined, undefined, (holder) => { asked.push(holder.instanceId); return true; });
    // Asked before validating, and again before releasing, since validation awaits Rojo.
    expect(asked).toEqual(['place:1', 'place:1']);
    expect(rojo.linkFor('place:1')).toBeUndefined();
    expect(rojo.linkFor('place:2')?.projectName).toBe('Foo');
  });
  test('a project held by a place still open, or one whose Studio came back during validation, is refused; a failed link releases nothing', async () => {
    const root = project({ 'default.project.json': '{"name":"Foo","tree":{"$className":"DataModel"}}', 'src/Main.server.luau': '' });
    roots.push(root);
    const file = path.join(root, 'default.project.json');
    let map: unknown = sourcemap;
    const rojo = new RojoIntegration(deps(async (args) => (args[0] === '--version' ? 'Rojo 7.6.1' : JSON.stringify(map))));
    await rojo.link('place:1', file);
    await expect(rojo.link('place:2', file, [], undefined, undefined, undefined, () => false)).rejects.toMatchObject({ message: expect.stringMatching(/already linked/) });
    map = { name: 'Lib', className: 'ModuleScript' };
    await expect(rojo.link('place:2', file, [], undefined, undefined, undefined, () => true)).rejects.toMatchObject({ message: expect.stringMatching(/not a place/) });
    expect(rojo.linkFor('place:1')).toBeDefined();
    expect(rojo.linkFor('place:2')).toBeUndefined();
    map = sourcemap;
    let gone = true;
    const back = new RojoIntegration(deps(async (args) => { if (args[0] === 'sourcemap') gone = false; return args[0] === '--version' ? 'Rojo 7.6.1' : JSON.stringify(map); }));
    await back.link('place:1', file);
    await expect(back.link('place:2', file, [], undefined, undefined, undefined, () => gone)).rejects.toMatchObject({ message: expect.stringMatching(/already linked/) });
    expect(back.linkFor('place:1')).toBeDefined();
  });
  test('refuses a non-place project at link time', async () => {
    const root = project({ 'default.project.json': '{"name":"Lib","tree":{"$path":"src"}}' });
    roots.push(root);
    const rojo = new RojoIntegration(deps(runner({ name: 'Lib', className: 'ModuleScript' })));
    await expect(rojo.link('place:1', path.join(root, 'default.project.json'))).rejects.toMatchObject({ code: 'rojo_link_invalid' });
  });
  test('resolve asks rojo again for a write only when the project changed since the sourcemap was read', async () => {
    const root = project({
      'default.project.json': '{"name":"Foo","tree":{"$className":"DataModel","ServerScriptService":{"$path":"src"}}}',
      'src/Main.server.luau': '',
    });
    roots.push(root);
    let sourcemapRuns = 0;
    const run: RojoRunner = async (args) => {
      if (args[0] === 'sourcemap') sourcemapRuns += 1;
      return args[0] === '--version' ? 'Rojo 7.6.1' : JSON.stringify(sourcemap);
    };
    let now = 0;
    const rojo = new RojoIntegration({ ...deps(run), now: () => now });
    await rojo.link('place:1', path.join(root, 'default.project.json'));
    const link = rojo.linkFor('place:1')!;
    const resolve = (fresh: boolean) => rojo.resolve(link, ['ServerScriptService', 'Main'], 'Script', true, { fresh });
    expect(sourcemapRuns).toBe(1);
    await resolve(false);
    expect(sourcemapRuns).toBe(1);
    // A write with the project as it was: the sourcemap still says which file makes which script.
    await resolve(true);
    expect(sourcemapRuns).toBe(1);
    // A script's own text never moves a file in the tree.
    fs.writeFileSync(path.join(root, 'src', 'Main.server.luau'), 'print("edited")\n');
    await resolve(true);
    expect(sourcemapRuns).toBe(1);
    // A read long after, with nothing changed, asks nothing either.
    now = 10_001;
    await resolve(false);
    expect(sourcemapRuns).toBe(1);
    // A new file changes the tree, for a write and for a read past the read cache.
    fs.writeFileSync(path.join(root, 'src', 'Other.luau'), 'return 1\n');
    await resolve(true);
    expect(sourcemapRuns).toBe(2);
    await resolve(true);
    expect(sourcemapRuns).toBe(2);
    fs.mkdirSync(path.join(root, 'src', 'Folder'));
    now = 20_002;
    await resolve(false);
    expect(sourcemapRuns).toBe(3);
    // So does a project file that is saved.
    fs.writeFileSync(path.join(root, 'default.project.json'), '{"name":"Foo","tree":{"$className":"DataModel","ServerScriptService":{"$path":"src"},"Lighting":{}}}');
    await resolve(true);
    expect(sourcemapRuns).toBe(4);
  });
  test('after a structural change one run of rojo answers for scripts too, for as long as the project is the same', async () => {
    const root = project({
      'default.project.json': '{"name":"Foo","tree":{"$className":"DataModel","ServerScriptService":{"$path":"src"}}}',
      'src/Main.server.luau': '',
    });
    roots.push(root);
    const asked: string[] = [];
    const run: RojoRunner = async (args) => {
      if (args[0] === '--version') return 'Rojo 7.6.1';
      asked.push(args.includes('--include-non-scripts') ? 'whole' : 'scripts');
      return JSON.stringify(sourcemap);
    };
    const rojo = new RojoIntegration(deps(run));
    await rojo.link('place:1', path.join(root, 'default.project.json'));
    const link = rojo.linkFor('place:1')!;
    const door = { op: 'remove' as const, path: 'game.ServerScriptService.Door', className: 'Part', uniquePath: true, descendants: 0, scripts: [] };
    const plan = () => rojo.planStructure(link, [], [door]);
    const write = () => rojo.resolve(link, ['ServerScriptService', 'Main'], 'Script', true, { fresh: true });
    await plan();
    await plan();
    expect(asked).toEqual(['scripts', 'whole']);
    // A file a build or a person adds: the write that comes next reads the map once, and the next plan takes it.
    fs.writeFileSync(path.join(root, 'src', 'New.luau'), 'return 1\n');
    expect(await write()).toMatchObject({ persistence: 'file', relativeFile: path.join('src', 'Main.server.luau') });
    await plan();
    await write();
    expect(asked).toEqual(['scripts', 'whole', 'whole']);
  });
  test('resolve re-runs rojo for every write when the project has no fingerprint', async () => {
    const root = project({ 'default.project.json': '{"name":"Foo","syncRules":[],"tree":{"$className":"DataModel"}}', 'src/Main.server.luau': '' });
    roots.push(root);
    let sourcemapRuns = 0;
    const run: RojoRunner = async (args) => {
      if (args[0] === 'sourcemap') sourcemapRuns += 1;
      return args[0] === '--version' ? 'Rojo 7.6.1' : JSON.stringify(sourcemap);
    };
    let now = 0;
    const rojo = new RojoIntegration({ ...deps(run), now: () => now });
    await rojo.link('place:1', path.join(root, 'default.project.json'));
    const link = rojo.linkFor('place:1')!;
    expect(sourcemapRuns).toBe(1);
    await rojo.resolve(link, ['ServerScriptService', 'Main'], 'Script', true, { fresh: false });
    expect(sourcemapRuns).toBe(1);
    await rojo.resolve(link, ['ServerScriptService', 'Main'], 'Script', true, { fresh: true });
    expect(sourcemapRuns).toBe(2);
    now = 10_001;
    await rojo.resolve(link, ['ServerScriptService', 'Main'], 'Script', true, { fresh: false });
    expect(sourcemapRuns).toBe(3);
  });
  test('a project that changes while rojo reads it keeps no fingerprint, so the next write asks again', async () => {
    const root = project({
      'default.project.json': '{"name":"Foo","tree":{"$className":"DataModel","ServerScriptService":{"$path":"src"}}}',
      'src/Main.server.luau': '',
    });
    roots.push(root);
    let sourcemapRuns = 0;
    const run: RojoRunner = async (args) => {
      if (args[0] !== 'sourcemap') return 'Rojo 7.6.1';
      sourcemapRuns += 1;
      // Saved while Rojo was reading: this sourcemap may or may not hold the file.
      if (sourcemapRuns === 1) fs.writeFileSync(path.join(root, 'src', 'Late.luau'), 'return 1\n');
      return JSON.stringify(sourcemap);
    };
    const rojo = new RojoIntegration(deps(run));
    await rojo.link('place:1', path.join(root, 'default.project.json'));
    const link = rojo.linkFor('place:1')!;
    await rojo.resolve(link, ['ServerScriptService', 'Main'], 'Script', true, { fresh: true });
    expect(sourcemapRuns).toBe(2);
    await rojo.resolve(link, ['ServerScriptService', 'Main'], 'Script', true, { fresh: true });
    expect(sourcemapRuns).toBe(2);
  });
  test('keeps what git said of every script at the link, and asks again, of every script at once, when an ignore file or the time says an answer may be old', async () => {
    const root = project({
      'default.project.json': '{"name":"Foo","tree":{"$className":"DataModel","ServerScriptService":{"$path":"src"}}}',
      'src/Main.server.luau': '',
      'src/Other.server.luau': '',
    });
    roots.push(root);
    const file = path.join(root, 'src', 'Main.server.luau');
    const other = path.join(root, 'src', 'Other.server.luau');
    const questions: string[][] = [];
    let ignores = false;
    let now = 0;
    const rojo = new RojoIntegration({
      ...deps(async (args) => (args[0] === 'sourcemap'
        ? JSON.stringify({ name: 'Foo', className: 'DataModel', children: [{ name: 'ServerScriptService', className: 'ServerScriptService', children: [
          { name: 'Main', className: 'Script', filePaths: ['src/Main.server.luau'] },
          { name: 'Other', className: 'Script', filePaths: ['src/Other.server.luau'] },
        ] }] })
        : 'Rojo 7.6.1')),
      ignored: async (_root, files) => {
        questions.push([...files].sort());
        return new Set(ignores ? files : []);
      },
      now: () => now,
    });
    await rojo.link('place:1', path.join(root, 'default.project.json'));
    const link = rojo.linkFor('place:1')!;
    // The link asked about every script of the project at once, and its answers are kept.
    expect(questions).toEqual([[file, other]]);
    const resolve = (name = 'Main') => rojo.resolve(link, ['ServerScriptService', name], 'Script', true, { fresh: true });
    expect(await resolve()).toMatchObject({ persistence: 'file', file });
    expect(await resolve('Other')).toMatchObject({ persistence: 'file', file: other });
    expect(questions).toHaveLength(1);
    // An ignore file above the scripts changes what git would say: one question answers for both.
    ignores = true;
    fs.writeFileSync(path.join(root, '.gitignore'), 'src/\n');
    expect(await resolve()).toMatchObject({ persistence: 'generated' });
    expect(await resolve('Other')).toMatchObject({ persistence: 'generated' });
    expect(await resolve()).toMatchObject({ persistence: 'generated' });
    expect(questions).toEqual([[file, other], [file, other]]);
    // The user's own ignore file is not one Tessel reads: an answer is kept five minutes at most.
    ignores = false;
    now = 5 * 60_000;
    expect(await resolve('Other')).toMatchObject({ persistence: 'file' });
    expect(await resolve()).toMatchObject({ persistence: 'file' });
    expect(questions).toHaveLength(3);
  });
  test('scripts read at the same time, whose answers are old, share one question to git', async () => {
    const root = project({
      'default.project.json': '{"name":"Foo","tree":{"$className":"DataModel","ServerScriptService":{"$path":"src"}}}',
      'src/Main.server.luau': '',
      'src/Other.server.luau': '',
    });
    roots.push(root);
    let asked = 0;
    let now = 0;
    const rojo = new RojoIntegration({
      ...deps(async (args) => (args[0] === 'sourcemap'
        ? JSON.stringify({ name: 'Foo', className: 'DataModel', children: [{ name: 'ServerScriptService', className: 'ServerScriptService', children: [
          { name: 'Main', className: 'Script', filePaths: ['src/Main.server.luau'] },
          { name: 'Other', className: 'Script', filePaths: ['src/Other.server.luau'] },
        ] }] })
        : 'Rojo 7.6.1')),
      ignored: async () => {
        asked += 1;
        await new Promise((done) => setTimeout(done, 20));
        return new Set<string>();
      },
      now: () => now,
    });
    await rojo.link('place:1', path.join(root, 'default.project.json'));
    const link = rojo.linkFor('place:1')!;
    asked = 0;
    now = 5 * 60_000;
    const owners = await Promise.all(['Main', 'Other', 'Main'].map((name) => rojo.resolve(link, ['ServerScriptService', name], 'Script', true, { fresh: false })));
    expect(owners.map((owner) => owner.persistence)).toEqual(['file', 'file', 'file']);
    expect(asked).toBe(1);
  });
  test('reads what git check-ignore reads, in a repository and in one of its worktrees', async () => {
    const root = project({ 'repo/.git/index': 'i', 'repo/.git/info/exclude': '', 'repo/.gitignore': 'a', 'repo/game/src/A.luau': '',
      'repo/.git/worktrees/w/commondir': '../..\n', 'repo/.git/worktrees/w/index': 'w', 'tree/game/src/A.luau': '' });
    roots.push(root);
    fs.writeFileSync(path.join(root, 'tree', '.git'), `gitdir: ${path.join(root, 'repo', '.git', 'worktrees', 'w')}\n`);
    const inRepo = path.join(root, 'repo', 'game', 'src', 'A.luau');
    const inTree = path.join(root, 'tree', 'game', 'src', 'A.luau');
    const first = await ignoreSignature(inRepo);
    expect(first).toContain(path.join(root, 'repo', '.git', 'index'));
    expect(first).toContain(path.join(root, 'repo', '.git', 'info', 'exclude'));
    expect(await ignoreSignature(inRepo)).toBe(first);
    fs.writeFileSync(path.join(root, 'repo', 'game', '.gitignore'), 'src/\n');
    expect(await ignoreSignature(inRepo)).not.toBe(first);
    // A worktree has its own index and shares the repository's exclude file.
    const tree = await ignoreSignature(inTree);
    expect(tree).toContain(path.join(root, 'repo', '.git', 'worktrees', 'w', 'index'));
    expect(tree).toContain(path.join(root, 'repo', '.git', 'info', 'exclude'));
    fs.writeFileSync(path.join(root, 'repo', '.git', 'worktrees', 'w', 'index'), 'changed!');
    expect(await ignoreSignature(inTree)).not.toBe(tree);
  });
  test('unlink forgets the place', async () => {
    const root = project({ 'default.project.json': '{"name":"Foo","tree":{"$className":"DataModel"}}', 'src/Main.server.luau': '' });
    roots.push(root);
    const rojo = new RojoIntegration(deps(runner()));
    await rojo.link('place:1', path.join(root, 'default.project.json'));
    expect(rojo.unlink('place:1')).toBe(true);
    expect(rojo.linkFor('place:1')).toBeUndefined();
    expect(rojo.hasLinks()).toBe(false);
  });
});
