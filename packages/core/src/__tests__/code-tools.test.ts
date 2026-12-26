import { execFileSync, spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { jest } from '@jest/globals';

import { createCodeMap, gitFiles, mapAfter, type MapFile, type PathChange } from '../code-tools/code-map.js';
import { steadyGitRead } from '../code-tools/plain-command.js';
import { bundledSearchProgram, installedSearchProgram } from '../code-tools/search-program.js';
import { disposeShells } from '../code-tools/shell.js';
import { applyReplacements, createCodeTools, forTheseTools, type CodeTools } from '../code-tools/tools.js';

const windowsTest = process.platform === 'win32' ? test : test.skip;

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

  afterAll(async () => {
    disposeShells();
    // The shell answers before its PowerShell has exited, which holds the folder some 50 ms more. rmSync does not retry that.
    await fs.promises.rm(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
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

  test('a link inside the root is followed only while it stays inside', async () => {
    const outside = fs.mkdtempSync(path.join(os.tmpdir(), 'code-tools-outside-'));
    try {
      fs.writeFileSync(path.join(outside, 'secret.txt'), 'secret');
      fs.mkdirSync(path.join(root, 'links'));
      fs.symlinkSync(outside, path.join(root, 'links', 'out'), 'junction');
      fs.symlinkSync(path.join(root, 'src'), path.join(root, 'links', 'in'), 'junction');
      for (const target of ['links/out/secret.txt', 'links/out/new/file.txt', 'links/out']) {
        const read = await tools.call('read_file', { path: target });
        expect([target, read.isError, answer(read)]).toEqual([target, true, expect.stringContaining('leads outside the root folder through a link')]);
      }
      expect((await tools.call('write_file', { path: 'links/out/new.txt', content: 'x' })).isError).toBe(true);
      expect(fs.readdirSync(outside)).toEqual(['secret.txt']);
      expect(answer(await tools.call('read_file', { path: 'links/in/Shop.luau' }))).toMatch(/^links\/in\/Shop\.luau: lines 1-/);
    } finally {
      fs.rmSync(path.join(root, 'links'), { recursive: true, force: true });
      fs.rmSync(outside, { recursive: true, force: true });
    }
  });

  test('a search, a map and a diff take in no file behind a link', async () => {
    const [repo, outside] = ['code-tools-', 'code-tools-outside-'].map((name) => fs.mkdtempSync(path.join(os.tmpdir(), name)));
    // A folder of a checkout: git's diff names its files from the checkout's top.
    const folder = path.join(repo, 'sub');
    try {
      fs.mkdirSync(path.join(folder, 'was'), { recursive: true });
      fs.writeFileSync(path.join(folder, 'was', 's.ts'), 'export const own = "needle";\n');
      fs.writeFileSync(path.join(folder, 'ação.ts'), 'export const accent = "needle";\n');
      for (const name of ['s.ts', 't.ts']) fs.writeFileSync(path.join(outside, name), 'export const outside = "needle";\n');
      const link = (): void => {
        fs.rmSync(path.join(folder, 'was'), { recursive: true });
        for (const name of ['was', 'ligação']) fs.symlinkSync(outside, path.join(folder, name), 'junction');
        fs.mkdirSync(path.join(folder, 'real'));
        fs.writeFileSync(path.join(folder, 'real', 'in.ts'), 'export const inside = "needle";\n');
        fs.symlinkSync(path.join(folder, 'real'), path.join(folder, 'again'), 'junction');
      };
      execFileSync('git', ['init', '-q'], { cwd: repo });
      execFileSync('git', ['add', 'sub/was'], { cwd: repo, stdio: 'pipe' });
      link();
      const plain = createCodeTools({ root: folder, shell: false, searchProgram: null });
      const asked = async (name: string, args: Record<string, unknown>): Promise<string> => answer(await plain.call(name, args));
      expect(await asked('search_code', { pattern: 'needle' })).toMatch(/^ação\.ts\n1:.*accent.*\n\nreal\/in\.ts\n1:.*inside.*(?:\n\[5 files behind a link left out, such as \S+: a search stays in the checkout's own folders\.\])?$/);
      expect(await asked('search_code', { pattern: 'needle', output: 'count' })).toMatch(/^ação\.ts:1\nreal\/in\.ts:1(?:\n\[5 files .*)?$/);
      expect(await asked('search_code', { pattern: 'outside', output: 'files' })).toMatch(/^No match for outside\.(?:\n\[4 files .*)?$/);
      // A link to a folder of the root is that folder, by its own path.
      expect(await asked('search_code', { pattern: 'needle', path: 'again', output: 'files' })).toBe('real/in.ts');
      expect(await asked('code_map', { path: 'again/in.ts' })).toContain('inside');
      expect(await asked('code_map', { query: 'outside' })).toMatch(/^No symbol/);
      expect(await asked('code_map', { query: 'accent' })).toContain('ação.ts:1');
      expect(await asked('git', { action: 'diff' })).not.toContain('outside');
      // A setting that names a diff's files from the folder, not from the checkout's top.
      execFileSync('git', ['config', 'diff.relative', 'true'], { cwd: repo });
      const relative = createCodeTools({ root: folder, shell: false, searchProgram: null });
      expect(answer(await relative.call('git', { action: 'diff' }))).not.toContain('outside');
      fs.rmSync(path.join(repo, '.git'), { recursive: true, force: true });
      const bare = createCodeTools({ root: folder, shell: false, searchProgram: null });
      expect(answer(await bare.call('search_code', { pattern: 'outside', output: 'files' }))).toMatch(/^No match for outside\./);
    } finally {
      for (const each of [repo, outside]) fs.rmSync(each, { recursive: true, force: true });
    }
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

  test('a file that is not UTF-8 is read with a warning, and refused by edit_file and write_file, which would damage it', async () => {
    const file = path.join(root, 'latin1.csv');
    const bytes = Buffer.concat([Buffer.from('caf'), Buffer.from([0xe9]), Buffer.from(',1\nleite,2\n')]);
    fs.writeFileSync(file, bytes);
    const refusedEdit = await tools.call('edit_file', { path: 'latin1.csv', old_text: 'leite,2', new_text: 'leite,3' });
    expect([refusedEdit.isError, answer(refusedEdit)]).toEqual([true, 'latin1.csv is not UTF-8 text, and an edit would damage its other characters: nothing changed. Convert it to UTF-8 first.']);
    expect(fs.readFileSync(file).equals(bytes)).toBe(true);

    // A read says which characters it lost, and a write of the whole file from such a read is refused too.
    const read = await tools.call('read_file', { path: 'latin1.csv', line_count: 1 });
    expect(answer(read)).toBe('latin1.csv: lines 1-1 of 2\nNot UTF-8 text: each \uFFFD below is another byte in the file.\n1\tcaf\uFFFD,1');
    const refusedWrite = await tools.call('write_file', { path: 'latin1.csv', content: 'caf\uFFFD,1\nleite,3\n' });
    expect([refusedWrite.isError, answer(refusedWrite)]).toEqual([true, 'latin1.csv is not UTF-8 text, and this tool writes UTF-8: nothing changed. Convert it first, or delete it to put a new file in its place.']);
    expect(fs.readFileSync(file).equals(bytes)).toBe(true);
    fs.rmSync(file);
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

  windowsTest('shell runs a later command in a PowerShell that started before it, with no state from the last one', async () => {
    await tools.call('shell', { command: '$left = 1' });
    // The next PowerShells start after an answer: give them the time to exist.
    await new Promise((resolve) => setTimeout(resolve, 1_000));
    const asked = Date.now();
    const result = await tools.call('shell', { command: '([DateTimeOffset](Get-Process -Id $PID).StartTime).ToUnixTimeMilliseconds(); "left=$left"; (Get-Location).Path', cwd: 'src' });
    const [started, left, folder] = answer(result).split('stdout:\n')[1].split(/\r?\n/);
    expect(Number(started)).toBeLessThan(asked);
    expect(left).toBe('left=');
    expect(path.basename(folder)).toBe('src');
  }, 60_000);

  windowsTest('another code tool starts the PowerShells, so the first shell command finds one', async () => {
    disposeShells();
    await createCodeTools({ root }).call('read_file', { path: 'src/Shop.luau' });
    await new Promise((resolve) => setTimeout(resolve, 1_000));
    const asked = Date.now();
    const result = answer(await tools.call('shell', { command: '([DateTimeOffset](Get-Process -Id $PID).StartTime).ToUnixTimeMilliseconds()' }));
    expect(Number(/stdout:\n(\d+)/.exec(result)?.[1])).toBeLessThan(asked);
  }, 60_000);

  windowsTest('shell answers the exit code of a failed command and its error text', async () => {
    const native = await tools.call('shell', { command: 'cmd /c exit 3' });
    expect(native.isError).toBe(true);
    expect(answer(native)).toMatch(/^Exit code 3 after/);
    const cmdlet = await tools.call('shell', { command: 'Write-Error boom' });
    expect(cmdlet.isError).toBe(true);
    expect(answer(cmdlet)).toMatch(/^Exit code 1 after[^]*stderr:\n[^]*boom/);
  }, 60_000);

  test('shell does not wait for a process the command left running with its output open', async () => {
    const child = "setTimeout(() => {}, 20000)";
    const parent = `const c = require('child_process').spawn(process.execPath, ['-e', ${JSON.stringify(child)}], { stdio: 'inherit', detached: true }); c.unref(); console.log('ready ' + c.pid)`;
    fs.writeFileSync(path.join(root, 'leave.cjs'), parent);
    const call = process.platform === 'win32' ? '& ' : '';
    const started = Date.now();
    const result = answer(await tools.call('shell', { command: `${call}'${process.execPath}' leave.cjs` }));
    const took = Date.now() - started;
    const pid = Number(/ready (\d+)/.exec(result)?.[1]);
    expect(pid).toBeGreaterThan(0);
    expect(took).toBeLessThan(15_000);
    process.kill(pid);
    expect(result).toMatch(/^Exit code 0 after/);
  }, 60_000);

  test('shell stops a command at its timeout', async () => {
    // The limit passes once the command has written: a busy PC can take longer than any short limit to start a shell.
    const started = path.join(root, 'started.txt');
    const later = setTimeout;
    const timers = jest.spyOn(globalThis, 'setTimeout').mockImplementation(((run: () => void, ms?: number, ...args: unknown[]) => {
      if (ms !== 3_000) return later(run, ms, ...args);
      // An interval's handle, which clearTimeout ends as well.
      const look = setInterval(() => {
        if (!fs.existsSync(started)) return;
        clearInterval(look);
        run();
      }, 5);
      return look;
    }) as typeof setTimeout);
    const result = await tools.call('shell', { command: 'echo before; echo x > started.txt; sleep 30', timeout_seconds: 3 });
    timers.mockRestore();
    fs.rmSync(started);
    expect(result.isError).toBe(true);
    expect(answer(result)).toMatch(/^Stopped after \d+ s: the command reached its timeout\.\n\nstdout:\nbefore/);
  }, 60_000);

  test('shell keeps the start and the end of a long output', async () => {
    fs.writeFileSync(path.join(root, 'long.cjs'), "process.stdout.write('first\\n' + 'x'.repeat(200000) + '\\nlast\\n')");
    const call = process.platform === 'win32' ? '& ' : '';
    const result = answer(await tools.call('shell', { command: `${call}'${process.execPath}' long.cjs` }));
    expect(result).toMatch(/stdout:\nfirst\n/);
    expect(result).toMatch(/characters cut/);
    expect(result.trimEnd().endsWith('last')).toBe(true);
    expect(result.length).toBeLessThan(31_000);
  }, 60_000);
});

describe('search_code with a search program', () => {
  let root: string;
  const installed = installedSearchProgram();

  beforeAll(() => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'code-search-'));
    fs.mkdirSync(path.join(root, 'src', 'deep'), { recursive: true });
    fs.writeFileSync(path.join(root, '.gitignore'), 'build/\n');
    fs.mkdirSync(path.join(root, 'build'));
    fs.writeFileSync(path.join(root, 'build', 'out.ts'), 'const hit = 0;\n');
    fs.writeFileSync(path.join(root, 'top.ts'), 'const hit = 1;\r\nother\r\n');
    fs.writeFileSync(path.join(root, 'src', 'a.ts'), 'one\nconst hit = 2;\nthree\nfour\nfive\nsix\nconst HIT = 3;\n');
    fs.writeFileSync(path.join(root, 'src', 'deep', 'b.luau'), 'local hit = 4\n');
    execFileSync('git', ['init', '-q'], { cwd: root });
    execFileSync('git', ['add', '.'], { cwd: root, stdio: 'ignore' });
  });

  afterAll(async () => {
    await fs.promises.rm(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  });

  /** A search program that answers each search with what `body` (JavaScript, with `args`) returns. */
  const fake = (name: string, body: string): { file: string; args: string[] } => {
    const script = path.join(root, 'build', `${name}.cjs`);
    fs.writeFileSync(script, `
      const answer = (args) => { ${body} };
      require('readline').createInterface({ input: process.stdin }).on('line', (line) => {
        const m = JSON.parse(line);
        if (m.id === undefined) return;
        const result = m.method === 'tools/call' ? answer(m.params.arguments) : {};
        console.log(JSON.stringify({ jsonrpc: '2.0', id: m.id, result }));
      });`);
    return { file: process.execPath, args: [script] };
  };

  test('git grep groups the matches of a file under its path', async () => {
    const tools = createCodeTools({ root, shell: false, searchProgram: null });
    expect(answer(await tools.call('search_code', { pattern: 'hit = [24]' }))).toBe('src/a.ts\n2:const hit = 2;\n\nsrc/deep/b.luau\n1:local hit = 4');
  });

  (installed === null ? test.skip : test)('the program and git grep give the same answers', async () => {
    const fast = createCodeTools({ root, shell: false, searchProgram: installed });
    const plain = createCodeTools({ root, shell: false, searchProgram: null });
    for (const args of [
      { pattern: 'hit' }, { pattern: 'hit', ignore_case: true }, { pattern: 'hit', context: 1, ignore_case: true }, { pattern: 'hit', output: 'files' },
      { pattern: 'hit', output: 'count' }, { pattern: 'hit', path: 'src' }, { pattern: 'hit', path: 'src/a.ts' }, { pattern: 'hit', path: '*.ts' },
      { pattern: 'hit', path: 'src/**/*.luau' }, { pattern: '(?<=const )hit' }, { pattern: 'nothing-like-this' },
    ]) {
      expect([args, answer(await fast.call('search_code', args))]).toEqual([args, answer(await plain.call('search_code', args))]);
    }
    fs.writeFileSync(path.join(root, 'src', 'new.ts'), 'const hit = 5;\n');
    expect(answer(await fast.call('search_code', { pattern: 'hit = 5', output: 'files' }))).toBe('src/new.ts');
  }, 60_000);

  test('an error of the program is the answer, and a program that ended is started again', async () => {
    const failing = createCodeTools({ root, shell: false, searchProgram: fake('fails', "return { isError: true, content: [{ type: 'text', text: 'bad pattern' }] };") });
    const refusedSearch = await failing.call('search_code', { pattern: '(' });
    expect(refusedSearch.isError).toBe(true);
    expect(answer(refusedSearch)).toContain('bad pattern');

    const dying = createCodeTools({ root, shell: false, searchProgram: fake('dies', "if (args.pattern === 'die') process.exit(1); return { content: [{ type: 'text', text: 'pid ' + process.pid }] };") });
    const first = answer(await dying.call('search_code', { pattern: 'x' }));
    expect(answer(await dying.call('search_code', { pattern: 'y' }))).toBe(first);
    const died = await dying.call('search_code', { pattern: 'die' });
    expect(died.isError).toBe(true);
    expect(answer(died)).toMatch(/search program ended/);
    expect(answer(await dying.call('search_code', { pattern: 'x' }))).toMatch(/^pid \d+$/);
  }, 60_000);

  test('searches asked while one runs go to the program together, and each gets its own answer', async () => {
    const script = path.join(root, 'build', 'batches.cjs');
    fs.writeFileSync(script, `
      const reply = (m) => ({ jsonrpc: '2.0', id: m.id, result: m.method === 'tools/call' ? { content: [{ type: 'text', text: m.params.arguments.pattern + ' in ' + lines }] } : {} });
      let lines = 0;
      require('readline').createInterface({ input: process.stdin }).on('line', (line) => {
        const m = JSON.parse(line);
        if (!Array.isArray(m) && m.id === undefined) return;
        lines += 1;
        const answer = Array.isArray(m) ? m.map(reply) : reply(m);
        setTimeout(() => console.log(JSON.stringify(answer)), 20);
      });`);
    const tools = createCodeTools({ root, shell: false, searchProgram: { file: process.execPath, args: [script] } });
    expect(answer(await tools.call('search_code', { pattern: 'first' }))).toBe('first in 2');
    const all = await Promise.all(['a', 'b', 'c', 'd'].map(async (pattern) => answer(await tools.call('search_code', { pattern }))));
    expect(all).toEqual(['a in 3', 'b in 4', 'c in 4', 'd in 4']);
  }, 60_000);

  test('a line of the program that is not JSON fails the search, not the server', async () => {
    const noisy = createCodeTools({ root, shell: false, searchProgram: fake('noisy', "if (args.pattern === 'noise') { console.log('oops'); } return { content: [{ type: 'text', text: 'fine' }] };") });
    expect(answer(await noisy.call('search_code', { pattern: 'x' }))).toBe('fine');
    const failed = await noisy.call('search_code', { pattern: 'noise' });
    expect(failed.isError).toBe(true);
    expect(answer(failed)).toMatch(/not JSON.*oops/);
    expect(answer(await noisy.call('search_code', { pattern: 'x' }))).toBe('fine');
  }, 60_000);

  test('an answer that an update of the program cut in half is left for the whole one', async () => {
    const updated = createCodeTools({ root, shell: false, searchProgram: fake('updated', "console.log('{\"jsonrpc\":\"2.0\",\"id[]'); return { content: [{ type: 'text', text: 'fine' }] };") });
    expect(answer(await updated.call('search_code', { pattern: 'x' }))).toBe('fine');
  }, 60_000);

  /**
   * A search program that counts changes as `change` says (the paths, or null for ones it cannot name), and tells how often it was asked
   * for the count. `looks`: it sees a write to a file that is still open, which an older one of the same version does not.
   * `writeOpen`: such a write, which the program counts only when a question makes it look at the files.
   */
  const counting = (name: string, version: string, looks = true): { program: { file: string; args: string[] }; change(changed: readonly PathChange[] | null): void; writeOpen(path: string): void; counted(): number } => {
    const place = (file: string): string => path.join(root, 'build', `${name}-${file}`);
    fs.writeFileSync(place('count'), JSON.stringify({ count: 1, changed: [] }));
    fs.writeFileSync(place('program.cjs'), `
      const fs = require('fs');
      const reply = (m) => {
        let result = { serverInfo: { version: '${version}' } };
        if (m.method === 'tools/call') {
          const counts = m.params.name === 'changes';
          const { since, files = false } = m.params.arguments;
          let { count, changed, open } = JSON.parse(fs.readFileSync(${JSON.stringify(place('count'))}, 'utf8'));
          if (files && ${looks} && open !== undefined) {
            count += 1;
            changed = [{ path: open, made: false }];
            fs.writeFileSync(${JSON.stringify(place('count'))}, JSON.stringify({ count, changed }));
          }
          const counted = since === undefined ? (${looks} ? JSON.stringify({ count, refs: count, files }) : String(count)) : JSON.stringify({ count, changed: since === count ? [] : changed });
          result = { content: [{ type: 'text', text: counts ? counted : 'searched ' + JSON.stringify(m.params.arguments) }] };
          if (counts) fs.appendFileSync(${JSON.stringify(place('counted'))}, '.');
        }
        return { jsonrpc: '2.0', id: m.id, result };
      };
      require('readline').createInterface({ input: process.stdin }).on('line', (line) => {
        const m = JSON.parse(line);
        if (Array.isArray(m)) console.log(JSON.stringify(m.map(reply)));
        else if (m.id !== undefined) console.log(JSON.stringify(reply(m)));
      });`);
    let count = 1;
    return {
      program: { file: process.execPath, args: [place('program.cjs')] },
      change: (changed) => { count += 1; fs.writeFileSync(place('count'), JSON.stringify({ count, changed })); },
      writeOpen: (file) => fs.writeFileSync(place('count'), JSON.stringify({ count, changed: [], open: file })),
      counted: () => (fs.existsSync(place('counted')) ? fs.statSync(place('counted')).size : 0),
    };
  };
  /**
   * Asks until the tools have the program's first count, from which on they keep answers. That it was asked for one does
   * not say that its answer came; it is asked for a second one only after that.
   */
  const indexed = async (tools: ReturnType<typeof createCodeTools>, counted: () => number): Promise<void> => {
    while (counted() < 2) await tools.call('git', { action: 'status' });
  };

  test('git, the code map and a plain git command answer what was kept until the program counts a change', async () => {
    const { program, change, counted } = counting('counting', '0.4.0');
    const tools = createCodeTools({ root, searchProgram: program });
    const asks: Array<[string, Record<string, unknown>]> = [['git', { action: 'status' }], ['code_map', { query: 'keptName' }]];
    if (process.platform === 'win32') asks.push(['shell', { command: 'git status --short' }]);
    const ask = (): Promise<string[]> => Promise.all(asks.map(async ([name, args]) => answer(await tools.call(name, args))));
    const file = path.join(root, 'src', 'kept-name.ts');
    try {
      await indexed(tools, counted);
      const before = await ask();
      fs.writeFileSync(file, 'export function keptName() {}\n');
      expect((await ask()).map((text) => text.replace(/after [\d.]+ s/, ''))).toEqual(before.map((text) => text.replace(/after [\d.]+ s/, '')));
      change(null);
      for (const text of await ask()) expect(text).toContain('src/kept-name.ts');
    } finally {
      disposeShells();
      fs.rmSync(file, { force: true });
    }
  }, 60_000);

  test('the code map has a write to a file that another program still holds open', async () => {
    const { program, writeOpen, counted } = counting('open-map', '0.4.0');
    const tools = createCodeTools({ root, searchProgram: program });
    const file = path.join(root, 'src', 'held-open.ts');
    try {
      fs.writeFileSync(file, 'export const heldBefore = 1;\n');
      await indexed(tools, counted);
      const query = async (name: string): Promise<string> => answer(await tools.call('code_map', { query: name }));
      expect(await query('heldBefore')).toContain('src/held-open.ts:1');
      expect(await query('heldBefore')).toContain('src/held-open.ts:1');
      fs.writeFileSync(file, 'export const heldLater = 1;\n');
      writeOpen('src/held-open.ts');
      expect(await query('heldLater')).toContain('src/held-open.ts:1');
      expect(await query('heldBefore')).not.toContain('src/held-open.ts:1');
    } finally {
      fs.rmSync(file, { force: true });
    }
  });

  test('on Windows, git answers each status beside a program that does not see a file still open', async () => {
    if (process.platform !== 'win32') return;
    const { program, counted } = counting('blind', '0.4.0', false);
    const tools = createCodeTools({ root, shell: false, searchProgram: program });
    const status = async (): Promise<string> => answer(await tools.call('git', { action: 'status' }));
    const file = path.join(root, 'src', 'not-counted.ts');
    try {
      await indexed(tools, counted);
      await status();
      fs.writeFileSync(file, '');
      expect(await status()).toContain('src/not-counted.ts');
    } finally {
      fs.rmSync(file, { force: true });
    }
  }, 60_000);

  test('the kept code map reads again only the files the program names', async () => {
    const { program, change, counted } = counting('naming', '0.4.0');
    const tools = createCodeTools({ root, shell: false, searchProgram: program });
    const find = async (): Promise<string> => answer(await tools.call('code_map', { query: 'patched' }));
    const files = ['one', 'two'].map((name) => path.join(root, 'src', `patched-${name}.ts`));
    try {
      for (const file of files) fs.writeFileSync(file, 'export function patchedBefore() {}\n');
      await indexed(tools, counted);
      expect(await find()).toContain('src/patched-one.ts:1  function  patchedBefore');
      for (const file of files) fs.writeFileSync(file, 'export function patchedAfter() {}\n');
      change([{ path: 'src/patched-one.ts', made: true }, { path: 'src', made: false }]);
      const found = await find();
      expect(found).toContain('src/patched-one.ts:1  function  patchedAfter');
      expect(found).toContain('src/patched-two.ts:1  function  patchedBefore');
    } finally {
      for (const file of files) fs.rmSync(file, { force: true });
    }
  }, 60_000);

  test('a map brought up to date with the changes is the map made again, or null where the list may differ', async () => {
    const checkout = fs.mkdtempSync(path.join(os.tmpdir(), 'code-map-after-'));
    const at = (file: string): string => path.join(checkout, file);
    const git = (args: readonly string[]): Promise<{ code: number; stdout: string; stderr: string }> => {
      const { status, stdout, stderr } = spawnSync('git', args, { cwd: checkout, encoding: 'utf8' });
      return Promise.resolve({ code: status ?? 1, stdout, stderr });
    };
    const again = (): Promise<readonly MapFile[]> => createCodeMap(checkout, gitFiles(git)).files();
    const change = (file: string, made = false): PathChange => ({ path: file, made });
    try {
      fs.mkdirSync(at('src/deep'), { recursive: true });
      for (const name of ['src/a.ts', 'src/b.ts', 'src/deep/c.ts', 'notes.md']) fs.writeFileSync(at(name), 'export function first() {}\n');
      execFileSync('git', ['init', '-q'], { cwd: checkout });
      const first = await again();
      expect(first.map((file) => file.path)).toEqual(['src/a.ts', 'src/b.ts', 'src/deep/c.ts']);

      fs.writeFileSync(at('notes.md'), 'more\n');
      expect(mapAfter(checkout, first, [change('notes.md'), change('src'), change('.git/HEAD', true), change('src/a.ts.tmp', true)])).toBe(first);
      fs.writeFileSync(at('src/b.ts'), 'export const second = 2;\n');
      fs.rmSync(at('src/a.ts'));
      expect(mapAfter(checkout, first, [change('src/a.ts', true), change('src/b.ts', true)])).toEqual(await again());

      for (const unsure of [change('.git/index', true), change('.git/info/exclude'), change('src/.gitignore'), change('src/deep', true), change('sub/.git', true)]) {
        expect(mapAfter(checkout, first, [unsure])).toBeNull();
      }
      fs.writeFileSync(at('src/new.ts'), 'export const fresh = 1;\n');
      expect(mapAfter(checkout, first, [change('src/new.ts', true)])).toBeNull();
      fs.renameSync(at('src/deep'), at('moved'));
      expect(mapAfter(checkout, first, [change('src/deep', true)])).toBeNull();
    } finally {
      fs.rmSync(checkout, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    }
  });

  test('a program older than the count keeps nothing, and gets no glob it would misread', async () => {
    const old = counting('old', '0.3.0');
    const tools = createCodeTools({ root, shell: false, searchProgram: old.program });
    expect(answer(await tools.call('search_code', { pattern: 'hit', path: '*.ts' }))).toBe('top.ts\n1:const hit = 1;');
    expect(answer(await tools.call('search_code', { pattern: 'hit', path: 'src/*.ts' }))).toBe('searched {"pattern":"hit","glob":"src/*.ts","output":"lines","ignore_case":false}');
    const file = path.join(root, 'src', 'seen.ts');
    try {
      await tools.call('git', { action: 'status' });
      fs.writeFileSync(file, 'x\n');
      expect(answer(await tools.call('git', { action: 'status' }))).toContain('src/seen.ts');
      expect(old.counted()).toBe(0);
    } finally {
      fs.rmSync(file, { force: true });
    }
    const current = createCodeTools({ root, shell: false, searchProgram: counting('current', '0.4.0').program });
    expect(answer(await current.call('search_code', { pattern: 'hit', path: '*.ts' }))).toContain('"glob":"/*.ts"');
  }, 60_000);

  test('the program a package carries runs from one copy in the home folder', () => {
    const home = fs.mkdtempSync(path.join(os.tmpdir(), 'code-search-home-'));
    try {
      const bin = path.join(home, 'package');
      expect(bundledSearchProgram(bin, home)).toBeNull();
      fs.mkdirSync(bin);
      fs.writeFileSync(path.join(bin, 'tessel-search-0.4.0-other-cpu'), 'other');
      expect(bundledSearchProgram(bin, home)).toBeNull();
      const name = `tessel-search-0.4.0-${process.platform}-${process.arch}${process.platform === 'win32' ? '.exe' : ''}`;
      fs.writeFileSync(path.join(bin, name), 'program');
      const file = path.join(home, '.tessel-search', 'bin', name);
      expect(bundledSearchProgram(bin, home)).toEqual({ file, args: [] });
      expect(bundledSearchProgram(bin, home)).toEqual({ file, args: [] });
      expect(fs.readFileSync(file, 'utf8')).toBe('program');
      expect(fs.readdirSync(path.dirname(file))).toEqual([name]);
    } finally {
      fs.rmSync(home, { recursive: true, force: true });
    }
  });

  test.each([
    [true, 'status -sb'], [true, 'log --oneline -n 5'], [true, 'log -3 --format=%h_%s'], [true, 'diff --stat HEAD~1 -- src'], [true, 'rev-parse --abbrev-ref HEAD'],
    [false, 'log --since=yesterday'], [false, 'log --format=%ar'], [false, 'log --relative-date'], [false, 'log --date=relative'], [false, '-C ../other status'],
    [false, 'diff --no-index a b'], [false, 'for-each-ref'], [false, 'push'],
  ])('an answer that only the checkout changes is kept (%s): git %s', (steady, command) => {
    expect(steadyGitRead(command.split(' '))).toBe(steady);
  });

  test('a folder outside git is searched with git grep', async () => {
    const outside = fs.mkdtempSync(path.join(os.tmpdir(), 'code-search-plain-'));
    try {
      fs.writeFileSync(path.join(outside, 'a.txt'), 'hit\n');
      const tools = createCodeTools({ root: outside, shell: false, searchProgram: fake('unused', "return { content: [{ type: 'text', text: 'the program ran' }] };") });
      expect(answer(await tools.call('search_code', { pattern: 'hit' }))).toBe('a.txt\n1:hit');
    } finally {
      fs.rmSync(outside, { recursive: true, force: true });
    }
  });
});
