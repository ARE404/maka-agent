function record(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

export function createAuth(saved, baileys, publish) {
  if (
    saved !== null &&
    (!record(saved) || saved.version !== 1 || !record(saved.creds) || !record(saved.keys))
  ) {
    throw new Error('Unsupported WhatsApp auth state');
  }
  const decoded =
    saved === null ? null : JSON.parse(JSON.stringify(saved), baileys.BufferJSON.reviver);
  const creds = decoded?.creds ?? baileys.initAuthCreds();
  const keys = new Map(
    Object.entries(decoded?.keys ?? {}).map(([category, values]) => {
      if (!record(values)) throw new Error('Invalid WhatsApp signal key category');
      return [category, new Map(Object.entries(values))];
    }),
  );
  const snapshot = () =>
    JSON.parse(
      JSON.stringify(
        {
          version: 1,
          creds,
          keys: Object.fromEntries(
            [...keys].map(([category, values]) => [category, Object.fromEntries(values)]),
          ),
        },
        baileys.BufferJSON.replacer,
      ),
    );
  const save = () => publish({ type: 'auth', auth: snapshot() });
  return {
    state: {
      creds,
      keys: {
        async get(category, ids) {
          return Object.fromEntries(
            ids.map((id) => {
              let value = keys.get(category)?.get(id);
              if (value && category === 'app-state-sync-key') {
                value = baileys.proto.Message.AppStateSyncKeyData.fromObject(value);
              }
              return [id, value];
            }),
          );
        },
        async set(update) {
          for (const [category, values] of Object.entries(update)) {
            let bucket = keys.get(category);
            if (!bucket) keys.set(category, (bucket = new Map()));
            for (const [id, value] of Object.entries(values)) {
              if (value == null) bucket.delete(id);
              else bucket.set(id, value);
            }
            if (bucket.size === 0) keys.delete(category);
          }
          await save();
        },
      },
    },
    async update(update) {
      Object.assign(creds, update);
      await save();
    },
    save,
    snapshot,
  };
}
