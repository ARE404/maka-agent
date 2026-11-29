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
  type EnrollmentChannel,
  type EnrollmentView,
} from './wechatEnrollmentState';
import { enrollmentText } from './wechatEnrollmentModel';

export function WechatEnrollment(props: {
  host: Host;
  channel?: EnrollmentChannel | null;
  disabled: boolean;
  onConfirmed(): unknown;
}) {
  const view = signal<EnrollmentView>({
    state: 'idle',
    image: null,
    expiresAt: 0,
    busy: false,
  });
  const controller = createWechatEnrollment(
    {
      mutate: async (method, input) =>
        settingsValue((await props.host.settingsMutation('settings', method, input)).reply),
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
    <If when={props.channel?.provider === 'wechat' || props.channel?.provider === 'wechat_bridge'}>
      <SettingsSection title={enrollmentText('title')}>
        <SettingsLede>{enrollmentText('hint')}</SettingsLede>
        <SettingsRow
          label={enrollmentText(view().state)}
          trailing={
            <>
              <SettingsButton
                label={enrollmentText('start')}
                disabled={props.disabled || view().busy || !controller.canStart()}
                onPress={() => {
                  void controller.start();
                }}
              />
              <If when={view().state !== 'idle' && view().state !== 'confirmed'}>
                <SettingsButton
                  label={enrollmentText('cancel')}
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
              accessibilityLabel={enrollmentText('hint')}
              style={{ width: 280, height: 280, objectFit: 'contain' }}
            />
          </View>
        </If>
      </SettingsSection>
    </If>
  );
}
