import { closeSync, existsSync, openSync, readdirSync, readSync } from 'fs';
import * as path from 'path';

/** Major, minor and build of a Studio. The fourth part does not fit the 16 bits the file keeps for it. */
export type StudioVersion = readonly [number, number, number];

/** The first Studio build that runs with `--headless`. */
export const FIRST_HEADLESS_STUDIO: StudioVersion = [0, 752, 400];

/** A headless launch refused before it starts, because the Studio it would start is too old for `--headless`. */
export class StudioTooOldForHeadlessError extends Error {
  override name = 'StudioTooOldForHeadlessError';
}

/** The signature and structure version that open VS_FIXEDFILEINFO, the version block of a Windows program. */
const FIXED_FILE_INFO = Buffer.from([0xbd, 0x04, 0xef, 0xfe, 0x00, 0x00, 0x01, 0x00]);
const PE_HEADER_BYTES = 4096;
const SECTION_BYTES = 40;
/** Studio's resource section is a few MB; a size past this is a damaged header. */
const MAX_RESOURCE_BYTES = 64 * 1024 * 1024;

function readAt(file: number, position: number, length: number): Buffer {
  const bytes = Buffer.alloc(length);
  return bytes.subarray(0, readSync(file, bytes, 0, length, position));
}

function resourceSection(file: number): Buffer | undefined {
  const header = readAt(file, 0, PE_HEADER_BYTES);
  const pe = header.readUInt32LE(0x3c);
  if (header.toString('latin1', pe, pe + 4) !== 'PE\0\0') return undefined;
  const sections = header.readUInt16LE(pe + 6);
  const table = pe + 24 + header.readUInt16LE(pe + 20);
  for (let index = 0; index < sections; index += 1) {
    const at = table + index * SECTION_BYTES;
    if (header.toString('latin1', at, at + 6) !== '.rsrc\0') continue;
    const size = header.readUInt32LE(at + 16);
    return size <= MAX_RESOURCE_BYTES ? readAt(file, header.readUInt32LE(at + 20), size) : undefined;
  }
  return undefined;
}

/**
 * The version a Windows program carries, or undefined when the file cannot be read or is no such program. It reads
 * only the resource section: asking PowerShell for the same fact takes 0.6 to 2 s.
 */
export function readExeVersion(exe: string): StudioVersion | undefined {
  let file: number | undefined;
  try {
    file = openSync(exe, 'r');
    const resources = resourceSection(file);
    const at = resources?.indexOf(FIXED_FILE_INFO) ?? -1;
    if (resources === undefined || at < 0) return undefined;
    return [resources.readUInt16LE(at + 10), resources.readUInt16LE(at + 8), resources.readUInt16LE(at + 14)];
  } catch {
    // A missing file or a cut header: the version is unknown, and an unknown version refuses no launch.
    return undefined;
  } finally {
    if (file !== undefined) closeSync(file);
  }
}

function runsHeadless(version: StudioVersion): boolean {
  for (const [index, needed] of FIRST_HEADLESS_STUDIO.entries()) {
    if (version[index] !== needed) return version[index] > needed;
  }
  return true;
}

/** A version that runs headless among the installs beside `exe` in Roblox's Versions folder. */
function headlessInstallBeside(exe: string): StudioVersion | undefined {
  const versions = path.dirname(path.dirname(exe));
  if (!existsSync(versions)) return undefined;
  return readdirSync(versions)
    .filter((name) => name.startsWith('version-'))
    .map((name) => readExeVersion(path.join(versions, name, path.basename(exe))))
    .find((version) => version !== undefined && runsHeadless(version));
}

/**
 * Throws when `exe` is known to be too old for `--headless`. Such a Studio ignores the argument and opens a window
 * with no place, so the launch waited its whole timeout (2026-12-30: the 0.752 build was downloaded, and the registry
 * still named 0.751). It names the newer install and does not start it: until Roblox registers an install, starting
 * another one can hand over to the installer (see `pickStudioExe`).
 */
export function requireHeadlessStudio(exe: string): void {
  const version = readExeVersion(exe);
  if (version === undefined || runsHeadless(version)) return;
  const ready = headlessInstallBeside(exe);
  throw new StudioTooOldForHeadlessError(
    `Nothing was launched: a headless launch needs Studio ${FIRST_HEADLESS_STUDIO.join('.')} or later, and the Studio this computer starts is ${version.join('.')} (${exe}). ` +
    (ready === undefined
      ? 'The user joins the headless early access of Roblox Studio, opens Studio, lets it update and closes it. Then launch again.'
      : `Studio ${ready.join('.')} is already downloaded, but its update is not finished: the user opens Roblox Studio once from the Start menu, lets it update and closes it. Then launch again.`),
  );
}
