/*
 * Licensed to the Apache Software Foundation (ASF) under one
 * or more contributor license agreements.  See the NOTICE file
 * distributed with this work for additional information
 * regarding copyright ownership.  The ASF licenses this file
 * to you under the Apache License, Version 2.0 (the
 * "License"); you may not use this file except in compliance
 * with the License.  You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing,
 * software distributed under the License is distributed on an
 * "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
 * KIND, either express or implied.  See the License for the
 * specific language governing permissions and limitations
 * under the License.
 */

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';

const appRoot = new URL('../app/', import.meta.url);
const cleanups = [];
globalThis.channelCleanup = (callback) => cleanups.push(callback);
const fixtures = {
  nsh: `export const cleanup = callback => globalThis.channelCleanup(callback);
    export const signal = initial => { let value = initial; return Object.assign(() => value, {set: next => { value = next; }}); };`,
  './locale': String.raw`export const currentLocale = () => 'en'; export const tr = (key, values = {}) => (globalThis.channelCatalog?.[key] ?? key).replace(/\{(\w+)\}/g, (_, name) => String(values[name] ?? '{' + name + '}'));`,
};
const hooks = registerHooks({
  resolve(specifier, context, next) {
    if (Object.hasOwn(fixtures, specifier))
      return {
        url: 'data:text/javascript,' + encodeURIComponent(fixtures[specifier]),
        shortCircuit: true,
      };
    if (
      context.parentURL?.startsWith(appRoot.href) &&
      specifier.startsWith('.') &&
      !/\.\w+$/u.test(specifier)
    )
      return next(specifier + '.ts', context);
    return next(specifier, context);
  },
});
const { createChannelSettings } = await import('../app/channelSettingsState.ts');
const { createSettingsOperations } = await import('../app/settingsOperations.ts');
const { channelValidation, channelSecret } = await import('../app/channelSettingsModel.ts');
const { enrollmentText } = await import('../app/wechatEnrollmentModel.ts');
hooks.deregister();

const installationId = ['00000000-0000-4000-8000-000000000001'];
const field = (key, label = key, required = true) => ({ key, label, required });
const providers = [
  { id: 'telegram', label: 'Telegram', configFields: [], secretFields: [field('token')] },
  { id: 'discord', label: 'Discord', configFields: [], secretFields: [field('token')] },
  {
    id: 'qq',
    label: 'QQ',
    configFields: [
      field('appId'),
      field('webhookBind'),
      field('connectionMode', 'connectionMode', false),
    ],
    secretFields: [field('appSecret')],
  },
  {
    id: 'wechat',
    label: 'WeChat',
    configFields: [field('accountId', 'accountId', false)],
    secretFields: [field('token'), field('baseUrl', 'baseUrl', false)],
  },
  {
    id: 'whatsapp_personal',
    label: 'WhatsApp (personal linked device)',
    configFields: [field('accountId', 'accountId', false)],
    secretFields: [],
  },
  {
    id: 'whatsapp',
    label: 'WhatsApp Business Cloud',
    configFields: [field('phoneNumberId')],
    secretFields: [field('accessToken'), field('verifyToken')],
  },
  {
    id: 'dingtalk',
    label: 'DingTalk',
    configFields: [field('appId')],
    secretFields: [field('appSecret')],
  },
  {
    id: 'feishu',
    label: 'Feishu / Lark',
    configFields: [field('appId'), field('domain', 'domain', false)],
    secretFields: [field('appSecret')],
  },
  { id: 'wecom', label: 'WeCom', configFields: [field('botId')], secretFields: [field('secret')] },
];
const pairing = {
  conversationId: 'synthetic-conversation',
  senderId: 'synthetic-owner',
  approved: false,
};
const channel = (provider, index) => ({
  id: `00000000-0000-4000-8000-${String(index + 2).padStart(12, '0')}`,
  revision: 1,
  installationId,
  provider: provider.id,
  enabled: true,
  config:
    provider.id === 'qq'
      ? { appId: 'synthetic-app', webhookBind: '127.0.0.1:19091' }
      : provider.id === 'wechat'
        ? { accountId: 'synthetic-bot' }
        : provider.id === 'whatsapp'
          ? { phoneNumberId: 'synthetic-phone' }
          : {},
  credentialConfigured: true,
  status: 'running',
  pairings: [{ ...pairing }],
});
const fixture = () => ({
  channels: providers.map(channel),
  providers: structuredClone(providers),
  installations: [{ id: installationId, name: 'Synthetic localhost bot' }],
});
const receipt = (value) => ({
  reply: {
    receipt: {
      kind: 'recorded',
      outcome: { kind: 'returned', result: { kind: 'success', value } },
    },
  },
});
const deferred = () => {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
};

async function setup(t, overrides = {}) {
  const data = fixture();
  const writes = [];
  const reads = [];
  const host = {
    pendingSettings: async () => [],
    queryChannels: async () => {
      reads.push(['settings', 'channelQuery', {}]);
      return structuredClone(data);
    },
    settingsMutation: async (endpoint, method, input, secret) => {
      writes.push({ endpoint, method, input: structuredClone(input), secret });
      const current = data.channels.find((entry) => entry.id === input.id);
      if (input.expectedRevision !== (current?.revision ?? 0)) return receipt({ kind: 'conflict' });
      if (method === 'channelPair') {
        current.pairings[0].approved = input.approved;
        current.revision += 1;
      } else if (method === 'channelRemove')
        data.channels = data.channels.filter((entry) => entry.id !== input.id);
      else {
        const next = {
          ...input,
          revision: input.expectedRevision + 1,
          credentialConfigured:
            input.credential === 'replace' ||
            (input.credential === 'keep' && (current?.credentialConfigured ?? false)),
          status: input.enabled ? 'starting' : 'stopped',
          pairings: [],
        };
        delete next.expectedRevision;
        delete next.credential;
        data.channels = [...data.channels.filter((entry) => entry.id !== input.id), next];
      }
      return receipt({ kind: 'applied', revision: input.expectedRevision + 1 });
    },
    ...overrides,
  };
  const operations = createSettingsOperations(host);
  const owner = createChannelSettings(host, operations);
  t.after(() => {
    for (const cleanup of cleanups.splice(0)) cleanup();
  });
  await owner.activate();
  return { data, writes, reads, host, operations, owner };
}

test('loads the real settings query shape and selects all synthetic accounts without creating sessions', async (t) => {
  const { owner, reads, writes, data } = await setup(t);
  assert.deepEqual(reads, [['settings', 'channelQuery', {}]]);
  for (const account of data.channels) {
    owner.choose(account.id, owner.action());
    assert.equal(owner.provider().id, account.provider);
    assert.deepEqual(owner.draft().installationId, installationId);
    assert.deepEqual(owner.secrets(), {});
    assert.equal(owner.dirty(), false);
  }
  assert.equal(writes.length, 0);
});

test('new accounts require an explicit platform before creating a provider draft', async (t) => {
  const { owner, writes } = await setup(t);
  owner.choose(null, owner.action());
  assert.equal(owner.provider(), undefined);
  owner.changeProvider('discord', owner.action());
  assert.equal(owner.draft().provider, 'discord');
  assert.deepEqual(owner.draft().installationId, []);
  assert.deepEqual(owner.secrets(), {});
  owner.editSecret('token', 'synthetic-discord-token', owner.action());
  assert.equal(owner.secrets().token, 'synthetic-discord-token');
  assert.equal(writes.length, 0);
});

test('new accounts require an existing installation and send immediately entered credentials only as a separate resource', async (t) => {
  const { owner, operations, writes } = await setup(t);
  owner.chooseProvider('telegram', owner.action());
  const id = owner.draft().id;
  assert.match(id, /^[0-9a-f-]{36}$/u);
  owner.edit({ enabled: true }, owner.action());
  await owner.save(owner.action());
  assert.equal(operations.error(), 'Select an existing bot installation.');
  assert.equal(writes.length, 0);
  owner.edit({ installationId }, owner.action());
  await owner.save(owner.action());
  assert.equal(operations.error(), 'Enter all required channel credentials.');
  owner.editSecret('token', 'synthetic-localhost-secret', owner.action());
  await owner.save(owner.action());
  assert.equal(writes.length, 1);
  assert.equal(writes[0].endpoint, 'settings');
  assert.equal(writes[0].method, 'channelSave');
  assert.equal(writes[0].input.id, id);
  assert.equal(writes[0].input.expectedRevision, 0);
  assert.deepEqual(writes[0].input.installationId, installationId);
  assert.equal(JSON.stringify(writes[0].input).includes('synthetic-localhost-secret'), false);
  assert.deepEqual(JSON.parse(writes[0].secret), { token: 'synthetic-localhost-secret' });
  assert.deepEqual(owner.secrets(), {});
  assert.equal(owner.draft(), null);
});

test('editing keeps stored credentials and deletion is explicit and cannot leave a required credential enabled', async (t) => {
  const { owner, data, writes, operations } = await setup(t);
  owner.choose(data.channels[0].id, owner.action());
  owner.edit({ enabled: false }, owner.action());
  await owner.save(owner.action());
  assert.equal(writes[0].input.credential, 'keep');
  assert.equal(writes[0].secret, null);
  owner.choose(data.channels.find((entry) => entry.provider === 'discord').id, owner.action());
  owner.credential('delete');
  await owner.save(owner.action());
  assert.equal(writes.length, 1);
  assert.equal(operations.error(), 'Enter all required channel credentials.');
  owner.edit({ enabled: false }, owner.action());
  await owner.save(owner.action());
  assert.equal(writes[1].input.credential, 'delete');
  assert.equal(writes[1].secret, null);
});

test('QR preparation requires an explicit Bot and saves a disabled account before returning its confirmed revision', async (t) => {
  for (const provider of ['wechat', 'whatsapp_personal']) {
    for (const enabled of [false, true]) {
      const { owner, writes, data } = await setup(t);
      owner.chooseProvider(provider, owner.action());
      owner.edit({ enabled }, owner.action());
      assert.equal(await owner.saveForEnrollment(owner.action()), undefined);
      assert.equal(writes.length, 0);
      owner.edit({ installationId }, owner.action());
      const id = owner.draft().id;
      const selection = await owner.saveForEnrollment(owner.action());
      assert.equal(selection.id, id);
      assert.equal(selection.revision, 1);
      assert.equal(selection.provider, provider);
      assert.equal(selection.enabled, false);
      assert.equal(writes.length, 1);
      assert.equal(writes[0].method, 'channelSave');
      assert.deepEqual(writes[0].input.installationId, installationId);
      assert.equal(writes[0].input.enabled, false);
      assert.equal(writes[0].input.expectedRevision, 0);
      assert.equal(writes[0].secret, null);
      assert.equal(owner.draft().enabled, enabled);
      assert.deepEqual(data.channels.find((account) => account.id === id).pairings, []);
    }
  }
});

test('QR preparation stops on conflict rather than returning an unsaved enrollment selection', async (t) => {
  const calls = [];
  const { owner, operations } = await setup(t, {
    settingsMutation: async (_endpoint, method) => {
      calls.push(method);
      return receipt({ kind: 'conflict' });
    },
  });
  owner.chooseProvider('whatsapp_personal', owner.action());
  owner.edit({ installationId }, owner.action());
  assert.equal(await owner.saveForEnrollment(owner.action()), undefined);
  assert.deepEqual(calls, ['channelSave']);
  assert.equal(owner.draft().expectedRevision, 0);
  assert.match(operations.error(), /settings changed/u);
});

test('enterprise quick setup preserves region or Gateway and never submits abandoned manual secrets', async (t) => {
  for (const provider of ['dingtalk', 'feishu', 'wecom', 'qq']) {
    const { owner, writes } = await setup(t);
    owner.chooseProvider(provider, owner.action());
    assert.equal(owner.setupMode(), 'quick');
    assert.equal(owner.usesQr(), true);
    assert.equal(owner.enrollmentReady(), false);
    owner.setSetupMode('manual');
    assert.equal(owner.usesQr(), false);
    const key = provider === 'wecom' ? 'secret' : 'appSecret';
    owner.editSecret(key, 'synthetic-abandoned-secret', owner.action());
    assert.equal(owner.secrets()[key], 'synthetic-abandoned-secret');
    owner.setSetupMode('quick');
    assert.deepEqual(owner.secrets(), {});
    owner.edit({ installationId }, owner.action());
    if (provider === 'feishu') owner.editConfig('domain', 'lark', owner.action());
    assert.equal(owner.enrollmentReady(), true);
    const selection = await owner.saveForEnrollment(owner.action());
    assert.equal(selection.provider, provider);
    assert.equal(writes[0].secret, null);
    assert.deepEqual(
      writes[0].input.config,
      provider === 'feishu'
        ? { domain: 'lark' }
        : provider === 'qq'
          ? { connectionMode: 'gateway' }
          : {},
    );
  }
});

test('QR preparation never returns a selection when the saved revision cannot be confirmed', async (t) => {
  const { owner, host, operations } = await setup(t);
  owner.chooseProvider('whatsapp_personal', owner.action());
  owner.edit({ installationId }, owner.action());
  host.queryChannels = async () => fixture();
  assert.equal(await owner.saveForEnrollment(owner.action()), undefined);
  assert.ok(operations.error());
});

test('QR credential confirmation does not approve an owner or enable a new disabled account', async (t) => {
  const { owner, data, writes } = await setup(t);
  owner.chooseProvider('whatsapp_personal', owner.action());
  owner.edit({ installationId }, owner.action());
  const selection = await owner.saveForEnrollment(owner.action());
  const account = data.channels.find((entry) => entry.id === selection.id);
  account.credentialConfigured = true;
  account.config = { accountId: 'synthetic-device' };
  account.revision += 1;
  account.pairings = [{ ...pairing }];
  await owner.refreshEnrollment();
  assert.equal(owner.selected().credentialConfigured, true);
  assert.equal(owner.draft().enabled, false);
  assert.equal(owner.selected().pairings[0].approved, false);
  assert.deepEqual(
    writes.map((write) => write.method),
    ['channelSave'],
  );
  await owner.pair(pairing, true, owner.action());
  assert.equal(writes[1].method, 'channelPair');
  assert.equal(writes[1].input.expectedRevision, 2);
  assert.equal(writes[1].input.senderId, pairing.senderId);
  assert.equal(owner.selected().pairings[0].approved, true);
});

test('owner approval and revocation use the observed source and channel revision', async (t) => {
  const { owner, data, writes } = await setup(t);
  const id = data.channels[0].id;
  owner.choose(id, owner.action());
  await owner.pair({ ...pairing, senderId: 'unobserved' }, true, owner.action());
  assert.equal(writes.length, 0);
  await owner.pair(pairing, true, owner.action());
  assert.deepEqual(writes[0].input, { id, expectedRevision: 1, ...pairing, approved: true });
  assert.equal(owner.selected().pairings[0].approved, true);
  assert.equal(owner.dirty(), false);
  await owner.pair(owner.selected().pairings[0], false, owner.action());
  assert.equal(writes[1].input.expectedRevision, 2);
  assert.equal(writes[1].input.approved, false);
});

test('unsaved secrets are not overwritten by refresh; cancel and provider changes erase them', async (t) => {
  const { owner, reads } = await setup(t);
  owner.chooseProvider('telegram', owner.action());
  owner.editSecret('token', 'synthetic', owner.action());
  await owner.refresh();
  assert.equal(reads.length, 1);
  owner.changeProvider('discord', owner.action());
  assert.deepEqual(owner.secrets(), {});
  owner.editSecret('token', 'synthetic', owner.action());
  owner.cancel();
  assert.equal(owner.discarding.asking(), true);
  owner.discarding.keep();
  assert.equal(owner.secrets().token, 'synthetic');
  owner.cancel();
  owner.discarding.discard();
  assert.equal(owner.draft(), null);
  assert.deepEqual(owner.secrets(), {});
});

test('stale actions cannot save, pair, or remove another account and removal requires confirmation', async (t) => {
  const { owner, data, writes } = await setup(t);
  owner.choose(data.channels[0].id, owner.action());
  const stale = owner.action();
  owner.choose(data.channels[1].id, owner.action());
  owner.edit({ enabled: false }, stale);
  owner.askRemove(stale);
  await owner.save(stale);
  await owner.pair(pairing, true, stale);
  await owner.remove(owner.action());
  assert.equal(writes.length, 0);
  assert.equal(owner.confirming(), null);
  owner.askRemove(owner.action());
  await owner.remove(owner.action());
  assert.equal(writes[0].method, 'channelRemove');
  assert.equal(writes[0].input.expectedRevision, 1);
});

test('conflicts retain draft and revision without replay; submitted secrets are erased on failure', async (t) => {
  let count = 0;
  const { owner, data, operations } = await setup(t, {
    settingsMutation: async () => {
      count += 1;
      return receipt({ kind: 'conflict' });
    },
  });
  owner.choose(data.channels[0].id, owner.action());
  owner.credential('replace');
  owner.editSecret('token', 'synthetic', owner.action());
  await owner.save(owner.action());
  assert.match(operations.error(), /settings changed/u);
  assert.equal(owner.draft().expectedRevision, 1);
  assert.deepEqual(owner.secrets(), {});
  assert.equal(count, 1);
});

test('unmounted pages reject late observations and clear secrets', async (t) => {
  const read = deferred();
  const { owner, host } = await setup(t);
  host.queryChannels = () => read.promise;
  const loading = owner.refresh();
  for (const cleanup of cleanups.splice(0)) cleanup();
  read.resolve({ ...fixture(), channels: [] });
  await loading;
  assert.equal(owner.snapshot().channels.length, providers.length);
  assert.deepEqual(owner.secrets(), {});
  assert.equal(owner.disabled(), true);
});

test('unknown pending settings results block all writes', async (t) => {
  const { owner, operations, writes } = await setup(t);
  owner.chooseProvider('telegram', owner.action());
  operations.pending.set([{ id: 'synthetic-pending' }]);
  owner.edit({ installationId }, owner.action());
  await owner.save(owner.action());
  assert.deepEqual(owner.draft().installationId, []);
  assert.equal(writes.length, 0);
});

test('provider registry drives optional secrets, multiple fields, and public-field validation', () => {
  const data = fixture();
  const slack = {
    id: 'slack',
    label: 'Slack',
    configFields: [],
    secretFields: [field('botToken'), field('appToken')],
  };
  data.providers.push(slack);
  const draft = {
    id: 'synthetic',
    expectedRevision: 0,
    installationId,
    provider: 'slack',
    enabled: true,
    config: {},
    credential: 'replace',
  };
  assert.equal(
    channelValidation(data, draft, { botToken: 'synthetic' }),
    'Enter all required channel credentials.',
  );
  const secrets = {
    botToken: 'synthetic-bot',
    appToken: 'synthetic-app',
    unrelated: 'never-serialized',
  };
  assert.equal(channelValidation(data, draft, secrets), null);
  assert.deepEqual(JSON.parse(channelSecret(slack, secrets)), {
    botToken: 'synthetic-bot',
    appToken: 'synthetic-app',
  });
  assert.equal(
    channelValidation(data, { ...draft, config: { token: 'forbidden-public-secret' } }, secrets),
    'This channel configuration contains unsupported fields.',
  );
  assert.equal(
    channelValidation(data, draft, { ...secrets, appToken: 'synthetic\n' }),
    'Channel credentials cannot contain control characters.',
  );
});

test('optional public fields are omitted when cleared and enabled credential validation stays strict', async (t) => {
  const { owner, data, operations, writes } = await setup(t);
  owner.chooseProvider('wechat', owner.action());
  owner.edit({ installationId }, owner.action());
  owner.editConfig('accountId', 'synthetic', owner.action());
  owner.editConfig('accountId', '', owner.action());
  assert.deepEqual(owner.draft().config, {});
  assert.equal(channelValidation(data, owner.draft(), {}), null);
  owner.edit({ enabled: true }, owner.action());
  await owner.save(owner.action());
  assert.match(operations.error(), /required channel credentials/u);
  assert.equal(writes.length, 0);
  owner.edit({ enabled: false }, owner.action());
  owner.editConfig('accountId', 'invalid\nline', owner.action());
  await owner.save(owner.action());
  assert.match(operations.error(), /single-line/u);
  owner.editConfig('accountId', '界'.repeat(2731), owner.action());
  await owner.save(owner.action());
  assert.match(operations.error(), /8192 bytes/u);
  owner.editConfig('accountId', '', owner.action());
  await owner.save(owner.action());
  assert.deepEqual(writes[0].input.config, {});
  assert.equal(writes[0].secret, null);
});

test('unmount clears an unsent secret and prevents queued edits or writes', async (t) => {
  const { owner, data, writes } = await setup(t);
  owner.choose(data.channels[0].id, owner.action());
  owner.credential('replace');
  owner.editSecret('token', 'synthetic-unsent', owner.action());
  const request = owner.action();
  for (const cleanup of cleanups.splice(0)) cleanup();
  owner.editSecret('token', 'synthetic-late', request);
  await owner.save(request);
  assert.deepEqual(owner.secrets(), {});
  assert.equal(owner.draft(), null);
  assert.equal(writes.length, 0);
});

test('restoring public fields does not produce a save that unnecessarily resets pairing', async (t) => {
  const { owner, data, writes } = await setup(t);
  owner.choose(data.channels[2].id, owner.action());
  owner.editConfig('appId', '', owner.action());
  assert.equal(owner.dirty(), true);
  owner.editConfig('appId', 'synthetic-app', owner.action());
  assert.equal(owner.dirty(), false);
  await owner.save(owner.action());
  assert.equal(writes.length, 0);
});

test('recovery reads the original channel action rather than replaying credential writes', async (t) => {
  const operation = { id: 'synthetic-original', endpoint: 'settings', method: 'channelSave' };
  let pending = [];
  const recovered = [];
  const { owner, data, host, operations, writes } = await setup(t, {
    pendingSettings: async () => pending,
    recoverSetting: async (id) => {
      recovered.push(id);
      pending = [];
      return receipt({ kind: 'applied', revision: 2 }).reply;
    },
  });
  owner.choose(data.channels[0].id, owner.action());
  owner.credential('replace');
  owner.editSecret('token', 'synthetic-localhost-secret', owner.action());
  host.settingsMutation = async () => {
    pending = [operation];
    throw Error('Synthetic transport interrupted');
  };
  await owner.save(owner.action());
  assert.equal(owner.disabled(), true);
  assert.deepEqual(owner.secrets(), {});
  assert.match(operations.error(), /transport interrupted/u);
  await owner.recover();
  assert.deepEqual(recovered, ['synthetic-original']);
  assert.equal(owner.disabled(), false);
  assert.equal(owner.draft(), null);
  assert.equal(writes.length, 0);
});

test('a rejected recovered channel action preserves the unsaved draft', async (t) => {
  let pending = [];
  const { owner, data, operations } = await setup(t, {
    pendingSettings: async () => pending,
    recoverSetting: async () => {
      pending = [];
      return receipt({ kind: 'conflict' }).reply;
    },
  });
  owner.choose(data.channels[0].id, owner.action());
  owner.edit({ enabled: false }, owner.action());
  pending = [{ id: 'synthetic-conflict', endpoint: 'settings', method: 'channelSave' }];
  await owner.recover();
  assert.equal(owner.draft().enabled, false);
  assert.equal(owner.draft().expectedRevision, 1);
  assert.match(operations.error(), /rejected/u);
});

test('recovering a QR start cancels its original enrollment without starting a replacement', async (t) => {
  let pending = [{ id: 'synthetic-start', endpoint: 'settings', method: 'channelQrStart' }];
  const writes = [];
  const { owner, operations } = await setup(t, {
    pendingSettings: async () => pending,
    recoverSetting: async (id) => {
      assert.equal(id, 'synthetic-start');
      pending = [];
      return receipt({ kind: 'started', enrollmentId: 'synthetic-enrollment' }).reply;
    },
    settingsMutation: async (endpoint, method, input, secret) => {
      writes.push({ endpoint, method, input, secret });
      return receipt({ kind: 'cancelled' });
    },
  });
  await owner.recover();
  assert.deepEqual(writes, [
    {
      endpoint: 'settings',
      method: 'channelQrCancel',
      input: { enrollmentId: 'synthetic-enrollment' },
      secret: null,
    },
  ]);
  assert.equal(operations.error(), '');
  assert.equal(owner.disabled(), false);
});

test('QR cancellation recovery accepts a confirmation race and refreshes credential status', async (t) => {
  let pending = [{ id: 'synthetic-cancel', endpoint: 'settings', method: 'channelQrCancel' }];
  const { owner, operations, reads, writes } = await setup(t, {
    pendingSettings: async () => pending,
    recoverSetting: async () => {
      pending = [];
      return receipt({ kind: 'confirmed' }).reply;
    },
  });
  await owner.recover();
  assert.equal(operations.error(), '');
  assert.equal(reads.length, 2);
  assert.equal(writes.length, 0);
});

test('connection-test recovery refreshes the saved account without testing again or approving an owner', async (t) => {
  let pending = [{ id: 'synthetic-probe', endpoint: 'settings', method: 'channelTestConnection' }];
  const { owner, data, writes, reads, operations } = await setup(t, {
    pendingSettings: async () => pending,
    recoverSetting: async (id) => {
      assert.equal(id, 'synthetic-probe');
      pending = [];
      return receipt({
        kind: 'tested',
        id: fixture().channels[0].id,
        revision: 1,
        outcome: { kind: 'verified', proof: 'telegram_bot_identity' },
      }).reply;
    },
  });
  await owner.recover();
  assert.equal(operations.error(), '');
  assert.equal(owner.disabled(), false);
  assert.equal(reads.length, 2);
  assert.equal(writes.length, 0);
  assert.equal(data.channels[0].pairings[0].approved, false);
});

test('failed QR recovery cancellation remains pending rather than replaying enrollment', async (t) => {
  let pending = [{ id: 'synthetic-start', endpoint: 'settings', method: 'channelQrStart' }];
  const { owner, operations } = await setup(t, {
    pendingSettings: async () => pending,
    recoverSetting: async () =>
      receipt({ kind: 'started', enrollmentId: 'synthetic-enrollment' }).reply,
    settingsMutation: async (_endpoint, method) => {
      assert.equal(method, 'channelQrCancel');
      pending = [{ id: 'synthetic-cancel', endpoint: 'settings', method: 'channelQrCancel' }];
      throw Error('Synthetic cancellation interrupted');
    },
  });
  await owner.recover();
  assert.match(operations.error(), /cancellation interrupted/u);
  assert.equal(owner.disabled(), true);
  assert.equal(operations.pending()[0].method, 'channelQrCancel');
});

test('personal accounts save without Cloud secrets and cannot manually replace device auth', async (t) => {
  const { owner, writes, operations, data } = await setup(t);
  owner.chooseProvider('whatsapp_personal', owner.action());
  owner.edit({ installationId }, owner.action());
  const id = owner.draft().id;
  owner.credential('replace');
  await owner.save(owner.action());
  assert.equal(
    operations.error(),
    'Link this WhatsApp account using a QR code instead of entering credentials.',
  );
  assert.equal(writes.length, 0);
  owner.credential('keep');
  await owner.save(owner.action());
  assert.equal(writes[0].input.provider, 'whatsapp_personal');
  assert.deepEqual(writes[0].input.config, {});
  assert.equal(writes[0].secret, null);
  assert.equal(data.channels.find((account) => account.id === id).credentialConfigured, false);
  owner.choose(id, owner.action());
  owner.credential('delete');
  await owner.save(owner.action());
  assert.equal(writes[1].input.credential, 'delete');
  assert.equal(writes[1].secret, null);
});

test('Cloud still requires its own business configuration and write-only credentials', async (t) => {
  const { owner, writes, operations } = await setup(t);
  owner.chooseProvider('whatsapp', owner.action());
  owner.edit({ installationId, enabled: true }, owner.action());
  await owner.save(owner.action());
  assert.equal(operations.error(), 'Complete the required channel fields.');
  owner.editConfig('phoneNumberId', 'synthetic-business-phone', owner.action());
  await owner.save(owner.action());
  assert.equal(operations.error(), 'Enter all required channel credentials.');
  assert.equal(writes.length, 0);
  owner.editSecret('accessToken', 'synthetic-cloud-access', owner.action());
  owner.editSecret('verifyToken', 'synthetic-cloud-verify', owner.action());
  await owner.save(owner.action());
  assert.equal(writes[0].input.provider, 'whatsapp');
  assert.deepEqual(JSON.parse(writes[0].secret), {
    accessToken: 'synthetic-cloud-access',
    verifyToken: 'synthetic-cloud-verify',
  });
  assert.equal(JSON.stringify(writes[0].input).includes('synthetic-cloud-access'), false);
});

test('personal device instructions and every enrollment state use the selected catalog', () => {
  const directory = new URL('../locales/', import.meta.url);
  const { locales } = JSON.parse(
    readFileSync(new URL('../../../../locales.manifest.json', import.meta.url), 'utf8'),
  );
  const states = [
    'title',
    'start',
    'cancel',
    'hint',
    'save',
    'loading',
    'waiting',
    'scanned',
    'confirmed',
    'expired',
    'cancelled',
    'error',
    'conflict',
    'unknown',
    'companion_required',
  ];
  try {
    for (const { tag: locale, overlay } of locales) {
      const read = (tag) => JSON.parse(readFileSync(new URL(`${tag}.json`, directory), 'utf8'));
      const catalog = { ...(overlay ? read(overlay) : {}), ...read(locale) };
      for (const state of states) {
        globalThis.channelCatalog = undefined;
        const key = enrollmentText(state, 'whatsapp_personal');
        assert.ok(catalog[key], `${locale}: ${key}`);
        globalThis.channelCatalog = catalog;
        assert.equal(enrollmentText(state, 'whatsapp_personal'), catalog[key]);
        if (locale !== 'en') assert.notEqual(catalog[key], key, `${locale}: untranslated ${key}`);
      }
    }
  } finally {
    delete globalThis.channelCatalog;
  }
  assert.equal(enrollmentText('title', 'wechat'), 'WeChat sign-in');
  assert.equal(enrollmentText('idle', 'whatsapp_personal'), '');
});
