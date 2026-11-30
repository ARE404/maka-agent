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

import { mount, signal, Text, View } from 'nsh';
import { Button } from 'nsh/base';
import type { SettingsPageNavigation } from '../../../../../packages/plugin-sdk/src/workbench-views';
import { ChannelSettings } from '../../app/ChannelSettings';
import type { ChannelAccount, ChannelSnapshot } from '../../app/channelSettingsModel';
import type { Host } from '../../app/host';
import { currentLocale } from '../../app/locale';
import { installWorkbenchLocaleCatalog } from '../../app/localeCatalog';
import { C, captionTextStyle } from '../../app/ui';

mount(() => {
  installWorkbenchLocaleCatalog();
  const navigation = signal<SettingsPageNavigation | null>(null);
  const outcome = signal('');
  const savedBot = signal('');
  let conflict = false;
  let enrollment: { account: ChannelAccount; state: string; expiresAt: number } | null = null;
  const installationId = ['00000000-0000-4000-8000-000000000001'];
  const field = (key: string, label: string) => ({ key, label, required: true });
  const providers = [
    {
      id: 'telegram',
      label: 'Telegram',
      configFields: [],
      secretFields: [field('token', 'Bot token')],
    },
    {
      id: 'discord',
      label: 'Discord',
      configFields: [],
      secretFields: [field('token', 'Bot token')],
    },
    {
      id: 'qq',
      label: 'QQ',
      configFields: [
        field('appId', 'App ID'),
        { key: 'connectionMode', label: 'Connection mode (webhook or gateway)', required: false },
        { key: 'webhookBind', label: 'Loopback webhook address', required: false },
      ],
      secretFields: [field('appSecret', 'App secret')],
    },
    {
      id: 'wechat',
      label: 'WeChat',
      configFields: [{ key: 'accountId', label: 'Linked account ID', required: false }],
      secretFields: [field('token', 'Bot token')],
    },
    {
      id: 'whatsapp_personal',
      label: 'WhatsApp personal',
      configFields: [{ key: 'accountId', label: 'Linked account ID', required: false }],
      secretFields: [],
    },
    {
      id: 'whatsapp',
      label: 'WhatsApp',
      configFields: [field('phoneNumberId', 'Phone number ID')],
      secretFields: [
        field('accessToken', 'Access token'),
        field('verifyToken', 'Webhook verification token'),
      ],
    },
    {
      id: 'dingtalk',
      label: 'DingTalk',
      configFields: [field('appId', 'App ID')],
      secretFields: [field('appSecret', 'App secret')],
    },
    {
      id: 'feishu',
      label: 'Feishu / Lark',
      configFields: [
        field('appId', 'App ID'),
        { key: 'domain', label: 'Domain (feishu or lark)', required: false },
      ],
      secretFields: [field('appSecret', 'App secret')],
    },
    {
      id: 'wecom',
      label: 'WeCom',
      configFields: [field('botId', 'Bot ID')],
      secretFields: [field('secret', 'Bot secret')],
    },
  ];
  const data: ChannelSnapshot = {
    providers,
    installations: [
      { id: installationId, name: 'Synthetic localhost bot' },
      { id: ['00000000-0000-4000-8000-000000000008'], name: 'Other synthetic bot' },
    ],
    channels: providers.map(
      (provider, index): ChannelAccount => ({
        id: `00000000-0000-4000-8000-${String(index + 2).padStart(12, '0')}`,
        revision: 1,
        provider: provider.id,
        installationId,
        enabled: provider.id !== 'whatsapp_personal',
        config:
          provider.id === 'qq'
            ? { appId: 'synthetic', webhookBind: '127.0.0.1:19091' }
            : provider.id === 'whatsapp'
              ? { phoneNumberId: 'synthetic-phone' }
              : {},
        credentialConfigured: provider.id !== 'whatsapp_personal',
        status: provider.id === 'whatsapp_personal' ? 'stopped' : 'running',
        pairings: [
          { conversationId: 'synthetic-room', senderId: 'synthetic-owner', approved: false },
        ],
      }),
    ),
  };
  const host = {
    pendingSettings: async () => [],
    queryChannels: async () => JSON.parse(JSON.stringify(data)),
    testChannelConnection: async (input: { id: string; expectedRevision: number }) =>
      host.settingsMutation('settings', 'channelTestConnection', input),
    queryChannelQrStatus: async () => {
      if (!enrollment) throw Error('No synthetic enrollment');
      return {
        state: enrollment.state,
        image:
          enrollment.state === 'waiting'
            ? 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScLbtAAAAABJRU5ErkJggg=='
            : null,
        expiresAt: enrollment.expiresAt,
      };
    },
    settingsMutation: async (_endpoint: string, method: string, input: any, secret?: string) => {
      let result: unknown;
      if (conflict) result = { kind: 'conflict' };
      else if (method === 'channelTestConnection') {
        const account = data.channels.find((entry) => entry.id === input.id);
        if (!account || input.expectedRevision !== account.revision || secret)
          throw Error('Invalid saved-account probe');
        result = {
          kind: 'tested',
          id: account.id,
          revision: account.revision,
          outcome:
            account.provider === 'telegram'
              ? { kind: 'verified', proof: 'telegram_bot_identity' }
              : { kind: 'unsupported', reason: 'no_safe_probe' },
        };
      } else if (method === 'channelQrStart') {
        const account = data.channels.find((entry) => entry.id === input.id)!;
        if (
          !['wechat', 'whatsapp_personal', 'qq', 'dingtalk', 'feishu', 'wecom'].includes(
            account.provider,
          ) ||
          (account.provider === 'whatsapp_personal' && account.enabled) ||
          account.revision !== input.expectedRevision ||
          !data.installations.some(
            (installation) =>
              JSON.stringify(installation.id) === JSON.stringify(account.installationId),
          ) ||
          secret
        )
          throw Error('Invalid personal enrollment request');
        enrollment = { account, state: 'waiting', expiresAt: Date.now() + 60000 };
        outcome.set('Synthetic device pairing started');
        result = { kind: 'started', enrollmentId: 'synthetic-enrollment' };
      } else if (method === 'channelQrCancel') {
        if (input.enrollmentId !== 'synthetic-enrollment') throw Error('Invalid enrollment');
        if (enrollment) enrollment.state = 'cancelled';
        result = { kind: 'cancelled' };
      } else {
        let account = data.channels.find((entry) => entry.id === input.id);
        if (input.expectedRevision !== (account?.revision ?? 0))
          throw Error('Unexpected channel revision');
        if (method === 'channelSave') {
          if (
            input.credential === 'replace' &&
            (!secret ||
              Object.values(JSON.parse(secret)).some(
                (value) => value !== 'synthetic-localhost-secret',
              ))
          )
            throw Error('Expected separate synthetic secret');
          if (JSON.stringify(input).includes('synthetic-localhost-secret'))
            throw Error('Secret leaked into public input');
          if (
            !data.installations.some(
              (installation) =>
                JSON.stringify(installation.id) === JSON.stringify(input.installationId),
            )
          )
            throw Error('Expected explicitly selected bot');
          if (!account) {
            account = {
              id: input.id,
              revision: 0,
              provider: input.provider,
              installationId: input.installationId,
              enabled: false,
              config: {},
              credentialConfigured: false,
              status: 'stopped',
              pairings: [],
            };
            data.channels.push(account);
          }
          account.revision += 1;
          account.installationId = input.installationId;
          savedBot.set(
            data.installations.find(
              (installation) =>
                JSON.stringify(installation.id) === JSON.stringify(input.installationId),
            )!.name,
          );
          account.enabled = input.enabled;
          account.status = input.enabled ? 'starting' : 'stopped';
          account.config = input.config;
          account.credentialConfigured =
            input.credential === 'replace' ||
            (input.credential === 'keep' && account.credentialConfigured);
          outcome.set(
            account.provider === 'telegram'
              ? 'Saved with separate write-only credential'
              : 'Channel saved',
          );
        } else if (method === 'channelPair') {
          if (!account) throw Error('Missing channel');
          const pairing = account.pairings.find(
            (entry) =>
              entry.conversationId === input.conversationId && entry.senderId === input.senderId,
          );
          if (!pairing) throw Error('Unobserved owner pairing');
          pairing.approved = input.approved;
          account.revision += 1;
          outcome.set(input.approved ? 'Owner approved' : 'Owner revoked');
        } else throw Error(method);
        result = { kind: 'applied', revision: account!.revision };
      }
      return {
        reply: {
          receipt: {
            kind: 'recorded',
            outcome: { kind: 'returned', result: { kind: 'success', value: result } },
          },
        },
      };
    },
  } as unknown as Host;
  return (
    <View style={{ flex: 1, backgroundColor: C.background }}>
      <View style={{ flexDirection: 'row', gap: 12 }}>
        <Button
          testID="request-owner"
          onPress={() => {
            if (!enrollment) return;
            enrollment.account.pairings = [
              { conversationId: 'synthetic-room', senderId: 'synthetic-owner', approved: false },
            ];
            enrollment.account.status = 'pairing_required';
          }}
        >
          <Text style={{ ...captionTextStyle, color: C.text }}>Request owner pairing</Text>
        </Button>
        <Button
          testID="confirm-device"
          onPress={() => {
            if (!enrollment) return;
            enrollment.state = 'confirmed';
            enrollment.account.credentialConfigured = true;
            enrollment.account.config = { accountId: 'synthetic-device' };
            enrollment.account.revision += 1;
          }}
        >
          <Text style={{ ...captionTextStyle, color: C.text }}>Confirm device</Text>
        </Button>
        <Button
          testID="expire-device"
          onPress={() => {
            if (enrollment) enrollment.state = 'expired';
          }}
        >
          <Text style={{ ...captionTextStyle, color: C.text }}>Expire device</Text>
        </Button>
        <Button
          testID="missing-device"
          onPress={() => {
            if (enrollment) enrollment.state = 'companion_required';
          }}
        >
          <Text style={{ ...captionTextStyle, color: C.text }}>Missing companion</Text>
        </Button>
        <Button testID="new" onPress={() => navigation()?.action?.()?.run()}>
          <Text style={{ ...captionTextStyle, color: C.text }}>New</Text>
        </Button>
        <Button
          testID="conflict"
          onPress={() => {
            conflict = true;
          }}
        >
          <Text style={{ ...captionTextStyle, color: C.text }}>Conflict</Text>
        </Button>
        <Button testID="zh" onPress={() => currentLocale.set('zh-CN')}>
          <Text style={{ ...captionTextStyle, color: C.text }}>简体</Text>
        </Button>
        <Button testID="tw" onPress={() => currentLocale.set('zh-TW')}>
          <Text style={{ ...captionTextStyle, color: C.text }}>繁體</Text>
        </Button>
      </View>
      <Text style={{ ...captionTextStyle, color: C.text }}>{outcome()}</Text>
      <Text style={{ ...captionTextStyle, color: C.text }}>
        {savedBot() ? `Saved Bot: ${savedBot()}` : ''}
      </Text>
      <ChannelSettings
        host={host}
        input={{
          settings: {
            attach: (handle) => {
              navigation.set(handle);
              return () => navigation.set(null);
            },
          },
        }}
      />
    </View>
  );
});
