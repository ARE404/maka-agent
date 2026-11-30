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

import { inputAction, platform, Text, View } from 'nsh';
import { Button } from 'nsh/base';
import { ChannelFlowHeader, ChannelMenuAction } from './ChannelFlowLayout';
import type { ChannelProvider } from './channelSettingsModel';
import type { ChannelSettingsOwner } from './channelSettingsState';
import { currentLocale, tr, type MessageKey } from './locale';
import { SettingsAnchor } from './SettingsAnchor';
import { SettingsLede, SettingsRow, SettingsSection } from './SettingsPage';
import { C, captionTextStyle, controlDisabledStyle, quietFocusStyle } from './ui';

const providers = [
  {
    id: 'wechat',
    names: ['WeChat', '微信', '微信'],
    methods: ['iLink QR sign-in', 'iLink 扫码', 'iLink 掃碼'],
  },
  {
    id: 'wecom',
    names: ['WeCom', '企业微信', '企業微信'],
    methods: ['Quick setup', '快速绑定', '快速綁定'],
  },
  {
    id: 'feishu',
    names: ['Feishu / Lark', '飞书 / Lark', '飛書 / Lark'],
    methods: ['App authorization', '应用授权', '應用授權'],
  },
  {
    id: 'dingtalk',
    names: ['DingTalk', '钉钉', '釘釘'],
    methods: ['Device authorization', '设备授权', '裝置授權'],
  },
  {
    id: 'qq',
    names: ['QQ', 'QQ', 'QQ'],
    methods: ['Open platform setup', '开放平台绑定', '開放平台綁定'],
  },
  {
    id: 'telegram',
    names: ['Telegram', 'Telegram', 'Telegram'],
    methods: ['Bot Token', 'Bot Token', 'Bot Token'],
  },
  {
    id: 'discord',
    names: ['Discord', 'Discord', 'Discord'],
    methods: ['Bot Token', 'Bot Token', 'Bot Token'],
  },
  {
    id: 'slack',
    names: ['Slack', 'Slack', 'Slack'],
    methods: ['Socket Mode', 'Socket Mode', 'Socket Mode'],
  },
  {
    id: 'whatsapp_personal',
    names: ['WhatsApp', 'WhatsApp', 'WhatsApp'],
    methods: ['Link personal device', '关联个人设备', '關聯個人裝置'],
  },
] as const;

const localized = (text: readonly [string, string, string]) => {
  const locale = currentLocale();
  return text[locale === 'zh-CN' ? 1 : locale.startsWith('zh') ? 2 : 0];
};

export const channelProviderLabel = (id: string, label: string) =>
  id === 'whatsapp_personal'
    ? tr('WhatsApp (personal linked device)')
    : id === 'whatsapp'
      ? tr('WhatsApp Business Cloud')
      : id === 'wechat_bridge'
        ? localized(['WeChat bridge', '微信桥接', '微信橋接'])
        : localized(
            providers.find((provider) => provider.id === id)?.names ?? [label, label, label],
          );

const statuses: Record<string, MessageKey> = {
  disabled: 'Disabled',
  starting: 'Starting',
  running: 'Running',
  pairing_required: 'Awaiting owner pairing',
  credentials_required: 'Credentials required',
  companion_required: 'WhatsApp companion required',
  reconnecting: 'Reconnecting',
  storage_unavailable: 'Storage unavailable',
  delivery_blocked: 'Delivery blocked',
  stopped: 'Stopped',
};

export const channelStatusLabel = (status: string) => tr(statuses[status] ?? 'Unknown');

export function ChannelCatalog({ owner }: { owner: ChannelSettingsOwner }) {
  const primary = () =>
    providers.flatMap((entry) => owner.providers().filter((provider) => provider.id === entry.id));
  const alternatives = () =>
    owner.providers().filter((provider) => !providers.some((entry) => entry.id === provider.id));
  const method = (provider: ChannelProvider) => {
    const entry = providers.find((entry) => entry.id === provider.id);
    return entry ? localized(entry.methods) : tr('Manual setup');
  };
  const providerRow = (provider: () => ChannelProvider) => (
    <Button
      accessibilityLabel={`${tr('Add channel account')} ${channelProviderLabel(provider().id, provider().label)}`}
      disabled={owner.disabled()}
      onPress={inputAction(({ id, request }) => owner.chooseProvider(id, request), {
        id: provider().id,
        request: owner.action(),
      })}
      style={{
        minHeight: 48,
        paddingHorizontal: 12,
        paddingVertical: 6,
        flexDirection: 'row',
        alignItems: 'center',
        gap: 12,
      }}
      hoverStyle={{ backgroundColor: C.raised }}
      focusStyle={quietFocusStyle()}
      disabledStyle={controlDisabledStyle}
    >
      <If when={provider().id !== primary()[0]?.id}>
        <View
          style={{
            position: 'absolute',
            left: 12,
            right: 12,
            top: 0,
            height: 1,
            backgroundColor: C.line,
            pointerEvents: 'none',
          }}
        />
      </If>
      <View style={{ flex: 1, minWidth: 0, pointerEvents: 'none' }}>
        <Text style={{ fontSize: 14, lineHeight: 20, fontWeight: '600', color: C.text }}>
          {provider().id === 'whatsapp_personal'
            ? 'WhatsApp'
            : channelProviderLabel(provider().id, provider().label)}
        </Text>
        <Text style={{ fontSize: 12, lineHeight: 16, color: C.muted }}>{method(provider())}</Text>
      </View>
      <Text style={{ ...captionTextStyle, color: C.accent, pointerEvents: 'none' }}>
        {localized(['Add account ›', '添加账号 ›', '新增帳號 ›'])}
      </Text>
    </Button>
  );
  return (
    <SettingsAnchor id="channel-accounts">
      <View style={{ gap: platform.idiom === 'terminal' ? 16 : 20 }}>
        <ChannelFlowHeader
          path={localized(['Settings / Channels', '设置　/　消息渠道', '設定　/　訊息渠道'])}
          title={tr('Channels')}
          hint={localized([
            'Select a platform to add a channel account.',
            '选择平台，添加渠道账号。',
            '選擇平台，新增渠道帳號。',
          ])}
          menu={
            alternatives().length ? (
              <Each of={alternatives()} key={(provider) => provider.id}>
                {(provider) => (
                  <ChannelMenuAction
                    label={`${tr('Add channel account')} · ${channelProviderLabel(provider().id, provider().label)}`}
                    disabled={owner.disabled()}
                    run={inputAction(({ id, request }) => owner.chooseProvider(id, request), {
                      id: provider().id,
                      request: owner.action(),
                    })}
                  />
                )}
              </Each>
            ) : undefined
          }
        />
        <If when={primary().length > 0}>
          <SettingsSection surface title={tr('Channel accounts')}>
            <Each of={primary()} key={(provider) => provider.id}>
              {providerRow}
            </Each>
          </SettingsSection>
        </If>
        <If when={owner.snapshot()!.channels.length > 0}>
          <SettingsSection
            surface
            title={localized(['Saved accounts', '已添加的账号', '已新增的帳號'])}
          >
            <Each of={owner.snapshot()!.channels} key={(account) => account.id}>
              {(account) => (
                <SettingsRow
                  label={channelProviderLabel(
                    account().provider,
                    owner.providers().find((provider) => provider.id === account().provider)
                      ?.label ?? account().provider,
                  )}
                  description={account().id}
                  detail={
                    <Text style={{ ...captionTextStyle, color: C.muted }}>
                      {owner
                        .snapshot()!
                        .installations.find(
                          (installation) =>
                            JSON.stringify(installation.id) ===
                            JSON.stringify(account().installationId),
                        )?.name ?? tr('No bot installations available')}
                    </Text>
                  }
                  strongLabel
                  opens
                  accessibilityLabel={`${tr('Edit')} ${account().id}`}
                  disabled={owner.disabled()}
                  onPress={inputAction(({ id, request }) => owner.choose(id, request), {
                    id: account().id,
                    request: owner.action(),
                  })}
                  trailing={
                    <Text style={{ ...captionTextStyle, color: C.secondary }}>
                      {channelStatusLabel(account().status)}
                    </Text>
                  }
                />
              )}
            </Each>
          </SettingsSection>
        </If>
        <If when={owner.providers().length === 0}>
          <SettingsLede>{tr('This channel provider is unavailable.')}</SettingsLede>
        </If>
      </View>
    </SettingsAnchor>
  );
}
