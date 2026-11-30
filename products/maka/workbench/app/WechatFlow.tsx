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

import { cleanup, effect, Image, inputAction, signal, Text, View } from 'nsh';
import type { Host } from './host';
import type { ChannelSettingsOwner } from './channelSettingsState';
import type { ChannelPairing } from './channelSettingsModel';
import { createWechatEnrollment, type EnrollmentView } from './wechatEnrollmentState';
import { enrollmentText } from './wechatEnrollmentModel';
import { settingsValue } from './settingsOperations';
import { createText, errorText } from './text';
import { tr, type MessageKey } from './locale';
import { C, captionTextStyle } from './ui';
import { SettingsButton, SettingsProblem, SettingsRow, SettingsSection } from './SettingsPage';
import { wechatFlowProgress, wechatFlowStage, wechatPairingKey } from './wechatFlowModel';
import { wechatFlowText as text } from './wechatFlowText';
import { ChannelFlowHeader, ChannelMenuAction, ChannelStatusTag } from './ChannelFlowLayout';

const receiverStatuses: Record<string, MessageKey> = {
  disabled: 'Disabled',
  starting: 'Starting',
  running: 'Running',
  pairing_required: 'Awaiting owner pairing',
  credentials_required: 'Credentials required',
  reconnecting: 'Reconnecting',
  storage_unavailable: 'Storage unavailable',
  delivery_blocked: 'Delivery blocked',
  stopped: 'Stopped',
};

export function WechatFlow({ owner, host }: { owner: ChannelSettingsOwner; host: Host }) {
  const enrollment = signal<EnrollmentView>({
    state: 'idle',
    image: null,
    expiresAt: 0,
    busy: false,
  });
  const renewed = signal(false);
  const problem = createText();
  const working = signal(false);
  const chosenSender = signal<string | null>(null);
  const denied = signal<string | null>(null);
  let alive = true;
  const account = owner.selected;
  const pairing = () =>
    account()?.pairings.find((entry) => wechatPairingKey(entry) === chosenSender()) ??
    account()?.pairings.find((entry) => !entry.approved) ??
    account()?.pairings[0] ??
    null;
  const stage = () =>
    wechatFlowStage({
      enrollment: enrollment().state,
      account: account(),
      pairing: pairing(),
      renewed: renewed(),
      denied: denied(),
    });
  const disabled = () => owner.disabled() || working() || enrollment().busy;
  const backDisabled = () =>
    owner.disabled() || working() || (enrollment().busy && enrollment().state !== 'loading');
  const bot = () =>
    owner
      .snapshot()
      ?.installations.find(
        (entry) => JSON.stringify(entry.id) === JSON.stringify(owner.draft()?.installationId),
      );
  const controller = createWechatEnrollment(
    {
      mutate: async (method, input) => {
        try {
          return settingsValue((await host.settingsMutation('settings', method, input)).reply);
        } catch (reason) {
          if (alive) problem.set(errorText(reason, 'Could not read or update settings.'));
          throw reason;
        } finally {
          await owner.settleEnrollment();
        }
      },
      status: (enrollmentId) => host.queryChannelQrStatus({ enrollmentId }),
    },
    enrollment.set,
    () => {
      void owner.refreshEnrollment();
    },
  );
  effect(() => controller.select(account()));
  const polling = setInterval(() => {
    if (
      account()?.enabled &&
      !owner.dirty() &&
      !disabled() &&
      ['idle', 'confirmed', 'cancelled'].includes(enrollment().state)
    )
      void owner.pollStatus().catch(() => {});
  }, 1500);
  cleanup(() => {
    alive = false;
    clearInterval(polling);
    controller.dispose();
  });
  const start = async () => {
    if (disabled() || !owner.enrollmentReady()) return;
    renewed.set(enrollment().state === 'expired' || renewed());
    problem.set('');
    if (account()) await controller.start();
    else await controller.prepareAndStart(() => owner.saveForEnrollment(owner.action()), 'wechat');
  };
  const back = async () => {
    if (backDisabled()) return;
    if (['qr', 'renew', 'scanned', 'expired', 'error'].includes(stage())) {
      await controller.cancel();
      if (['unknown', 'conflict'].includes(enrollment().state)) owner.cancel();
      else if (enrollment().state === 'cancelled') problem.set('');
      return;
    }
    owner.cancel();
  };
  const saveEnabled = async (enabled: boolean) => {
    if (disabled() || !account()) return;
    const id = account()!.id;
    owner.edit({ enabled }, owner.action());
    await owner.save(owner.action());
    if (!owner.draft()) owner.choose(id, owner.action());
  };
  const authorize = async (source: ChannelPairing, approved: boolean, request: number) => {
    if (disabled() || owner.dirty()) return;
    chosenSender.set(wechatPairingKey(source));
    working.set(true);
    try {
      const committed = await owner.pair(source, approved, request);
      if (alive && committed) denied.set(approved ? null : wechatPairingKey(source));
    } finally {
      if (alive) working.set(false);
    }
  };
  const authorizationProblem = () =>
    account()?.status === 'credentials_required'
      ? tr('Credentials required')
      : enrollmentText(enrollment().state, 'wechat');
  const hint = () => {
    switch (stage()) {
      case 'start':
      case 'qr':
        return text('scanHint');
      case 'renew':
        return text('renewHint');
      case 'scanned':
        return text('scannedHint');
      case 'expired':
        return text('expiredHint');
      case 'error':
        return authorizationProblem();
      case 'saved':
        return text('savedHint');
      case 'ready':
        return text('readyHint');
      case 'request':
        return text('requestHint');
      case 'denied':
        return text('deniedHint');
      case 'approved':
        return text('approvedHint');
      case 'blocked':
        return text('blockedHint');
      case 'done':
        return text('doneHint');
    }
  };
  return (
    <View style={{ gap: 20 }}>
      <View style={{ gap: 18 }}>
        <ChannelFlowHeader
          path={text('path')}
          title={text(stage())}
          hint={hint()}
          backDisabled={backDisabled()}
          back={() => {
            void back();
          }}
          menu={
            <>
              <ChannelMenuAction
                label={text('back')}
                disabled={backDisabled()}
                run={() => {
                  void back();
                }}
              />
              <If when={stage() === 'start'}>
                <Each
                  of={owner.snapshot()?.installations ?? []}
                  key={(entry) => JSON.stringify(entry.id)}
                >
                  {(entry) => (
                    <ChannelMenuAction
                      label={`${text('installation')} · ${entry().name}`}
                      selected={
                        JSON.stringify(entry().id) === JSON.stringify(owner.draft()?.installationId)
                      }
                      disabled={disabled() || !!account()}
                      run={inputAction(
                        ({ installationId, request }) => owner.edit({ installationId }, request),
                        { installationId: entry().id, request: owner.action() },
                      )}
                    />
                  )}
                </Each>
              </If>
              <If when={account()?.config.accountId}>
                <Text
                  style={{ ...captionTextStyle, color: C.muted, padding: 12, userSelect: 'text' }}
                >
                  {`${text('linkedAccount')}: ${account()?.config.accountId}`}
                </Text>
              </If>
              <If when={account()?.enabled}>
                <If when={(account()?.pairings.length ?? 0) > 1}>
                  <Each of={account()!.pairings} key={wechatPairingKey}>
                    {(entry) => (
                      <ChannelMenuAction
                        label={`${text('chooseSender')} · ${entry().senderId} · ${entry().conversationId}`}
                        selected={wechatPairingKey(entry()) === wechatPairingKey(pairing()!)}
                        disabled={disabled()}
                        run={inputAction(chosenSender.set, wechatPairingKey(entry()))}
                      />
                    )}
                  </Each>
                </If>
                <If when={pairing() && stage() !== 'request'}>
                  <Text
                    style={{ ...captionTextStyle, color: C.muted, padding: 12, userSelect: 'text' }}
                  >
                    {`${text('conversation')}: ${pairing()!.conversationId}`}
                  </Text>
                </If>
                <If when={stage() === 'denied'}>
                  <ChannelMenuAction
                    label={text('approve')}
                    disabled={disabled() || owner.dirty()}
                    run={inputAction(({ source, request }) => authorize(source, true, request), {
                      source: pairing()!,
                      request: owner.action(),
                    })}
                  />
                </If>
                <ChannelMenuAction
                  label={text('refresh')}
                  disabled={disabled() || owner.dirty()}
                  run={() => {
                    void owner.refresh();
                  }}
                />
                <ChannelMenuAction
                  label={text('disable')}
                  disabled={disabled() || owner.dirty()}
                  run={() => {
                    void saveEnabled(false);
                  }}
                />
                <If when={pairing()?.approved}>
                  <ChannelMenuAction
                    label={text('revoke')}
                    danger
                    disabled={disabled() || owner.dirty()}
                    run={inputAction(({ source, request }) => authorize(source, false, request), {
                      source: pairing()!,
                      request: owner.action(),
                    })}
                  />
                </If>
              </If>
              <If
                when={
                  account() && !account()?.enabled && !['qr', 'renew', 'scanned'].includes(stage())
                }
              >
                <ChannelMenuAction
                  label={text('remove')}
                  danger
                  disabled={disabled() || owner.dirty()}
                  run={inputAction(owner.askRemove, owner.action())}
                />
              </If>
              <If when={account() && owner.dirty()}>
                <ChannelMenuAction
                  label={text('save')}
                  disabled={disabled()}
                  run={inputAction(owner.save, owner.action())}
                />
              </If>
            </>
          }
        />
        <View
          accessibilityLabel={text('progress')}
          style={{ flexDirection: 'row', gap: 3, paddingHorizontal: 12 }}
        >
          <Each of={[1, 2, 3, 4, 5]} key={(step) => String(step)}>
            {(step) => (
              <View
                style={{
                  width: 32,
                  height: 3,
                  borderRadius: 4,
                  backgroundColor:
                    step() <= (stage() === 'ready' ? 4 : wechatFlowProgress(stage()))
                      ? C.accent
                      : C.line,
                }}
              />
            )}
          </Each>
        </View>
      </View>
      <If when={problem()}>
        <SettingsProblem message={problem()} />
      </If>
      <If when={stage() === 'start'}>
        <SettingsSection surface title={text('ownership')}>
          <SettingsRow
            strongLabel
            label={text('installation')}
            description={text('installationHint')}
            trailing={<ChannelStatusTag>{bot()?.name ?? text('selectBot')}</ChannelStatusTag>}
          />
          <If when={!owner.snapshot()?.installations.length}>
            <SettingsRow label={text('noBots')} />
          </If>
        </SettingsSection>
      </If>
      <If when={stage() === 'qr' || stage() === 'renew'}>
        <SettingsSection surface title={text('authorization')}>
          <View
            style={{
              flexDirection: 'row',
              flexWrap: 'wrap',
              alignItems: 'center',
              gap: 14,
              padding: 14,
            }}
          >
            <If
              when={enrollment().image}
              else={
                <View style={{ width: 136, height: 136, justifyContent: 'center' }}>
                  <Text style={{ ...captionTextStyle, color: C.secondary }}>
                    {text('preparing')}
                  </Text>
                </View>
              }
            >
              <Image
                src={enrollment().image!}
                role="image"
                accessibilityLabel={text('scanHint')}
                style={{
                  width: 136,
                  height: 136,
                  borderRadius: 8,
                  objectFit: 'contain',
                  backgroundColor: '#ffffff',
                }}
              />
            </If>
            <View style={{ flex: 1, minWidth: 180, maxWidth: 280, gap: 8 }}>
              <Text style={{ fontSize: 14, lineHeight: 20, fontWeight: '600', color: C.text }}>
                {text('waiting')}
              </Text>
              <Text style={{ ...captionTextStyle, lineHeight: 20, color: C.secondary }}>
                {text('scanHint')}
              </Text>
            </View>
          </View>
        </SettingsSection>
      </If>
      <If when={stage() === 'scanned'}>
        <SettingsSection surface title={text('currentAuthorization')}>
          <SettingsRow
            strongLabel
            label={text('wechat')}
            description={text('start')}
            trailing={<ChannelStatusTag>{text('confirmationPending')}</ChannelStatusTag>}
          />
        </SettingsSection>
      </If>
      <If when={stage() === 'expired'}>
        <SettingsSection surface title={text('authorizationStatus')}>
          <SettingsRow
            strongLabel
            label={text('pastValidity')}
            description={text('expiredDetail')}
            status={text('expiredStatus')}
          />
        </SettingsSection>
      </If>
      <If when={stage() === 'error'}>
        <SettingsSection surface title={text('authorizationStatus')}>
          <SettingsRow label={authorizationProblem()} tone="danger" />
        </SettingsSection>
      </If>
      <If when={stage() === 'saved'}>
        <SettingsSection surface title={text('accountStatus')}>
          <SettingsRow
            strongLabel
            label={text('wechat')}
            description={text('start')}
            trailing={<ChannelStatusTag>{text('savedStatus')}</ChannelStatusTag>}
          />
          <SettingsRow
            strongLabel
            label={text('installation')}
            description={bot()?.name ?? text('selectBot')}
          />
        </SettingsSection>
      </If>
      <If when={account()?.enabled}>
        <If when={stage() === 'ready' || (stage() === 'blocked' && !pairing())}>
          <SettingsSection surface title={text('receiving')}>
            <SettingsRow
              strongLabel
              label={text('receiver')}
              description={
                account()!.status === 'running'
                  ? text('listening')
                  : tr(receiverStatuses[account()!.status] ?? 'Unknown')
              }
              trailing={
                account()!.status === 'running' ? (
                  <Text style={{ ...captionTextStyle, color: C.success, fontWeight: '500' }}>
                    {tr('Enabled')}
                  </Text>
                ) : undefined
              }
            />
            <If when={!pairing()}>
              <SettingsRow strongLabel label={text('senderRequests')} description={text('none')} />
            </If>
          </SettingsSection>
        </If>
        <If when={pairing()}>
          <SettingsSection
            surface
            title={
              stage() === 'request'
                ? text('pendingRequest')
                : stage() === 'denied'
                  ? text('requestDetails')
                  : stage() === 'blocked'
                    ? text('deliveryStatus')
                    : stage() === 'done'
                      ? pairing()!.conversationId
                      : text('permissions')
            }
          >
            <SettingsRow
              strongLabel
              label={text(stage() === 'approved' ? 'authorized' : 'sender')}
              description={pairing()!.senderId}
              trailing={
                stage() === 'denied' ? (
                  <ChannelStatusTag>{text('deniedStatus')}</ChannelStatusTag>
                ) : stage() === 'blocked' && pairing()!.approved ? (
                  <Text style={{ ...captionTextStyle, color: C.success, fontWeight: '500' }}>
                    {text('approvedStatus')}
                  </Text>
                ) : undefined
              }
            />
            <If when={stage() === 'request'}>
              <SettingsRow
                strongLabel
                label={text('conversation')}
                description={pairing()!.conversationId}
              />
            </If>
            <If when={pairing()!.approved}>
              <SettingsRow
                strongLabel
                label={
                  stage() === 'blocked'
                    ? text('outboundMessage')
                    : stage() === 'done'
                      ? (bot()?.name ?? text('installation'))
                      : text('delivery')
                }
                description={stage() === 'done' ? text('sendConfirmed') : text('awaitingProof')}
                status={stage() === 'blocked' ? text('needsReview') : undefined}
                trailing={
                  stage() === 'done' ? (
                    <Text style={{ ...captionTextStyle, color: C.success, fontWeight: '500' }}>
                      {text('deliveredStatus')}
                    </Text>
                  ) : undefined
                }
              />
            </If>
          </SettingsSection>
        </If>
      </If>
      <If when={['start', 'expired', 'error', 'saved', 'request', 'done'].includes(stage())}>
        <View
          style={{
            flexDirection: 'row',
            flexWrap: 'wrap',
            justifyContent: 'flex-end',
            gap: 8,
            borderTopWidth: 1,
            borderTopColor: C.line,
            paddingTop: 12,
          }}
        >
          <If when={stage() === 'done'}>
            <SettingsButton
              label={text('finish')}
              tone="primary"
              disabled={backDisabled()}
              onPress={() => {
                void back();
              }}
            />
          </If>
          <If when={stage() === 'start' || stage() === 'expired' || stage() === 'error'}>
            <SettingsButton
              label={text(stage() === 'start' ? 'generate' : 'regenerate')}
              tone="primary"
              disabled={
                disabled() ||
                !owner.enrollmentReady() ||
                (account() ? !controller.canStart() : !controller.canPrepare('wechat'))
              }
              onPress={() => {
                void start();
              }}
            />
          </If>
          <If when={stage() === 'saved'}>
            <SettingsButton
              label={text('enable')}
              tone="primary"
              disabled={disabled() || owner.dirty()}
              onPress={() => {
                void saveEnabled(true);
              }}
            />
          </If>
          <If when={stage() === 'request'}>
            <SettingsButton
              label={text('approve')}
              tone="primary"
              disabled={disabled() || owner.dirty()}
              onPress={inputAction(({ source, request }) => authorize(source, true, request), {
                source: pairing()!,
                request: owner.action(),
              })}
            />
          </If>
          <If when={stage() === 'request'}>
            <SettingsButton
              label={text('deny')}
              disabled={disabled() || owner.dirty()}
              onPress={inputAction(({ source, request }) => authorize(source, false, request), {
                source: pairing()!,
                request: owner.action(),
              })}
            />
          </If>
        </View>
      </If>
    </View>
  );
}
