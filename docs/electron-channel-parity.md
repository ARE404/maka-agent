<!--
  Licensed to the Apache Software Foundation (ASF) under one
  or more contributor license agreements.  See the NOTICE file
  distributed with this work for additional information
  regarding copyright ownership.  The ASF licenses this file
  to you under the Apache License, Version 2.0 (the
  "License"); you may not use this file except in compliance
  with the License.  You may obtain a copy of the License at

      http://www.apache.org/licenses/LICENSE-2.0

  Unless required by applicable law or agreed to in writing,
  software distributed under the License is distributed on an
  "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
  KIND, either express or implied.  See the License for the
  specific language governing permissions and limitations
  under the License.
-->

# Electron channel inventory

Apache 0.2.2-incubating (eeeae5128c) registered eight providers. The fork at
de242b43b4 added WhatsApp linked-device sessions.

The last tree before the TypeScript desktop stack was removed is
`06109a97b21d799fc6168ae3dfc36be84cd4add2`. Its
`packages/core/src/bot-chat-settings.ts` lists the settings providers, and
`packages/runtime/src/bots/bot-registry.ts` constructs their bridges. The
renderer also labels support levels in `apps/desktop/src/renderer/settings/bot-chat-shared.tsx`.

| Channel | Electron receive transport | Credentials | Reply context |
| --- | --- | --- | --- |
| Telegram | Bot API long polling | BotFather token | Chat, topic and source message |
| Discord | Gateway WebSocket | Bot token and enabled intents | Channel and source message |
| Slack | Socket Mode | App-level token and bot token | Channel and root thread timestamp |
| QQ | Bot Gateway WebSocket | App ID and app secret exchanged for a bot access token | Guild channel, direct message, group or C2C target, plus event/message ID for passive replies |
| DingTalk | Stream WebSocket | Client ID and client secret | Group conversation ID or the direct sender's staff ID |
| Feishu / Lark | Official SDK long connection | App ID, app secret and region | Original chat and message, in the same region |
| WeCom | Intelligent bot WebSocket | Bot ID and secret | Original chat via the authenticated socket |
| WeChat | iLink long polling or a separately installed loopback SSE bridge | QR-bound iLink token or local bridge credentials | Account, peer and iLink context token |
| WhatsApp (fork) | Baileys linked-device connection | QR-paired companion session | Original WhatsApp chat |

In Electron, the UI labeled WeChat, Feishu and WeCom as credential checks, even
though their runtime bridges exposed receive and send methods. Its separate
`BOT_DELIVERY_PROVIDERS` list described proactive delivery. These lists answer
different questions and all registry entries belong in the native channel audit.

## Platform availability

WeChat's published iLink client uses QR bot type 3, an opaque get-updates cursor,
and a context token from the incoming conversation on replies. It handles token
expiry and QR status redirects between data centers. The Electron default of
localhost port 18400 depended on a separate bridge process. For user binding,
iLink requires the user to authorize the bot in WeChat.
[Published iLink client](https://www.npmjs.com/package/@tencent-weixin/openclaw-weixin/v/2.4.10)

QQ's current onboarding explicitly supports switching Gateway and signed HTTP
callbacks; the historical end-of-2024 phaseout notice does not establish a current
blanket ban or a precise new-account cutoff. Native Gateway is opt-in, while
existing configurations continue to use signed HTTPS webhook. See
[QQ Gateway availability and configuration](qq-gateway-availability.md) for primary
sources, eligibility limits, and the historical/current policy distinction. The callback
mode needs a reachable HTTPS address registered in the developer console and an
Ed25519 challenge response. The app's granted events determine which of guild,
group, direct and C2C messages can be received. Access to the developer console
and authorization of an individual bot are separate from local protocol tests.
[QQ event delivery](https://bot.q.qq.com/wiki/develop/api-v2/dev-prepare/interface-framework/event-emit.html)

## Binding and verifying an account

In native channel settings, choose the existing Maka Bot installation that should
answer. Select a model for that Bot, enter the platform credential (or complete
QR enrollment), and enable the account. Send the first message from the intended
chat, then approve the observed conversation/sender pair. A subsequent admitted
message can produce a reply when that Bot calls SendUser. The source message and
turn determine its destination. Retrying an external send after an ambiguous
network failure can produce a duplicate on platforms without idempotent sends.

For WeChat iLink, scan the displayed QR with the personal account and finish the
confirmation on the phone. For the local WeChat bridge, start the user's bridge
on loopback, sign in there, and supply its base URL and bearer credential in
settings. The SSE worker resumes using the last admitted event ID and timestamp
on a transport reconnect. After a Host restart, stored inbound IDs suppress
replayed messages. The bridge service must retain the messages to be replayed.

The Electron fork's personal WhatsApp path is a linked device. Its lockfile pins
Baileys 6.7.23. Scan its QR in WhatsApp under Linked devices. The separate Meta
Cloud path uses a Business phone-number ID, an access token, an app secret and a
public, verified webhook. The two paths use different account credentials.
