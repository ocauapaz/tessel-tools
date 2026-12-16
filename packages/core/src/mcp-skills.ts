import { skillEntry, SkillsExtension } from '@modelcontextprotocol/server/ext/skills';
import { TOOL_GUIDE_MARKDOWN } from './mcp-compat.js';

const name = 'roblox-studio-tools';
const uri = `skill://${name}/SKILL.md`;
const text = `---
name: ${name}
description: Use Tessel's Roblox Studio MCP tools for editing, playtests, assets, and inspection.
---
${TOOL_GUIDE_MARKDOWN}`;

const entry = skillEntry(name, { 'SKILL.md': text });

export const studioSkills = new SkillsExtension({
  source: {
    list: async () => ({ skills: [await entry] }),
    get: async (requestedUri) => requestedUri === uri ? entry : undefined,
    read: async (requestedUri) => requestedUri === uri ? { text, mimeType: 'text/markdown' } : undefined,
  },
});
