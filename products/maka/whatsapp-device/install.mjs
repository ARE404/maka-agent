import { realpathSync } from 'node:fs';
import { execFile } from 'node:child_process';
import { copyFile, mkdir, mkdtemp, rename, rm, lstat } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs, promisify } from 'node:util';
import { COMPONENT_FILES } from './files.mjs';
import { dependencyHome } from './main.mjs';

const run = promisify(execFile);

export async function install(destination, { offline = false } = {}) {
  destination = resolve(destination);
  const existing = await lstat(destination).catch((error) => {
    if (error.code !== 'ENOENT') throw error;
    return null;
  });
  if (existing) throw new Error('Destination already exists; select a new private directory');
  await mkdir(dirname(destination), { recursive: true, mode: 0o700 });
  const staging = await mkdtemp(join(dirname(destination), '.whatsapp-device-'));
  try {
    const source = dirname(fileURLToPath(import.meta.url));
    for (const name of COMPONENT_FILES) await copyFile(join(source, name), join(staging, name));
    const args = [
      'ci',
      '--ignore-scripts',
      '--omit=optional',
      '--no-audit',
      '--no-fund',
      ...(offline ? ['--offline'] : []),
    ];
    const windows = process.platform === 'win32';
    await run(
      windows ? process.env.ComSpec || 'cmd.exe' : 'npm',
      windows ? ['/d', '/s', '/c', `npm ${args.join(' ')}`] : args,
      {
        cwd: staging,
        timeout: 300000,
        windowsHide: true,
      },
    );
    const result = await run(process.execPath, [join(staging, 'main.mjs'), '--self-test'], {
      env: { ...process.env, MAKA_WHATSAPP_DEVICE_HOME: staging },
      timeout: 30000,
    });
    const receipt = JSON.parse(result.stdout);
    if (receipt.type !== 'ready' || receipt.baileys !== '6.7.23')
      throw new Error('Companion probe failed');
    await rename(staging, destination);
    return { ...receipt, directory: destination };
  } finally {
    await rm(staging, { recursive: true, force: true });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
  try {
    const { values } = parseArgs({
      options: { destination: { type: 'string' }, offline: { type: 'boolean', default: false } },
    });
    const receipt = await install(values.destination || dependencyHome(), {
      offline: values.offline,
    });
    process.stdout.write(JSON.stringify(receipt) + '\n');
  } catch (error) {
    process.stderr.write(`WhatsApp companion installation failed: ${error.message}\n`);
    process.exitCode = 1;
  }
}
