import { execFileSync } from 'child_process';
import { windowsProcessListScript } from '../studio-instance-manager.js';

/**
 * The list of Studio processes when none runs. The list once ended with exit code 1 there, which the manager read as
 * a failed observation: an eval pass ended on "Cannot verify the managed Studio process" when it closed a Studio that
 * had already exited.
 */
describe('windowsProcessListScript', () => {
  test('names the process it lists and calls no cmdlet, whose module each new PowerShell would load', () => {
    const script = windowsProcessListScript('RobloxStudioBeta');
    expect(script).toContain("GetProcessesByName('RobloxStudioBeta')");
    expect(script).not.toMatch(/\b(?:Get|ConvertTo|ForEach|Select|Where)-[A-Z]/);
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
    const rows = (Array.isArray(parsed) ? parsed : [parsed]) as Array<{ Id: number; Name: string; Path: string; MainWindowTitle: string; StartTimeUtcFileTime: string }>;
    expect(rows.length).toBeGreaterThan(0);
    expect(rows[0].Name.toLowerCase()).toBe('powershell');
    expect(typeof rows[0].Id).toBe('number');
    expect(rows[0].StartTimeUtcFileTime).toMatch(/^\d+$/);
    expect(rows[0].Path.toLowerCase()).toMatch(/^[a-z]:\\.*\\powershell\.exe$/);
    expect(typeof rows[0].MainWindowTitle).toBe('string');
  });
});
