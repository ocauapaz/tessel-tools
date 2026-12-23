import { execFileSync, spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';

import { installedSearchProgram } from '../code-tools/search-program.js';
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
    const result = await tools.call('shell', { command: 'echo before; sleep 30', timeout_seconds: 3 });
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
