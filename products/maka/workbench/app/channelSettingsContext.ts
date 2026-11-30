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

import type { SettingsPageInput } from '../../../../packages/plugin-sdk/src/workbench-views';
import type { Host } from './host';

export type ChannelSettingsInput<Element = unknown> = SettingsPageInput<Element> & {
  channelSettings?: { activeInstallation(): Promise<string[] | null> };
};

export async function activeChannelInstallation(
  host: Pick<Host, 'query'>,
  deployment: string,
): Promise<string[] | null> {
  const bot = await host.query('agent', 'botOutbox', { limit: 0 });
  if (!bot.enabled || !bot.sessionId) return null;
  const { session } = await host.query('agent', 'observe', { sessionId: bot.sessionId });
  if (session.id !== bot.sessionId || session.dataSource.deployment !== deployment) return null;
  return session.dataSource.namespace;
}
