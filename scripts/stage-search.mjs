#!/usr/bin/env node

/**
 * Puts the built tessel-search program into the public package, for this computer's system:
 * packages/robloxstudio-mcp/bin/tessel-search-<version>-<platform>-<arch>[.exe], with the notices its libraries ask for.
 * Build it first: cargo build --release in tessel-search. For a release, build with the paths of this computer left out
 * (RUSTFLAGS below): Rust writes the path of each source file into the program.
 */

import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
// Beside this folder in the monorepo, inside it in the public repository.
const source = [join(root, 'tessel-search'), join(root, '..', 'tessel-search')].find((folder) => existsSync(join(folder, 'Cargo.toml')));
if (source === undefined) throw new Error('The tessel-search folder was not found.');
const version = /^version = "(\d+\.\d+\.\d+)"/m.exec(readFileSync(join(source, 'Cargo.toml'), 'utf8'))?.[1];
if (version === undefined) throw new Error('tessel-search/Cargo.toml names no version.');
const suffix = process.platform === 'win32' ? '.exe' : '';
const built = join(source, 'target', 'release', `tessel-search${suffix}`);
if (!existsSync(built)) throw new Error(`${built} does not exist: run cargo build --release in ${source} first.`);

const bin = join(root, 'packages', 'robloxstudio-mcp', 'bin');
rmSync(bin, { recursive: true, force: true });
mkdirSync(bin, { recursive: true });
const name = `tessel-search-${version}-${process.platform}-${process.arch}${suffix}`;
copyFileSync(built, join(bin, name));
copyFileSync(join(source, 'THIRD_PARTY_NOTICES.md'), join(bin, 'THIRD_PARTY_NOTICES.md'));
console.log(`Staged bin/${name}`);
if (readFileSync(built).includes(homedir())) {
  console.warn(`It names your home folder. Before you publish it, build it again with RUSTFLAGS="--remap-path-prefix=${homedir()}=home".`);
}
