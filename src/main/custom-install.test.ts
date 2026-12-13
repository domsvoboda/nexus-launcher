import { chmod, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { parsePackageXml } from './package-xml.js';
import {
  CUSTOM_INSTALL_MAX_ATTEMPTS,
  CUSTOM_INSTALL_STATE_FILE,
  declaredCustomInstallActions,
  packageCustomInstallActions,
  runCustomInstallActionInPrefix,
  runPendingCustomInstallActions,
  windowsCommandLineArguments,
  type CustomInstallAction,
  type PackageCustomInstall,
} from './custom-install.js';

const created: string[] = [];

afterEach(async () => {
  await Promise.all(created.splice(0).map((directory) => rm(directory, { recursive: true, force: true })));
});

async function temporaryDirectory(): Promise<string> {
  const directory = await mkdtemp(path.join(tmpdir(), 'xodus-nexus-custom-install-'));
  created.push(directory);
  return directory;
}

const EOS_ARGUMENTS = '/install productId=2163d6beaed54368bc352596f5c96072 /quiet';

const gameConfig = `<?xml version="1.0" encoding="utf-8"?>
<Game configVersion="1">
  <Identity Name="Example.Game" Publisher="CN=Example" Version="1.3.0.0" />
  <DesktopRegistration>
    <CustomInstallActions>
      <Folder>CustomInstall</Folder>
      <InstallActionList>
        <InstallAction File="EpicOnlineServices\\EpicOnlineServicesInstaller.exe" Arguments="${EOS_ARGUMENTS}" Name="EpicOnlineServices" />
      </InstallActionList>
      <UninstallActionList>
        <UninstallAction File="EpicOnlineServices\\EpicOnlineServicesInstaller.exe" Arguments="/uninstall /quiet" Name="EpicOnlineServices" />
      </UninstallActionList>
    </CustomInstallActions>
  </DesktopRegistration>
</Game>`;

const appxManifest = `<?xml version="1.0" encoding="utf-8"?>
<Package xmlns:desktop6="http://schemas.microsoft.com/appx/manifest/desktop/windows10/6" xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Identity Name="Example.Game" Publisher="CN=Example" Version="1.3.0.0" />
  <Extensions>
    <desktop6:Extension Category="windows.customInstall">
      <desktop6:CustomInstall Folder="Setup">
        <desktop6:InstallActions>
          <desktop6:InstallAction File="Service\\Setup.exe" Name="Service" Arguments="/s" />
        </desktop6:InstallActions>
        <desktop6:UninstallActions>
          <desktop6:UninstallAction File="Service\\Setup.exe" Name="Service" Arguments="/remove" />
        </desktop6:UninstallActions>
      </desktop6:CustomInstall>
    </desktop6:Extension>
  </Extensions>
</Package>`;

function action(overrides: Partial<CustomInstallAction> = {}): CustomInstallAction {
  return {
    name: 'EpicOnlineServices',
    file: 'CustomInstall/EpicOnlineServices/EpicOnlineServicesInstaller.exe',
    path: '/games/example/CustomInstall/EpicOnlineServices/EpicOnlineServicesInstaller.exe',
    arguments: ['/install', 'productId=2163d6beaed54368bc352596f5c96072', '/quiet'],
    declaredArguments: EOS_ARGUMENTS,
    size: 1024,
    ...overrides,
  };
}

describe('declared custom install actions', () => {
  it('reads install actions from MicrosoftGame.config and ignores uninstall actions', () => {
    expect(declaredCustomInstallActions(parsePackageXml(gameConfig), parsePackageXml(appxManifest))).toEqual([{
      name: 'EpicOnlineServices',
      folder: 'CustomInstall',
      file: 'EpicOnlineServices\\EpicOnlineServicesInstaller.exe',
      arguments: EOS_ARGUMENTS,
    }]);
  });

  it('falls back to the appxmanifest windows.customInstall extension', () => {
    expect(declaredCustomInstallActions(undefined, parsePackageXml(appxManifest))).toEqual([{
      name: 'Service', folder: 'Setup', file: 'Service\\Setup.exe', arguments: '/s',
    }]);
  });

  it('returns nothing for packages without install actions', () => {
    const plain = parsePackageXml('<Game configVersion="1"><Identity Name="Plain" Version="1.0.0.0" /></Game>');
    expect(declaredCustomInstallActions(plain, undefined)).toEqual([]);
    expect(declaredCustomInstallActions(undefined, undefined)).toEqual([]);
  });
});

describe('Windows command-line arguments', () => {
  it('splits arguments like CommandLineToArgvW', () => {
    expect(windowsCommandLineArguments(EOS_ARGUMENTS)).toEqual(['/install', 'productId=2163d6beaed54368bc352596f5c96072', '/quiet']);
    expect(windowsCommandLineArguments('  /dir="C:\\Program Files\\Game"  /q ')).toEqual(['/dir=C:\\Program Files\\Game', '/q']);
    expect(windowsCommandLineArguments('"a b" c\\d "e\\"f" g\\\\"h i"')).toEqual(['a b', 'c\\d', 'e"f', 'g\\h i']);
    expect(windowsCommandLineArguments('"" x')).toEqual(['', 'x']);
    expect(windowsCommandLineArguments('')).toEqual([]);
  });
});

describe('package custom install actions', () => {
  it('resolves installers case-insensitively and reports missing or encrypted ones', async () => {
    const root = await temporaryDirectory();
    await writeFile(path.join(root, 'MicrosoftGame.Config'), gameConfig.replace('</InstallActionList>', [
      '<InstallAction File="Missing\\Setup.exe" Name="Missing" />',
      '<InstallAction File="Encrypted\\Setup.exe" Name="Encrypted" />',
      '</InstallActionList>',
    ].join('')));
    await mkdir(path.join(root, 'customInstall', 'epiconlineservices'), { recursive: true });
    await writeFile(path.join(root, 'customInstall', 'epiconlineservices', 'EpicOnlineServicesInstaller.exe'), Buffer.from('MZ installer'));
    await mkdir(path.join(root, 'customInstall', 'Encrypted'));
    await writeFile(path.join(root, 'customInstall', 'Encrypted', 'Setup.exe'), Buffer.from([0xc3, 0xad, 0x7c, 0xb4]));

    const result = await packageCustomInstallActions(root);
    expect(result.actions).toEqual([{
      name: 'EpicOnlineServices',
      file: path.join('customInstall', 'epiconlineservices', 'EpicOnlineServicesInstaller.exe'),
      path: path.join(root, 'customInstall', 'epiconlineservices', 'EpicOnlineServicesInstaller.exe'),
      arguments: ['/install', 'productId=2163d6beaed54368bc352596f5c96072', '/quiet'],
      declaredArguments: EOS_ARGUMENTS,
      size: 12,
    }]);
    expect(result.unavailable).toEqual([
      { name: 'Missing', reason: 'its installer is missing from the package' },
      { name: 'Encrypted', reason: 'its installer is encrypted in the package' },
    ]);
  });

  it('never resolves an installer outside the package', async () => {
    const root = await temporaryDirectory();
    await writeFile(path.join(root, 'MicrosoftGame.config'), gameConfig.replace('<Folder>CustomInstall</Folder>', '<Folder>..</Folder>'));
    const result = await packageCustomInstallActions(root);
    expect(result.actions).toEqual([]);
    expect(result.unavailable).toEqual([{ name: 'EpicOnlineServices', reason: 'its installer is missing from the package' }]);
  });
});

describe('pending custom install actions', () => {
  const identity = { packageName: 'Example.Game', version: '1.3.0.0' };
  const now = () => new Date('2026-12-13T00:00:00.000Z');

  it('runs an action once per package version and prefix', async () => {
    const prefix = await temporaryDirectory();
    const install: PackageCustomInstall = { actions: [action()], unavailable: [] };
    const ran: string[] = [];
    const lines: string[] = [];
    const options = { prefix, identity, install, now, log: (line: string) => lines.push(line),
      run: async (entry: CustomInstallAction) => { ran.push(entry.name); return { code: 0 }; } };

    await runPendingCustomInstallActions(options);
    await runPendingCustomInstallActions(options);
    expect(ran).toEqual(['EpicOnlineServices']);
    expect(lines).toEqual([
      'Running package install action EpicOnlineServices (CustomInstall/EpicOnlineServices/EpicOnlineServicesInstaller.exe) in this game\'s Proton prefix…',
      'Package install action EpicOnlineServices completed.',
    ]);
    const state = JSON.parse(await readFile(path.join(prefix, CUSTOM_INSTALL_STATE_FILE), 'utf8'));
    expect(Object.values(state.actions)).toEqual([{ name: 'EpicOnlineServices', status: 'installed', attempts: 1, code: 0, at: '2026-12-13T00:00:00.000Z' }]);

    await runPendingCustomInstallActions({ ...options, identity: { ...identity, version: '1.4.0.0' } });
    expect(ran).toEqual(['EpicOnlineServices', 'EpicOnlineServices']);
    const updated = JSON.parse(await readFile(path.join(prefix, CUSTOM_INSTALL_STATE_FILE), 'utf8'));
    expect(Object.keys(updated.actions)).toHaveLength(1);
  });

  it('accepts restart-required codes as success', async () => {
    const prefix = await temporaryDirectory();
    const ran: string[] = [];
    const options = { prefix, identity, now, log: () => {}, install: { actions: [action()], unavailable: [] },
      run: async () => { ran.push('run'); return { code: 3010 }; } };
    await runPendingCustomInstallActions(options);
    await runPendingCustomInstallActions(options);
    expect(ran).toHaveLength(1);
  });

  it('retries failures a bounded number of times without blocking the launch', async () => {
    const prefix = await temporaryDirectory();
    const lines: string[] = [];
    let calls = 0;
    const options = { prefix, identity, now, log: (line: string) => lines.push(line), install: { actions: [action()], unavailable: [] },
      run: async () => {
        calls += 1;
        if (calls === 1) throw new Error('spawn failed');
        return calls === 2 ? { code: 1, timedOut: true } : { code: 1603 };
      } };
    for (let attempt = 0; attempt < CUSTOM_INSTALL_MAX_ATTEMPTS + 2; attempt += 1) await runPendingCustomInstallActions(options);
    expect(calls).toBe(CUSTOM_INSTALL_MAX_ATTEMPTS);
    expect(lines).toContain('Package install action EpicOnlineServices could not start: spawn failed');
    expect(lines).toContain('Package install action EpicOnlineServices failed with exit code -1. Continuing without it.');
    expect(lines).toContain('Package install action EpicOnlineServices did not finish within 180 seconds and was stopped. Continuing without it.');
    expect(lines).toContain('Package install action EpicOnlineServices failed with exit code 1603. Continuing without it.');
    expect(lines.at(-1)).toBe(`Package install action EpicOnlineServices failed ${CUSTOM_INSTALL_MAX_ATTEMPTS} times and is not retried until the game is updated. Game features that depend on it may be unavailable.`);
  });

  it('reports unavailable actions and does not create state without runnable actions', async () => {
    const prefix = await temporaryDirectory();
    const lines: string[] = [];
    await runPendingCustomInstallActions({ prefix, identity, now, log: line => lines.push(line),
      install: { actions: [], unavailable: [{ name: 'Encrypted', reason: 'its installer is encrypted in the package' }] },
      run: async () => { throw new Error('must not run'); } });
    expect(lines).toEqual(['Package install action Encrypted cannot run because its installer is encrypted in the package. Game features that depend on it may be unavailable.']);
    await expect(readFile(path.join(prefix, CUSTOM_INSTALL_STATE_FILE))).rejects.toThrow();
  });
});

describe('running an action in the prefix', () => {
  async function script(directory: string, name: string, body: string): Promise<string> {
    const file = path.join(directory, name);
    await writeFile(file, `#!/bin/sh\n${body}\n`);
    await chmod(file, 0o700);
    return file;
  }

  it('passes the installer and its arguments to the prefix runner from the installer directory', async () => {
    const directory = await temporaryDirectory();
    const installerDirectory = path.join(directory, 'Custom Install');
    await mkdir(installerDirectory);
    const runner = await script(directory, 'runner', 'printf "%s|" "$PWD" "$@"; echo; exit 3');
    const lines: string[] = [];
    const result = await runCustomInstallActionInPrefix(
      { command: runner, stopPrefix: { command: '/bin/false', args: [] } },
      action({ path: path.join(installerDirectory, 'Setup.exe'), arguments: ['/install', 'two words'] }),
      { PATH: process.env.PATH }, line => lines.push(line),
    );
    expect(result).toEqual({ code: 3, timedOut: false });
    expect(lines).toEqual([`${installerDirectory}|${path.join(installerDirectory, 'Setup.exe')}|/install|two words|`]);
  });

  it('stops the prefix when an installer does not finish in time', async () => {
    const directory = await temporaryDirectory();
    const marker = path.join(directory, 'stopped');
    const runner = await script(directory, 'runner', 'exec sleep 30');
    const stop = await script(directory, 'stop', `: > '${marker}'`);
    const result = await runCustomInstallActionInPrefix(
      { command: runner, stopPrefix: { command: stop, args: [] } },
      action({ path: path.join(directory, 'Setup.exe') }), { PATH: process.env.PATH }, () => {}, 200,
    );
    expect(result.timedOut).toBe(true);
    await expect(readFile(marker, 'utf8')).resolves.toBe('');
  });
});
