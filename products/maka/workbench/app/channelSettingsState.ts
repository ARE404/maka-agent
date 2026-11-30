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

import { cleanup, signal } from 'nsh';
import { randomUUID } from 'crypto';
import type { Host } from './host';
import { settingsRejection, type SettingsOperations } from './settingsOperations';
import { createSettingsDiscard } from './settingsDiscard';
import { tr } from './locale';
import { UiError } from './text';
import type { EnrollmentChannel } from './wechatEnrollmentState';
import {
  channelDraft,
  channelInstallation,
  channelQuickProvider,
  channelQrProvider,
  channelSecret,
  channelValidation,
  type ChannelAccount,
  type ChannelDraft,
  type ChannelPairing,
  type ChannelSnapshot,
} from './channelSettingsModel';

export function createChannelSettings(
  host: Host,
  operations: SettingsOperations,
  activeInstallation?: () => Promise<string[] | null>,
) {
  const snapshot = signal<ChannelSnapshot | null>(null);
  const draft = signal<ChannelDraft | null>(null);
  const secrets = signal<Record<string, string>>({});
  const loading = signal(false);
  const confirming = signal<ChannelAccount | null>(null);
  const setupMode = signal<'quick' | 'manual'>('quick');
  const usesQr = () => {
    const provider = draft()?.provider ?? '';
    return (
      channelQrProvider(provider) && (!channelQuickProvider(provider) || setupMode() === 'quick')
    );
  };
  let enrollmentAccount: string | null = null;
  let generation = 0;
  let observation = 0;
  let alive = true;
  let active: string[] | null = null;
  const action = () => generation;
  const disabled = () =>
    !alive ||
    loading() ||
    operations.busy() ||
    !operations.pendingKnown() ||
    operations.pending().length > 0;
  const selected = () => snapshot()?.channels.find((account) => account.id === draft()?.id) ?? null;
  const matchesSavedConfiguration = () => {
    const value = draft();
    const original = selected();
    if (!value || !original) return false;
    return (
      !Object.values(secrets()).some((secret) => secret !== '') &&
      value.expectedRevision === original.revision &&
      value.provider === original.provider &&
      value.credential === 'keep' &&
      JSON.stringify(value.installationId) === JSON.stringify(original.installationId) &&
      Object.keys(value.config).length === Object.keys(original.config).length &&
      Object.entries(value.config).every(([key, entry]) => original.config[key] === entry)
    );
  };
  const dirty = () =>
    !!draft()?.provider &&
    (!matchesSavedConfiguration() || draft()?.enabled !== selected()?.enabled);
  const clear = () => {
    generation += 1;
    draft.set(null);
    secrets.set({});
    confirming.set(null);
    enrollmentAccount = null;
  };
  cleanup(() => {
    alive = false;
    observation += 1;
    clear();
  });
  const discarding = createSettingsDiscard(dirty, clear);
  const load = async () => {
    const read = ++observation;
    loading.set(true);
    try {
      const next = await host.queryChannels();
      if (!alive || read !== observation) return;
      let installation: string[] | null = null;
      if (activeInstallation) {
        try {
          installation = await activeInstallation();
        } catch (reason) {
          if (alive && read === observation) operations.report(reason);
        }
      }
      if (!alive || read !== observation) return;
      const preserve = dirty();
      const selectedId = draft()?.expectedRevision ? draft()?.id : undefined;
      active = installation;
      snapshot.set(next);
      if (!preserve && selectedId) {
        const account = selected();
        generation += 1;
        draft.set(account ? channelDraft(account) : null);
      }
    } catch (reason) {
      if (alive && read === observation) operations.report(reason);
    } finally {
      if (alive && read === observation) loading.set(false);
    }
  };
  const current = (request: number) => alive && request === generation;
  const choose = (id: string | null, request: number, providerId = '') => {
    if (!current(request) || disabled()) return;
    discarding.leave(() => {
      const account = snapshot()?.channels.find((entry) => entry.id === id);
      clear();
      setupMode.set('quick');
      if (account) {
        draft.set(channelDraft(account));
        if (account.credentialConfigured) setupMode.set('manual');
      } else if (id === null) {
        if (!providerId || snapshot()?.providers.some((provider) => provider.id === providerId))
          draft.set({
            id: randomUUID(),
            expectedRevision: 0,
            provider: providerId,
            installationId: channelInstallation(snapshot()?.installations ?? [], active),
            enabled: false,
            config: providerId === 'qq' ? { connectionMode: 'gateway' } : {},
            credential: providerId && !channelQrProvider(providerId) ? 'replace' : 'keep',
          });
      }
    });
  };
  const edit = (
    change: Partial<Pick<ChannelDraft, 'installationId' | 'enabled' | 'config'>>,
    request: number,
  ) => {
    const value = draft();
    if (value && current(request) && !disabled()) draft.set({ ...value, ...change });
  };
  const changeProvider = (provider: string, request: number) => {
    const value = draft();
    if (
      !value ||
      value.expectedRevision !== 0 ||
      !current(request) ||
      disabled() ||
      !snapshot()?.providers.some((entry) => entry.id === provider)
    )
      return;
    generation += 1;
    setupMode.set('quick');
    secrets.set({});
    draft.set({
      ...value,
      provider,
      config: provider === 'qq' ? { connectionMode: 'gateway' } : {},
      credential: channelQrProvider(provider) ? 'keep' : 'replace',
    });
  };
  const editSecret = (key: string, value: string, request: number) => {
    const valueDraft = draft();
    if (
      valueDraft &&
      current(request) &&
      !disabled() &&
      (valueDraft.credential === 'replace' || !selected()?.credentialConfigured)
    ) {
      draft.set({ ...valueDraft, credential: 'replace' });
      secrets.set({ ...secrets(), [key]: value });
    }
  };
  const applied = (
    result: { kind: 'applied'; revision: number } | { kind: 'conflict' | 'rejected' },
  ) => {
    if (result.kind === 'conflict')
      throw new UiError(
        'Channel settings changed. Discard the draft and refresh before trying again.',
      );
    if (result.kind === 'rejected')
      throw new UiError(
        'The host rejected this channel change. Refresh and check the account fields.',
      );
  };
  const save = (request: number) => {
    if (!current(request) || disabled() || !dirty()) return;
    return operations.run(async () => {
      const value = draft();
      const state = snapshot();
      if (!current(request) || !value || !state) return;
      const problem = channelValidation(state, value, secrets());
      if (problem) throw new UiError(problem);
      const provider = state.providers.find((entry) => entry.id === value.provider)!;
      const secret =
        value.credential === 'replace' ? channelSecret(provider, secrets()) : undefined;
      secrets.set({});
      applied(await operations.mutate('settings', 'channelSave', value, secret));
      if (!current(request)) return;
      clear();
      await load();
    });
  };
  const saveForEnrollment = async (request: number): Promise<EnrollmentChannel | undefined> => {
    if (!current(request) || disabled() || !usesQr()) return;
    const existing = selected();
    if (existing) {
      const onlyEnabledChanged = enrollmentAccount === existing.id && matchesSavedConfiguration();
      if (!dirty() || onlyEnabledChanged)
        return {
          id: existing.id,
          revision: existing.revision,
          provider: existing.provider,
          enabled: existing.enabled,
        };
      return;
    }
    let confirmed: EnrollmentChannel | undefined;
    await operations.run(async () => {
      const value = draft();
      const state = snapshot();
      if (!current(request) || !value || !state || value.expectedRevision !== 0) return;
      const provider = state.providers.find((entry) => entry.id === value.provider);
      if (!provider || !usesQr()) return;
      const bridgeSecrets = value.provider === 'wechat_bridge' ? secrets() : {};
      const replacement = Object.values(bridgeSecrets).some((secret) => secret !== '');
      const saved: ChannelDraft = {
        ...value,
        enabled: false,
        credential: replacement ? 'replace' : 'keep',
      };
      const problem = channelValidation(state, saved, bridgeSecrets, true);
      if (problem) throw new UiError(problem);
      const secret = replacement ? channelSecret(provider, bridgeSecrets) : undefined;
      secrets.set({});
      const result = await operations.mutate('settings', 'channelSave', saved, secret);
      applied(result);
      if (!current(request)) return;
      const read = ++observation;
      const refreshed = await host.queryChannels();
      if (!current(request) || read !== observation) return;
      snapshot.set(refreshed);
      const account = refreshed.channels.find((entry) => entry.id === saved.id);
      if (
        !account ||
        account.revision !== result.revision ||
        account.enabled ||
        account.provider !== saved.provider ||
        JSON.stringify(account.installationId) !== JSON.stringify(saved.installationId)
      )
        throw new UiError(
          'Channel settings changed. Discard the draft and refresh before trying again.',
        );
      draft.set({ ...channelDraft(account), enabled: value.enabled });
      enrollmentAccount = account.id;
      confirmed = {
        id: account.id,
        revision: account.revision,
        provider: account.provider,
        enabled: account.enabled,
      };
    });
    return current(request) && !disabled() ? confirmed : undefined;
  };
  const refreshEnrollment = async () => {
    if (!alive) return;
    const request = generation;
    const value = draft();
    const preserve = !matchesSavedConfiguration();
    const read = ++observation;
    loading.set(true);
    try {
      const next = await host.queryChannels();
      if (!current(request) || read !== observation) return;
      snapshot.set(next);
      const account = next.channels.find((entry) => entry.id === value?.id);
      if (account && value && !preserve) {
        generation += 1;
        secrets.set({});
        draft.set({ ...channelDraft(account), enabled: value.enabled });
      }
    } catch (reason) {
      if (current(request)) operations.report(reason);
    } finally {
      if (alive && read === observation) loading.set(false);
    }
  };
  const pair = async (pairing: ChannelPairing, approved: boolean, request: number) => {
    const account = selected();
    if (
      !account ||
      !current(request) ||
      disabled() ||
      dirty() ||
      !account.pairings.some(
        (entry) =>
          entry.conversationId === pairing.conversationId &&
          entry.senderId === pairing.senderId &&
          (!approved || !entry.approved),
      )
    )
      return false;
    let committed = false;
    await operations.run(async () => {
      if (!current(request)) return;
      applied(
        await operations.mutate('settings', 'channelPair', {
          id: account.id,
          expectedRevision: account.revision,
          conversationId: pairing.conversationId,
          senderId: pairing.senderId,
          approved,
        }),
      );
      committed = true;
      if (current(request)) await load();
    });
    return committed;
  };
  const remove = (request: number) => {
    const account = confirming();
    if (!account || !current(request) || disabled()) return;
    return operations.run(async () => {
      if (!current(request)) return;
      applied(
        await operations.mutate('settings', 'channelRemove', {
          id: account.id,
          expectedRevision: account.revision,
        }),
      );
      if (!current(request)) return;
      clear();
      await load();
    });
  };
  // Receiver updates can arrive while a sender menu is open. Preserve the draft
  // and its action generation until the selected account's revision changes.
  const pollStatus = async () => {
    const before = selected();
    if (!before || disabled() || dirty()) return;
    const read = ++observation;
    const request = action();
    const next = await host.queryChannels();
    if (read !== observation || !current(request) || disabled() || dirty()) return;
    const account = next.channels.find((entry) => entry.id === before.id);
    snapshot.set(next);
    if (account?.revision !== before.revision) {
      generation += 1;
      draft.set(account ? channelDraft(account) : null);
    }
  };
  const refresh = () => {
    if (!alive || loading() || operations.busy() || dirty()) return;
    operations.error.set('');
    return load();
  };
  return {
    snapshot,
    draft,
    secrets,
    loading,
    confirming,
    selected,
    action,
    disabled,
    dirty,
    discarding,
    choose,
    chooseProvider: (provider: string, request: number) => choose(null, request, provider),
    setupMode,
    usesQr,
    setSetupMode(mode: 'quick' | 'manual') {
      const value = draft();
      if (!value || disabled() || mode === setupMode() || !channelQuickProvider(value.provider))
        return;
      if (value.expectedRevision !== 0) {
        setupMode.set(mode);
        return;
      }
      secrets.set({});
      setupMode.set(mode);
      draft.set({
        ...value,
        credential: mode === 'manual' ? 'replace' : 'keep',
        config:
          value.provider === 'qq' && mode === 'quick'
            ? { connectionMode: 'gateway' }
            : value.provider === 'feishu' && value.config.domain
              ? { domain: value.config.domain }
              : {},
      });
    },
    edit,
    editConfig(key: string, text: string, request: number) {
      const value = draft();
      if (!value) return;
      const config = { ...value.config };
      if (text === '') delete config[key];
      else config[key] = text;
      edit({ config }, request);
    },
    editSecret,
    changeProvider,
    save,
    saveForEnrollment,
    pollStatus,
    refreshEnrollment,
    settleEnrollment: () => operations.run(async () => {}),
    enrollmentReady: () =>
      !disabled() &&
      !!draft()?.installationId.length &&
      usesQr() &&
      (!selected() ||
        !dirty() ||
        (enrollmentAccount === selected()?.id && matchesSavedConfiguration())),
    pair,
    remove,
    refresh,
    activate: load,
    provider: () => snapshot()?.providers.find((entry) => entry.id === draft()?.provider),
    providers: () => snapshot()?.providers ?? [],
    credential(mode: ChannelDraft['credential']) {
      const value = draft();
      if (!value || disabled()) return;
      secrets.set({});
      draft.set({ ...value, credential: mode });
    },
    cancel: () => {
      if (!disabled()) discarding.leave(clear);
    },
    askRemove(request: number) {
      if (current(request) && !disabled() && !dirty()) confirming.set(selected());
    },
    cancelRemove: () => {
      if (!disabled()) confirming.set(null);
    },
    leave: (next: () => void) => {
      if (!operations.busy()) discarding.leave(next);
    },
    back() {
      if (operations.busy()) return false;
      if (confirming()) {
        confirming.set(null);
        return false;
      }
      if (discarding.back()) return false;
      if (draft()) {
        clear();
        return false;
      }
      return true;
    },
    title: () => tr('Channels'),
    recover: () =>
      operations.recover(async (original, value) => {
        if (!alive || original.endpoint !== 'settings') return;
        if (original.method === 'channelQrStart') {
          const result = await operations.mutate('settings', 'channelQrCancel', {
            enrollmentId: (value as { enrollmentId: string }).enrollmentId,
          });
          if (!result || !['cancelled', 'confirmed'].includes(result.kind))
            throw settingsRejection(result);
          if (alive) await load();
          return;
        }
        if (original.method === 'channelQrCancel' || original.method === 'channelTestConnection') {
          await load();
          return;
        }
        if (['channelSave', 'channelRemove', 'channelPair'].includes(original.method)) {
          clear();
          await load();
        }
      }),
  };
}

export type ChannelSettingsOwner = ReturnType<typeof createChannelSettings>;
