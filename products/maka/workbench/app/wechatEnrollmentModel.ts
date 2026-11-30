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

import { currentLocale, tr, type MessageKey } from './locale';

const messages = {
  title: ['WeChat sign-in', '微信登录', '微信登入'],
  start: ['Show QR code', '显示二维码', '顯示 QR 碼'],
  cancel: ['Cancel sign-in', '取消登录', '取消登入'],
  hint: [
    'Scan with WeChat, then confirm on your phone.',
    '用微信扫码，然后在手机上确认。',
    '用微信掃碼，然後在手機上確認。',
  ],
  save: [
    'Save this channel first. You can leave it disabled until sign-in finishes.',
    '请先保存频道；登录完成前可保持停用。',
    '請先儲存頻道；登入完成前可保持停用。',
  ],
  prepare: [
    'Select a Bot. Showing the QR code first saves this channel disabled.',
    '选择 Bot 后获取二维码，将先保存为停用的频道。',
    '選擇 Bot 後取得 QR 碼，將先儲存為停用的頻道。',
  ],
  disable: [
    'Disable and save this channel before setup.',
    '请先停用并保存此频道，再进行配置。',
    '請先停用並儲存此頻道，再進行設定。',
  ],
  idle: ['', '', ''],
  loading: ['Preparing QR code…', '正在准备二维码…', '正在準備 QR 碼…'],
  waiting: ['Waiting for scan', '等待扫码', '等待掃碼'],
  scanned: ['Confirm sign-in on your phone', '请在手机上确认登录', '請在手機上確認登入'],
  confirmed: [
    'Signed in. Enable the channel when ready; owner pairing is still required.',
    '已登录。准备好后启用频道，仍需单独批准所有者配对。',
    '已登入。準備好後啟用頻道，仍需另外核准擁有者配對。',
  ],
  expired: [
    'QR code expired. Request a new code.',
    '二维码已过期，请重新获取。',
    'QR 碼已過期，請重新取得。',
  ],
  cancelled: ['Sign-in cancelled', '已取消登录', '已取消登入'],
  error: [
    'Sign-in could not be completed. Cancel before retrying; recover any pending settings action first.',
    '登录未完成。重试前请取消，并先恢复待确认的设置操作。',
    '登入未完成。重試前請取消，並先復原待確認的設定操作。',
  ],
  conflict: [
    'This channel changed. Reload it before signing in again.',
    '频道已更改，请刷新后重新登录。',
    '頻道已變更，請重新載入後再登入。',
  ],
  unknown: [
    'Credential storage could not be confirmed. Reload the channel before trying again.',
    '无法确认凭据是否已保存。请刷新频道后再尝试。',
    '無法確認憑證是否已儲存。請重新載入頻道後再試。',
  ],
} as const;

const whatsappMessages = {
  title: 'WhatsApp linked device',
  start: 'Link device',
  cancel: 'Cancel linking',
  hint: 'On your phone, open WhatsApp Settings (iPhone) or Menu (Android), then Linked devices > Link a device. Scan this QR code.',
  save: 'Save this channel first, then link your phone. You can leave the channel disabled until linking finishes.',
  disable: 'Disable and save this channel before linking a device.',
  loading: 'Preparing device QR code…',
  waiting: 'Waiting for device scan',
  scanned: 'Confirm device linking on your phone',
  confirmed: 'Device linked. Enable the channel when ready; owner approval is still required.',
  expired: 'Device QR code expired. Request a new code.',
  cancelled: 'Device linking cancelled',
  error:
    'Device linking failed. Cancel before retrying; recover any pending settings action first.',
  conflict: 'This channel changed. Reload it before linking again.',
  unknown:
    'Device credential storage could not be confirmed. Reload the channel before trying again.',
} satisfies Record<Exclude<keyof typeof messages, 'idle' | 'prepare'>, MessageKey>;

const quickProviders: Record<string, readonly [string, string, string]> = {
  dingtalk: ['DingTalk', '钉钉', '釘釘'],
  feishu: ['Feishu / Lark', '飞书 / Lark', '飛書 / Lark'],
  wecom: ['WeCom', '企业微信', '企業微信'],
  qq: ['QQ', 'QQ', 'QQ'],
};
const quickMessages = {
  cancel: ['Cancel setup', '取消配置', '取消設定'],
  scanned: ['Confirm setup on your phone', '请在手机上确认配置', '請在手機上確認設定'],
  confirmed: [
    'Credentials saved. Enable the channel when ready; owner approval is still required.',
    '凭据已保存。准备好后启用频道，仍需单独批准所有者配对。',
    '憑證已儲存。準備好後啟用頻道，仍需另外核准擁有者配對。',
  ],
  cancelled: ['Setup cancelled', '已取消配置', '已取消設定'],
  error: [
    'Setup could not be completed. Cancel before retrying; recover any pending settings action first.',
    '配置未完成。重试前请取消，并先恢复待确认的设置操作。',
    '設定未完成。重試前請取消，並先復原待確認的設定操作。',
  ],
  conflict: [
    'This channel changed. Reload it before setting up again.',
    '频道已更改，请刷新后重新配置。',
    '頻道已變更，請重新載入後再設定。',
  ],
} as const;

export function enrollmentText(
  key: keyof typeof messages | 'companion_required',
  provider = 'wechat',
): string {
  if (key === 'companion_required')
    return tr(
      "On the Host, open Maka's whatsapp-device directory and run node install.mjs with Node.js 24 or newer. Then retry linking.",
    );
  if (provider === 'whatsapp_personal' && key !== 'prepare')
    return key === 'idle' ? '' : tr(whatsappMessages[key]);
  const locale = currentLocale().toLowerCase();
  const index =
    locale.startsWith('zh-tw') || locale.startsWith('zh-hk') ? 2 : locale.startsWith('zh') ? 1 : 0;
  const names = quickProviders[provider];
  if (names) {
    if (key === 'title')
      return [`Connect ${names[0]}`, `连接${names[1]}`, `連線${names[2]}`][index]!;
    if (key === 'hint')
      return [
        `Scan with ${names[0]}, then confirm setup on your phone.`,
        `用${names[1]}扫码，然后在手机上确认配置。`,
        `用${names[2]}掃碼，然後在手機上確認設定。`,
      ][index]!;
    if (key in quickMessages) return quickMessages[key as keyof typeof quickMessages][index];
  }
  return messages[key][index];
}
