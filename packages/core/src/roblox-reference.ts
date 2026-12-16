/**
 * Reads the engine reference from a local copy of Roblox's creator-docs and
 * API dump, `~/roblox-reference` (or ROBLOX_REFERENCE_DIR), so
 * get_roblox_docs answers offline, at once and in a compact form: each
 * member's signature, tags and summary, with deprecated members flagged from
 * both the docs and API-Dump.json. A page the copy lacks falls back to the
 * website (roblox-docs.ts).
 */
import * as fs from 'fs/promises';
import * as os from 'os';
import * as path from 'path';

export type YamlValue = string | null | YamlValue[] | { [key: string]: YamlValue };
type YamlMap = { [key: string]: YamlValue };

const SAFE_NAME = /^[A-Za-z0-9_]+$/;
const KEY = /^[A-Za-z0-9_.-]+:(?:\s|$)/;
const PAGE_KINDS: Record<string, string> = {
  classes: 'Class', enums: 'Enum', datatypes: 'Datatype', libraries: 'Library', globals: 'Global',
};
// Page fields rendered on their own, or left out as noise for an agent.
const PAGE_KEYS = new Set([
  'name', 'type', 'summary', 'description', 'code_samples', 'tags', 'deprecation_message',
  'inherits', 'descendants', 'memory_category',
]);
const INHERITED_GROUPS: ReadonlyArray<readonly [string, string]> = [
  ['Property', 'Properties'], ['Function', 'Methods'], ['Event', 'Events'], ['Callback', 'Callbacks'],
];

export function referenceRoot(): string {
  return process.env.ROBLOX_REFERENCE_DIR || path.join(os.homedir(), 'roblox-reference');
}

function engineDir(root: string, category: string): string {
  return path.join(root, 'creator-docs', 'content', 'en-us', 'reference', 'engine', category);
}

/**
 * Parses the YAML subset the creator-docs generator writes: maps, lists,
 * `|` block scalars, quoted and plain scalars and inline `[]` lists.
 */
export function parseReferenceYaml(text: string): YamlValue {
  const lines = text.replace(/^﻿/, '').split(/\r?\n/);
  let at = 0;
  const indentOf = (line: string) => line.length - line.trimStart().length;
  const isItem = (line: string) => /^\s*-(\s|$)/.test(line);
  const skip = () => {
    while (at < lines.length && (lines[at].trim() === '' || lines[at].trimStart().startsWith('#'))) at++;
  };

  function scalar(raw: string): YamlValue {
    const value = raw.trim();
    if (value === '' || value === '~' || value === 'null') return null;
    if (value === '[]') return [];
    if (value === '{}') return {};
    if (value.length >= 2 && value.startsWith("'") && value.endsWith("'")) return value.slice(1, -1).replace(/''/g, "'");
    if (value.length >= 2 && value.startsWith('"') && value.endsWith('"')) {
      try {
        return JSON.parse(value) as string;
      } catch {
        return value.slice(1, -1);
      }
    }
    if (value.startsWith('[') && value.endsWith(']')) return value.slice(1, -1).split(',').map(scalar);
    return value;
  }

  function block(parentIndent: number): string {
    const out: string[] = [];
    let blockIndent = -1;
    while (at < lines.length) {
      const line = lines[at];
      if (line.trim() === '') {
        out.push('');
        at++;
        continue;
      }
      const indent = indentOf(line);
      if (indent <= parentIndent || (blockIndent >= 0 && indent < blockIndent)) break;
      if (blockIndent < 0) blockIndent = indent;
      out.push(line.slice(blockIndent));
      at++;
    }
    while (out.length > 0 && out[out.length - 1] === '') out.pop();
    return out.join('\n');
  }

  function node(minIndent: number): YamlValue {
    skip();
    if (at >= lines.length || indentOf(lines[at]) < minIndent) return null;
    const indent = indentOf(lines[at]);
    return isItem(lines[at]) ? list(indent) : map(indent);
  }

  function map(indent: number): YamlMap {
    const out: YamlMap = {};
    for (skip(); at < lines.length; skip()) {
      const line = lines[at];
      if (indentOf(line) !== indent || isItem(line)) break;
      const match = /^([A-Za-z0-9_.-]+):(?:\s+(.*))?$/.exec(line.trim());
      at++;
      if (!match) continue;
      const [, key, rest = ''] = match;
      if (/^[|>][-+]?$/.test(rest.trim())) {
        out[key] = block(indent);
      } else if (rest.trim() !== '') {
        out[key] = scalar(rest);
      } else {
        skip();
        const next = lines[at];
        const nested = next !== undefined && (indentOf(next) > indent || (indentOf(next) === indent && isItem(next)));
        out[key] = nested ? node(indent) : null;
      }
    }
    return out;
  }

  function list(indent: number): YamlValue[] {
    const out: YamlValue[] = [];
    for (skip(); at < lines.length; skip()) {
      const line = lines[at];
      if (indentOf(line) !== indent || !isItem(line)) break;
      const content = line.trimStart().slice(1).trimStart();
      if (content === '') {
        at++;
        out.push(node(indent + 1));
      } else if (KEY.test(content)) {
        // The item is a map whose first key shares the dash's line.
        const contentIndent = line.length - content.length;
        lines[at] = ' '.repeat(contentIndent) + content;
        out.push(map(contentIndent));
      } else {
        at++;
        out.push(scalar(content));
      }
    }
    return out;
  }

  return node(0);
}

interface DumpMember { Name: string; MemberType: string; Tags?: unknown[] }
interface DumpClass { Name: string; Superclass?: string; Tags?: unknown[]; Members?: DumpMember[] }
interface DumpEnum { Name: string; Tags?: unknown[]; Items?: { Name: string; Tags?: unknown[] }[] }
export interface ApiDump { classes: Map<string, DumpClass>; enums: Map<string, DumpEnum> }

let dumpCache: { file: string; mtimeMs: number; dump: ApiDump } | undefined;

async function loadDump(root: string): Promise<ApiDump | undefined> {
  const file = path.join(root, 'API-Dump.json');
  try {
    const { mtimeMs } = await fs.stat(file);
    if (dumpCache && dumpCache.file === file && dumpCache.mtimeMs === mtimeMs) return dumpCache.dump;
    const raw = JSON.parse(await fs.readFile(file, 'utf8')) as { Classes?: DumpClass[]; Enums?: DumpEnum[] };
    const dump: ApiDump = {
      classes: new Map((raw.Classes ?? []).map((entry) => [entry.Name, entry])),
      enums: new Map((raw.Enums ?? []).map((entry) => [entry.Name, entry])),
    };
    dumpCache = { file, mtimeMs, dump };
    return dump;
  } catch {
    return undefined;
  }
}

async function readVersion(root: string): Promise<string | undefined> {
  try {
    const first = (await fs.readFile(path.join(root, 'version.txt'), 'utf8')).trim().split(/\r?\n/)[0];
    return first ? first.slice(0, 40) : undefined;
  } catch {
    return undefined;
  }
}

const isMap = (value: YamlValue | undefined): value is YamlMap =>
  value !== null && value !== undefined && typeof value === 'object' && !Array.isArray(value);
const str = (value: YamlValue | undefined): string => (typeof value === 'string' ? value.trim() : '');
const arr = (value: YamlValue | undefined): YamlValue[] => (Array.isArray(value) ? value : []);
const strings = (value: YamlValue | undefined): string[] =>
  arr(value).filter((entry): entry is string => typeof entry === 'string');
const hasTag = (tags: unknown[] | undefined, tag: string) => Array.isArray(tags) && tags.includes(tag);
const oneLine = (text: string) => text.replace(/\s+/g, ' ').trim();

function preferred(tags: unknown[] | undefined): string | undefined {
  for (const tag of tags ?? []) {
    if (tag && typeof tag === 'object' && 'PreferredDescriptorName' in tag) {
      const name = (tag as { PreferredDescriptorName?: unknown }).PreferredDescriptorName;
      if (typeof name === 'string' && name) return name;
    }
  }
  return undefined;
}

/** The deprecation line of a page or member, or undefined when it is not deprecated. */
function deprecationLine(entry: YamlMap, dumpTags: unknown[] | undefined): string | undefined {
  const message = oneLine(str(entry.deprecation_message));
  if (!message && !strings(entry.tags).includes('Deprecated') && !hasTag(dumpTags, 'Deprecated')) return undefined;
  const instead = preferred(dumpTags);
  return ['**Deprecated.**', message, instead ? `Use ${instead}.` : ''].filter(Boolean).join(' ');
}

function parameterList(value: YamlValue | undefined): string {
  return arr(value).filter(isMap).map((parameter) => {
    const type = str(parameter.type);
    const fallback = str(parameter.default);
    return `${str(parameter.name)}${type ? `: ${type}` : ''}${fallback ? ` = ${fallback}` : ''}`;
  }).join(', ');
}

function returnList(value: YamlValue | undefined): string {
  const types = arr(value).filter(isMap).map((entry) => str(entry.type)).filter(Boolean);
  if (types.length === 0) return '()';
  return types.length === 1 ? types[0] : `(${types.join(', ')})`;
}

function signature(item: YamlMap): string | undefined {
  const name = str(item.name);
  if (item.type_a !== undefined) {
    return `${str(item.type_a)} ${str(item.operation) || name} ${str(item.type_b)}: ${str(item.return_type)}`;
  }
  if (item.parameters !== undefined || item.returns !== undefined) {
    return `${name}(${parameterList(item.parameters)})${item.returns !== undefined ? `: ${returnList(item.returns)}` : ''}`;
  }
  if (item.value !== undefined && item.value !== null) return `${name} = ${str(item.value)}`;
  const type = str(item.type);
  return type ? `${name}: ${type}` : undefined;
}

function securityNote(value: YamlValue | undefined): string | undefined {
  if (typeof value === 'string') return value && value !== 'None' ? `security ${value}` : undefined;
  if (!isMap(value)) return undefined;
  const read = str(value.read) || 'None';
  const write = str(value.write) || 'None';
  return read === 'None' && write === 'None' ? undefined : `security read ${read}, write ${write}`;
}

function renderItem(item: YamlMap, dumpTags: unknown[] | undefined): string[] {
  const lines = [`### ${str(item.name)}`];
  const deprecated = deprecationLine(item, dumpTags);
  if (deprecated) lines.push(deprecated);
  const sig = signature(item);
  const notes = [
    sig ? `\`${sig}\`` : '',
    strings(item.tags).filter((tag) => tag !== 'Deprecated').join(', '),
    securityNote(item.security) ?? '',
  ].filter(Boolean);
  if (notes.length > 0) lines.push(notes.join(' · '));
  const text = str(item.summary) || str(item.description);
  if (text) lines.push(text);
  return lines;
}

function sectionTitle(key: string): string {
  return key.split('_').map((word) => word.charAt(0).toUpperCase() + word.slice(1)).join(' ');
}

function ancestors(dump: ApiDump | undefined, entry: DumpClass | undefined): string[] {
  const chain: string[] = [];
  let next = entry?.Superclass;
  while (dump && next && dump.classes.has(next) && chain.length < 50) {
    chain.push(next);
    next = dump.classes.get(next)?.Superclass;
  }
  return chain;
}

/** Renders one reference page as compact markdown with `##` sections, as the website's pages have. */
export function renderReferencePage(category: string, page: YamlMap, dump?: ApiDump, version?: string): string {
  const name = str(page.name);
  const dumpClass = category === 'classes' ? dump?.classes.get(name) : undefined;
  const dumpEnum = category === 'enums' ? dump?.enums.get(name) : undefined;
  const memberTags = new Map<string, unknown[] | undefined>();
  for (const member of dumpClass?.Members ?? []) memberTags.set(member.Name, member.Tags);
  for (const item of dumpEnum?.Items ?? []) memberTags.set(item.Name, item.Tags);

  const out = [
    `# ${PAGE_KINDS[category] ?? 'Page'}: ${name}`,
    '',
    `_Local Roblox reference${version ? ` ${version}` : ''}: each member's signature and summary. ` +
      'Never use a member marked **Deprecated** in new code._',
    '',
  ];
  const summary = str(page.summary);
  if (summary) out.push(`> ${summary.replace(/\n/g, '\n> ')}`, '');
  const deprecated = deprecationLine(page, dumpClass?.Tags ?? dumpEnum?.Tags);
  if (deprecated) out.push(deprecated, '');
  const chain = dumpClass ? ancestors(dump, dumpClass) : strings(page.inherits);
  if (chain.length > 0) out.push(`Inherits: ${chain.join(' → ')}`, '');
  const tags = strings(page.tags).filter((tag) => tag !== 'Deprecated');
  if (tags.length > 0) out.push(`Tags: ${tags.join(', ')}`, '');
  const description = str(page.description);
  if (description) out.push('## Description', '', description, '');

  for (const [key, value] of Object.entries(page)) {
    if (PAGE_KEYS.has(key)) continue;
    const items = arr(value).filter(isMap);
    if (items.length === 0) continue;
    out.push(`## ${sectionTitle(key)}`, '');
    for (const item of items) {
      const shortName = str(item.name).split(/[.:]/).pop() ?? '';
      out.push(...renderItem(item, memberTags.get(shortName)), '');
    }
  }

  const inherited: string[] = [];
  for (const ancestor of dumpClass ? chain : []) {
    const members = dump?.classes.get(ancestor)?.Members ?? [];
    const groups = INHERITED_GROUPS.flatMap(([memberType, label]) => {
      const names = members
        .filter((member) => member.MemberType === memberType && !hasTag(member.Tags, 'NotScriptable'))
        .map((member) => (hasTag(member.Tags, 'Deprecated') ? `${member.Name} (deprecated)` : member.Name));
      return names.length > 0 ? [`${label}: ${names.join(', ')}`] : [];
    });
    if (groups.length > 0) inherited.push(`### From ${ancestor}`, '', ...groups, '');
  }
  if (inherited.length > 0) out.push('## Inherited Members', '', ...inherited);

  return `${out.join('\n').trimEnd()}\n`;
}

// A single dump generation: retaining a previous API dump for each page would defeat the bound.
const rendered = new Map<string, { text: string; version?: string; content: string }>();
let renderedDump: ApiDump | undefined;

export function clearRenderedDocs(): void {
  rendered.clear();
  renderedDump = undefined;
}

/** The page rendered from the local reference, or undefined when the copy does not have it. */
export async function readLocalDoc(category: string, name: string): Promise<string | undefined> {
  if (!SAFE_NAME.test(name) || !(category in PAGE_KINDS)) return undefined;
  const root = referenceRoot();
  const file = path.join(engineDir(root, category), `${name}.yaml`);
  const [text, dump, version] = await Promise.all([
    fs.readFile(file, 'utf8').catch(() => undefined), loadDump(root), readVersion(root),
  ]);
  if (text === undefined) return undefined;
  if (renderedDump !== dump) {
    rendered.clear();
    renderedDump = dump;
  }
  const key = `${category}/${name}`;
  const hit = rendered.get(key);
  if (hit) {
    rendered.delete(key);
    if (hit.version === version && hit.text === text) {
      rendered.set(key, hit);
      return hit.content;
    }
  }
  const page = parseReferenceYaml(text);
  if (!isMap(page) || !str(page.name)) return undefined;
  const content = renderReferencePage(category, page, dump, version);
  // At most 256 pairs of 256 Ki characters (128 MiB of UTF-16 payload).
  if (text.length + content.length <= 256 * 1024) {
    if (rendered.size >= 256) {
      const oldest = rendered.keys().next().value;
      if (oldest !== undefined) rendered.delete(oldest);
    }
    rendered.set(key, { text, version, content });
  }
  return content;
}

/** Every page name the local reference has, or undefined when there is no local reference. */
export async function localDocCatalog<C extends string>(
  categories: readonly C[],
): Promise<{ category: C; name: string }[] | undefined> {
  const root = referenceRoot();
  const pages: { category: C; name: string }[] = [];
  let found = false;
  for (const category of categories) {
    let files: string[];
    try {
      files = await fs.readdir(engineDir(root, category));
    } catch {
      continue;
    }
    found = true;
    for (const file of files) {
      if (file.endsWith('.yaml')) pages.push({ category, name: file.slice(0, -'.yaml'.length) });
    }
  }
  return found && pages.length > 0 ? pages : undefined;
}
