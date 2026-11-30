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
import {
  SettingsButton,
  SettingsLede,
  SettingsProblem,
  SettingsRow,
  SettingsSection,
  SettingsSelect,
} from './SettingsPage';
import { wechatFlowProgress, wechatFlowStage, wechatPairingKey } from './wechatFlowModel';
import { wechatFlowText as text } from './wechatFlowText';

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
      void owner.refresh();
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
        return enrollmentText(enrollment().state, 'wechat');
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
      <Text style={{ ...captionTextStyle, color: C.muted, paddingHorizontal: 12 }}>
        {text('path')}
      </Text>
      <View style={{ gap: 8 }}>
        <Text
          role="header"
          style={{
            fontSize: 18,
            lineHeight: 24,
            fontWeight: '600',
            color: C.text,
            paddingHorizontal: 12,
          }}
        >
          {text(stage())}
        </Text>
        <SettingsLede>{hint()}</SettingsLede>
      </View>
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
                backgroundColor: step() <= wechatFlowProgress(stage()) ? C.accent : C.line,
              }}
            />
          )}
        </Each>
      </View>
      <If when={problem()}>
        <SettingsProblem message={problem()} />
      </If>
      <If when={stage() === 'start'}>
        <SettingsSection title={text('ownership')}>
          <SettingsSelect
            label={text('installation')}
            description={text('installationHint')}
            value={JSON.stringify(owner.draft()?.installationId ?? [])}
            placeholder={text('selectBot')}
            disabled={disabled() || !!account()}
            choices={(owner.snapshot()?.installations ?? []).map((entry) => ({
              value: JSON.stringify(entry.id),
              title: entry.name,
            }))}
            change={(value) => {
              const entry = owner
                .snapshot()
                ?.installations.find((item) => JSON.stringify(item.id) === value);
              if (entry) owner.edit({ installationId: entry.id }, owner.action());
            }}
          />
          <If when={!owner.snapshot()?.installations.length}>
            <SettingsRow label={text('noBots')} />
          </If>
        </SettingsSection>
      </If>
      <If when={stage() === 'qr' || stage() === 'renew'}>
        <SettingsSection title={text('authorization')}>
          <View
            style={{
              flexDirection: 'row',
              flexWrap: 'wrap',
              alignItems: 'center',
              gap: 16,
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
        <SettingsSection title={text('authorizationStatus')}>
          <SettingsRow
            label={text('wechat')}
            description={text('start')}
            status={text('waiting')}
          />
        </SettingsSection>
      </If>
      <If when={stage() === 'expired'}>
        <SettingsSection title={text('authorizationStatus')}>
          <SettingsRow
            label={text('expired')}
            description={text('expiredDetail')}
            status={text('expiredStatus')}
          />
        </SettingsSection>
      </If>
      <If when={stage() === 'error'}>
        <SettingsSection title={text('authorizationStatus')}>
          <SettingsRow label={enrollmentText(enrollment().state, 'wechat')} tone="danger" />
        </SettingsSection>
      </If>
      <If when={stage() === 'saved'}>
        <SettingsSection title={text('accountStatus')}>
          <SettingsRow label={text('wechat')} description={text('start')} status={text('saved')} />
          <If when={account()?.config.accountId}>
            <SettingsRow label={text('linkedAccount')} description={account()?.config.accountId} />
          </If>
          <SettingsRow
            label={text('installation')}
            description={bot()?.name ?? text('selectBot')}
          />
        </SettingsSection>
      </If>
      <If when={account()?.enabled}>
        <If when={stage() === 'ready' || stage() === 'blocked'}>
          <SettingsSection title={text('receiving')}>
            <SettingsRow
              label={text('receiver')}
              description={tr(receiverStatuses[account()!.status] ?? 'Unknown')}
            />
            <If when={!pairing()}>
              <SettingsRow label={text('senderRequests')} description={text('none')} />
            </If>
          </SettingsSection>
        </If>
        <If when={pairing()}>
          <SettingsSection
            title={stage() === 'request' ? text('pendingRequest') : text('permissions')}
          >
            <If when={(account()?.pairings.length ?? 0) > 1}>
              <SettingsSelect
                label={text('chooseSender')}
                value={wechatPairingKey(pairing()!)}
                disabled={disabled()}
                choices={account()!.pairings.map((entry) => ({
                  value: wechatPairingKey(entry),
                  title: `${entry.senderId} · ${entry.conversationId}`,
                }))}
                change={chosenSender.set}
              />
            </If>
            <SettingsRow
              label={text('sender')}
              description={pairing()!.senderId}
              status={pairing()!.approved ? text('authorized') : undefined}
            />
            <SettingsRow label={text('conversation')} description={pairing()!.conversationId} />
            <If when={pairing()!.approved}>
              <SettingsRow
                label={text('delivery')}
                description={stage() === 'done' ? text('sendConfirmed') : text('awaitingProof')}
              />
            </If>
          </SettingsSection>
        </If>
      </If>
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
        <SettingsButton
          label={text(stage() === 'done' ? 'finish' : 'back')}
          tone="quiet"
          disabled={backDisabled()}
          onPress={() => {
            void back();
          }}
        />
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
        <If when={stage() === 'request' || stage() === 'denied'}>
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
            tone="quiet"
            disabled={disabled() || owner.dirty()}
            onPress={inputAction(({ source, request }) => authorize(source, false, request), {
              source: pairing()!,
              request: owner.action(),
            })}
          />
        </If>
        <If when={account()?.enabled}>
          <SettingsButton
            label={text('refresh')}
            disabled={disabled() || owner.dirty()}
            onPress={() => {
              void owner.refresh();
            }}
          />
          <SettingsButton
            label={text('disable')}
            tone="quiet"
            disabled={disabled() || owner.dirty()}
            onPress={() => {
              void saveEnabled(false);
            }}
          />
          <If when={pairing()?.approved}>
            <SettingsButton
              label={text('revoke')}
              tone="danger"
              disabled={disabled() || owner.dirty()}
              onPress={inputAction(({ source, request }) => authorize(source, false, request), {
                source: pairing()!,
                request: owner.action(),
              })}
            />
          </If>
        </If>
        <If
          when={
            account() &&
            !account()?.enabled &&
            stage() !== 'qr' &&
            stage() !== 'renew' &&
            stage() !== 'scanned'
          }
        >
          <SettingsButton
            label={text('remove')}
            tone="danger"
            disabled={disabled() || owner.dirty()}
            onPress={inputAction(owner.askRemove, owner.action())}
          />
        </If>
        <If when={account() && owner.dirty()}>
          <SettingsButton
            label={text('save')}
            disabled={disabled()}
            onPress={inputAction(owner.save, owner.action())}
          />
        </If>
      </View>
    </View>
  );
}
