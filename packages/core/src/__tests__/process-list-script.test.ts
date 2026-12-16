import { execFileSync } from 'child_process';
import { windowsProcessListScript } from '../studio-instance-manager.js';

/**
 * The list of Studio processes when none runs. `Get-Process <name> -ErrorAction SilentlyContinue` alone ends
 * with exit code 1 there, which the manager read as a failed observation: an eval pass ended on "Cannot verify the
 * managed Studio process" when it closed a Studio that had already exited.
 */
describe('windowsProcessListScript', () => {
  test('names the process it lists and ends cleanly when there is none', () => {
    const script = windowsProcessListScript('RobloxStudioBeta');
    expect(script).toContain('Get-Process RobloxStudioBeta -ErrorAction SilentlyContinue');
    expect(script).toContain('if ($found.Count -eq 0) { exit 0 }');
    expect(script).toContain('ConvertTo-Json -Compress');
  });

  const onWindows = process.platform === 'win32' ? test : test.skip;

  onWindows('prints nothing and exits 0 for a process that does not run', () => {
    // execFileSync throws on any exit code but 0, as the manager's own call does.
    const out = execFileSync('powershell.exe', ['-NoProfile', '-Command', windowsProcessListScript('NoSuchProcessTesselTest')], { encoding: 'utf8', timeout: 30_000 });
    expect(out.trim()).toBe('');
  });

  onWindows('lists a process that runs, as JSON', () => {
    const out = execFileSync('powershell.exe', ['-NoProfile', '-Command', windowsProcessListScript('powershell')], { encoding: 'utf8', timeout: 30_000 });
    const parsed: unknown = JSON.parse(out);
    const rows = (Array.isArray(parsed) ? parsed : [parsed]) as Array<{ Id: number; Name: string; StartTimeUtcFileTime: string }>;
    expect(rows.length).toBeGreaterThan(0);
    expect(rows[0].Name.toLowerCase()).toBe('powershell');
    expect(typeof rows[0].Id).toBe('number');
    expect(rows[0].StartTimeUtcFileTime).toMatch(/^\d+$/);
  });
});
