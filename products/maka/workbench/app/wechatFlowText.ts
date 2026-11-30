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

import { currentLocale } from './locale';

const messages = {
  path: [
    'Settings / Channels / WeChat',
    '设置　/　消息渠道　/　微信',
    '設定　/　訊息渠道　/　微信',
  ],
  start: ['iLink sign-in', 'iLink 扫码', 'iLink 掃碼'],
  qr: ['Scan to sign in', '扫码授权', '掃碼授權'],
  renew: ['Use the new QR code', '使用新授权码', '使用新授權碼'],
  scanned: ['Confirm on your phone', '在手机上确认', '在手機上確認'],
  expired: ['QR code expired', '授权码已过期', '授權碼已過期'],
  error: ['Sign-in needs attention', '授权需要处理', '授權需要處理'],
  saved: ['Account saved', '账号已保存', '帳號已儲存'],
  ready: ['Waiting for the first sender', '等待第一位发送者', '等待第一位傳送者'],
  request: ['Authorize this sender?', '授权这位发送者？', '授權這位傳送者？'],
  denied: ['Sender denied', '已拒绝发送者', '已拒絕傳送者'],
  approved: ['Waiting for the first reply', '等待首条回复', '等待首條回覆'],
  blocked: ['Reply delivery blocked', '回复未送达', '回覆未送達'],
  done: ['First reply delivered', '首条回复已送达', '首條回覆已送達'],
  scanHint: [
    'Scan with WeChat, then confirm sign-in on your phone.',
    '在微信里打开扫一扫，在手机上确认本次登录。',
    '在微信裡開啟掃一掃，在手機上確認本次登入。',
  ],
  renewHint: [
    'Scan this new QR code on your phone.',
    '请在手机上扫描本次授权码。',
    '請在手機上掃描本次授權碼。',
  ],
  scannedHint: [
    'Check the account and confirm this request on your phone.',
    '已识别授权请求，请核对账号后在手机上确认。',
    '已識別授權請求，請核對帳號後在手機上確認。',
  ],
  expiredHint: [
    'The old code is no longer valid. Keep this bot installation and request a new code.',
    '旧码已失效。保留当前平台与机器人安装，领取新码即可继续。',
    '舊碼已失效。保留目前平台與機器人安裝，領取新碼即可繼續。',
  ],
  savedHint: [
    'Enable receiving, then verify the inbox with a message.',
    '账号已关联。启用接收，用一条入站消息验证收件路径。',
    '帳號已關聯。啟用接收，用一條入站訊息驗證收件路徑。',
  ],
  readyHint: [
    'Send “Hello” to this bot in a direct message from your own WeChat account.',
    '请从自己的微信账号向机器人单独发送「你好」。',
    '請從自己的微信帳號向機器人單獨傳送「你好」。',
  ],
  requestHint: [
    'Check the sender and conversation. Only approve the identity you recognize.',
    '核对平台身份和会话后，仅允许选中的发送者使用此机器人。',
    '核對平台身分和對話後，僅允許選中的傳送者使用此機器人。',
  ],
  deniedHint: [
    'This sender is not allowed to start tasks with the bot.',
    '该发送者无法向机器人发起任务。',
    '該傳送者無法向機器人發起任務。',
  ],
  approvedHint: [
    'Send “Hello” again from the approved account and check the reply in the same conversation.',
    '请用已批准的账号再次发送「你好」，查看同一会话的机器人回复。',
    '請用已核准的帳號再次傳送「你好」，查看同一對話的機器人回覆。',
  ],
  blockedHint: [
    'Check the receiver network and bot permissions, then send a new message.',
    '检查接收器网络、机器人发言权限与目标会话，再发送一条新消息。',
    '檢查接收器網路、機器人發言權限與目標對話，再傳送一條新訊息。',
  ],
  doneHint: [
    'The Host confirmed a successful send to this approved sender in this conversation. This is not a read receipt.',
    'Host 已确认向此已批准发送者所在会话成功发送回复。这不是已读回执。',
    'Host 已確認向此已核准傳送者所在對話成功傳送回覆。這不是已讀回條。',
  ],
  ownership: ['Account ownership', '账号归属', '帳號歸屬'],
  installation: ['Bot installation', '机器人安装', '機器人安裝'],
  installationHint: [
    'This installation handles messages received by this account.',
    '此账号收到的消息由该安装处理。',
    '此帳號收到的訊息由該安裝處理。',
  ],
  selectBot: ['Select a bot installation', '选择机器人安装', '選擇機器人安裝'],
  noBots: [
    'Create a bot installation before signing in.',
    '请先创建机器人安装，再进行扫码登录。',
    '請先建立機器人安裝，再進行掃碼登入。',
  ],
  generate: ['Generate QR code', '生成授权码', '產生授權碼'],
  regenerate: ['Generate new code', '生成新码', '產生新碼'],
  authorization: ['Authorization code', '授权码', '授權碼'],
  authorizationStatus: ['Authorization status', '授权状态', '授權狀態'],
  currentAuthorization: ['Current authorization', '本次授权', '本次授權'],
  confirmationPending: ['Awaiting confirmation', '等待确认', '等待確認'],
  requestDetails: ['Request details', '请求详情', '請求詳情'],
  deniedStatus: ['Denied', '已拒绝', '已拒絕'],
  approvedStatus: ['Approved', '已批准', '已核准'],
  deliveredStatus: ['Delivered', '已送达', '已送達'],
  deliveryStatus: ['Delivery status', '送达状态', '送達狀態'],
  outboundMessage: ['Outbound message', '出站消息', '出站訊息'],
  needsReview: ['Needs review', '待复查', '待複查'],
  listening: ['Listening for incoming messages.', '正在监听入站消息。', '正在監聽入站訊息。'],
  savedStatus: ['Saved', '已保存', '已儲存'],
  pastValidity: ['Validity period exceeded', '超出有效期', '超出有效期'],
  waiting: ['Waiting for phone confirmation', '等待手机确认', '等待手機確認'],
  preparing: ['Preparing authorization…', '正在准备授权…', '正在準備授權…'],
  expiredStatus: ['No longer valid', '已失效', '已失效'],
  expiredDetail: [
    'Request a new authorization to continue.',
    '等待重新发起授权。',
    '等待重新發起授權。',
  ],
  accountStatus: ['Account status', '账号状态', '帳號狀態'],
  wechat: ['WeChat', '微信', '微信'],
  linkedAccount: ['Linked account', '已关联账号', '已關聯帳號'],
  enable: ['Enable and wait for a message', '启用并等待消息', '啟用並等待訊息'],
  receiving: ['Receiving status', '接收状态', '接收狀態'],
  receiver: ['Receiver', '接收器', '接收器'],
  senderRequests: ['Sender requests', '发送者请求', '傳送者請求'],
  none: ['None received yet', '尚未收到', '尚未收到'],
  pendingRequest: ['Pending request', '待批准的请求', '待核准的請求'],
  sender: ['Sender ID', '发送者 ID', '傳送者 ID'],
  conversation: ['Conversation', '会话', '對話'],
  chooseSender: ['Choose sender', '选择发送者', '選擇傳送者'],
  approve: ['Approve this sender', '批准此发送者', '核准此傳送者'],
  deny: ['Deny request', '拒绝请求', '拒絕請求'],
  permissions: ['Current permissions', '当前权限', '目前權限'],
  authorized: ['Approved sender', '已授权发送者', '已授權傳送者'],
  delivery: ['Reply delivery', '消息送达', '訊息送達'],
  awaitingProof: [
    'No successful send has been confirmed yet.',
    '尚未获得成功发送的确认。',
    '尚未取得成功傳送的確認。',
  ],
  sendConfirmed: ['Send confirmed by Host', 'Host 已确认发送', 'Host 已確認傳送'],
  back: ['Back', '返回', '返回'],
  refresh: ['Refresh status', '刷新状态', '重新整理狀態'],
  finish: ['Back to channels', '返回消息渠道', '返回訊息渠道'],
  remove: ['Remove account', '移除账号', '移除帳號'],
  revoke: ['Revoke sender', '撤销发送者授权', '撤銷傳送者授權'],
  disable: ['Disable receiving', '停用接收', '停用接收'],
  save: ['Save changes', '保存修改', '儲存修改'],
  recover: [
    'Recover the original action before trying again.',
    '请先恢复原操作，再尝试重新授权。',
    '請先復原原操作，再嘗試重新授權。',
  ],
  progress: ['Connection progress', '连接进度', '連線進度'],
} as const;

export function wechatFlowText(key: keyof typeof messages): string {
  const locale = currentLocale().toLowerCase();
  return messages[key][
    locale.startsWith('zh-tw') || locale.startsWith('zh-hk') ? 2 : locale.startsWith('zh') ? 1 : 0
  ];
}
