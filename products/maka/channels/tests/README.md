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

# Synthetic protocol tests

The four core adapter suites exercise real HTTP/WebSocket framing against
ephemeral `127.0.0.1` listeners. They never use production credentials, account
discovery, persisted sessions, or live platform services. Production-looking
URLs in rejection tests must be rejected before connecting.

```sh
cargo test -p maka-channels --test qq --test wechat --test telegram --test discord --test transport
```

| Suite | Protocol coverage |
| --- | --- |
| QQ | Independent Ed25519 vectors, unsigned URL challenge, signed raw-body callbacks, timestamp/application binding, durable admission acknowledgement, all four reply routes, token cache/expiry and non-replayed failures |
| WeChat iLink | QR request/status/confirmation/expiry, base URL trust boundary, session headers, opaque polling cursor, context-bound replies, large message IDs, API errors and cancellation |
| Telegram | Identity, explicit webhook removal, long-poll request and committed offset, topic-aware replies, typing, media normalization, rate limits, malformed responses and cancellation |
| Discord | Gateway discovery and query, Identify, heartbeat/ACK watchdog, Resume, invalid sessions, fatal close, durable sequence advancement, backpressure, admission-time heartbeats, Identify budget, REST replies and cancellation |
| Transport | Endpoint validation, redirect refusal, response size bounds and credential-safe errors |

Socket binding is required; restricted environments may fail with `EPERM` before
any protocol exchange. The suites intentionally fail rather than silently skip.
Compilation alone does not establish that these protocol scenarios pass.

Checks that do not require listeners:

```sh
cargo test -p maka-channels --lib http::tests::
cargo test -p maka-channels --test qq independent_dispatch_and_official_challenge_vectors_match
cargo test -p maka-channels --test qq webhook_signatures_bind_body_timestamp_and_application
cargo test -p maka-channels --test transport insecure_and_ambiguous_endpoints_are_rejected
cargo test -p maka-channels --test telegram utf16_limits_and_negative_offsets_are_checked_without_io
```
