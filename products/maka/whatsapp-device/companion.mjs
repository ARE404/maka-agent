import { createAuth } from './auth.mjs';

const logger = {
  level: 'silent',
  trace() {},
  debug() {},
  info() {},
  warn() {},
  error() {},
  fatal() {},
  child() {
    return this;
  },
};
const MAX_PENDING = 256;
const MAX_REPLIES = 512;

function textField(value, name, max = 512) {
  if (
    typeof value !== 'string' ||
    !value.length ||
    Buffer.byteLength(value) > max ||
    (max === 512 && /[\u0000-\u001f\u007f]/u.test(value))
  )
    throw new Error(`Invalid ${name}`);
  return value;
}

export function validateCommand(command) {
  if (!command || typeof command !== 'object' || Array.isArray(command))
    throw new Error('Invalid command');
  switch (command.type) {
    case 'start':
      if (!Object.hasOwn(command, 'auth')) throw new Error('Missing auth');
      break;
    case 'send':
      textField(command.id, 'send id');
      textField(command.chatId, 'chatId');
      textField(command.text, 'text', 65536);
      if (command.replyTo != null) textField(command.replyTo, 'replyTo');
      break;
    case 'ack':
    case 'auth_saved':
      textField(command.id, 'ack id');
      break;
    default:
      throw new Error('Unknown command type');
  }
  return command;
}

export class Companion {
  constructor(baileys, publish, closed = () => {}) {
    this.baileys = baileys;
    this.publish = publish;
    this.closed = closed;
    this.state = 'idle';
    this.pending = new Map();
    this.replies = new Map();
    this.events = Promise.resolve();
    this.queuedEvents = 0;
    this.restarts = 0;
  }

  queue(action) {
    if (this.state === 'closed') return;
    if (++this.queuedEvents > 64) {
      this.events = this.events.then(() => this.stop('protocol_error'));
      this.socket?.ev.removeAllListeners();
      return;
    }
    this.events = this.events
      .then(action)
      .catch(() => this.stop('protocol_error'))
      .finally(() => {
        this.queuedEvents--;
      });
  }

  connect() {
    const socket = this.baileys.default({
      auth: this.auth.state,
      logger,
      browser: ['Maka', 'Desktop', '0.3.0'],
      syncFullHistory: false,
      markOnlineOnConnect: false,
      connectTimeoutMs: 30000,
      getMessage: async (key) => this.replies.get(key.id)?.message,
    });
    this.socket = socket;
    socket.ev.on('creds.update', (update) =>
      this.queue(async () => {
        if (this.state !== 'closed' && this.socket === socket) await this.auth.update(update);
      }),
    );
    socket.ev.on('connection.update', (update) =>
      this.queue(async () => {
        if (this.state === 'closed' || this.socket !== socket) return;
        if (update.qr) await this.publish({ type: 'qr', value: update.qr });
        if (update.connection === 'open') {
          const accountId = textField(socket.user?.id, 'account identity');
          await this.auth.save();
          this.state = 'open';
          await this.publish({ type: 'open', accountId });
        } else if (update.connection === 'close') {
          const code = update.lastDisconnect?.error?.output?.statusCode;
          if (code === this.baileys.DisconnectReason.restartRequired && this.restarts++ < 3) {
            this.state = 'connecting';
            socket.ev.removeAllListeners();
            await this.auth.save();
            this.connect();
          } else {
            await this.stop(
              code === this.baileys.DisconnectReason.loggedOut ? 'logged_out' : 'transport_closed',
            );
          }
        }
      }),
    );
    socket.ev.on('messages.upsert', (event) =>
      this.queue(async () => {
        if (this.state !== 'open' || this.socket !== socket || event.type !== 'notify') return;
        for (const incoming of event.messages) {
          const key = incoming.key;
          if (
            !key?.id ||
            !key.remoteJid ||
            key.fromMe ||
            key.remoteJid.endsWith('@broadcast') ||
            key.remoteJid.endsWith('@newsletter')
          )
            continue;
          const message = this.baileys.normalizeMessageContent(incoming.message);
          const text =
            message?.conversation ||
            message?.extendedTextMessage?.text ||
            message?.imageMessage?.caption ||
            message?.videoMessage?.caption;
          if (!text) continue;
          const cached = this.replies.get(key.id);
          if (cached) {
            if (cached.key.remoteJid !== key.remoteJid)
              throw new Error('Ambiguous incoming message ID');
            continue;
          }
          if (this.pending.size >= MAX_PENDING) throw new Error('Too many unacknowledged messages');
          textField(key.id, 'message id');
          textField(key.remoteJid, 'chat id');
          textField(key.participant || key.remoteJid, 'sender id');
          textField(text, 'message text', 65536);
          const quoted = { key, message: { conversation: text } };
          this.pending.set(key.id, key);
          this.replies.set(key.id, quoted);
          while (this.replies.size > MAX_REPLIES) {
            const removable = [...this.replies.keys()].find((id) => !this.pending.has(id));
            if (!removable) throw new Error('Reply cache full');
            this.replies.delete(removable);
          }
          await this.publish({
            type: 'message',
            id: key.id,
            chatId: key.remoteJid,
            senderId: key.participant || key.remoteJid,
            text,
          });
        }
      }),
    );
  }

  async handle(input) {
    const command = validateCommand(input);
    if (command.type === 'start') {
      if (this.state !== 'idle') throw new Error('Companion already started');
      this.auth = createAuth(command.auth, this.baileys, this.publish);
      this.state = 'connecting';
      this.connect();
      return;
    }
    if (this.state !== 'open') throw new Error('WhatsApp is not connected');
    if (command.type === 'ack') {
      const key = this.pending.get(command.id);
      if (!key) return;
      await this.socket.readMessages([key]);
      this.pending.delete(command.id);
    } else {
      const quoted = command.replyTo == null ? undefined : this.replies.get(command.replyTo);
      if (command.replyTo != null && (!quoted || quoted.key.remoteJid !== command.chatId)) {
        throw new Error('Reply target is unavailable for this chat');
      }
      const socket = this.socket;
      const sent = await socket.sendMessage(
        command.chatId,
        { text: command.text },
        quoted ? { quoted } : {},
      );
      if (this.state !== 'open' || this.socket !== socket)
        throw new Error('WhatsApp disconnected during send');
      if (!sent?.key?.id) throw new Error('WhatsApp did not confirm sending');
      await this.publish({ type: 'sent', id: command.id });
    }
  }

  async stop(reason = 'stopped') {
    if (this.state === 'closed') return;
    this.state = 'closed';
    this.socket?.ev.removeAllListeners();
    this.socket?.end(new Error('Companion stopped'));
    this.pending.clear();
    this.replies.clear();
    try {
      await this.publish({ type: 'closed', reason });
    } finally {
      this.closed();
    }
  }
}
