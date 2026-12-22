import { pickStudioExe, registeredClientExe } from '../studio-instance-manager.js';

/**
 * Which Studio a launch starts. On 2026-12-21 the Versions folder held an older 0.751 build whose file was newer
 * than the registered 0.752 headless build: the newest-file pick started it with --headless, it handed over to
 * Roblox's installer, and the installer opened the current Studio with a window and no place.
 */
describe('pickStudioExe', () => {
  const stale = 'C:\\Users\\dev\\AppData\\Local\\Roblox\\Versions\\version-f4c79f07a7ec40d0\\RobloxStudioBeta.exe';
  const current = 'C:\\Users\\dev\\AppData\\Local\\Roblox\\Versions\\version-9a13f27ba28b4ee5\\RobloxStudioBeta.exe';

  test('starts the install Roblox registered, not the newest file', () => {
    expect(pickStudioExe(current, [stale, current])).toBe(current);
    // The registry's case can differ from the folder's.
    expect(pickStudioExe(current.toUpperCase(), [stale, current])).toBe(current);
  });

  test('takes the newest install when none is registered, or the registered one is gone', () => {
    expect(pickStudioExe(undefined, [stale, current])).toBe(stale);
    expect(pickStudioExe('C:\\Gone\\RobloxStudioBeta.exe', [stale, current])).toBe(stale);
  });

  test('reads clientExe from reg query', () => {
    const out = [
      '',
      'HKEY_CURRENT_USER\\Software\\ROBLOX Corporation\\Environments\\roblox-studio',
      '    (Default)    REG_SZ    C:\\Users\\dev\\AppData\\Local\\Roblox\\Versions\\version-9a13f27ba28b4ee5\\RobloxStudioInstaller.exe',
      `    clientExe    REG_SZ    ${current}`,
      '',
    ].join('\r\n');
    expect(registeredClientExe(out)).toBe(current);
    expect(registeredClientExe('HKEY_CURRENT_USER\\Software\\ROBLOX Corporation\\Environments\\roblox-studio\r\n')).toBeUndefined();
  });
});
