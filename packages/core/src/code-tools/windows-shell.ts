import { accessSync, constants } from "node:fs";
import path from "node:path";

/**
 * The PowerShell that runs a `shell` command on Windows. PowerShell 7 when it is installed: it takes `&&` and `||`
 * and writes files as UTF-8 with no BOM. Its start is no reason to choose it: about 510 ms against 340 ms for Windows
 * PowerShell 5.1 on 2026-12-09 (480 ms against 1,120 ms on 2026-11-27). Windows PowerShell 5.1 comes with Windows, so
 * it runs the command otherwise.
 */
export type WindowsShell = Readonly<{
  /** The program `shellInvocation` starts. */
  file: string;
  /** What the `shell` tool's description says of it. */
  description: string;
}>;

export const WINDOWS_POWERSHELL: WindowsShell = {
  file: "powershell.exe",
  description: "Windows PowerShell 5.1 (powershell.exe -NoProfile); use PowerShell syntax: it has no && or ||, so join steps with ; or if ($?) { ... }.",
};

function powerShell7(file: string): WindowsShell {
  return { file, description: "PowerShell 7 (pwsh -NoProfile); use PowerShell syntax, where && and || work." };
}

function exists(file: string): boolean {
  try {
    accessSync(file, constants.F_OK);
    return true;
  } catch {
    return false;
  }
}

const filled = (value: string | undefined): value is string => value !== undefined && value.trim() !== "";

/** PowerShell 7 in Program Files, then one on PATH, else Windows PowerShell. Reads only the environment and `found`. */
export function findWindowsShell(env: NodeJS.ProcessEnv, found: (file: string) => boolean = exists): WindowsShell {
  const installed = [env.ProgramFiles, env.ProgramW6432].filter(filled).map((root) => path.win32.join(root, "PowerShell", "7", "pwsh.exe"));
  const onPath = (env.PATH ?? env.Path ?? "").split(";").filter(filled).map((folder) => path.win32.join(folder, "pwsh.exe"));
  const file = [...installed, ...onPath].find(found);
  return file === undefined ? WINDOWS_POWERSHELL : powerShell7(file);
}

let chosen: WindowsShell | undefined;

/** This process's PowerShell, found once: the tool's description and every command use the same one. */
export function windowsShell(): WindowsShell {
  chosen ??= findWindowsShell(process.env);
  return chosen;
}
