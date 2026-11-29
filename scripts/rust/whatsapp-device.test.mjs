import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import test from 'node:test';
import { stageWhatsAppDevice } from './whatsapp-device.mjs';
import { COMPONENT_FILES } from '../../products/maka/whatsapp-device/files.mjs';
import { install } from '../../products/maka/whatsapp-device/install.mjs';

test('bundled launcher carries the locked installer but never external GPL dependency bytes', async (context) => {
  const root = await mkdtemp(join(tmpdir(), 'maka-device-package-'));
  context.after(() => rm(root, { recursive: true, force: true }));
  const directory = await stageWhatsAppDevice(
    fileURLToPath(new URL('../../', import.meta.url)),
    root,
  );
  assert.deepEqual((await readdir(directory)).sort(), [...COMPONENT_FILES].sort());
  const lock = JSON.parse(await readFile(join(directory, 'package-lock.json'), 'utf8'));
  assert.equal(lock.packages['node_modules/baileys'].version, '6.7.23');
  assert.match(
    lock.packages['node_modules/libsignal'].resolved,
    /bcea72df9ec34d9d9140ab30619cf479c7c144c7$/,
  );
  assert.ok(
    Object.values(lock.packages)
      .filter((entry) => entry.resolved)
      .every((entry) => entry.integrity),
  );
  await assert.rejects(
    promisify(execFile)(process.execPath, [join(directory, 'main.mjs'), '--self-test'], {
      env: { ...process.env, MAKA_WHATSAPP_DEVICE_HOME: join(root, 'missing') },
    }),
    (error) => {
      const output = JSON.parse(error.stdout);
      assert.equal(output.reason, 'dependency_missing');
      assert.match(output.message, /install.mjs/);
      assert.equal(error.stderr, '');
      return true;
    },
  );
});

test('explicit installer refuses to replace an existing directory', async (context) => {
  const root = await mkdtemp(join(tmpdir(), 'maka-device-install-'));
  context.after(() => rm(root, { recursive: true, force: true }));
  await mkdir(join(root, 'existing'));
  await writeFile(join(root, 'existing/sentinel'), 'preserved');
  await assert.rejects(install(join(root, 'existing')), /already exists/);
  assert.equal(await readFile(join(root, 'existing/sentinel'), 'utf8'), 'preserved');
});
