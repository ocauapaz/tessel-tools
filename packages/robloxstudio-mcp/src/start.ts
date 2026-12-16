import { RobloxStudioMCPServer, getAllTools, removeRetiredPlugins, type ExtraTools } from '@tessel/mcp-core';
import { createRequire } from 'module';

export const flagValue = (flag: string): string | undefined => {
  const idx = process.argv.indexOf(flag);
  return idx !== -1 && idx + 1 < process.argv.length ? process.argv[idx + 1] : undefined;
};

export const hasFlag = (flag: string): boolean => process.argv.includes(flag);

/** Starts the Studio MCP server on stdio, with `extraTools` beside the Studio catalog. */
export function startServer(options: { name: string; extraTools?: ExtraTools }): void {
  // Tessel reaches Studio through Studio's built-in MCP and installs no plugin.
  // A plugin file an older Tessel installed would still load in Studio, so it
  // goes. The log goes to stderr: stdout belongs to the MCP stdio transport.
  const retired = removeRetiredPlugins();
  for (const file of retired.removed) {
    console.error(`[plugins-folder] Removed ${file} from ${retired.folder}: Tessel no longer uses a Studio plugin.`);
  }
  for (const { file, reason } of retired.failed) {
    console.error(`[plugins-folder] Could not remove ${file} from ${retired.folder}: ${reason}. Delete it by hand.`);
  }

  const creatorId = flagValue('--creator-id');
  const creatorGroupId = flagValue('--creator-group-id');

  if (creatorId) process.env.ROBLOX_CREATOR_USER_ID = creatorId;
  if (creatorGroupId) process.env.ROBLOX_CREATOR_GROUP_ID = creatorGroupId;

  // Lets an MCP client that cannot drive manage_instance {action:
  // "link_project"} itself still get a Rojo-linked place: core links the
  // connected place to this project lazily, on first script read/write.
  const rojoProject = flagValue('--rojo-project') || process.env.TESSEL_ROJO_PROJECT;

  const require = createRequire(import.meta.url);
  const { version: VERSION } = require('../package.json');

  const server = new RobloxStudioMCPServer({
    name: options.name,
    version: VERSION,
    tools: getAllTools(),
    pluginVariant: 'main',
    rojoProject,
    nativeStudio: true,
    extraTools: options.extraTools,
  });

  server.run().catch((error) => {
    console.error('Server failed to start:', error);
    process.exit(1);
  });
}
