import { execFileSync, spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';

import { applyReplacements, createCodeTools, forTheseTools, type CodeTools } from '../code-tools/tools.js';

const answer = (result: { content: Array<{ text: string }>; isError?: boolean }): string => result.content.map((block) => block.text).join('\n');

describe('code tools', () => {
  let root: string;
  let tools: CodeTools;

  beforeAll(() => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'code-tools-'));
    fs.mkdirSync(path.join(root, 'src'));
    fs.writeFileSync(path.join(root, 'src', 'Shop.luau'), 'local Shop = {}\n\nfunction Shop.buy(item)\n  return item\nend\n\nreturn Shop\n');
    fs.writeFileSync(path.join(root, 'src', 'util.ts'), 'export function clamp(value: number): number {\r\n  return value;\r\n}\r\n');
    execFileSync('git', ['init', '-q'], { cwd: root });
    execFileSync('git', ['-c', 'user.email=t@example.com', '-c', 'user.name=t', 'add', '.'], { cwd: root });
    execFileSync('git', ['-c', 'user.email=t@example.com', '-c', 'user.name=t', 'commit', '-q', '-m', 'init'], { cwd: root });
    tools = createCodeTools({ root });
  });

  afterAll(() => {
    fs.rmSync(root, { recursive: true, force: true });
  });

  test('offers the file, git and shell tools, and leaves the shell out on request', () => {
    expect(tools.definitions.map((definition) => definition.name)).toEqual(['read_file', 'search_code', 'code_map', 'edit_file', 'write_file', 'git', 'shell']);
    expect(createCodeTools({ root, shell: false }).definitions.map((definition) => definition.name)).not.toContain('shell');
  });

  // A root given by its Windows short name (RUNNER~1), as the temp folder of a CI runner often is.
  (process.platform === 'win32' ? test : test.skip)('a root given by its short name still reaches its files', async () => {
    const short = spawnSync('cmd', ['/d', '/s', '/c', `"for %I in ("${root}") do @echo %~sI"`], { encoding: 'utf8', windowsVerbatimArguments: true }).stdout.trim();
    expect(short).not.toBe('');
    const result = await createCodeTools({ root: short }).call('read_file', { path: 'src/Shop.luau', line_count: 1 });
    expect(answer(result)).toBe('src/Shop.luau: lines 1-1 of 7\n1\tlocal Shop = {}');
  });

  test('read_file numbers the lines of a range', async () => {
    const result = await tools.call('read_file', { path: 'src/Shop.luau', start_line: 3, line_count: 2 });
    expect(result.isError).toBeUndefined();
    expect(answer(result)).toBe('src/Shop.luau: lines 3-4 of 7\n3\tfunction Shop.buy(item)\n4\t  return item');
  });

  test('refuses a path outside the root and inside .git', async () => {
    const outside = await tools.call('read_file', { path: '../secret.txt' });
    expect(outside.isError).toBe(true);
    expect(answer(outside)).toMatch(/outside the root folder/);
    const git = await tools.call('write_file', { path: '.git/config', content: 'x' });
    expect(git.isError).toBe(true);
    expect(answer(git)).toMatch(/inside \.git/);
  });

  test('edit_file needs an old_text that occurs once, and changes nothing otherwise', async () => {
    fs.writeFileSync(path.join(root, 'twice.txt'), 'a\na\n');
    const twice = await tools.call('edit_file', { path: 'twice.txt', old_text: 'a', new_text: 'b' });
    expect(twice.isError).toBe(true);
    expect(answer(twice)).toMatch(/occurs 2 times/);
    expect(fs.readFileSync(path.join(root, 'twice.txt'), 'utf8')).toBe('a\na\n');
  });

  test('edit_file matches LF text in a CRLF file and keeps CRLF', async () => {
    const result = await tools.call('edit_file', { path: 'src/util.ts', old_text: 'number {\n  return value;', new_text: 'number {\n  return Math.max(0, value);' });
    expect(answer(result)).toBe('Edited src/util.ts, from line 1.');
    expect(fs.readFileSync(path.join(root, 'src', 'util.ts'), 'utf8')).toBe('export function clamp(value: number): number {\r\n  return Math.max(0, value);\r\n}\r\n');
  });

  test('applyReplacements applies every edit or none', () => {
    expect(applyReplacements('x y', [{ old_text: 'x', new_text: '1' }, { old_text: 'z', new_text: '2' }])).toEqual({ error: 'edits[1].old_text was not found in the file. Read the file and copy the text exactly.' });
    expect(applyReplacements('x y', [{ old_text: 'x', new_text: '1' }, { old_text: 'y', new_text: '2' }])).toEqual({ text: '1 2', firstLine: 1 });
  });

  test('write_file creates folders and the file', async () => {
    const result = await tools.call('write_file', { path: 'new/deep/file.md', content: '# hi\n' });
    expect(answer(result)).toBe('Created new/deep/file.md (2 lines).');
    expect(fs.readFileSync(path.join(root, 'new', 'deep', 'file.md'), 'utf8')).toBe('# hi\n');
  });

  test('search_code finds tracked and untracked files', async () => {
    const found = answer(await tools.call('search_code', { pattern: 'Shop\\.buy|# hi', output: 'files' }));
    expect(found.split('\n').sort()).toEqual(['new/deep/file.md', 'src/Shop.luau']);
    const none = await tools.call('search_code', { pattern: 'nothing-like-this' });
    expect(answer(none)).toBe('No match for nothing-like-this.');
  });

  test('code_map finds a Luau function by name', async () => {
    const found = answer(await tools.call('code_map', { query: 'buy' }));
    expect(found).toContain('src/Shop.luau:3  function  Shop.buy');
  });

  test('the map hints name these tools', () => {
    expect(forTheseTools("No symbol. {action:'search'} finds text")).toBe('No symbol. search_code finds text');
  });

  test('git status lists the changed files', async () => {
    const status = answer(await tools.call('git', { action: 'status' }));
    expect(status).toContain('M src/util.ts');
    const option = await tools.call('git', { action: 'diff', ref: '--output=x' });
    expect(option.isError).toBe(true);
  });

  test('shell runs a command in the root and refuses a forbidden one', async () => {
    const result = await tools.call('shell', { command: 'git rev-parse --is-inside-work-tree' });
    expect(answer(result)).toMatch(/^Exit code 0 after/);
    expect(answer(result)).toContain('true');
    const pushed = await tools.call('shell', { command: 'git push --force origin main' });
    expect(pushed.isError).toBe(true);
  }, 60_000);
});
