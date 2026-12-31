import { describe, expect, test } from '@jest/globals';
import { RojoError, loadSourcemap, rojoVersion, scriptsOnly, validateSourcemap, type RojoRunner } from '../rojo/sourcemap.js';

const tree = { name: 'Game', className: 'DataModel', children: [
  { name: 'ServerScriptService', className: 'ServerScriptService', children: [
    { name: 'Main', className: 'Script', filePaths: ['src/server/Main.server.luau'] },
  ] },
] };

describe('rojo sourcemap', () => {
  test('reads the version from rojo --version', async () => {
    const run: RojoRunner = async () => 'Rojo 7.6.1\n';
    await expect(rojoVersion(run, '/p')).resolves.toBe('7.6.1');
  });
  test('refuses Rojo older than 7.3', async () => {
    const run: RojoRunner = async () => 'Rojo 7.2.1\n';
    await expect(rojoVersion(run, '/p')).rejects.toMatchObject({ code: 'rojo_link_invalid' });
  });
  test('a missing rojo binary is rojo_not_found with a fix', async () => {
    const run: RojoRunner = async () => { throw Object.assign(new Error('spawn rojo ENOENT'), { code: 'ENOENT' }); };
    const error = await rojoVersion(run, '/p').catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(RojoError);
    expect((error as RojoError).code).toBe('rojo_not_found');
    expect((error as RojoError).message).toMatch(/install Rojo|PATH/);
  });
  test('runs sourcemap in the project folder with the project file and no --absolute', async () => {
    const seen: { args: string[]; cwd: string }[] = [];
    const run: RojoRunner = async (args: string[], cwd: string) => { seen.push({ args, cwd }); return JSON.stringify(tree); };
    await expect(loadSourcemap('/games/My Game/default.project.json', run)).resolves.toEqual(tree);
    expect(seen).toEqual([{ args: ['sourcemap', 'default.project.json'], cwd: '/games/My Game' }]);
  });
  test('a project with no script, for which rojo prints null, is asked for whole and answers with its root', async () => {
    const seen: string[][] = [];
    const whole = { name: 'Empty', className: 'DataModel', filePaths: ['default.project.json'], children: [{ name: 'ServerScriptService', className: 'ServerScriptService' }] };
    const run: RojoRunner = async (args) => { seen.push(args); return args.includes('--include-non-scripts') ? JSON.stringify(whole) : 'null\n'; };
    await expect(loadSourcemap('/p/default.project.json', run)).resolves.toEqual({ name: 'Empty', className: 'DataModel' });
    expect(seen).toEqual([['sourcemap', 'default.project.json'], ['sourcemap', 'default.project.json', '--include-non-scripts']]);
  });
  test('null for the whole map is an error, asked for once', async () => {
    let runs = 0;
    const run: RojoRunner = async () => { runs += 1; return 'null\n'; };
    await expect(loadSourcemap('/p/default.project.json', run, { nonScripts: true })).rejects.toMatchObject({ code: 'rojo_link_invalid' });
    expect(runs).toBe(1);
    // Asked for the scripts first, the whole map that is null too is the same error, not a loop.
    await expect(loadSourcemap('/p/default.project.json', run)).rejects.toMatchObject({ code: 'rojo_link_invalid' });
    expect(runs).toBe(3);
  });
  test('the whole map without what is no script and holds none is the map of the scripts', () => {
    const whole = { name: 'Game', className: 'DataModel', filePaths: ['default.project.json'], children: [
      { name: 'Workspace', className: 'Workspace', children: [{ name: 'Door', className: 'Model', filePaths: ['src/Door.rbxm'], children: [{ name: 'Leaf', className: 'Part' }] }] },
      { name: 'ServerScriptService', className: 'ServerScriptService', children: [
        { name: 'Main', className: 'Script', filePaths: ['src/server/Main.server.luau'], children: [{ name: 'Data', className: 'StringValue' }] },
        { name: 'Tools', className: 'Folder', children: [{ name: 'Fire', className: 'LocalScript', filePaths: ['src/server/Tools/Fire.client.luau'] }] },
        { name: 'Empty', className: 'Folder' },
      ] },
    ] };
    expect(scriptsOnly(whole)).toEqual({ name: 'Game', className: 'DataModel', filePaths: ['default.project.json'], children: [
      { name: 'ServerScriptService', className: 'ServerScriptService', children: [
        { name: 'Main', className: 'Script', filePaths: ['src/server/Main.server.luau'] },
        { name: 'Tools', className: 'Folder', children: [{ name: 'Fire', className: 'LocalScript', filePaths: ['src/server/Tools/Fire.client.luau'] }] },
      ] },
    ] });
  });
  test('rejects a tree that is not a sourcemap', () => {
    expect(() => validateSourcemap({ name: 'x' })).toThrow(RojoError);
    expect(() => validateSourcemap({ name: 'x', className: 'Folder', children: [{ name: 1 }] })).toThrow(RojoError);
    expect(() => validateSourcemap({ name: 'x', className: 'Folder', filePaths: ['a', 2] })).toThrow(RojoError);
  });
  test('unparseable output is rojo_link_invalid', async () => {
    const run: RojoRunner = async () => 'error: could not find project';
    await expect(loadSourcemap('/p/default.project.json', run)).rejects.toMatchObject({ code: 'rojo_link_invalid' });
  });
  test('multi-line stderr is collapsed to single line', async () => {
    const run: RojoRunner = async () => { throw Object.assign(new Error('spawn failed'), { stderr: 'error: bad project\n  --> default.project.json:3\n   ^' }); };
    const error = await loadSourcemap('/p/default.project.json', run).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(RojoError);
    expect((error as RojoError).message).not.toMatch(/\n/);
  });
  test('ANSI escape sequences are stripped from the error message', async () => {
    const run: RojoRunner = async () => { throw Object.assign(new Error('spawn failed'), { stderr: '\u001b[31mERROR\u001b[0m: bad project' }); };
    const error = await loadSourcemap('/p/default.project.json', run).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(RojoError);
    // eslint-disable-next-line no-control-regex
    expect((error as RojoError).message).not.toMatch(/\u001b/);
    expect((error as RojoError).message).toContain('ERROR: bad project');
  });
  test('a Rokit shim with no rojo in the project manifest is rojo_not_found with a fix', async () => {
    const run: RojoRunner = async () => {
      throw Object.assign(new Error('rojo --version failed'), { stderr: "\u001b[31mERROR\u001b[0m Failed to find tool 'rojo' in any project manifest file." });
    };
    const error = await rojoVersion(run, '/p').catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(RojoError);
    expect((error as RojoError).code).toBe('rojo_not_found');
    expect((error as RojoError).message).toMatch(/rokit add rojo-rbx\/rojo/);
    expect((error as RojoError).message).toMatch(/rokit add --global rojo-rbx\/rojo/);
  });
});
