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
import test from 'node:test';
import { wechatFlowProgress, wechatFlowStage, wechatPairingKey } from '../app/wechatFlowModel.ts';

const sender = { conversationId: 'conversation-a', senderId: 'sender-a', approved: false };
const account = {
  id: 'account-a',
  revision: 1,
  provider: 'wechat',
  installationId: ['bot-a'],
  enabled: true,
  config: {},
  credentialConfigured: true,
  status: 'running',
  pairings: [sender],
};
const state = (overrides = {}) =>
  wechatFlowStage({
    enrollment: 'idle',
    account,
    pairing: sender,
    renewed: false,
    denied: null,
    ...overrides,
  });

test('WeChat follows authoritative QR lifecycle instead of UI simulation', () => {
  assert.equal(state({ account: null, pairing: null }), 'start');
  assert.equal(state({ enrollment: 'loading' }), 'qr');
  assert.equal(state({ enrollment: 'waiting' }), 'qr');
  assert.equal(state({ enrollment: 'waiting', renewed: true }), 'renew');
  assert.equal(state({ enrollment: 'scanned' }), 'scanned');
  assert.equal(state({ enrollment: 'expired' }), 'expired');
  for (const enrollment of ['error', 'unknown', 'conflict', 'companion_required'])
    assert.equal(state({ enrollment }), 'error');
  assert.equal(
    state({ enrollment: 'confirmed', account: { ...account, credentialConfigured: false } }),
    'start',
  );
  assert.equal(
    state({ enrollment: 'confirmed', account: { ...account, enabled: false } }),
    'saved',
  );
});

test('receiving and sender approval do not establish reply delivery', () => {
  assert.equal(state({ account: { ...account, status: 'credentials_required' } }), 'error');
  assert.equal(state({ pairing: null }), 'ready');
  assert.equal(state(), 'request');
  assert.equal(state({ pairing: { ...sender, approved: true } }), 'approved');
  assert.equal(
    state({ pairing: { ...sender, approved: true, replyDelivered: false } }),
    'approved',
  );
  assert.equal(state({ pairing: { ...sender, approved: true, replyDelivered: true } }), 'done');
  assert.equal(state({ pairing: { ...sender, replyDelivered: true } }), 'request');
});

test('delivery is evaluated for the selected sender, not another pairing', () => {
  const other = {
    conversationId: 'conversation-b',
    senderId: 'sender-b',
    approved: true,
    replyDelivered: true,
  };
  assert.equal(state({ account: { ...account, pairings: [sender, other] } }), 'request');
  assert.equal(
    state({
      account: { ...account, pairings: [sender, other] },
      pairing: { ...sender, approved: true },
    }),
    'approved',
  );
});

test('local denied hint remains compatible with snapshots without a decision', () => {
  assert.equal(state({ denied: wechatPairingKey(sender) }), 'denied');
  assert.equal(
    state({ denied: wechatPairingKey({ ...sender, conversationId: 'another' }) }),
    'request',
  );
  assert.equal(state({ denied: null }), 'request');
  assert.equal(
    state({ denied: wechatPairingKey(sender), pairing: { ...sender, approved: true } }),
    'approved',
  );
});

test('persisted decisions survive reopening and override stale local hints', () => {
  assert.equal(state({ pairing: { ...sender, decision: 'denied' } }), 'denied');
  assert.equal(
    state({ pairing: { ...sender, decision: 'pending' }, denied: wechatPairingKey(sender) }),
    'request',
  );
  assert.equal(
    state({
      pairing: { ...sender, approved: true, decision: 'approved' },
      denied: wechatPairingKey(sender),
    }),
    'approved',
  );
  assert.equal(
    state({ pairing: { ...sender, approved: true, decision: 'denied', replyDelivered: true } }),
    'denied',
  );
  assert.equal(
    state({ pairing: { ...sender, decision: 'approved', replyDelivered: true } }),
    'done',
  );
});

test('only blocked receiver state establishes a delivery problem', () => {
  assert.equal(
    state({
      account: { ...account, status: 'delivery_blocked' },
      pairing: { ...sender, approved: true },
    }),
    'blocked',
  );
  assert.equal(
    state({
      account: { ...account, status: 'reconnecting' },
      pairing: { ...sender, approved: true },
    }),
    'approved',
  );
  assert.equal(
    state({
      account: { ...account, enabled: false },
      pairing: { ...sender, approved: true, replyDelivered: true },
    }),
    'saved',
  );
});

test('progress retains authorization position through expiry and retry', () => {
  assert.equal(wechatFlowProgress('start'), 1);
  for (const stage of ['qr', 'renew', 'scanned', 'expired', 'error'])
    assert.equal(wechatFlowProgress(stage), 2);
  assert.equal(wechatFlowProgress('saved'), 3);
  assert.equal(wechatFlowProgress('request'), 4);
  assert.equal(wechatFlowProgress('done'), 5);
});
