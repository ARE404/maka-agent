import { Companion, validateCommand } from './companion.mjs';

export async function* commands(input, maxBytes = 8 * 1024 * 1024 + 65536) {
  let pending = Buffer.alloc(0);
  for await (const chunk of input) {
    pending = Buffer.concat([pending, Buffer.from(chunk)]);
    let newline;
    while ((newline = pending.indexOf(10)) !== -1) {
      if (newline > maxBytes) throw new Error('Command exceeds size limit');
      const line = pending.subarray(0, newline).toString('utf8');
      pending = pending.subarray(newline + 1);
      yield JSON.parse(line);
    }
    if (pending.length > maxBytes) throw new Error('Command exceeds size limit');
  }
  if (pending.length) throw new Error('Truncated command');
}

export function createTransport(baileys, write, close, saveTimeoutMs = 30000) {
  const saves = new Map();
  let serial = 0;
  let queued = 0;
  let actions = Promise.resolve();
  const publish = async (event) => {
    if (event.type !== 'auth') return write(event);
    if (saves.size >= 32) throw new Error('Too many pending auth writes');
    if (Buffer.byteLength(JSON.stringify(event.auth)) > 8 * 1024 * 1024)
      throw new Error('Auth state exceeds limit');
    const id = String(++serial);
    const saved = new Promise((complete, reject) => {
      const timer = setTimeout(() => {
        saves.delete(id);
        reject(new Error('Auth persistence timed out'));
      }, saveTimeoutMs);
      saves.set(id, { complete, reject, timer });
    });
    try {
      await Promise.all([write({ ...event, id }), saved]);
    } finally {
      const pending = saves.get(id);
      if (pending) clearTimeout(pending.timer);
      saves.delete(id);
    }
  };
  const companion = new Companion(baileys, publish, () => {
    for (const pending of saves.values()) {
      clearTimeout(pending.timer);
      pending.reject(new Error('Companion closed before auth was saved'));
    }
    saves.clear();
    close();
  });
  return {
    companion,
    accept(input) {
      const command = validateCommand(input);
      if (command.type === 'auth_saved') {
        const pending = saves.get(command.id);
        if (!pending) throw new Error('Unknown auth acknowledgement');
        clearTimeout(pending.timer);
        saves.delete(command.id);
        pending.complete();
      } else {
        if (++queued > 32) throw new Error('Too many pending commands');
        actions = actions
          .then(() => companion.handle(command))
          .catch(() => companion.stop('protocol_error'))
          .finally(() => {
            queued--;
          });
      }
    },
    async drain() {
      await actions;
      await companion.events;
    },
  };
}
