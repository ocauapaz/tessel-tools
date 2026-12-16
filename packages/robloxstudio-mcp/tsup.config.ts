import { defineConfig } from 'tsup';
import { copyFileSync, mkdirSync } from 'fs';
import { join } from 'path';

export default defineConfig({
  entry: ['src/index.ts', 'src/tessel-tools.ts'],
  format: ['esm'],
  target: 'node20',
  bundle: true,
  splitting: false,
  clean: true,
  noExternal: ['@tessel/mcp-core'],
  external: ['proper-lockfile'],
  banner: {
    js: '#!/usr/bin/env node',
  },
  onSuccess: async () => {
    const assetsDir = join('dist', 'assets');
    mkdirSync(assetsDir, { recursive: true });
    copyFileSync(join('..', 'core', 'assets', 'Baseplate.rbxl'), join(assetsDir, 'Baseplate.rbxl'));
  },
});
