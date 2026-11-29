import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { Readable } from 'node:stream';
import test from 'node:test';
import { createAuth } from '../auth.mjs';
import { Companion, validateCommand } from '../companion.mjs';
import { commands, createTransport } from '../transport.mjs';

function fixture() {
  const sockets = [];
  const output = [];
  const baileys = {
    BufferJSON: {
      replacer: (_key, value) =>
        value?.type === 'Buffer'
          ? { type: 'Buffer', data: Buffer.from(value.data).toString('base64') }
          : value,
      reviver: (_key, value) =>
        value?.type === 'Buffer' ? Buffer.from(value.data, 'base64') : value,
    },
    initAuthCreds: () => ({ noiseKey: { private: Buffer.from('secret') }, registered: false }),
    proto: {
      Message: { AppStateSyncKeyData: { fromObject: (value) => ({ ...value, decoded: true }) } },
    },
    DisconnectReason: { restartRequired: 515, loggedOut: 401 },
    normalizeMessageContent: (message) => message?.ephemeralMessage?.message ?? message,
    default(options) {
      const socket = {
        options,
        ev: new EventEmitter(),
        user: { id: '123:4@s.whatsapp.net' },
        reads: [],
        sends: [],
        ended: false,
        end() {
          this.ended = true;
        },
        async readMessages(keys) {
          this.reads.push(keys);
        },
        async sendMessage(...args) {
          this.sends.push(args);
          return { key: { id: 'server-id' } };
        },
      };
      sockets.push(socket);
      return socket;
    },
  };
  const companion = new Companion(baileys, async (event) => {
    output.push(structuredClone(event));
  });
  return { companion, baileys, sockets, output };
}

async function opened() {
  const value = fixture();
  await value.companion.handle({ type: 'start', auth: null });
  value.sockets[0].ev.emit('connection.update', { connection: 'open' });
  await value.companion.events;
  return value;
}

function inbound(id = 'inbound', chat = 'group@g.us') {
  return {
    key: { id, remoteJid: chat, participant: 'sender@s.whatsapp.net' },
    message: { conversation: 'hello' },
  };
}

test('auth snapshots preserve buffers, key deletion and app-state protobuf restoration', async () => {
  const { baileys, output } = fixture();
  const auth = createAuth(null, baileys, async (event) => output.push(event));
  await auth.state.keys.set({
    session: { device: Buffer.from([1, 2, 255]) },
    'app-state-sync-key': { key: { keyData: Buffer.from('key') } },
  });
  await auth.update({ registered: true });
  const restored = createAuth(output.at(-1).auth, baileys, async () => {});
  assert.deepEqual(restored.state.creds.noiseKey.private, Buffer.from('secret'));
  assert.deepEqual(
    (await restored.state.keys.get('session', ['device'])).device,
    Buffer.from([1, 2, 255]),
  );
  assert.equal((await restored.state.keys.get('app-state-sync-key', ['key'])).key.decoded, true);
  await auth.state.keys.set({ session: { device: null } });
  assert.equal(output.at(-1).auth.keys.session, undefined);
  assert.throws(
    () => createAuth({ version: 2, creds: {}, keys: {} }, baileys, () => {}),
    /Unsupported/,
  );
  assert.throws(
    () => createAuth({ version: 1, creds: {}, keys: { session: [] } }, baileys, () => {}),
    /category/,
  );
});

test('QR rotation and restartRequired reuse auth; post-open credentials still persist', async () => {
  const { companion, sockets, output } = fixture();
  await companion.handle({ type: 'start', auth: null });
  const socket = sockets[0];
  socket.ev.emit('connection.update', { qr: 'one' });
  socket.ev.emit('connection.update', { qr: 'two' });
  socket.ev.emit('creds.update', { registered: true });
  socket.ev.emit('connection.update', {
    connection: 'close',
    lastDisconnect: { error: { output: { statusCode: 515 } } },
  });
  await companion.events;
  assert.deepEqual(
    output.filter((event) => event.type === 'qr').map((event) => event.value),
    ['one', 'two'],
  );
  assert.equal(sockets.length, 2);
  assert.equal(sockets[1].options.auth.creds.registered, true);
  sockets[1].ev.emit('connection.update', { connection: 'open' });
  sockets[1].ev.emit('creds.update', { nextPreKeyId: 42 });
  await companion.events;
  assert.equal(output.at(-1).auth.creds.nextPreKeyId, 42);
  assert.equal(output.find((event) => event.type === 'open').accountId, socket.user.id);
  await companion.stop();
});

test('filters history, own, broadcast, empty; unwraps captions and quotes after ack', async () => {
  const { companion, sockets, output } = await opened();
  const socket = sockets[0];
  socket.ev.emit('messages.upsert', { type: 'append', messages: [inbound('history')] });
  const own = inbound('own');
  own.key.fromMe = true;
  const caption = inbound();
  caption.message = { ephemeralMessage: { message: { imageMessage: { caption: 'caption' } } } };
  socket.ev.emit('messages.upsert', {
    type: 'notify',
    messages: [
      own,
      inbound('status', 'status@broadcast'),
      { ...inbound('empty'), message: {} },
      caption,
      caption,
    ],
  });
  await companion.events;
  assert.deepEqual(
    output.filter((event) => event.type === 'message'),
    [
      {
        type: 'message',
        id: 'inbound',
        chatId: 'group@g.us',
        senderId: 'sender@s.whatsapp.net',
        text: 'caption',
      },
    ],
  );
  assert.equal(socket.reads.length, 0);
  await companion.handle({ type: 'ack', id: 'inbound' });
  await companion.handle({ type: 'ack', id: 'inbound' });
  assert.deepEqual(socket.reads, [[caption.key]]);
  await companion.handle({
    type: 'send',
    id: 'request',
    chatId: 'group@g.us',
    text: 'reply',
    replyTo: 'inbound',
  });
  assert.equal(socket.sends[0][2].quoted.key.participant, 'sender@s.whatsapp.net');
  assert.equal(socket.sends[0][2].quoted.message.conversation, 'caption');
  assert.deepEqual(output.at(-1), { type: 'sent', id: 'request' });
  await assert.rejects(
    companion.handle({
      type: 'send',
      id: 'wrong',
      chatId: 'different@g.us',
      text: 'reply',
      replyTo: 'inbound',
    }),
    /unavailable/,
  );
  assert.equal(socket.sends.length, 1);
  await companion.stop();
});

test('failed send never emits sent and close during a send cannot acknowledge success', async () => {
  const { companion, sockets, output } = await opened();
  sockets[0].sendMessage = async () => {
    throw new Error('failed');
  };
  await assert.rejects(
    companion.handle({ type: 'send', id: 'request', chatId: 'chat@s.whatsapp.net', text: 'hello' }),
    /failed/,
  );
  sockets[0].sendMessage = async () => {
    await companion.stop();
    return { key: { id: 'late' } };
  };
  await assert.rejects(
    companion.handle({ type: 'send', id: 'late', chatId: 'chat@s.whatsapp.net', text: 'hello' }),
    /disconnected/,
  );
  assert.equal(
    output.some((event) => event.type === 'sent'),
    false,
  );
});

test('logged out is terminal and stale socket events cannot reopen the device', async () => {
  const { companion, sockets, output } = await opened();
  sockets[0].ev.emit('connection.update', {
    connection: 'close',
    lastDisconnect: { error: { output: { statusCode: 401 } } },
  });
  await companion.events;
  sockets[0].ev.emit('connection.update', { connection: 'open' });
  assert.deepEqual(output.at(-1), { type: 'closed', reason: 'logged_out' });
  assert.equal(sockets[0].ended, true);
  assert.equal(sockets.length, 1);
});

test('backpressure closes instead of growing unacknowledged messages without bound', async () => {
  const { companion, sockets, output } = await opened();
  sockets[0].ev.emit('messages.upsert', {
    type: 'notify',
    messages: Array.from({ length: 257 }, (_, index) => inbound(String(index))),
  });
  await companion.events;
  assert.equal(output.filter((event) => event.type === 'message').length, 256);
  assert.deepEqual(output.at(-1), { type: 'closed', reason: 'protocol_error' });
  assert.equal(companion.pending.size, 0);
});

test('durable auth acknowledgements are read while send awaits a signal-key write', async () => {
  const { baileys, sockets, output } = fixture();
  let saved;
  let pendingSave;
  const saveObserved = () =>
    new Promise((complete) => {
      saved = complete;
    });
  let observed = saveObserved();
  const transport = createTransport(
    baileys,
    async (event) => {
      output.push(event);
      if (event.type === 'auth') {
        pendingSave = event;
        saved();
      }
    },
    () => {},
  );
  transport.accept({ type: 'start', auth: null });
  await transport.drain();
  sockets[0].ev.emit('connection.update', { connection: 'open' });
  await observed;
  assert.equal(
    output.some((event) => event.type === 'open'),
    false,
  );
  transport.accept({ type: 'auth_saved', id: pendingSave.id });
  await transport.drain();
  sockets[0].sendMessage = async () => {
    await sockets[0].options.auth.keys.set({ session: { key: Buffer.from('updated') } });
    return { key: { id: 'server' } };
  };
  observed = saveObserved();
  transport.accept({ type: 'send', id: 'request', chatId: 'chat@s.whatsapp.net', text: 'reply' });
  await observed;
  assert.equal(
    output.some((event) => event.type === 'sent'),
    false,
  );
  transport.accept({ type: 'auth_saved', id: pendingSave.id });
  await transport.drain();
  assert.deepEqual(output.at(-1), { type: 'sent', id: 'request' });
  assert.throws(() => transport.accept({ type: 'auth_saved', id: 'unknown' }), /Unknown/);
  await transport.companion.stop();
});

test('persistence timeout closes without declaring the device open', async () => {
  const { baileys, sockets, output } = fixture();
  const transport = createTransport(
    baileys,
    async (event) => output.push(event),
    () => {},
    1,
  );
  transport.accept({ type: 'start', auth: null });
  await transport.drain();
  sockets[0].ev.emit('connection.update', { connection: 'open' });
  await transport.drain();
  assert.equal(
    output.some((event) => event.type === 'open'),
    false,
  );
  assert.deepEqual(output.at(-1), { type: 'closed', reason: 'protocol_error' });
});

test('NDJSON supports chunked UTF-8 and rejects oversize, truncated and malformed frames', async () => {
  const frame = Buffer.from('{"type":"send","text":"你好"}\n');
  const result = [];
  for await (const command of commands(Readable.from([frame.subarray(0, 25), frame.subarray(25)])))
    result.push(command);
  assert.equal(result[0].text, '你好');
  for (const [bytes, pattern] of [
    ['12345', /size limit/],
    ['{}', /Truncated/],
    ['no\n', /JSON/],
  ]) {
    await assert.rejects(async () => {
      for await (const _command of commands(Readable.from([bytes]), 4)) {
      }
    }, pattern);
  }
  assert.throws(
    () => validateCommand({ type: 'send', id: 'x\n', chatId: 'chat', text: 'x' }),
    /Invalid/,
  );
  assert.throws(
    () => validateCommand({ type: 'send', id: 'x', chatId: 'chat', text: '你'.repeat(30000) }),
    /Invalid/,
  );
});
