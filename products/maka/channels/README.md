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

# Maka channels

Standalone platform protocols for a host worker. No settings, vault, database,
account discovery, real-session fixtures, or background tasks are created.
Constructors do not connect. All network activity is explicit and asynchronous.

`TextSender::send_text(&mut self, &ReplyTarget, text)` is the common send API.
An `IncomingMessage` carries the platform, source ID, sender, plain text,
attachment-presence flag, and typed reply context. Route the reply to the same
account's sender. Context tokens are sensitive and their Debug output is redacted.
Text is not interpreted as Markdown. Oversized text is rejected before sending;
the host chooses chunking and handles partial multi-message delivery.

Receive entry points:

- `whatsapp_personal::WhatsAppPersonal` owns a private stdio child running the
  optional linked-device companion. `Worker::open_personal` accepts a Host
  `SessionStore`; startup reloads the latest vault snapshot, every authentication
  update is committed before `auth_saved`, and logout clears the session.
  Replies correlate by request ID; input acknowledgement follows Host admission.
  Cancellation stops and reaps the child. QR enrollment requires a disabled
  channel, saves with revision checks, and never exposes authentication state
  in settings snapshots. Install the optional companion dependencies explicitly
  using [the companion setup guide](../whatsapp-device/README.md).
  The separate `whatsapp` provider remains the optional Business Cloud adapter.

- `telegram::Telegram::poll(offset, cancel)` performs one long poll. Call
  `prepare_polling()` explicitly to remove a webhook without dropping updates.
- `wechat::Login` requests a QR payload and polls its status. A confirmed
  `Session` constructs `Wechat`, whose `poll(cursor, cancel)` returns a batch.
- `qq::Webhook::handle(headers, original_body, now)` verifies callbacks and returns
  an acknowledgement plus an optional message. Mount it in the host's HTTP
  server, persist/accept the message, then return the acknowledgement. `serve`
  is a loopback HTTP server using a bounded `Delivery` queue. It replies only
  after the host sends `true` on `Delivery::ack`; rejection, queue saturation,
  cancellation or a five-second admission timeout produces HTTP 503.
- `qq_gateway::QqGateway::run(messages, cancel)` handles one official Gateway
  connection; Worker owns reconnect/backoff and retains in-memory Resume state.
  The separate `sender()` shares `qq::Qq` REST/token logic. QQ defaults to webhook;
  opt in with `connectionMode: "gateway"` and omit `webhookBind`. Optional `intents`
  is a positive decimal string for app-authorized events. See
  [availability, eligibility and setup](../../../docs/qq-gateway-availability.md).
- `discord::Discord::run(messages, cancel)` maintains the gateway until cancelled
  or a terminal failure. Its bounded queue carries `Delivery` values; acknowledge
  after durable acceptance. Heartbeats continue during admission, with up to 64
  outstanding admissions and a 30-second deadline. Resume advances only through
  contiguous accepted deliveries, never just received WebSocket frames.
  `sender()` returns an independent REST sender;
  `subscribe()` observes connection state without an unbounded event history.

For polling, persist `PollBatch::next_cursor` only after accepting the entire
batch. Telegram acknowledges on the *next* getUpdates call. iLink echoes an opaque
cursor. Do not run concurrent pollers for an account. Futures are cancellation
safe for receiving; cancelling a send has an **unknown delivery outcome**.
Host policy owns polling retry/backoff, allowlists, durable deduplication (keyed by
account + conversation + source ID), and credential storage. Errors preserve HTTP,
JSON and WebSocket causes; HTTP errors strip URLs containing Telegram bot tokens.
Remote error bodies are not copied into diagnostics.

HTTP 429 (and Telegram's JSON 429) returns `Error::RateLimited` with retry delay.
No send is automatically replayed on network/5xx failure. QQ refreshes access
tokens before expiration. iLink error -14 requires fresh QR login, not a hot loop.
All HTTP responses and webhook bodies are bounded to 2 MiB; redirects are disabled.
Default endpoints are production HTTPS. `with_endpoint` constructors accept HTTPS
or literal loopback HTTP for synthetic tests; local clients bypass proxies.

Scope: text receiving/replies, attachment presence, protocol authentication and
connection lifecycle. Media upload/download, slash commands, application policy,
and UI rendering of the QR payload are deliberately not part of this crate.
The protocol crate stores no files. The Host vault owns linked-device credentials;
its rotation, revocation, and historical upgrade continuation have dedicated tests.

For QQ, `ReplyTarget::Qq::message_sequence` starts at 1. Increment it for each
distinct reply to the same group/C2C message, or use `Qq::send_reply` with a
`NonZeroU32`. Reuse the sequence only when deliberately retrying that reply.
Guild DMs use `/dms/{guild_id}/messages`, not the channel ID from the event.

Discord uses gateway v10, JSON without compression, a single shard, jittered
heartbeats with ACK detection, Identify/Resume, invalid-session and close-code
handling, five-second Identify spacing and the advertised session-start budget.
It rejects servers requiring multiple shards rather than silently missing events.
Its resume session is in memory; restarting the process cannot recover it.
Both reconnects and caller restarts may redeliver input: deduplicate durably.

Protocol references (reviewed 2026-11-30): historical Maka adapters under
`8d82007c49^:packages/runtime/src/bots`, QQ's official webhook signing and callback
specifications, Telegram Bot API, Discord's gateway documentation, and Tencent's
WeKnora iLink implementation. QQ retains signed webhooks by default and offers
opt-in Gateway based on current official onboarding, not an assumption of legacy
eligibility; historical iLink empty reply context and ignored
credential expiry were not carried forward.

- QQ signing: <https://bot.q.qq.com/wiki/develop/api-v2/dev-prepare/interface-framework/sign.html>
- QQ callbacks: <https://bot.q.qq.com/wiki/develop/api-v2/dev-prepare/interface-framework/event-emit.html>
- Telegram: <https://core.telegram.org/bots/api>
- Discord: <https://github.com/discord/discord-api-docs/blob/main/developers/events/gateway.mdx>
- iLink: <https://github.com/Tencent/WeKnora/tree/main/internal/im/wechat>

The QQ challenge test uses the official documentation's public example, not real
credentials. The exact-body dispatch signature is independently generated using
Node's OpenSSL Ed25519 implementation: the signature printed in QQ's signing page
does not verify against the displayed body, although its public-key derivation
and the separate challenge example match. No signature verification is relaxed.
Every network test uses invented tokens and literal loopback servers.

## Settings connection probes

`settings.channelTestConnection` is an explicit mutation taking a saved channel
ID and `expectedRevision`, not draft credentials. The native service reads that
account's vault credential in the selected deployment and rejects stale revisions
both before and after probing. Probing does not enable a channel, update its
status, approve senders, poll messages, or send external messages.

Successful results identify exactly the evidence obtained:

| Proof | What was verified | Not verified |
| --- | --- | --- |
| Telegram / Discord bot identity | Authenticated bot identity response | Receive permissions or message delivery |
| Slack bot identity | Bot token via `auth.test` | App token or Socket Mode |
| DingTalk / Feishu / QQ access token | Saved app credentials accepted for a valid token | Bot permissions, receive transport or delivery |
| WeCom authenticated socket | Matching successful `aibot_subscribe` acknowledgment | Message receipt or delivery |

WeCom probes require a disabled account. A process-local socket lease shared with
the receiver prevents concurrent probes or a still-stopping receiver from opening
another connection for the same bot. This does not detect receivers in other
processes or machines. WeChat, optional bridges, and both WhatsApp variants return
`unsupported/no_safe_probe` rather than claim that local configuration is remote
authentication. All probes have a 20-second overall deadline. Results contain only
typed proof/failure reasons: no credentials, access tokens, URLs or response bodies.

Run `cargo test -p maka-channels` and `cargo clippy -p maka-channels --all-targets -- -D warnings`.
Tests bind ephemeral loopback ports and use only invented credentials/payloads.
