import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { findGit } from '../code-tools/git-program.js';
import { plainCommand } from '../code-tools/plain-command.js';
import { disposeShells, runShell } from '../code-tools/shell.js';
import { windowsShell } from '../code-tools/windows-shell.js';

const windowsTest = process.platform === 'win32' ? test : test.skip;
const plain = (command: string, chains = true) => plainCommand(command, { chains });

describe('plainCommand', () => {
  test('reads a line of git reads and echoes as steps', () => {
    expect(plain('git status -sb; echo "--- log ---" && git log -1 --format="%h %s"')).toEqual([
      { join: ';', run: 'git', args: ['status', '-sb'] },
      { join: ';', run: 'echo', args: ['--- log ---'] },
      { join: '&&', run: 'git', args: ['log', '-1', '--format=%h %s'] },
    ]);
    expect(plain("  git -C 'a b' show HEAD~1:src/x.ts ")).toEqual([{ join: ';', run: 'git', args: ['-C', 'a b', 'show', 'HEAD~1:src/x.ts'] }]);
  });

  test.each([
    'git commit -m x', 'git push', 'git', 'git --version', 'npm test', 'echo', 'git log | cat', 'git log > x', 'git log 2>$null', 'git log $ref', 'git log "$ref"',
    'git log "a`tb"', 'git log a,b', 'git log @{u}', 'git log (1)', 'git log # note', 'git ls-files ~', 'git ls-files ~/x', 'git log "a"b', "git log 'it''s'", 'git log ""',
    'git log --% x', 'git log "open', 'git log -x.y', 'echo -NoEnumerate', 'echo --', 'echo 12', 'git log;; git log', '; git log', 'git log &&', 'git log\ngit log', 'git log &',
    'git log \u201ca\u201d', 'git log \u2013x', "git log 'a b\\'", 'git log *.ts', '& git log', 'git log {a}', 'echo a &&& echo b', 'git log %x',
  ])('leaves %j to PowerShell', (command) => {
    expect(plain(command)).toBeNull();
  });

  test('leaves a long path with a comma after it to PowerShell at once', () => {
    const started = performance.now();
    expect(plain("Select-String Server/PVWarriorService.luau,Server/PVEnemyService.luau -Pattern 'Respawn|Regen'")).toBeNull();
    // A pattern that backtracks over it takes far longer; a busy PC alone can pause a test for a second.
    expect(performance.now() - started).toBeLessThan(5_000);
  });

  test('leaves && and || to a PowerShell that has none', () => {
    expect(plain('echo a && echo b', false)).toBeNull();
    expect(plain('echo a; echo b', false)).toHaveLength(2);
  });

  windowsTest('gives git the words PowerShell gives it', () => {
    const words = [
      '-1', '--oneline', '--format=%h', '--format="%h %s"', "--format='%h %s'", '--since=2.days', '--author=x', '-n5', '-S', 'HEAD~1', 'HEAD^', 'HEAD~2..HEAD', 'a:b/c.ts', 'a=b', 'a+b',
      '--', 'src/x.ts', 'src\\x.ts', 'C:\\a\\b.ts', '"a b"', "'a b'", '"a;b"', "'a|b'", "'$x'", "'*.ts'", '"a,b"', 'v1.2.3', '1.0', '1kb', '0x10', 'origin/main', '--stat=80', '-U0', '--date=format:%Y', 'a"b c"d', '-C', '-uno',
      '--word-diff', '--a.b', '-a:b', 'a--b', 'a%b', "'#x'", "'@'", '_x', '/x', './x', '../x', '.', '..',
    ];
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'plain-words-'));
    try {
      const printer = path.join(root, 'words.cjs');
      fs.writeFileSync(printer, 'console.log(JSON.stringify(process.argv.slice(2)))');
      // One program takes every word at once, so the test starts it once: each word stands between marks.
      const all = `& '${process.execPath}' '${printer}' ${words.map((word) => `MARK ${word}`).join(' ')}`;
      const given = (JSON.parse(execFileSync(windowsShell().file, ['-NoProfile', '-NonInteractive', '-Command', all], { encoding: 'utf8', input: '' })) as string[]).join('\0').split('MARK\0').slice(1).map((part) => part.replace(/\0$/, '').split('\0'));
      const wrong = words.flatMap((word, index) => {
        const read = plain(`git log ${word}`);
        return read === null || JSON.stringify(read[0].args.slice(1)) === JSON.stringify(given[index]) ? [] : [{ word, read: read[0].args.slice(1), powershell: given[index] }];
      });
      expect(wrong).toEqual([]);
      const left = words.filter((word) => plain(`git log ${word}`) === null);
      expect(left).toEqual(['--a.b', '-a:b']);
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  }, 60_000);

  windowsTest('finds the git that the Git for Windows launcher starts', () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'plain-git-'));
    try {
      const make = (file: string): string => { fs.mkdirSync(path.dirname(path.join(root, file)), { recursive: true }); fs.writeFileSync(path.join(root, file), ''); return path.join(root, file); };
      make('Git/cmd/git.exe');
      const real = make('Git/mingw64/bin/git.exe');
      const other = make('other/git.exe');
      make('script/git.cmd');
      expect(findGit({ PATH: `${root}\\none;${root}\\Git\\cmd;${root}\\other` })).toBe(real);
      expect(findGit({ Path: `${root}\\other;${root}\\Git\\cmd` })).toBe(other);
      // A git.cmd comes first on this PATH: PowerShell runs that one.
      expect(findGit({ PATH: `${root}\\script;${root}\\other` })).toBeNull();
      expect(findGit({ PATH: `${root}\\none` })).toBeNull();
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  });
});

describe('runShell without PowerShell', () => {
  let root: string;
  beforeAll(() => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'plain-run-'));
    const git = (...args: string[]) => execFileSync('git', args, { cwd: root, stdio: 'ignore' });
    git('init', '-q');
    git('config', 'user.name', 'Jo\u00e3o \u2603');
    git('config', 'user.email', 'a@b.c');
    fs.writeFileSync(path.join(root, 'a.txt'), 'one\ntwo \u00e9\n');
    git('add', 'a.txt');
    git('commit', '-q', '-m', 'first \u00e7');
    fs.writeFileSync(path.join(root, 'no-end.txt'), 'x');
    git('add', 'no-end.txt');
  });
  afterAll(async () => {
    disposeShells();
    await fs.promises.rm(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  });

  windowsTest('answers what PowerShell answers', async () => {
    const chains = windowsShell().file.endsWith('pwsh.exe');
    const commands = [
      'echo ok', 'echo a b', 'echo "=== x ==="; echo ---', 'git log -1 --format=%an%x09%s', 'git show :no-end.txt; echo after', 'git status --porcelain; echo --- ; git show HEAD:a.txt',
      'git rev-parse nope', 'git rev-parse nope; echo hi', 'echo hi; git rev-parse nope', 'git diff --cached --stat', 'git log --author=nobody',
      ...(chains ? ['git rev-parse nope && echo hi', 'git rev-parse nope || echo hi', 'echo a && git rev-parse nope || echo b', 'git rev-parse nope && echo a || echo b; echo c'] : []),
    ];
    const seen = (result: Awaited<ReturnType<typeof runShell>>) => ({ code: result.code, stdout: result.stdout.replace(/\r\n/g, '\n').trimEnd(), stderr: result.stderr.replace(/\r\n/g, '\n').trimEnd(), timedOut: result.timedOut });
    const got: unknown[] = [];
    const want: unknown[] = [];
    for (const command of commands) {
      expect([command, plain(command, chains) !== null]).toEqual([command, true]);
      got.push([command, seen(await runShell(command, root, 60))]);
      // A new line sends the same command to PowerShell.
      want.push([command, seen(await runShell(`${command}\n`, root, 60))]);
    }
    expect(got).toEqual(want);
  }, 120_000);

  windowsTest('keeps the start and the end of a long output of several steps', async () => {
    fs.writeFileSync(path.join(root, 'long.txt'), `first\n${'y'.repeat(100_000)}\nlast\n`);
    execFileSync('git', ['add', 'long.txt'], { cwd: root, stdio: 'ignore' });
    const { stdout } = await runShell('echo top; git show :long.txt; git show :long.txt; echo bottom', root, 60);
    expect(stdout.startsWith('top\nfirst\nyyy')).toBe(true);
    expect(stdout.trimEnd().endsWith('last\nbottom')).toBe(true);
    expect(stdout).toContain(`[... ${2 * 100_012 + 'top\nbottom\n'.length - 30_000} characters cut ...]`);
  }, 60_000);
});
