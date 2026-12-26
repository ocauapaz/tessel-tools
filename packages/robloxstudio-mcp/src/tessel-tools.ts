import './adopt-legacy-env.js';
import { fileURLToPath } from 'node:url';
import { bundledSearchProgram, createCodeTools } from '@tessel/mcp-core';
import { flagValue, hasFlag, startServer } from './start.js';

// Tessel Tools: the Studio tools, plus code tools (read, search, map, edit,
// write, git) over one root folder and a shell. The root is --root, else
// TESSEL_TOOLS_ROOT, else the folder the client starts the server in.
const root = flagValue('--root') || process.env.TESSEL_TOOLS_ROOT || process.cwd();
// The search program the package carries; with none for this system, the installed one, else git grep.
const searchProgram = bundledSearchProgram(fileURLToPath(new URL('../bin', import.meta.url))) ?? undefined;
const codeTools = createCodeTools({ root, shell: !hasFlag('--no-shell'), searchProgram });
console.error(`Code tools work in ${codeTools.root}${hasFlag('--no-shell') ? ' (no shell)' : ''}.`);

startServer({ name: 'tessel-tools', extraTools: codeTools });
