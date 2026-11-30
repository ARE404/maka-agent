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

import { cleanup, inputAction, Text, type JSX } from 'nsh';
import type { SettingsPageInput } from '../../../../packages/plugin-sdk/src/workbench-views';
import type { Host } from './host';
import { createSettingsOperations } from './settingsOperations';
import { createChannelSettings, type ChannelSettingsOwner } from './channelSettingsState';
import { tr, type MessageKey } from './locale';
import { C, captionTextStyle } from './ui';
import { SettingsAnchor } from './SettingsAnchor';
import { SettingsSkeleton } from './Loading';
import { WechatEnrollment } from './WechatEnrollment';
import { channelQuickProvider } from './channelSettingsModel';
import { ChannelConnectionStatus } from './ChannelConnectionStatus';
import {
  SettingsBody,
  SettingsButton,
  SettingsConfirm,
  SettingsDiscard,
  SettingsInput,
  SettingsLede,
  SettingsProblem,
  SettingsRow,
  SettingsSection,
  SettingsSelect,
  SettingsSwitch,
} from './SettingsPage';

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
const fieldLabels: Record<string, MessageKey> = {
  'App ID': 'App ID',
  'App secret': 'App secret',
  'Bot token': 'Bot token',
  'Bot ID': 'Bot ID',
  'Bot secret': 'Bot secret',
  'Loopback webhook address': 'Loopback webhook address',
  'Loopback address (required for webhook)': 'Loopback address (required for webhook)',
  'Connection mode (webhook or gateway)': 'Connection mode (webhook or gateway)',
  'Gateway intents (decimal integer)': 'Gateway intents (decimal integer)',
  'iLink bot account ID': 'iLink bot account ID',
  'Linked account ID': 'Linked account ID',
  'Official iLink session base URL': 'Official iLink session base URL',
  'Loopback bridge URL': 'Loopback bridge URL',
  'Bridge bearer token': 'Bridge bearer token',
  'Socket Mode app token': 'Socket Mode app token',
  'Domain (feishu or lark)': 'Domain (feishu or lark)',
  'Phone number ID': 'Phone number ID',
  'Business account ID': 'Business account ID',
  'Graph API version': 'Graph API version',
  'Access token': 'Access token',
  'Webhook verification token': 'Webhook verification token',
};
const fieldLabel = (label: string) => (fieldLabels[label] ? tr(fieldLabels[label]!) : label);
const providerLabel = (id: string, label: string) =>
  id === 'whatsapp_personal'
    ? tr('WhatsApp (personal linked device)')
    : id === 'whatsapp'
      ? tr('WhatsApp Business Cloud')
      : label;

export function ChannelSettings(props: { host: Host; input?: SettingsPageInput }): JSX.Element {
  const operations = createSettingsOperations(props.host);
  const owner = createChannelSettings(props.host, operations);
  if (props.input?.settings)
    cleanup(
      props.input.settings.attach({
        title: owner.title,
        nested: () => owner.draft() !== null,
        navigation: () => String(owner.action()),
        back: owner.back,
        leave: owner.leave,
        busy: operations.navigationBusy,
        ownsError: () => true,
        action: () => ({
          label: tr('Add channel account'),
          run: () => owner.choose(null, owner.action()),
          disabled: owner.disabled() || owner.providers().length === 0,
        }),
      }),
    );
  void owner.activate();
  return (
    <If
      when={!owner.discarding.asking()}
      else={
        <SettingsDiscard
          name={tr('Channels')}
          onDiscard={owner.discarding.discard}
          onKeep={owner.discarding.keep}
        />
      }
    >
      <If
        when={!owner.confirming()}
        else={
          <SettingsConfirm
            title={tr('Remove channel account?')}
            body={tr('This stops the channel and removes its credentials and owner pairing.')}
            confirm={tr('Remove')}
            destructive
            disabled={owner.disabled()}
            error={operations.error()}
            onCancel={owner.cancelRemove}
            onConfirm={inputAction(owner.remove, owner.action())}
          />
        }
      >
        <SettingsBody
          footer={
            <>
              <SettingsButton
                label={tr('Refresh')}
                disabled={owner.loading() || operations.busy() || owner.dirty()}
                onPress={() => {
                  void owner.refresh();
                }}
              />
              <If when={owner.draft()}>
                <SettingsButton
                  label={tr('Cancel')}
                  tone="quiet"
                  disabled={owner.disabled()}
                  onPress={owner.cancel}
                />
                <If when={owner.selected()}>
                  <SettingsButton
                    label={tr('Remove')}
                    tone="danger"
                    disabled={owner.disabled() || owner.dirty()}
                    onPress={inputAction(owner.askRemove, owner.action())}
                  />
                </If>
                <If when={!owner.usesQr() || !!owner.selected()}>
                  <SettingsButton
                    label={tr('Save')}
                    accessibilityLabel={tr('Save channel account')}
                    tone="primary"
                    disabled={owner.disabled() || !owner.dirty()}
                    onPress={inputAction(owner.save, owner.action())}
                  />
                </If>
              </If>
            </>
          }
        >
          <If when={operations.error()}>
            <SettingsProblem message={operations.error()} />
          </If>
          <If when={!operations.pendingKnown() || operations.pending().length > 0}>
            <SettingsSection
              note={tr(
                'The result is unknown. Recover the original action before making another change.',
              )}
            >
              <SettingsRow
                label={tr('Recover settings actions')}
                trailing={
                  <SettingsButton
                    label={tr('Recover original')}
                    disabled={operations.busy()}
                    onPress={owner.recover}
                  />
                }
              />
            </SettingsSection>
          </If>
          <If
            when={owner.snapshot()}
            else={
              <If
                when={owner.loading()}
                else={
                  <SettingsProblem
                    message={tr('Could not load channel accounts.')}
                    retry={() => {
                      void owner.refresh();
                    }}
                  />
                }
              >
                <SettingsSkeleton padded={false} rows={4} label={tr('Loading channel accounts…')} />
              </If>
            }
          >
            <If when={owner.draft()} else={<ChannelAccounts owner={owner} />}>
              <ChannelForm
                owner={owner}
                enrollment={
                  <If when={owner.usesQr()}>
                    <WechatEnrollment
                      host={props.host}
                      channel={owner.selected()}
                      provider={owner.draft()?.provider}
                      disabled={!owner.enrollmentReady()}
                      canPrepare={owner.enrollmentReady()}
                      prepareEnrollment={() => owner.saveForEnrollment(owner.action())}
                      onConfirmed={() => owner.refreshEnrollment()}
                      onMutationSettled={() => operations.run(async () => {})}
                    />
                  </If>
                }
                connection={
                  <If when={owner.selected()}>
                    <ChannelConnectionStatus
                      host={props.host}
                      channel={owner.selected()}
                      disabled={owner.disabled() || owner.dirty()}
                      onRefresh={() => owner.refresh()}
                      onMutationSettled={() => operations.run(async () => {})}
                    />
                  </If>
                }
              />
            </If>
          </If>
        </SettingsBody>
      </If>
    </If>
  );
}

function ChannelAccounts({ owner }: { owner: ChannelSettingsOwner }) {
  const groups = () => [
    ...owner.providers(),
    ...Array.from(new Set(owner.snapshot()!.channels.map((account) => account.provider)))
      .filter((id) => !owner.providers().some((provider) => provider.id === id))
      .map((id) => ({ id, label: id })),
  ];
  return (
    <SettingsAnchor id="channel-accounts">
      <SettingsSection
        title={tr('Channel accounts')}
        note={tr('Only explicitly paired owners can send messages to the selected bot.')}
      >
        <Each of={groups()} key={(provider) => provider.id}>
          {(provider) => (
            <SettingsSection title={providerLabel(provider().id, provider().label)}>
              <If when={owner.providers().some((entry) => entry.id === provider().id)}>
                <SettingsRow
                  label={providerLabel(provider().id, provider().label)}
                  trailing={
                    <SettingsButton
                      label={tr('Add channel account')}
                      accessibilityLabel={`${tr('Add channel account')} ${providerLabel(provider().id, provider().label)}`}
                      disabled={owner.disabled()}
                      onPress={inputAction(({ id, request }) => owner.chooseProvider(id, request), {
                        id: provider().id,
                        request: owner.action(),
                      })}
                    />
                  }
                />
              </If>
              <Each
                of={owner
                  .snapshot()!
                  .channels.filter((account) => account.provider === provider().id)}
                key={(account) => account.id}
              >
                {(account) => (
                  <SettingsRow
                    label={providerLabel(
                      account().provider,
                      owner.providers().find((provider) => provider.id === account().provider)
                        ?.label ?? account().provider,
                    )}
                    description={account().id}
                    trailing={
                      <>
                        <Text style={{ ...captionTextStyle, color: C.secondary }}>
                          {tr(statuses[account().status] ?? 'Unknown')}
                        </Text>
                        <SettingsButton
                          label={tr('Edit')}
                          accessibilityLabel={`${tr('Edit')} ${account().id}`}
                          disabled={owner.disabled()}
                          onPress={inputAction(({ id, request }) => owner.choose(id, request), {
                            id: account().id,
                            request: owner.action(),
                          })}
                        />
                      </>
                    }
                  />
                )}
              </Each>
            </SettingsSection>
          )}
        </Each>
      </SettingsSection>
    </SettingsAnchor>
  );
}

function ChannelForm({
  owner,
  enrollment,
  connection,
}: {
  owner: ChannelSettingsOwner;
  enrollment: JSX.Element;
  connection: JSX.Element;
}) {
  const value = () => owner.draft()!;
  return (
    <>
      <SettingsAnchor id="channel-accounts">
        <SettingsSection
          title={tr('Channel account')}
          note={tr('Changing the installation, configuration or credentials resets owner pairing.')}
        >
          <SettingsSelect
            label={tr('Provider')}
            value={value().provider}
            placeholder={tr('Select a channel platform.')}
            choices={owner.providers().map((provider) => ({
              value: provider.id,
              title: providerLabel(provider.id, provider.label),
            }))}
            disabled={owner.disabled() || value().expectedRevision !== 0}
            change={(provider) => owner.changeProvider(provider, owner.action())}
          />
          <If when={channelQuickProvider(value().provider)}>
            <SettingsSelect
              label={tr('Setup method')}
              value={owner.setupMode()}
              choices={[
                { value: 'quick', title: tr('Quick setup') },
                { value: 'manual', title: tr('Manual setup') },
              ]}
              disabled={owner.disabled()}
              change={(mode) => {
                if (mode === 'quick' || mode === 'manual') owner.setSetupMode(mode);
              }}
            />
          </If>
          <If when={value().provider === 'whatsapp_personal'}>
            <SettingsLede>
              {tr(
                'Links your personal WhatsApp account through an unofficial integration, not the Business Cloud API. WhatsApp may restrict your account.',
              )}
            </SettingsLede>
            <SettingsLede>
              {tr(
                'Install the optional WhatsApp companion on the Host before linking. No dependencies are installed automatically.',
              )}
            </SettingsLede>
          </If>
          <If when={value().provider === 'whatsapp'}>
            <SettingsLede>
              {tr(
                'Uses the WhatsApp Business Cloud API and business credentials, not personal device linking.',
              )}
            </SettingsLede>
          </If>
          <SettingsSelect
            label={tr('Bot installation')}
            value={JSON.stringify(value().installationId)}
            placeholder={tr('Select an existing bot installation.')}
            choices={owner.snapshot()!.installations.map((installation) => ({
              value: JSON.stringify(installation.id),
              title: installation.name,
            }))}
            disabled={owner.disabled()}
            change={(key) => {
              const installation = owner
                .snapshot()
                ?.installations.find((entry) => JSON.stringify(entry.id) === key);
              if (installation) owner.edit({ installationId: installation.id }, owner.action());
            }}
          />
          <If when={!owner.snapshot()!.installations.length}>
            <SettingsRow label={tr('No bot installations available')} />
          </If>
          <SettingsSwitch
            label={tr('Enabled')}
            checked={value().enabled}
            disabled={owner.disabled()}
            onPress={inputAction(({ request, enabled }) => owner.edit({ enabled }, request), {
              request: owner.action(),
              enabled: !value().enabled,
            })}
          />
          <If when={value().provider === 'feishu' && owner.usesQr()}>
            <SettingsSelect
              label={tr('Domain (feishu or lark)')}
              value={value().config.domain ?? 'feishu'}
              choices={[
                { value: 'feishu', title: 'Feishu' },
                { value: 'lark', title: 'Lark' },
              ]}
              disabled={owner.disabled()}
              change={(domain) => owner.editConfig('domain', domain, owner.action())}
            />
          </If>
          <Each
            of={
              owner.usesQr() && channelQuickProvider(value().provider)
                ? []
                : (owner.provider()?.configFields ?? [])
            }
            key={(field) => field.key}
          >
            {(field) => (
              <If
                when={value().provider === 'whatsapp_personal' && field().key === 'accountId'}
                else={
                  <SettingsInput
                    label={fieldLabel(field().label)}
                    description={field().required ? tr('Required') : tr('Optional')}
                    value={value().config[field().key] ?? ''}
                    disabled={owner.disabled()}
                    change={(text) => owner.editConfig(field().key, text, owner.action())}
                  />
                }
              >
                <If when={value().config.accountId}>
                  <SettingsRow
                    label={fieldLabel(field().label)}
                    description={value().config.accountId}
                  />
                </If>
              </If>
            )}
          </Each>
        </SettingsSection>
      </SettingsAnchor>
      {enrollment}
      <If
        when={
          owner.provider() &&
          (!owner.usesQr() ||
            value().provider === 'wechat_bridge' ||
            owner.selected()?.credentialConfigured)
        }
      >
        <SettingsAnchor id="channel-credentials">
          <SettingsSection
            title={tr('Credentials')}
            note={tr('Credentials are write-only and are never read back.')}
          >
            <SettingsRow
              label={
                owner.selected()?.credentialConfigured
                  ? tr('Credentials stored')
                  : tr('No credentials stored')
              }
            />
            <If when={owner.selected()?.credentialConfigured}>
              <SettingsSelect
                label={tr('Credential action')}
                value={value().credential}
                disabled={owner.disabled()}
                choices={[
                  { value: 'keep', title: tr('Keep credentials') },
                  { value: 'replace', title: tr('Replace credentials') },
                  { value: 'delete', title: tr('Delete credentials') },
                ].filter(
                  (choice) =>
                    value().provider !== 'whatsapp_personal' || choice.value !== 'replace',
                )}
                change={(mode) => {
                  if (mode === 'keep' || mode === 'replace' || mode === 'delete')
                    owner.credential(mode);
                }}
              />
            </If>
            <If
              when={
                value().credential === 'replace' ||
                (!owner.selected()?.credentialConfigured &&
                  (!owner.usesQr() || value().provider === 'wechat_bridge'))
              }
            >
              <Each of={owner.provider()?.secretFields ?? []} key={(field) => field.key}>
                {(field) => (
                  <SettingsInput
                    label={fieldLabel(field().label)}
                    description={field().required ? tr('Required') : tr('Optional')}
                    value={owner.secrets()[field().key] ?? ''}
                    masked
                    disabled={owner.disabled()}
                    change={(text) => owner.editSecret(field().key, text, owner.action())}
                  />
                )}
              </Each>
            </If>
            <If when={value().credential === 'delete'}>
              <SettingsRow
                label={tr('Stored credentials will be deleted when you save.')}
                tone="danger"
              />
            </If>
          </SettingsSection>
        </SettingsAnchor>
      </If>
      {connection}
      <If when={owner.selected()}>
        <SettingsAnchor id="channel-owner">
          <SettingsSection
            title={tr('Owner pairing')}
            note={tr('Only explicitly paired owners can send messages to the selected bot.')}
          >
            <SettingsRow
              label={tr('Status')}
              trailing={
                <Text style={{ ...captionTextStyle, color: C.secondary }}>
                  {tr(statuses[owner.selected()!.status] ?? 'Unknown')}
                </Text>
              }
            />
            <If
              when={owner.selected()!.pairings.length > 0}
              else={<SettingsRow label={tr('No owner pairing requests')} />}
            >
              <Each
                of={owner.selected()!.pairings}
                key={(pairing) => JSON.stringify([pairing.conversationId, pairing.senderId])}
              >
                {(pairing) => (
                  <SettingsRow
                    label={pairing().senderId}
                    description={`${tr('Conversation')}: ${pairing().conversationId}`}
                    trailing={
                      <>
                        <Text style={{ ...captionTextStyle, color: C.secondary }}>
                          {pairing().approved ? tr('Paired') : tr('Awaiting owner pairing')}
                        </Text>
                        <SettingsButton
                          label={pairing().approved ? tr('Revoke owner') : tr('Approve owner')}
                          disabled={owner.disabled() || owner.dirty()}
                          onPress={inputAction(
                            ({ source, approved, request }) =>
                              owner.pair(source, approved, request),
                            {
                              source: pairing(),
                              approved: !pairing().approved,
                              request: owner.action(),
                            },
                          )}
                        />
                      </>
                    }
                  />
                )}
              </Each>
            </If>
          </SettingsSection>
        </SettingsAnchor>
      </If>
      <If when={!owner.provider()}>
        <SettingsLede>{tr('This channel provider is unavailable.')}</SettingsLede>
      </If>
    </>
  );
}
