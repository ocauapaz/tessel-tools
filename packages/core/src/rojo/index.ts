import * as fs from 'fs';
import * as path from 'path';
import { checkFile, gitIgnored, locateScript, scriptFiles, type Ownership, type Persistence } from './ownership.js';
import type { PlannedTop } from './new-files.js';
import { projectFingerprint } from './project-fingerprint.js';
import { probeRojoServer } from './rojo-server.js';
import { RojoError, execRojo, loadSourcemap, rojoVersion, scriptsOnly, type RojoRunner, type SourcemapNode } from './sourcemap.js';
import type { StudioOwner } from './identity-history.js';
import {
  applyStructure, backupFolder, planStructure,
  type Disposition, type PlannedLive, type ProjectChange, type StructureContext,
} from './structure.js';

export { RojoError } from './sourcemap.js';
export type { Ownership, Persistence } from './ownership.js';
export { ProjectFilesError } from './file-ops.js';
export type { NewInstance, PlannedNode, PlannedTop } from './new-files.js';
export type { Disposition, PlannedLive, ProjectChange, StudioCheck } from './structure.js';

const DEFAULT_SERVE_PORT = 34872;
const READ_CACHE_MS = 10_000;
/** How long an answer of `git check-ignore` is kept at most, while everything it was read from is unchanged. */
const IGNORED_CACHE_MS = 5 * 60_000;
/** The most scripts one question to git names; a project with more asks about the first of them and the one read. */
const MAX_IGNORED_AT_ONCE = 5_000;

/**
 * What one pass over many files has read already: the signature of each folder, and each stat under it. The files of
 * a project share most of their folders, so a pass over all of them reads each folder's ignore file once.
 */
export interface SignatureMemo {
  signatures: Map<string, Promise<string>>;
  lines: Map<string, Promise<string>>;
  kinds: Map<string, Promise<fs.Stats | undefined>>;
}

export const signatureMemo = (): SignatureMemo => ({ signatures: new Map(), lines: new Map(), kinds: new Map() });

function once<T>(kept: Map<string, Promise<T>> | undefined, key: string, read: () => Promise<T>): Promise<T> {
  const before = kept?.get(key);
  if (before !== undefined) return before;
  const made = read();
  kept?.set(key, made);
  return made;
}

const statLine = (file: string, memo?: SignatureMemo): Promise<string> =>
  once(memo?.lines, file, () => fs.promises.stat(file).then((info) => `${file}:${info.mtimeMs}:${info.size}`, () => `${file}:-`));

/**
 * What `git check-ignore` reads to answer for `file`, as one text: every
 * `.gitignore` from the file's folder up to the repository's, the
 * repository's own exclude file, and its index (a tracked file is never
 * ignored). The same text means the same answer, short of the user's global
 * ignore file, which the time limit on a kept answer covers.
 */
export function ignoreSignature(file: string, memo?: SignatureMemo): Promise<string> {
  // The answer is the folder's: every file in it reads the same ignore files.
  return once(memo?.signatures, path.dirname(file), () => folderSignature(path.dirname(file), memo));
}

async function folderSignature(folder: string, memo?: SignatureMemo): Promise<string> {
  const lines: Promise<string>[] = [];
  for (let dir = folder; ; dir = path.dirname(dir)) {
    lines.push(statLine(path.join(dir, '.gitignore'), memo));
    const dotGit = path.join(dir, '.git');
    const info = await once(memo?.kinds, dotGit, () => fs.promises.stat(dotGit).catch(() => undefined));
    if (info !== undefined) {
      let gitDir = dotGit;
      let commonDir = dotGit;
      if (info.isFile()) {
        // A worktree: `.git` is a file that names its own folder, which names the shared one.
        const named = /^gitdir:\s*(.+)$/m.exec(await fs.promises.readFile(dotGit, 'utf8').catch(() => ''))?.[1]?.trim();
        if (named !== undefined) {
          gitDir = path.resolve(dir, named);
          const common = (await fs.promises.readFile(path.join(gitDir, 'commondir'), 'utf8').catch(() => '')).trim();
          commonDir = common === '' ? gitDir : path.resolve(gitDir, common);
        }
      }
      lines.push(statLine(path.join(gitDir, 'index'), memo), statLine(path.join(commonDir, 'info', 'exclude'), memo));
      break;
    }
    if (path.dirname(dir) === dir) {
      lines.push(Promise.resolve('no repository'));
      break;
    }
  }
  return (await Promise.all(lines)).join('\n');
}
const MAX_PROBLEMS = 5;

export interface ProjectLink {
  instanceId: string;
  projectFile: string;
  root: string;
  projectName: string;
  rojoVersion: string;
  port: number;
  /** Never returned in public link summaries; retained by ledger callbacks. */
  studioOwner?: StudioOwner;
}

export interface LinkSummary {
  project: string;
  root: string;
  rojoVersion: string;
  scripts: Record<Persistence, number>;
  problems: string[];
  rojoServer: { port: number; reachable: boolean; matches?: boolean };
}

interface Deps {
  run?: RojoRunner;
  ignored?: typeof gitIgnored;
  probe?: typeof probeRojoServer;
  now?: () => number;
  /** What the sourcemap depends on, as one hash, or undefined when only Rojo can say; see project-fingerprint.ts. */
  fingerprint?: typeof projectFingerprint;
}

/**
 * A sourcemap, and the project's fingerprint when it was read. It answers a
 * later question for as long as the fingerprint is the same; with no
 * fingerprint (`undefined`) it is only good for `READ_CACHE_MS` of reads.
 */
interface CachedSourcemap {
  at: number;
  tree: SourcemapNode;
  fingerprint: Promise<string | undefined>;
}

/**
 * Which Rojo project each connected place is linked to, and what Rojo's
 * sourcemap says about its scripts. Links live as long as this server.
 */
export class RojoIntegration {
  private readonly links = new Map<string, ProjectLink>();
  private readonly cache = new Map<string, CachedSourcemap>();
  /** The sourcemap with every instance in it, which structural changes are planned against, by project file. */
  private readonly structures = new Map<string, CachedSourcemap>();
  /** Whether Git ignores a file, by its path, with what the answer was read from. */
  private readonly ignoredAnswers = new Map<string, { signature: string; at: number; ignored: boolean }>();
  /** The question about a project's scripts that is under way, by its root: the reads that start meanwhile wait for it. */
  private readonly ignoredAsking = new Map<string, Promise<unknown>>();
  private readonly fingerprint: typeof projectFingerprint;
  private readonly run: RojoRunner;
  private readonly ignored: typeof gitIgnored;
  private readonly probeServer: typeof probeRojoServer;
  private readonly now: () => number;

  constructor(deps: Deps = {}) {
    this.run = deps.run ?? execRojo;
    this.ignored = deps.ignored ?? gitIgnored;
    this.probeServer = deps.probe ?? probeRojoServer;
    this.now = deps.now ?? Date.now;
    this.fingerprint = deps.fingerprint ?? projectFingerprint;
  }

  /**
   * Rojo's sourcemap, read now, with the project's fingerprint when the
   * project did not change while Rojo read it: taken before and after, a
   * fingerprint that moved in between is not kept, and the next question asks
   * Rojo again. The one after is taken behind the answer: the next question
   * waits for it, not this one. `before` is the one taken already, if any.
   */
  private async readSourcemap(projectFile: string, options: { nonScripts?: boolean; before?: Promise<string | undefined> } = {}): Promise<CachedSourcemap> {
    const before = await (options.before ?? this.print(projectFile));
    const tree = await loadSourcemap(projectFile, this.run, options);
    const fingerprint = before === undefined ? Promise.resolve(undefined) : this.print(projectFile).then((after) => after === before ? before : undefined);
    return { at: this.now(), tree, fingerprint };
  }

  private print(projectFile: string): Promise<string | undefined> {
    return this.fingerprint(projectFile).catch(() => undefined);
  }

  /**
   * The project's fingerprint, read from now on: a write starts it beside its plan's trip to Studio, so
   * `planStructure` and `resolve` do not wait for it after.
   */
  startPrint(link: ProjectLink): Promise<string | undefined> {
    return this.print(link.projectFile);
  }

  /** The sourcemap a structural change is planned against: the kept one while the project's fingerprint is its own, else Rojo's, read now. */
  private async structure(projectFile: string, print: Promise<string | undefined>): Promise<SourcemapNode> {
    const kept = this.structures.get(projectFile);
    const now = await print;
    if (kept !== undefined && now !== undefined && await kept.fingerprint === now) return kept.tree;
    return (await this.readStructure(projectFile, print)).tree;
  }

  private async readStructure(projectFile: string, before?: Promise<string | undefined>): Promise<CachedSourcemap> {
    const read = await this.readSourcemap(projectFile, { nonScripts: true, ...(before === undefined ? {} : { before }) });
    this.structures.set(projectFile, read);
    return read;
  }

  /**
   * The sourcemap for a question about a script. `fresh` is a write: it takes
   * the kept sourcemap only while the project's fingerprint is the one the
   * sourcemap was read with, which says no file or folder was added, removed
   * or renamed and no project, model or meta file was saved since. A read
   * also takes one read in the last `READ_CACHE_MS`. The map a structural
   * change read answers too, by the same rule: a script written right after
   * the build that made its file starts no Rojo.
   */
  private async sourcemap(projectFile: string, fresh: boolean, asked?: Promise<string | undefined>): Promise<SourcemapNode> {
    const cached = this.cache.get(projectFile);
    if (cached && !fresh && this.now() - cached.at <= READ_CACHE_MS) return cached.tree;
    const before = asked ?? this.print(projectFile);
    const print = await before;
    if (cached !== undefined && print !== undefined && await cached.fingerprint === print) {
      // Another call may have replaced the entry while the names were read; this tree is still the project's.
      if (this.cache.get(projectFile) === cached) cached.at = this.now();
      return cached.tree;
    }
    // A project whose structure was changed once has its whole map kept: one run of Rojo then answers for both.
    let whole = this.structures.get(projectFile);
    if (whole !== undefined && (print === undefined || await whole.fingerprint !== print)) whole = await this.readStructure(projectFile, before);
    const read = whole === undefined
      ? await this.readSourcemap(projectFile, { before })
      : { at: this.now(), tree: scriptsOnly(whole.tree), fingerprint: whole.fingerprint };
    this.cache.set(projectFile, read);
    return read.tree;
  }

  hasLinks(): boolean {
    return this.links.size > 0;
  }

  getLinks(): ProjectLink[] {
    return [...this.links.values()].map((link) => ({ ...link, instanceId: link.studioOwner?.instanceId ?? link.instanceId }));
  }

  /** Accepted physical registrations update anchors even after a scope is unlinked. */
  followStudioIdentity(owner: StudioOwner): void {
    for (const [key, link] of [...this.links]) if (link.studioOwner?.physicalSessionId === owner.physicalSessionId) {
      link.studioOwner.instanceId = owner.instanceId;
      link.instanceId = owner.instanceId;
      if (key !== owner.instanceId && !this.links.has(owner.instanceId)) {
        this.links.delete(key); this.links.set(owner.instanceId, link);
      }
    }
  }

  ownedKeys(owner: StudioOwner): string[] {
    return [...this.links].filter(([, link]) => link.studioOwner?.physicalSessionId === owner.physicalSessionId).map(([key]) => key);
  }

  linkFor(instanceId: string | undefined): ProjectLink | undefined {
    return instanceId === undefined ? undefined : this.links.get(instanceId);
  }

  unlink(instanceId: string): boolean {
    const link = this.links.get(instanceId);
    if (link) {
      this.cache.delete(link.projectFile);
      this.structures.delete(link.projectFile);
    }
    return this.links.delete(instanceId);
  }

  /**
   * `port` is where `rojo serve` answers for this project when it is not the file's servePort (Rojo Manager passes --port).
   * `holderGone` says another place's link to this project file belongs to a Studio that is no longer open: that link
   * gives the file up once this one validates, instead of refusing it.
   */
  async link(instanceId: string, projectPath: string, equivalentIds: readonly string[] = [], studioOwner?: StudioOwner, assertOwner?: () => void, port?: number, holderGone?: (holder: ProjectLink) => boolean): Promise<LinkSummary> {
    if (!/\.project\.json$/i.test(projectPath)) {
      throw new RojoError('rojo_link_invalid', 'project must be a Rojo *.project.json file, such as default.project.json');
    }
    if (port !== undefined && !(Number.isInteger(port) && port >= 1 && port <= 65535)) {
      throw new RojoError('rojo_link_invalid', 'port must be a whole number from 1 to 65535');
    }
    let projectFile: string;
    try {
      projectFile = fs.realpathSync.native(path.resolve(projectPath));
      if (!fs.statSync(projectFile).isFile()) throw new Error('not a file');
    } catch {
      throw new RojoError('rojo_link_invalid', `No project file at ${projectPath}`);
    }
    const released: string[] = [];
    for (const [key, other] of this.links) {
      if (other.projectFile === projectFile && other.instanceId !== instanceId && !equivalentIds.includes(other.instanceId)) {
        if (holderGone?.(other)) { released.push(key); continue; }
        throw new RojoError('rojo_link_invalid', `${path.basename(projectFile)} is already linked to ${other.instanceId}; unlink it there first`);
      }
    }
    let config: { name?: unknown; servePort?: unknown };
    try {
      config = JSON.parse(fs.readFileSync(projectFile, 'utf8'));
    } catch {
      throw new RojoError('rojo_link_invalid', `${path.basename(projectFile)} is not valid JSON`);
    }
    const root = path.dirname(projectFile);
    const version = await rojoVersion(this.run, root);
    const read = await this.readSourcemap(projectFile);
    const { tree } = read;
    if (tree.className !== 'DataModel') {
      throw new RojoError('rojo_link_invalid', `${path.basename(projectFile)} builds a ${tree.className}, not a place; link the place's project file`);
    }
    const link: ProjectLink = {
      instanceId,
      projectFile,
      root,
      projectName: typeof config.name === 'string' ? config.name : path.basename(root),
      rojoVersion: version,
      port: port ?? (typeof config.servePort === 'number' ? config.servePort : DEFAULT_SERVE_PORT),
      ...(studioOwner ? { studioOwner: { ...studioOwner } } : {}),
    };
    const files = scriptFiles(tree);
    // Kept: the first read of each script would else ask git again, a process for each.
    const ignored = await this.askIgnored(root, files.map((file) => path.resolve(root, file)));
    const scripts: Record<Persistence, number> = { file: 0, studio_only: 0, generated: 0, unsupported: 0 };
    const problems: string[] = [];
    for (const file of files) {
      const owner = checkFile(root, file, (real) => ignored.has(real) || ignored.has(path.resolve(root, file)));
      scripts[owner.persistence] += 1;
      if (owner.persistence === 'unsupported' && !owner.mappedOutside && problems.length < MAX_PROBLEMS && owner.reason) problems.push(owner.reason);
    }
    const summary = {
      project: path.basename(projectFile),
      root,
      rojoVersion: version,
      scripts,
      problems,
      rojoServer: { port: link.port, ...(await this.probe(link)) },
    };
    // Validate before replacing alias bindings: a failed rebind preserves the old project.
    assertOwner?.();
    const occupied = this.links.get(instanceId);
    if (occupied?.studioOwner && occupied.studioOwner.instanceId !== instanceId && !equivalentIds.includes(instanceId)) {
      throw new RojoError('rojo_link_invalid', 'A previous Studio owner still holds this binding key. Explicitly unlink its current place before relinking; no binding was replaced.');
    }
    // Validation awaited Rojo: a holder whose Studio came back in the meantime keeps its project.
    for (const key of released) {
      const holder = this.links.get(key);
      if (holder && !holderGone?.(holder)) throw new RojoError('rojo_link_invalid', `${path.basename(projectFile)} is already linked to ${holder.instanceId}; unlink it there first`);
    }
    for (const key of released) this.unlink(key);
    for (const id of equivalentIds) if (id !== instanceId) this.unlink(id);
    this.links.set(instanceId, link);
    this.cache.set(projectFile, read);
    return summary;
  }

  async probe(link: ProjectLink): Promise<{ reachable: boolean; matches?: boolean }> {
    const server = await this.probeServer(link.port);
    return server.reachable
      ? { reachable: true, ...(server.projectName !== undefined ? { matches: server.projectName === link.projectName } : {}) }
      : { reachable: false };
  }

  async resolve(
    link: ProjectLink,
    segments: string[],
    studioClassName: string | undefined,
    uniqueInStudio: boolean,
    options: { fresh: boolean; print?: Promise<string | undefined> },
  ): Promise<Ownership> {
    const tree = await this.sourcemap(link.projectFile, options.fresh, options.print);
    const located = locateScript(tree, segments, studioClassName, uniqueInStudio);
    if (!('found' in located)) return located;
    const absolute = path.resolve(link.root, located.found);
    const ignored = await this.ignoredOne(link.root, absolute, tree);
    return checkFile(link.root, located.found, (real) => ignored.has(real) || ignored.has(absolute));
  }


  /**
   * Whether Git ignores one script file, as the set `ignored` answers with.
   * `git check-ignore` is a process (65 ms of an 85 ms read on Windows); its
   * answer is kept while the ignore files above the script and the
   * repository's index are as they were, and for five minutes at most. An
   * answer that is missing or old is asked for every script of the project at
   * once: a model reads many scripts once each, and one process answers for
   * all of them.
   */
  private async ignoredOne(root: string, absolute: string, tree: SourcemapNode): Promise<Set<string>> {
    const kept = async (): Promise<Set<string> | undefined> => {
      const signature = await ignoreSignature(absolute).catch(() => undefined);
      const answer = this.ignoredAnswers.get(absolute);
      if (signature === undefined || answer === undefined || answer.signature !== signature || this.now() - answer.at >= IGNORED_CACHE_MS) return undefined;
      return answer.ignored ? new Set([absolute]) : new Set();
    };
    const known = await kept();
    if (known !== undefined) return known;
    // A question about this project is under way: it most likely answers for this script too.
    const asking = this.ignoredAsking.get(root);
    if (asking !== undefined) {
      await asking.catch(() => undefined);
      const answered = await kept();
      if (answered !== undefined) return answered;
    }
    const files = new Set(scriptFiles(tree).slice(0, MAX_IGNORED_AT_ONCE).map((file) => path.resolve(root, file)));
    files.add(absolute);
    const asked = this.askIgnored(root, [...files]);
    this.ignoredAsking.set(root, asked);
    try {
      return await asked;
    } finally {
      if (this.ignoredAsking.get(root) === asked) this.ignoredAsking.delete(root);
    }
  }

  /** Asks git about `files` in one process, and keeps each answer with what it was read from. */
  private async askIgnored(root: string, files: string[]): Promise<Set<string>> {
    const ignored = await this.ignored(root, files);
    const memo = signatureMemo();
    const at = this.now();
    await Promise.all(files.map(async (file) => {
      const signature = await ignoreSignature(file, memo).catch(() => undefined);
      if (signature === undefined) this.ignoredAnswers.delete(file);
      else this.ignoredAnswers.set(file, { signature, at, ignored: ignored.has(file) });
    }));
    return ignored;
  }

  private context(link: ProjectLink, read: () => Promise<SourcemapNode>): StructureContext {
    // One view of the project per plan or check.
    let tree: Promise<SourcemapNode> | undefined;
    return {
      projectFile: link.projectFile,
      root: link.root,
      sourcemap: () => (tree ??= read()),
      ignored: this.ignored,
    };
  }

  /**
   * Where a planned build or property write belongs on a linked place: saved
   * to the project's files, applied in Studio, or refused. Reads only the
   * project files until something lands in a project folder, so a change with
   * nothing to do with the project never waits on Rojo. `print` is the
   * project's fingerprint when the caller already asked for it (`startPrint`).
   */
  planStructure(link: ProjectLink, tops: PlannedTop[], lives: PlannedLive[], print?: Promise<string | undefined>): Promise<Disposition> {
    return planStructure(this.context(link, () => this.structure(link.projectFile, print ?? this.print(link.projectFile))), tops, lives);
  }

  /**
   * Saves a planned change to the project's files and checks Rojo reads them
   * back as planned; rejects with ProjectFilesError, having undone it, when
   * not. Resolves with the folder holding copies of what it removed, if any.
   */
  async applyStructure(link: ProjectLink, change: ProjectChange, beforeApply?: () => void): Promise<{ backup?: string; lockReleaseWarning?: string }> {
    const backup = backupFolder(link.projectName, this.now());
    // Script ownership is read from a cached sourcemap; it no longer matches the files.
    this.cache.delete(link.projectFile);
    let applied: { lockReleaseWarning?: string };
    try {
      // The check of what the files now make is always Rojo's own, read after they changed, never a kept map.
      applied = await applyStructure(this.context(link, async () => (await this.readStructure(link.projectFile)).tree), change, backup, beforeApply);
    } finally {
      this.cache.delete(link.projectFile);
    }
    return { ...(change.removed.length > 0 ? { backup } : {}), ...applied };
  }
}
