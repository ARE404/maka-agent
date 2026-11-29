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

# QQ Bot Gateway availability

Checked **2026-11-30 (Asia/Shanghai)** against public official documentation and Tencent-owned repositories. No real accounts, credentials, bot API calls, or platform WebSocket connections were used. Local synthetic protocol tests are separate from this availability research.

## Conclusion

**Do not classify Gateway as generally retired today.** Current official onboarding explicitly offers WebSocket/Webhook selection, rather than merely preserving protocol documentation. Gateway parity is therefore officially viable for eligible bots, including the documented new-bot onboarding route; actual account eligibility and connectivity remain untested. Maka retains webhook support and adds opt-in Gateway. [1–5]

## Evidence and dates

| Source | Exact relevant quotation | What it establishes |
| --- | --- | --- |
| [1] QQ official onboarding, displayed update **2026-11-13** | “可切换 WebSocket 与 Webhook 连接方式。” | Section 8.1 explicitly describes the management-console transport selector after registration and bot creation. It recommends WebSocket for personal single-machine use and Webhook for public services. This is current onboarding guidance, not just Identify/Resume documentation. |
| [2] Official BotGo retirement notice, present in commit dated **2024-10-10**, still on `master` | “24年年底前逐步下线，后续官方不再维护。” | Announces phased WebSocket event-delivery retirement by the end of **2024**, not a verified universal shutdown on a particular day. The same notice allows existing bots to keep receiving WebSocket events during the webhook rollout. |
| [3] Current official WSS endpoint reference, displayed update **2026-07-30** | “用于获取 WSS 接入地址” | Documents `GET /gateway`; the companion page documents `GET /gateway/bot`. Endpoint documentation alone cannot establish account eligibility. |
| [4] Current Tencent `qqbot-nodejs` README, read **2026-11-30** | “WebSocket (default) — long-lived connection + heartbeat + RESUME” | Contemporary SDK guidance supports both transports. Corroboration, not an independent permission grant. |
| [5] Tencent Cloud product documentation, displayed update **2026-10-26** | “即可直接新建一个 QQ 机器人。” | Explicitly supports registration for previously unregistered QQ-platform accounts and creation of new bots. This ClawPro guide does not itself specify the transport. |
| [6] QQ official SDK guidance, displayed update **2026-07-21** | “SDK 仅提供接入参考，详情能力以官方文档能力描述为准” | Prefer current platform capability/onboarding statements over SDK examples. |

**Retirement reconciliation:** [2] is genuine historical policy, including temporary existing-app support; it does not promise permanent grandfathering or establish new-app entitlement at that time. Neither its publication date nor its end-of-2024 target is a precise new-account/new-app cutoff. The reviewed sources do not establish an actual universal shutdown date or a formal reopening/revocation date. Current explicit onboarding [1], supported by [4–5], prevents carrying the 2024 plan forward as a blanket 2026 prohibition. Do not invent a 2025 cutoff.

The current event-delivery page [7] (displayed update **2026-09-11**) still describes Identify, heartbeat and Resume. These describe mechanics, not rollout eligibility. Historical SDK/protocol examples and Maka's historical Gateway implementation likewise establish implementation precedent only, not permission to connect today.

## Eligibility and implementation boundary

- **New accounts/apps:** [1,5] document a new-bot route, not an old-app-only exception. [1] distinguishes unverified accounts (groups owned/administered by the creator), verified individuals (no public use; up to 2,000 groups), and verified enterprises (public service scopes available).
- **Historical apps:** [2]'s rollout exception is time-bounded. [1]'s current exception for historically approved bots concerns the group-count limit, not a special Gateway entitlement.
- **Per-app conditions:** use the official transport selector and permitted service scopes [1], valid AppID/AppSecret-based access credentials [6], and authorized event intents [7]. Unsupported intents can close the connection. A specific app's console/support confirmation remains a prerequisite before claiming that app works; no such check occurred here.
- **Maka decision:** implement optional Gateway transport based on current official guidance, not old code alone. Existing configurations still select signed HTTPS webhook by default. Gateway is an explicit opt-in; `appId + webhookBind` is not evidence of Gateway readiness. If a target app lacks official Gateway access, retain webhook without implementing a bypass.

## Native configuration and lifecycle

Keep credentials in the channel vault as `{"appSecret":"..."}` in either mode.
Existing webhook configuration remains `{"appId":"...","webhookBind":"127.0.0.1:32100"}`;
explicit `"connectionMode":"webhook"` is equivalent. Gateway configuration is
`{"appId":"...","connectionMode":"gateway"}` with no webhook listener.
Optional `"intents":"..."` is a positive decimal bitmask string in Gateway mode
only. The default requests guild mentions, guild direct messages, and group/C2C
events (bits 30, 12, and 25); select only the intents authorized for the app [7].
Changing Maka's setting does not change QQ's console setting. An operator must
select the matching transport in the official console; switching there takes
effect immediately [1]. No automatic fallback changes that setting.

`qq_gateway::QqGateway` discovers the official WSS endpoint, authenticates using
the existing `qq::Qq` token cache, and implements Identify, heartbeat/ACK and Resume.
Its separate REST sender shares that cache and uses the same message dispatch and
reply logic as webhook. Each `run` handles one connection; Worker owns backoff and
reconnects. Token refresh deadlines trigger reconnect/Resume with refreshed
credentials even without outbound messages. Close handling follows the current
[Tencent SDK lifecycle guidance](https://raw.githubusercontent.com/tencent-connect/qqbot-nodejs/main/USAGE.md#73-重连):
4004 refreshes credentials, invalid-session closes clear session state, 4008 waits,
and 4914/4915 require operator intervention. Protocol/intents rejection is terminal.

Resume checkpoints advance only after the host acknowledges durable acceptance.
Heartbeats remain responsive while up to 64 admissions await acknowledgement;
failed, dropped, saturated or timed-out admissions do not checkpoint the rejected
event. Replayed dispatches are accepted before RESUMED, as required by the official
protocol [7]. Session state is in memory only; a process restart identifies anew.
One shard is supported; a discovery response recommending multiple shards is
rejected explicitly rather than silently losing events. No new persisted session
payload or database migration is introduced; old webhook configs remain valid.

Synthetic TCP tests live in `products/maka/channels/tests/qq_gateway.rs`; separate
in-memory WebSocket tests in `src/qq_gateway/tests.rs` cover acknowledgement
deadlines, replay checkpoints, handshake timeout and discovery trust. Run those
without network access using `cargo test -p maka-channels --lib qq_gateway::tests`.
The upgrade harness also verifies live continuation with persisted legacy webhook
configuration followed by an explicit Gateway switch preserving vault credentials.
Tests never use real accounts, and injected HTTP endpoints may discover only literal
loopback `ws://` destinations. Production discovery accepts only QQ's documented
WSS hosts on port 443. Local protocol tests cannot prove platform acceptance of
any particular app.

## Official sources

1. QQ Bot introduction, onboarding, service scopes, and transport selection: <https://bot.q.qq.com/wiki/> (§3, §5.1, §8.1).
2. Historical BotGo notice: <https://github.com/tencent-connect/botgo/blob/42cb5b8354bbe839a507f99d19e93a0344941b94/README.md>. Commit date: <https://api.github.com/repos/tencent-connect/botgo/commits?path=README.md&per_page=3>. Still-published notice: <https://raw.githubusercontent.com/tencent-connect/botgo/master/README.md>.
3. WSS endpoints: <https://bot.q.qq.com/wiki/develop/api-v2/openapi/wss/url_get.html> and <https://bot.q.qq.com/wiki/develop/api-v2/openapi/wss/shard_url_get.html>.
4. Tencent SDK, dual-transport section: <https://raw.githubusercontent.com/tencent-connect/qqbot-nodejs/main/README.md>.
5. Tencent Cloud ClawPro QQ onboarding (product documentation, not a community post): <https://cloud.tencent.com/document/product/213/129175>.
6. QQ startup/SDK guidance: <https://bot.q.qq.com/wiki/develop/api-v2/dev-prepare/getting-started.html>.
7. QQ event-delivery protocol and intent permissions: <https://bot.q.qq.com/wiki/develop/api-v2/dev-prepare/interface-framework/event-emit.html>.

Dates above distinguish source revision dates, historical policy targets, and this research date. Displayed page-update dates do not establish when a capability launched. Moving-branch URLs describe the public contents observed during this check. No third-party tutorials or issue comments are used as policy evidence.
