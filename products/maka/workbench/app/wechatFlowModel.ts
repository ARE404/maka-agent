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

import type { ChannelAccount, ChannelPairing } from './channelSettingsModel';
import type { EnrollmentState } from './wechatEnrollmentState';

export type WechatFlowStage =
  | 'start'
  | 'qr'
  | 'renew'
  | 'scanned'
  | 'expired'
  | 'error'
  | 'saved'
  | 'ready'
  | 'request'
  | 'denied'
  | 'approved'
  | 'blocked'
  | 'done';

export const wechatPairingKey = (pairing: ChannelPairing) =>
  JSON.stringify([pairing.conversationId, pairing.senderId]);

export function wechatFlowStage(input: {
  enrollment: EnrollmentState;
  account: ChannelAccount | null;
  pairing: ChannelPairing | null;
  renewed: boolean;
  denied: string | null;
}): WechatFlowStage {
  const { enrollment, account, pairing } = input;
  if (enrollment === 'loading' || enrollment === 'waiting') return input.renewed ? 'renew' : 'qr';
  if (enrollment === 'scanned') return 'scanned';
  if (enrollment === 'expired') return 'expired';
  if (['error', 'conflict', 'unknown', 'companion_required'].includes(enrollment)) return 'error';
  if (account?.enabled && account.status === 'credentials_required') return 'error';
  if (!account?.credentialConfigured) return 'start';
  if (!account.enabled) return 'saved';
  const approved = pairing?.decision ? pairing.decision === 'approved' : pairing?.approved;
  if (pairing && !approved) {
    const denied = pairing.decision
      ? pairing.decision === 'denied'
      : input.denied === wechatPairingKey(pairing);
    return denied ? 'denied' : 'request';
  }
  if (approved && pairing?.replyDelivered === true) return 'done';
  if (account.status === 'delivery_blocked') return 'blocked';
  if (approved) return 'approved';
  return 'ready';
}

export function wechatFlowProgress(stage: WechatFlowStage): number {
  switch (stage) {
    case 'start':
      return 1;
    case 'qr':
    case 'renew':
    case 'scanned':
    case 'expired':
    case 'error':
      return 2;
    case 'saved':
    case 'ready':
      return 3;
    case 'request':
    case 'denied':
      return 4;
    case 'approved':
    case 'blocked':
    case 'done':
      return 5;
  }
}
