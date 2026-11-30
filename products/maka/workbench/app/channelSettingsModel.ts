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

import type { MessageKey } from './locale';

export type ChannelField = { key: string; label: string; required: boolean };
export type ChannelProvider = {
  id: string;
  label: string;
  configFields: ChannelField[];
  secretFields: ChannelField[];
};

export type ChannelPairing = {
  conversationId: string;
  senderId: string;
  approved: boolean;
  replyDelivered?: boolean;
  decision?: 'pending' | 'approved' | 'denied';
};
export type ChannelAccount = {
  id: string;
  revision: number;
  provider: string;
  installationId: string[];
  enabled: boolean;
  config: Record<string, string>;
  credentialConfigured: boolean;
  status: string;
  pairings: ChannelPairing[];
};
export type ChannelSnapshot = {
  channels: ChannelAccount[];
  installations: { id: string[]; name: string }[];
  providers: ChannelProvider[];
};
export type ChannelDraft = Pick<
  ChannelAccount,
  'id' | 'provider' | 'installationId' | 'enabled' | 'config'
> & { expectedRevision: number; credential: 'keep' | 'replace' | 'delete' };

export function channelInstallation(
  installations: ChannelSnapshot['installations'],
  active: string[] | null,
): string[] {
  const matches = active
    ? installations.filter((entry) => JSON.stringify(entry.id) === JSON.stringify(active))
    : [];
  if (matches.length === 1) return [...matches[0].id];
  return installations.length === 1 ? [...installations[0].id] : [];
}

export const channelQuickProvider = (provider: string) =>
  ['dingtalk', 'feishu', 'wecom', 'qq'].includes(provider);

export const channelQrProvider = (provider: string) =>
  channelQuickProvider(provider) ||
  ['wechat', 'wechat_bridge', 'whatsapp_personal'].includes(provider);

export function channelDraft(account: ChannelAccount): ChannelDraft {
  return {
    id: account.id,
    expectedRevision: account.revision,
    provider: account.provider,
    installationId: account.installationId,
    enabled: account.enabled,
    config: { ...account.config },
    credential: 'keep',
  };
}

export function channelValidation(
  snapshot: ChannelSnapshot,
  draft: ChannelDraft,
  secrets: Record<string, string>,
  enrollment = false,
): MessageKey | null {
  const provider = snapshot.providers.find((entry) => entry.id === draft.provider);
  if (!provider) return 'This channel provider is unavailable.';
  if (provider.id === 'whatsapp_personal' && draft.credential === 'replace')
    return 'Link this WhatsApp account using a QR code instead of entering credentials.';
  if (
    !snapshot.installations.some(
      (entry) => JSON.stringify(entry.id) === JSON.stringify(draft.installationId),
    )
  )
    return 'Select an existing bot installation.';
  if (
    !(enrollment && channelQuickProvider(provider.id)) &&
    provider.configFields.some((field) => field.required && !draft.config[field.key]?.trim())
  )
    return 'Complete the required channel fields.';
  if (
    Object.keys(draft.config).some(
      (key) => !provider.configFields.some((field) => field.key === key),
    )
  )
    return 'This channel configuration contains unsupported fields.';
  if (
    [...Object.values(draft.config), ...Object.values(secrets)].some(
      (value) => new TextEncoder().encode(value).length > 8192,
    ) ||
    Object.values(draft.config).some((value) => !value.trim() || /[\x00-\x1f\x7f]/u.test(value))
  )
    return 'Channel fields must be nonblank, single-line and at most 8192 bytes.';
  const stored =
    snapshot.channels.find((entry) => entry.id === draft.id)?.credentialConfigured ?? false;
  const required = provider.secretFields.some((field) => field.required);
  if (
    draft.enabled &&
    required &&
    (draft.credential === 'delete' || (draft.credential === 'keep' && !stored))
  )
    return 'Enter all required channel credentials.';
  if (
    draft.credential === 'replace' &&
    provider.secretFields.some((field) => field.required && !secrets[field.key]?.trim())
  )
    return 'Enter all required channel credentials.';
  if (Object.values(secrets).some((value) => /[\x00-\x1f\x7f]/u.test(value)))
    return 'Channel credentials cannot contain control characters.';
  return null;
}

export function channelSecret(provider: ChannelProvider, secrets: Record<string, string>): string {
  return JSON.stringify(
    Object.fromEntries(
      provider.secretFields
        .filter((field) => secrets[field.key] !== undefined && secrets[field.key] !== '')
        .map((field) => [field.key, secrets[field.key]]),
    ),
  );
}
