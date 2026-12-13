import { createHash } from 'node:crypto';
import { promises as fs } from 'node:fs';
import path from 'node:path';
import { parsePackageXml, type XmlNode } from './package-xml.js';
import { manifestAttribute, manifestElements } from './manifest-xml.js';
import { resolvePackageFile } from './windows-path.js';
import { run, spawnTracked } from './process.js';

// Store packages can declare installers that Windows runs once when the game
// is installed or updated (MicrosoftGame.config <CustomInstallActions>, or the
// appxmanifest windows.customInstall extension). Games use them for services
// the game itself expects to find, for example the Epic Online Services
// runtime that provides the EOS social overlay. Nexus runs them in the game's
// own Proton prefix before Play, because that prefix is the game's Windows.

/** Prefix-local record of the actions already run, kept with the prefix it describes. */
export const CUSTOM_INSTALL_STATE_FILE = '.nexus-custom-install.json';
/** A failing action is not retried on every launch forever; a package update starts over. */
export const CUSTOM_INSTALL_MAX_ATTEMPTS = 3;
export const CUSTOM_INSTALL_TIMEOUT_MS = 180_000;
/** Windows Installer success codes, including "restart required" (no restart happens in Wine). */
const SUCCESS_CODES = new Set([0, 1641, 3010]);

export interface DeclaredCustomInstallAction {
  name: string;
  /** The package folder that holds the installers, as declared. */
  folder: string;
  /** The installer, relative to `folder`, as declared. */
  file: string;
  /** The Windows command-line arguments, exactly as declared. */
  arguments: string;
}

export interface CustomInstallAction {
  name: string;
  /** Package-relative path of the installer, resolved on disk. */
  file: string;
  /** Absolute path of the installer. */
  path: string;
  /** The declared arguments, split like Windows does. */
  arguments: string[];
  declaredArguments: string;
  size: number;
}

export interface UnavailableCustomInstallAction {
  name: string;
  reason: string;
}

export interface PackageCustomInstall {
  actions: CustomInstallAction[];
  unavailable: UnavailableCustomInstallAction[];
}

interface ActionRecord {
  name: string;
  status: 'installed' | 'failed';
  attempts: number;
  code?: number;
  at: string;
}

interface CustomInstallState {
  version: 1;
  actions: Record<string, ActionRecord>;
}

const localName = (node: XmlNode) => node.name.split(':').at(-1)?.toLowerCase() ?? '';
const childElements = (node: XmlNode, name: string) => node.children.filter(child => localName(child) === name.toLowerCase());

function declaredAction(folder: string, node: XmlNode): DeclaredCustomInstallAction | undefined {
  const name = manifestAttribute(node, 'Name')?.trim();
  const file = manifestAttribute(node, 'File')?.trim();
  if (!name || !file) return undefined;
  return { name, folder, file, arguments: manifestAttribute(node, 'Arguments')?.trim() ?? '' };
}

/**
 * The install actions a package declares, in declaration order. A GDK package
 * declares them in MicrosoftGame.config and repeats them in its generated
 * appxmanifest, so the config is used when it lists any; the appxmanifest
 * covers packages without a config. Uninstall actions are never returned.
 */
export function declaredCustomInstallActions(configXml?: XmlNode, appxXml?: XmlNode): DeclaredCustomInstallAction[] {
  const fromConfig: DeclaredCustomInstallAction[] = [];
  for (const block of manifestElements(configXml, 'CustomInstallActions')) {
    const folder = childElements(block, 'Folder')[0]?.text.trim() ?? '';
    for (const list of childElements(block, 'InstallActionList')) {
      for (const node of childElements(list, 'InstallAction')) {
        const action = declaredAction(folder, node);
        if (action) fromConfig.push(action);
      }
    }
  }
  const fromAppx: DeclaredCustomInstallAction[] = [];
  for (const block of manifestElements(appxXml, 'CustomInstall')) {
    const folder = manifestAttribute(block, 'Folder')?.trim() ?? '';
    for (const list of childElements(block, 'InstallActions')) {
      for (const node of childElements(list, 'InstallAction')) {
        const action = declaredAction(folder, node);
        if (action) fromAppx.push(action);
      }
    }
  }
  const seen = new Set<string>();
  return (fromConfig.length ? fromConfig : fromAppx).filter(action => {
    const key = action.name.toLowerCase();
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

/**
 * Split a Windows command line the way CommandLineToArgvW does, so each
 * argument reaches the installer unchanged after Wine joins them again.
 */
export function windowsCommandLineArguments(commandLine: string): string[] {
  const result: string[] = [];
  let current = '';
  let started = false;
  let quoted = false;
  for (let index = 0; index < commandLine.length; index += 1) {
    const character = commandLine[index];
    if (character === '\\') {
      let slashes = 0;
      while (commandLine[index] === '\\') { slashes += 1; index += 1; }
      if (commandLine[index] === '"') {
        current += '\\'.repeat(Math.floor(slashes / 2));
        if (slashes % 2) current += '"';
        else { quoted = !quoted; }
      } else {
        current += '\\'.repeat(slashes);
        index -= 1;
      }
      started = true;
    } else if (character === '"') {
      if (quoted && commandLine[index + 1] === '"') { current += '"'; index += 1; }
      else quoted = !quoted;
      started = true;
    } else if (!quoted && /\s/.test(character)) {
      if (started) result.push(current);
      current = '';
      started = false;
    } else {
      current += character;
      started = true;
    }
  }
  if (started) result.push(current);
  return result;
}

async function beginsWithMz(file: string): Promise<boolean> {
  const handle = await fs.open(file, 'r');
  try {
    const header = Buffer.alloc(2);
    const { bytesRead } = await handle.read(header, 0, 2, 0);
    return bytesRead === 2 && header[0] === 0x4d && header[1] === 0x5a;
  } finally { await handle.close(); }
}

/** Read and resolve a package's install actions. A package without any returns empty lists. */
export async function packageCustomInstallActions(gamePath: string): Promise<PackageCustomInstall> {
  const root = await fs.realpath(gamePath);
  const entries = await fs.readdir(root).catch(() => [] as string[]);
  const read = async (name: string) => {
    const entry = entries.find(candidate => candidate.toLowerCase() === name);
    if (!entry) return undefined;
    const source = await fs.readFile(path.join(root, entry), 'utf8').catch(() => '');
    if (!source) return undefined;
    try { return parsePackageXml(source); } catch { return undefined; }
  };
  const declared = declaredCustomInstallActions(await read('microsoftgame.config'), await read('appxmanifest.xml'));
  const result: PackageCustomInstall = { actions: [], unavailable: [] };
  for (const action of declared) {
    const relative = await resolvePackageFile(root, [action.folder, action.file].filter(Boolean).join('\\'));
    if (!relative) {
      result.unavailable.push({ name: action.name, reason: 'its installer is missing from the package' });
      continue;
    }
    const absolute = path.join(root, relative);
    // Encrypted package files are only readable through the backend's launch
    // view; Wine cannot run them from the installation directory.
    if (!await beginsWithMz(absolute).catch(() => false)) {
      result.unavailable.push({ name: action.name, reason: 'its installer is encrypted in the package' });
      continue;
    }
    result.actions.push({
      name: action.name,
      file: relative,
      path: absolute,
      arguments: windowsCommandLineArguments(action.arguments),
      declaredArguments: action.arguments,
      size: (await fs.stat(absolute)).size,
    });
  }
  return result;
}

/** Identifies one action of one package version; a changed installer or update runs it again. */
export function customInstallFingerprint(identity: { packageName?: string; version?: string }, action: CustomInstallAction): string {
  return createHash('sha256').update(JSON.stringify([
    identity.packageName ?? '', identity.version ?? '', action.name.toLowerCase(),
    action.file.toLowerCase(), action.declaredArguments, action.size,
  ])).digest('hex').slice(0, 32);
}

async function readState(prefix: string): Promise<CustomInstallState> {
  try {
    const parsed = JSON.parse(await fs.readFile(path.join(prefix, CUSTOM_INSTALL_STATE_FILE), 'utf8')) as Partial<CustomInstallState>;
    if (parsed.version === 1 && parsed.actions && typeof parsed.actions === 'object') return { version: 1, actions: parsed.actions };
  } catch { /* A missing or unreadable record runs the actions again; they are idempotent installers. */ }
  return { version: 1, actions: {} };
}

async function writeState(prefix: string, state: CustomInstallState): Promise<void> {
  const target = path.join(prefix, CUSTOM_INSTALL_STATE_FILE);
  const temporary = `${target}.tmp-${process.pid}`;
  try {
    await fs.writeFile(temporary, `${JSON.stringify(state, null, 2)}\n`, { mode: 0o600 });
    await fs.rename(temporary, target);
  } finally { await fs.unlink(temporary).catch(() => undefined); }
}

export interface CustomInstallRunResult {
  code: number;
  timedOut?: boolean;
}

export interface CustomInstallOptions {
  /** The Wine prefix (`pfx`) the actions install into. */
  prefix: string;
  identity: { packageName?: string; version?: string };
  install: PackageCustomInstall;
  log: (line: string) => void;
  run: (action: CustomInstallAction) => Promise<CustomInstallRunResult>;
  now?: () => Date;
}

/**
 * Run each declared install action that has not completed in this prefix for
 * this package version. Failures are reported and recorded, never thrown:
 * the game still starts, as it would on Windows without the optional service.
 */
export async function runPendingCustomInstallActions(options: CustomInstallOptions): Promise<void> {
  const { prefix, identity, install, log } = options;
  const now = options.now ?? (() => new Date());
  for (const unavailable of install.unavailable) {
    log(`Package install action ${unavailable.name} cannot run because ${unavailable.reason}. Game features that depend on it may be unavailable.`);
  }
  if (!install.actions.length) return;
  const previous = await readState(prefix);
  // Keep only the records of the current package, so updates do not accumulate entries.
  const state: CustomInstallState = { version: 1, actions: {} };
  for (const action of install.actions) {
    const fingerprint = customInstallFingerprint(identity, action);
    const record = previous.actions[fingerprint];
    if (record?.status === 'installed') { state.actions[fingerprint] = record; continue; }
    if (record?.status === 'failed' && record.attempts >= CUSTOM_INSTALL_MAX_ATTEMPTS) {
      state.actions[fingerprint] = record;
      log(`Package install action ${action.name} failed ${record.attempts} times and is not retried until the game is updated. Game features that depend on it may be unavailable.`);
      continue;
    }
    const attempts = (record?.attempts ?? 0) + 1;
    log(`Running package install action ${action.name} (${action.file}) in this game's Proton prefix…`);
    let result: CustomInstallRunResult;
    try { result = await options.run(action); }
    catch (error) {
      log(`Package install action ${action.name} could not start: ${(error as Error).message}`);
      result = { code: -1 };
    }
    if (!result.timedOut && SUCCESS_CODES.has(result.code)) {
      state.actions[fingerprint] = { name: action.name, status: 'installed', attempts, code: result.code, at: now().toISOString() };
      log(`Package install action ${action.name} completed.`);
    } else {
      state.actions[fingerprint] = { name: action.name, status: 'failed', attempts, code: result.code, at: now().toISOString() };
      log(result.timedOut
        ? `Package install action ${action.name} did not finish within ${Math.round(CUSTOM_INSTALL_TIMEOUT_MS / 1000)} seconds and was stopped. Continuing without it.`
        : `Package install action ${action.name} failed with exit code ${result.code}. Continuing without it.`);
    }
    await writeState(prefix, state);
  }
  if (JSON.stringify(state) !== JSON.stringify(previous)) await writeState(prefix, state);
}

export interface CustomInstallPrefixRunner {
  /** Runs Wine in the game's prefix and waits until the prefix is idle. */
  command: string;
  /** Stops every process in the prefix. */
  stopPrefix: { command: string; args: string[] };
}

/**
 * Run one install action with the prefix's plain Wine runner. Nothing else is
 * running in the prefix yet, so a timeout stops the whole prefix: an installer
 * that never finishes must not hold Play indefinitely.
 */
export async function runCustomInstallActionInPrefix(
  runner: CustomInstallPrefixRunner,
  action: CustomInstallAction,
  environment: NodeJS.ProcessEnv,
  onLine: (line: string) => void,
  timeoutMs = CUSTOM_INSTALL_TIMEOUT_MS,
): Promise<CustomInstallRunResult> {
  const tracked = spawnTracked(runner.command, [action.path, ...action.arguments], {
    cwd: path.dirname(action.path),
    env: environment,
    onLine,
    maxOutput: 200_000,
  });
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    void run(runner.stopPrefix.command, runner.stopPrefix.args, { env: environment, maxOutput: 10_000 })
      .catch(() => undefined)
      .finally(() => tracked.child.kill('SIGTERM'));
  }, timeoutMs);
  try {
    const result = await tracked.result;
    return { code: result.code, timedOut };
  } finally { clearTimeout(timer); }
}
