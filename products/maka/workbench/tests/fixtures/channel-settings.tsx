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
  let conflict = false;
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
      configFields: [field('appId', 'App ID'), field('webhookBind', 'Loopback webhook address')],
      secretFields: [field('appSecret', 'App secret')],
    },
    {
      id: 'wechat',
      label: 'WeChat',
      configFields: [],
      secretFields: [field('token', 'Bot token')],
    },
  ];
  const data: ChannelSnapshot = {
    providers,
    installations: [{ id: installationId, name: 'Synthetic localhost bot' }],
    channels: providers.map(
      (provider, index): ChannelAccount => ({
        id: `00000000-0000-4000-8000-${String(index + 2).padStart(12, '0')}`,
        revision: 1,
        provider: provider.id,
        installationId,
        enabled: true,
        config: provider.id === 'qq' ? { appId: 'synthetic', webhookBind: '127.0.0.1:19091' } : {},
        credentialConfigured: true,
        status: 'running',
        pairings: [
          { conversationId: 'synthetic-room', senderId: 'synthetic-owner', approved: false },
        ],
      }),
    ),
  };
  const host = {
    pendingSettings: async () => [],
    queryChannels: async () => JSON.parse(JSON.stringify(data)),
    settingsMutation: async (_endpoint: string, method: string, input: any, secret?: string) => {
      let result: unknown;
      if (conflict) result = { kind: 'conflict' };
      else {
        const account = data.channels.find((entry) => entry.id === input.id)!;
        if (method === 'channelSave') {
          if (
            input.credential !== 'replace' ||
            JSON.parse(secret!).token !== 'synthetic-localhost-secret'
          )
            throw Error('Expected separate synthetic secret');
          if (JSON.stringify(input).includes('synthetic-localhost-secret'))
            throw Error('Secret leaked into public input');
          account.revision += 1;
          outcome.set('Saved with separate write-only credential');
        } else if (method === 'channelPair') {
          account.pairings[0]!.approved = input.approved;
          account.revision += 1;
          outcome.set(input.approved ? 'Owner approved' : 'Owner revoked');
        } else throw Error(method);
        result = { kind: 'applied', revision: account.revision };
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
