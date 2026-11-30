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

import { cleanup, effect, Image, signal, View } from 'nsh';
import type { Host } from './host';
import { SettingsButton, SettingsLede, SettingsRow, SettingsSection } from './SettingsPage';
import { settingsValue } from './settingsOperations';
import {
  createWechatEnrollment,
  enrollmentRequiresDisabled,
  supportsChannelQr,
  type EnrollmentChannel,
  type EnrollmentView,
  type PrepareEnrollment,
} from './wechatEnrollmentState';
import { enrollmentText } from './wechatEnrollmentModel';

export function WechatEnrollment(props: {
  host: Host;
  channel?: EnrollmentChannel | null;
  provider?: string;
  disabled: boolean;
  prepareEnrollment?: PrepareEnrollment;
  onConfirmed(): unknown;
  onMutationSettled(): Promise<void>;
}) {
  const provider = () => props.channel?.provider ?? props.provider ?? '';
  const text = (key: Parameters<typeof enrollmentText>[0]) => enrollmentText(key, provider());
  const view = signal<EnrollmentView>({
    state: 'idle',
    image: null,
    expiresAt: 0,
    busy: false,
  });
  const controller = createWechatEnrollment(
    {
      mutate: async (method, input) => {
        try {
          return settingsValue(
            (await props.host.settingsMutation('settings', method, input)).reply,
          );
        } finally {
          await props.onMutationSettled();
        }
      },
      status: (enrollmentId) => props.host.queryChannelQrStatus({ enrollmentId }),
    },
    (next) => view.set(next),
    () => {
      void props.onConfirmed();
    },
  );
  effect(() => {
    controller.select(props.channel);
  });
  cleanup(controller.dispose);
  return (
    <If when={supportsChannelQr(provider())}>
      <SettingsSection title={text('title')}>
        <SettingsLede>
          {text(props.channel ? 'hint' : props.prepareEnrollment ? 'prepare' : 'save')}
        </SettingsLede>
        <If when={enrollmentRequiresDisabled(provider()) && props.channel?.enabled}>
          <SettingsLede>{text('disable')}</SettingsLede>
        </If>
        <SettingsRow
          label={text(view().state)}
          trailing={
            <>
              <SettingsButton
                label={text('start')}
                disabled={
                  props.disabled ||
                  view().busy ||
                  (props.channel
                    ? !controller.canStart()
                    : !props.prepareEnrollment || !controller.canPrepare(provider()))
                }
                onPress={() => {
                  if (props.disabled || view().busy) return;
                  if (props.channel) void controller.start();
                  else if (props.prepareEnrollment)
                    void controller.prepareAndStart(props.prepareEnrollment, provider());
                }}
              />
              <If when={view().state !== 'idle' && view().state !== 'confirmed'}>
                <SettingsButton
                  label={text('cancel')}
                  disabled={view().busy && view().state !== 'loading'}
                  onPress={() => {
                    void controller.cancel();
                  }}
                />
              </If>
            </>
          }
        />
        <If when={view().image}>
          <View
            style={{
              alignItems: 'flex-start',
              padding: 8,
              backgroundColor: '#ffffff',
            }}
          >
            <Image
              src={view().image!}
              role="image"
              accessibilityLabel={text('hint')}
              style={{ width: 280, height: 280, objectFit: 'contain' }}
            />
          </View>
        </If>
      </SettingsSection>
    </If>
  );
}
