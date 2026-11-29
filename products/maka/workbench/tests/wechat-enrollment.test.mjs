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
import nodeTest from 'node:test';
import { createWechatEnrollment } from '../app/wechatEnrollmentState.ts';

for (const provider of ['wechat', 'wechat_bridge', 'whatsapp_personal']) {
  const test = (name, run) => nodeTest(`${provider}: ${name}`, run);
  const channel = { id: 'fixture-channel', revision: 1, provider, enabled: false };
  const image = 'data:image/png;base64,c3ludGhldGlj';
  const deferred = () => {
    let resolve;
    let reject;
    const promise = new Promise((done, fail) => {
      resolve = done;
      reject = fail;
    });
    return { promise, resolve, reject };
  };

  function fixture(statuses) {
    const calls = [];
    const views = [];
    const startable = [];
    const timers = new Map();
    let time = 100;
    let confirmed = 0;
    const transport = {
      async mutate(method, input) {
        calls.push({ method, input });
        return method === 'channelQrStart'
          ? { kind: 'started', enrollmentId: 'fixture-session' }
          : { kind: 'cancelled' };
      },
      async status() {
        return statuses.shift();
      },
    };
    const clock = {
      now: () => time,
      later: (callback, delay) => {
        const key = { delay };
        timers.set(key, callback);
        return key;
      },
      clear: (key) => timers.delete(key),
    };
    const owner = createWechatEnrollment(
      transport,
      (view) => {
        views.push(view);
        startable.push(owner.canStart());
      },
      () => {
        confirmed += 1;
      },
      clock,
    );
    owner.select(channel);
    return {
      owner,
      transport,
      calls,
      views,
      startable,
      timers,
      confirmed: () => confirmed,
      setTime: (next) => {
        time = next;
      },
      async tick() {
        const [key, callback] = [...timers.entries()].sort(
          ([left], [right]) => left.delay - right.delay,
        )[0];
        timers.delete(key);
        callback();
        await new Promise(setImmediate);
      },
    };
  }

  test('QR flow polls serially, clears image on completion, and never submits credential', async () => {
    const flow = fixture([
      { state: 'waiting', image, expiresAt: 5000 },
      { state: 'scanned', image, expiresAt: 5000 },
      { state: 'confirmed', image: null, expiresAt: 5000 },
    ]);
    await flow.owner.start();
    assert.equal(flow.views.at(-1).image, image);
    assert.equal(flow.timers.size, 2);
    await flow.tick();
    assert.equal(flow.views.at(-1).state, 'scanned');
    await flow.tick();
    assert.equal(flow.views.at(-1).state, 'confirmed');
    assert.equal(flow.views.at(-1).image, null);
    assert.equal(flow.confirmed(), 1);
    assert.equal(flow.timers.size, 0);
    assert.deepEqual(flow.calls, [
      {
        method: 'channelQrStart',
        input: { id: channel.id, expectedRevision: 1 },
      },
    ]);
  });

  test('late start after selection change is cancelled instead of displayed', async () => {
    const flow = fixture([]);
    const pending = deferred();
    flow.transport.mutate = async (method, input) => {
      flow.calls.push({ method, input });
      return method === 'channelQrStart' ? pending.promise : { kind: 'cancelled' };
    };
    const start = flow.owner.start();
    flow.owner.select({ ...channel, id: 'another-channel' });
    pending.resolve({ kind: 'started', enrollmentId: 'late-session' });
    await start;
    assert.equal(flow.views.at(-1).state, 'idle');
    assert.deepEqual(flow.calls.at(-1), {
      method: 'channelQrCancel',
      input: { enrollmentId: 'late-session' },
    });
  });

  test('cancel prevents a late status response from resurrecting QR', async () => {
    const flow = fixture([]);
    const pending = deferred();
    flow.transport.status = () => pending.promise;
    const start = flow.owner.start();
    await new Promise(setImmediate);
    await flow.owner.cancel();
    pending.resolve({ state: 'waiting', image, expiresAt: 5000 });
    await start;
    assert.equal(flow.views.at(-1).state, 'cancelled');
    assert.equal(flow.views.at(-1).image, null);
    assert.equal(flow.timers.size, 0);
  });

  test('expiry clears QR and cancels Host session', async () => {
    const flow = fixture([{ state: 'waiting', image, expiresAt: 99 }]);
    await flow.owner.start();
    assert.equal(flow.views.at(-1).state, 'expired');
    assert.equal(flow.views.at(-1).image, null);
    assert.equal(flow.calls.at(-1).method, 'channelQrCancel');
  });

  test('native image never fetches a provider-controlled external image', async () => {
    const flow = fixture([
      {
        state: 'waiting',
        image: 'https://images.invalid/qr.png',
        expiresAt: 5000,
      },
    ]);
    await flow.owner.start();
    assert.equal(flow.views.at(-1).state, 'error');
    assert.equal(flow.views.at(-1).image, null);
    flow.owner.dispose();
  });

  test('expiry hides QR even when the status request is stalled', async () => {
    const flow = fixture([{ state: 'waiting', image, expiresAt: 5000 }]);
    await flow.owner.start();
    const pending = deferred();
    flow.transport.status = () => pending.promise;
    await flow.tick();
    flow.setTime(5000);
    await flow.tick();
    assert.equal(flow.views.at(-1).state, 'expired');
    assert.equal(flow.views.at(-1).image, null);
    pending.resolve({ state: 'waiting', image, expiresAt: 5000 });
    await new Promise(setImmediate);
    assert.equal(flow.views.at(-1).state, 'expired');
    assert.equal(flow.timers.size, 0);
  });

  test('cancellation racing with durable confirmation reports confirmed', async () => {
    const flow = fixture([{ state: 'waiting', image, expiresAt: 5000 }]);
    await flow.owner.start();
    flow.transport.mutate = async () => ({ kind: 'confirmed' });
    await flow.owner.cancel();
    assert.equal(flow.views.at(-1).state, 'confirmed');
    assert.equal(flow.confirmed(), 1);
  });

  test('dispose cancels active enrollment and removes scheduled polls', async () => {
    const flow = fixture([{ state: 'waiting', image, expiresAt: 5000 }]);
    await flow.owner.start();
    const count = flow.views.length;
    flow.owner.dispose();
    await new Promise(setImmediate);
    assert.equal(flow.timers.size, 0);
    assert.equal(flow.views.length, count);
    assert.equal(flow.calls.at(-1).method, 'channelQrCancel');
  });

  test('uncertain vault write clears QR without claiming confirmation', async () => {
    const flow = fixture([{ state: 'unknown', image, expiresAt: 5000 }]);
    await flow.owner.start();
    assert.equal(flow.views.at(-1).state, 'unknown');
    assert.equal(flow.views.at(-1).image, null);
    assert.equal(flow.confirmed(), 0);
    assert.equal(flow.timers.size, 0);
  });

  test('old cleanup failure cannot replace the next enrollment view', async () => {
    const flow = fixture([
      { state: 'waiting', image, expiresAt: 5000 },
      { state: 'scanned', image, expiresAt: 5000 },
    ]);
    await flow.owner.start();
    const cleanup = deferred();
    const mutate = flow.transport.mutate;
    flow.transport.mutate = (method, input) =>
      method === 'channelQrCancel' ? cleanup.promise : mutate(method, input);
    flow.owner.select({ ...channel, id: 'next-channel' });
    await flow.owner.start();
    cleanup.reject(new Error('old cancellation failed'));
    await new Promise(setImmediate);
    assert.equal(flow.views.at(-1).state, 'scanned');
    assert.equal(flow.views.at(-1).image, image);
    flow.owner.dispose();
  });

  test('Cloud accounts never start QR enrollment', async () => {
    const flow = fixture([]);
    flow.owner.select({ ...channel, provider: 'whatsapp' });
    assert.equal(flow.owner.canStart(), false);
    await flow.owner.start();
    assert.deepEqual(flow.calls, []);
  });

  test('QR rotation updates only the current session and keeps its deadline', async () => {
    const rotated = 'data:image/png;base64,cm90YXRlZA==';
    const flow = fixture([
      { state: 'waiting', image, expiresAt: 5000 },
      { state: 'waiting', image: rotated, expiresAt: 5000 },
    ]);
    await flow.owner.start();
    await flow.tick();
    assert.equal(flow.views.at(-1).image, rotated);
    assert.equal(flow.calls.length, 1);
    flow.owner.dispose();
  });

  if (provider === 'whatsapp_personal') {
    test('enabled personal accounts require disable and save before linking', async () => {
      const flow = fixture([{ state: 'waiting', image, expiresAt: 5000 }]);
      flow.owner.select({ ...channel, enabled: true });
      await flow.owner.start();
      assert.equal(flow.owner.canStart(), false);
      assert.deepEqual(flow.calls, []);
      flow.owner.select({ ...channel, revision: 2, enabled: false });
      assert.equal(flow.owner.canStart(), true);
      await flow.owner.start();
      assert.equal(flow.calls[0].input.expectedRevision, 2);
      flow.owner.dispose();
    });

    test('missing companion is actionable, terminal, and never claims linked credentials', async () => {
      const flow = fixture([{ state: 'companion_required', image: null, expiresAt: 5000 }]);
      await flow.owner.start();
      assert.equal(flow.views.at(-1).state, 'companion_required');
      assert.equal(flow.confirmed(), 0);
      assert.equal(flow.timers.size, 0);
      assert.equal(flow.owner.canStart(), true);
      assert.equal(flow.startable.at(-1), true);
      flow.owner.dispose();
    });
  }
}
