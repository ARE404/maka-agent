import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import {
  channelNextStep,
  connectionFailures,
  connectionProofs,
  createChannelConnection,
} from '../app/channelConnectionState.ts';

const appRoot = new URL('../app/', import.meta.url);
const fixtures = {
  nsh: 'export const context = value => Object.assign(() => value, {Provider: null}); export const cleanup = () => {}; export const signal = initial => { let value = initial; return Object.assign(() => value, {set: next => { value = next; }}); };',
  'maka/host': 'export const host = {};',
  './locale': 'export const tr = key => key;',
  './text':
    'export class UiError extends Error {} export const createText = () => { let value = ""; return Object.assign(() => value, {set: next => { value = next; }}); }; export const createTransientText = createText; export const errorText = value => value; export const message = value => value;',
  './immutableAsset': 'export const immutableAsset = value => value;',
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
const { createHost } = await import('../app/host.ts');
const { settingsValue, createSettingsOperations } = await import('../app/settingsOperations.ts');
hooks.deregister();

const account = {
  id: 'saved-account',
  revision: 7,
  provider: 'telegram',
  installationId: ['fixture-bot'],
  enabled: false,
  credentialConfigured: true,
  config: {},
  status: 'stopped',
  pairings: [],
};
const tested = (outcome, selected = account) => ({
  kind: 'tested',
  id: selected.id,
  revision: selected.revision,
  outcome,
});
const verified = () => tested({ kind: 'verified', proof: 'telegram_bot_identity' });
const receipt = (value) => ({
  operationId: 'fixture-operation',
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
function setup() {
  const calls = [];
  const views = [];
  const native = {
    async settingsMutation(...args) {
      calls.push(args);
      return receipt(verified());
    },
  };
  const host = createHost(native);
  const transport = {
    test: async (input) => settingsValue((await host.testChannelConnection(input)).reply),
    refresh: async () => {
      calls.push(['refresh']);
    },
    disabled: () => false,
  };
  const controller = createChannelConnection(transport, (view) => views.push(view));
  controller.select(structuredClone(account), host);
  return { controller, transport, native, host, calls, views, last: () => views.at(-1) };
}

test('native bridge tests saved identity/revision without credentials, saves, enablement or pairing', async () => {
  const { controller, calls, last } = setup();
  await controller.test(controller.action());
  assert.deepEqual(calls, [
    ['settings', 'channelTestConnection', { id: account.id, expectedRevision: 7 }],
  ]);
  assert.deepEqual(last(), {
    activity: null,
    result: { kind: 'verified', proof: 'telegram_bot_identity' },
    error: null,
  });
});

test('known proof and failure variants retain their exact limited authority', async () => {
  const { controller, transport, last } = setup();
  const outcomes = [
    ...connectionProofs.map((proof) => ({ kind: 'verified', proof })),
    ...connectionFailures.map((reason) => ({ kind: 'failed', reason })),
    ...['receiver_active', 'no_safe_probe'].map((reason) => ({ kind: 'unsupported', reason })),
  ];
  for (const outcome of outcomes) {
    transport.test = async () => tested(outcome);
    await controller.test(controller.action());
    assert.deepEqual(last().result, outcome);
  }
  for (const kind of ['conflict', 'rejected']) {
    transport.test = async () => ({ kind });
    await controller.test(controller.action());
    assert.deepEqual(last().result, { kind });
  }
});

test('malformed, mismatched and unrecognized results cannot become success', async () => {
  const { controller, transport, last } = setup();
  for (const value of [
    null,
    {},
    { kind: 'applied' },
    { kind: 'verified', proof: 'telegram_bot_identity' },
    { ...verified(), id: 'other-account' },
    { ...verified(), revision: 8 },
    { ...verified(), outcome: null },
    tested({ kind: 'verified', proof: 'delivery_works' }),
    tested({ kind: 'failed', reason: 'sensitive server diagnostic' }),
    tested({ kind: 'unsupported', reason: 'unknown' }),
  ]) {
    transport.test = async () => value;
    await controller.test(controller.action());
    assert.deepEqual(last(), { activity: null, result: null, error: 'test' });
  }
});

test('transport and unavailable journal errors are contained without displaying raw diagnostics', async () => {
  const { controller, native, last } = setup();
  native.settingsMutation = async () => {
    throw new Error('secret-like diagnostic');
  };
  await controller.test(controller.action());
  assert.deepEqual(last(), { activity: null, result: null, error: 'test' });
  native.settingsMutation = async () => ({
    operationId: 'pending',
    reply: { receipt: { kind: 'pending' } },
  });
  await controller.test(controller.action());
  assert.equal(last().error, 'test');
});

test('testing is single-flight and refresh cannot race the same saved account', async () => {
  const { controller, transport, calls, last } = setup();
  const pending = deferred();
  transport.test = () => {
    calls.push(['test']);
    return pending.promise;
  };
  const running = controller.test(controller.action());
  assert.equal(last().activity, 'testing');
  await controller.test(controller.action());
  await controller.refresh(controller.action());
  assert.deepEqual(calls, [['test']]);
  pending.resolve(verified());
  await running;
  assert.equal(last().activity, null);
});

for (const change of [
  'account',
  'revision',
  'bot',
  'provider',
  'source',
  'away-and-back',
  'removed',
  'dispose',
]) {
  test(`${change}: late completion and old input actions cannot affect the selection`, async () => {
    const { controller, transport, host, views, calls, last } = setup();
    const pending = deferred();
    const originalAction = controller.action();
    transport.test = () => pending.promise;
    const running = controller.test(originalAction);
    if (change === 'account') controller.select({ ...account, id: 'other-account' }, host);
    if (change === 'revision') controller.select({ ...account, revision: 8 }, host);
    if (change === 'bot') controller.select({ ...account, installationId: ['other-bot'] }, host);
    if (change === 'provider') controller.select({ ...account, provider: 'discord' }, host);
    if (change === 'source') controller.select(account, {});
    if (change === 'away-and-back') {
      controller.select(null, host);
      controller.select(account, host);
    }
    if (change === 'removed') controller.select(null, host);
    if (change === 'dispose') controller.dispose();
    const count = views.length;
    pending.resolve(verified());
    await running;
    await controller.test(originalAction);
    await controller.refresh(originalAction);
    assert.equal(views.length, count);
    assert.deepEqual(calls, []);
    assert.equal(last().result, null);
  });
}

test('late errors cannot replace a new selection result', async () => {
  const { controller, transport, host, last } = setup();
  const old = deferred();
  transport.test = () => old.promise;
  const running = controller.test(controller.action());
  const next = { ...account, id: 'second-account' };
  controller.select(next, host);
  transport.test = async () => tested({ kind: 'unsupported', reason: 'no_safe_probe' }, next);
  await controller.test(controller.action());
  old.reject(new Error('old failure'));
  await running;
  assert.deepEqual(last().result, { kind: 'unsupported', reason: 'no_safe_probe' });
  assert.equal(last().error, null);
});

test('disabled actions and missing accounts cannot test or refresh', async () => {
  const { controller, transport, calls, host } = setup();
  transport.disabled = () => true;
  await controller.test(controller.action());
  await controller.refresh(controller.action());
  transport.disabled = () => false;
  controller.select(null, host);
  await controller.test(controller.action());
  await controller.refresh(controller.action());
  assert.deepEqual(calls, []);
});

test('refresh keeps errors observable and cannot apply after a source switch', async () => {
  const { controller, transport, views, last } = setup();
  transport.refresh = async () => {
    throw new Error('offline');
  };
  await controller.refresh(controller.action());
  assert.equal(last().error, 'refresh');
  const pending = deferred();
  transport.refresh = () => pending.promise;
  const running = controller.refresh(controller.action());
  controller.select(account, {});
  const count = views.length;
  pending.reject(new Error('late refresh failure'));
  await running;
  assert.equal(views.length, count);
  assert.equal(last().error, null);
});

test('next step separates credentials, explicit enablement, receiver readiness and sender approval', () => {
  assert.equal(channelNextStep(account), 'enable');
  assert.equal(channelNextStep({ ...account, credentialConfigured: false }), 'credentials');
  assert.equal(channelNextStep({ ...account, enabled: true, status: 'starting' }), 'wait');
  assert.equal(channelNextStep({ ...account, enabled: true, status: 'reconnecting' }), 'wait');
  assert.equal(channelNextStep({ ...account, enabled: true, status: 'running' }), 'send');
  assert.equal(
    channelNextStep({ ...account, enabled: true, status: 'storage_unavailable' }),
    'repair',
  );
  const pairing = { conversationId: 'this-conversation', senderId: 'this-sender', approved: false };
  assert.equal(channelNextStep({ ...account, pairings: [pairing] }), 'approve');
  assert.equal(
    channelNextStep({ ...account, pairings: [{ ...pairing, approved: true }] }),
    'enable',
  );
  assert.deepEqual(account.pairings, []);
});

test('pending connection tests recover their receipt without retesting or changing channels', async () => {
  const operation = { id: 'pending-probe', endpoint: 'settings', method: 'channelTestConnection' };
  const recovered = [];
  const handled = [];
  let pending = [operation];
  const operations = createSettingsOperations({
    pendingSettings: async () => pending,
    recoverSetting: async (id) => {
      recovered.push(id);
      pending = [];
      return receipt(verified()).reply;
    },
  });
  await operations.recover((original, value) => handled.push([original, value]));
  assert.deepEqual(recovered, ['pending-probe']);
  assert.deepEqual(handled, [[operation, verified()]]);
  assert.equal(operations.error(), '');
  assert.deepEqual(operations.pending(), []);
});

test('conflicted connection recovery reports failure rather than accepting stale proof', async () => {
  const operation = { id: 'pending-probe', endpoint: 'settings', method: 'channelTestConnection' };
  const handled = [];
  let pending = [operation];
  const operations = createSettingsOperations({
    pendingSettings: async () => pending,
    recoverSetting: async () => {
      pending = [];
      return receipt({ kind: 'conflict' }).reply;
    },
  });
  await operations.recover((original, value) => handled.push([original, value]));
  assert.deepEqual(handled, []);
  assert.ok(operations.error() instanceof Error);
});
