import { realpathSync } from 'node:fs';
import { createRequire } from 'node:module';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { readFile } from 'node:fs/promises';
import { commands, createTransport } from './transport.mjs';

export const dependencyHome = () =>
  resolve(process.env.MAKA_WHATSAPP_DEVICE_HOME || join(homedir(), '.maka', 'whatsapp-device'));

export async function loadBaileys(home = dependencyHome()) {
  const require = createRequire(join(home, 'package.json'));
  let entry;
  let manifest;
  try {
    manifest = JSON.parse(await readFile(join(home, 'node_modules/baileys/package.json'), 'utf8'));
    entry = require.resolve('baileys');
  } catch (error) {
    throw new Error(
      'WhatsApp companion dependencies missing. Install Node.js 24+ and run: node <Maka bundle>/whatsapp-device/install.mjs --destination <private-directory>; set MAKA_WHATSAPP_DEVICE_HOME to that directory.',
      { cause: error },
    );
  }
  if (manifest.version !== '6.7.23')
    throw new Error('WhatsApp companion requires pinned Baileys 6.7.23; rerun its installer');
  return import(pathToFileURL(entry).href);
}

async function main() {
  process.stdout.on('error', () => process.exit(1));
  for (const method of ['log', 'info', 'debug', 'warn', 'error', 'trace', 'dir'])
    console[method] = () => {};
  let writes = Promise.resolve();
  const publish = (event) => {
    const line = JSON.stringify(event) + '\n';
    writes = writes.then(
      () =>
        new Promise((complete, reject) => {
          process.stdout.write(line, (error) => (error ? reject(error) : complete()));
        }),
    );
    return writes;
  };
  let companion;
  try {
    if (Number(process.versions.node.split('.')[0]) < 24)
      throw new Error('WhatsApp companion requires Node.js 24+');
    const baileys = await loadBaileys();
    if (process.argv[2] === '--self-test') {
      await publish({ type: 'ready', protocol: 1, baileys: '6.7.23' });
      return;
    }
    const transport = createTransport(baileys, publish, () => process.stdin.destroy());
    companion = transport.companion;
    for (const signal of ['SIGTERM', 'SIGINT'])
      process.once(signal, () => {
        void companion.stop().finally(() => process.exit(0));
      });
    for await (const command of commands(process.stdin)) transport.accept(command);
    await companion.stop('input_closed');
    await transport.drain();
  } catch (error) {
    process.exitCode = 1;
    if (companion) await companion.stop('protocol_error');
    else await publish({ type: 'closed', reason: 'dependency_missing', message: error.message });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
  await main();
}
