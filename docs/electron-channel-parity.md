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

# Electron channel onboarding parity

## Evidence boundary

This is a source-derived walkthrough of the controls actually rendered and the
handlers they invoke, not a live-account or screenshot acceptance result.
Historical platform API availability is not inferred from a successful local
test or from UI copy. No real QR authorization or message delivery was performed
for this audit.

| Baseline | Exact tree | Scope |
| --- | --- | --- |
| Apache Electron | `eeeae5128cdc7e498e2c8cae0881f138df3d8301` | Eight providers, including both WeChat paths under one provider |
| Fork Electron | `de242b43b4a095679ddc7a750a7ea2dbcf546a2e` | Nine providers; adds personal WhatsApp linked-device onboarding |
| Native | `28aa491d4cc91b8af87266d884fb9ffa4a24fcec` | Checked-in native UI, Host admission and optional companion; excludes concurrent uncommitted work |

The two Electron trees are independent comparison points, not a claim that all
Apache behavior is inherited by the fork. Do not substitute the later
pre-removal Electron tree for either requested revision. Historical paths below
are inspectable with `git show <revision>:<path>`; native paths refer to the
pinned native tree above.

## First screen and shared controls

1. In both Electron trees, `BotChatOverview` shows active channels and an
   available-platform catalog. Clicking a platform opens `BotChatChannelDetail`;
   it does not immediately start scanning or create an account. The
   `autoOpenScanLogin` exception is an E2E fixture, not the normal initial state.
2. Apache additionally shows a global message-handling selector (separate task,
   WorkHub, personal assistant), defaulting to task, and a per-channel selector
   with an inherit option. Those selectors are absent from these fork overview
   and detail components. Neither detail form selects a native Bot installation.
3. Both details show Back, platform/help text, readiness, an enable switch, an
   official setup-guide link, and runtime identity/connection/last-event/last-test
   information. The initially disabled channel cannot be enabled until its
   readiness permits it. Fields autosave; there is no shared Save-account step.
4. DingTalk, Feishu/Lark, WeCom and QQ initially select **Quick setup
   (recommended)**, with a **Manual setup** alternative. WeChat has no mode
   toggle. Telegram, Discord and Slack show their credential forms immediately.
   Fork WhatsApp is also QR-only. `BOT_ONBOARDING_PROVIDERS`, not the presence of
   a runtime adapter, determines which quick controls exist.
5. Quick setup opens `BotOnboardingModal`: QR/loading/status, privacy copy,
   refresh/cancel, regenerate after expiry/denial/error, and Done after completion.
   Open in browser appears only when the snapshot permits it and is waiting or
   scanned. Confirmation stores credentials, enables the channel and applies
   runtime effects; a saved-but-not-connected warning is distinct from success.
6. For runtime-labeled manual providers, **Test and connect** tests credentials,
   then enables and restarts the listener on success. A running listener exposes
   Test connection and Restart listener. Feishu, WeCom and WeChat are instead
   labeled `credentials` in both trees: their manual action can say **Test and
   connect** while calling only `testChannel`. Do not mistake that label, or a
   passing credential test, for an operational listener. Quick onboarding has
   its own runtime-start path.

Evidence in both Electron trees:

- `apps/desktop/src/renderer/settings/bot-chat-overview.tsx` — `BotChatOverview`.
- `apps/desktop/src/renderer/settings/bot-chat-detail.tsx` — `BotChatChannelDetail`,
  `supportsQuickOnboarding`, `canEnableBotChannel`, `botCredentialFields`.
- `apps/desktop/src/renderer/settings/bot-chat-settings-page.tsx` — `testChannel`,
  `testAndConnect`, `restartChannel`, `disconnectLinkedSession`.
- `apps/desktop/src/renderer/settings/bot-chat-shared.tsx` — `BOT_LABELS`;
  `packages/core/src/bot-onboarding.ts` — `BOT_ONBOARDING_PROVIDERS`.
- `apps/desktop/src/renderer/settings/bot-onboarding-modal.tsx` —
  `BotOnboardingModal`; `apps/desktop/src/main/bot-onboarding-main.ts` —
  `persistCredential`, `channelPatchFromCredential`,
  `createProductionBotOnboardingAdapters`.

## Platform-by-platform visible sequence

The rows describe a new, unconfigured channel. The shared readiness and warning
rules above still apply; availability of external creation services is not
verified here.

| Platform | Apache `eeeae5128c`: visible steps | Fork `de242b43b4`: visible differences |
| --- | --- | --- |
| Telegram | Read BotFather help / open setup guide → enter Telegram Bot Token → optional proxy and Allowed user IDs → Test and connect → inspect live status. Token fields are visible immediately, not behind Manual setup. | Same onboarding path, including official-flow notice, proxy and allowlist. No Telegram quick/QR option in either tree. |
| Discord | Open guide → enter Bot Token and proxy → read authentication-only proxy / system TUN notice → Test and connect. | Same sequence. No quick option; no in-app intent-permission wizard. |
| Slack | Open guide → enter `xoxb-…` Bot Token and `xapp-…` App-Level Token → Test and connect. | Same sequence; no OAuth-install or QR wizard in this form. |
| DingTalk | Quick selected → Scan to connect / Scan with DingTalk → scan and confirm → saved credentials and connection result. Alternatively Manual setup → app key and Client Secret → Test and connect. | Same controls and branching. |
| Feishu / Lark | Quick selected → choose Feishu or Lark → Scan with selected brand → confirm → result. Manual setup exposes Allowed user IDs, credential ID, App Secret and domain. | Same quick brand choice, but manual form has App ID, App Secret and domain only: no Feishu allowlist editor. Apache quick completion saves returned `open_id` into `allowedUserIds`; fork completion does not. |
| WeCom | Quick selected → Quick connect / Start quick connect → administrator scans and confirms → Bot ID/Secret saved. Manual setup exposes Bot ID and Secret, with the credential-only test behavior noted above. | Same sequence; this is intelligent-bot binding, not a group webhook URL form. |
| QQ | Quick selected → scan with mobile QQ to create/bind → confirm → AppID/AppSecret saved and Gateway started. Manual setup exposes App ID and AppSecret → Test and connect. | Same sequence. Neither Electron form offers native's webhook/Gateway selector or intents field. |
| WeChat | Scan to sign in, Local bridge QR code and Test connection are immediately available; Bot Token plus expandable advanced fields remain visible. No Quick/Manual toggle. Follow one of the two distinct paths below. | Same two paths and controls. Apache iLink completion saves the returned user into `allowedUserIds`; the fork does not. |
| WhatsApp personal | Not in this provider catalog or onboarding union. | QR-only: linked-device callout and protocol-risk warning → Scan to connect / Scan with WhatsApp → scan on phone → local session saved and listener started. Unlink WhatsApp appears once `sessionConfigured` is true. No manual token form. |

Field/control evidence is `botCredentialFields` and `BotChatChannelDetail` in
`apps/desktop/src/renderer/settings/bot-chat-detail.tsx`; displayed help/notices
come from `apps/desktop/src/renderer/locales/settings-bot-copy.ts`
(`getBotSettingsCopy`). Official links are `BOT_BRAND` in
`packages/ui/src/bot-brand.ts`. The main-process quick adapters are concrete:
DingTalk registration init/begin/poll; Feishu/Lark account registration; WeCom
`ai/qc/generate` and `query_result`; QQ `createQQBindTask` / `pollQQBindTask` in
`apps/desktop/src/main/qq-bot-scan-login.ts`. These are not generic token-entry
dialogs disguised as quick onboarding.

### Telegram: official creation guidance is not quick onboarding

In **both** Electron revisions, the clickable **View setup guide** points to
`https://core.telegram.org/bots/tutorial` (`BOT_BRAND.telegram.configDocUrl`).
The help text says to create a bot with `@BotFather`; `telegramOfficialFlow`
explains the token-based flow. `@BotFather` is rendered as text, not a dedicated
`t.me/BotFather` creation button in this form. Telegram is absent from
`BOT_ONBOARDING_PROVIDERS` in both trees. There is no scan-to-create wizard,
automatic token retrieval, or embedded BotFather conversation to reproduce.

Native has a Bot token input via `products/maka/channels/src/driver.rs`
(`PROVIDERS`) and `ChannelForm`, but no corresponding official-guide link,
BotFather help, per-channel proxy field or numeric-user allowlist editor in
the pinned UI. Those are visible gaps, not evidence that native cannot receive
Telegram messages. Native's owner approval is a separate admission mechanism.

### WeChat: official iLink and optional local bridge

Both Electron revisions expose these separately even though both are stored
under the `wechat` provider:

1. **Scan to sign in** opens `BotOnboardingModal`, whose `wechat` adapter calls
   `fetchWeChatQrcode` then `pollWeChatQrcodeStatus` in
   `apps/desktop/src/main/wechat-scan-login.ts`. It requests iLink bot type 3.
   Phone confirmation returns a bot token, base URL and bot identity;
   `channelPatchFromCredential` stores those and enables the channel. No local
   bridge daemon is required for this branch.
2. **Local bridge QR code** opens the different `WechatQrLoginModal` in
   `apps/desktop/src/renderer/settings/bot-wechat-login.tsx`. It calls
   `settings.bots.wechatQrCode()`, backed by `getWechatBridgeQrCode` in
   `packages/runtime/src/bots/wechat-bridge.ts`, to read the user's bridge QR
   endpoint. The bridge must already exist and be reachable; this action does
   not install or start it. The default bridge URL is `http://127.0.0.1:18400`.
3. `BotWeChatFields` shows Bot Token and an advanced disclosure containing
   bridge URL, App ID and App Secret (initially expanded when those advanced
   settings are already populated). Those legacy fields do not turn official
   iLink scanning into public-account provisioning.
4. `WechatBridge` chooses iLink versus bridge using `isWechatIlinkChannel`;
   iLink uses getupdates/sendmessage, whereas the bridge has its own local
   transport. The generic WeChat setup-guide link points to public-account
   documentation, not to an iLink QR creation guide. Retain that distinction
   when comparing the visible guidance.

Native deliberately splits the choices into `wechat` (**WeChat (official
iLink)**) and `wechat_bridge` (**WeChat (optional loopback bridge)** in
`products/maka/channels/src/driver.rs::PROVIDERS`. Save the account first, then
use **Show QR code** in `products/maka/workbench/app/WechatEnrollment.tsx`.
The iLink branch saves its token/session base URL; the bridge branch uses the
configured loopback URL and optional bearer credential and observes bridge
login status. `plugins/settings/native/src/wechat_enrollment.rs::acquire`
implements that distinction. Neither branch grants native owner approval.
Native does not expose Electron's public-account App ID/App Secret fields.

### WhatsApp: fork personal linking is not Business Cloud

The fork's `whatsapp` ID means **personal linked device**. Its
`createProductionBotOnboardingAdapters().whatsapp` starts
`startWhatsAppQrLogin` from `packages/runtime/src/bots/whatsapp-auth.ts`, using
the local `whatsapp/default` auth directory beneath `botDataDir`. The QR is
scanned through the phone's Linked devices flow; completion sets
`sessionConfigured` and `botUserId`, rather than accepting a Business API token.
`packages/runtime/src/bots/whatsapp-bridge.ts` supplies the linked-device
runtime. The detail includes an unofficial-protocol/account-risk notice;
`disconnectLinkedSession` requests confirmation before unlinking. This channel
is absent at Apache `eeeae5128c`.

Native has two separate choices and must not claim that one substitutes for the
other:

| Native choice | Visible sequence and prerequisites |
| --- | --- |
| `whatsapp_personal` | Select an existing Bot installation → save disabled → install the optional companion dependencies on the Host → Link device → scan through WhatsApp Linked devices → enable and save → approve the observed owner. The UI explains the unofficial integration/account risk, disallows manual credential replacement, and requires an enabled account to be disabled and saved before linking. |
| `whatsapp` (WhatsApp Business Cloud) | Enter phone-number ID, business-account ID, Graph API version, loopback webhook bind address, access token, app secret and verification token → save/enable with externally configured reachable webhook → approve the observed owner. No personal QR flow. This is an additional native path, not fork parity. |

Native personal linking is **not dependency-free**. The distribution includes
the companion/installer, not Node.js or installed Baileys/libsignal. The UI's
`companion_required` state instructs the user to run `node install.mjs` in the
Host's `whatsapp-device` directory with Node.js 24+. There is no automatic
dependency installation. See `products/maka/workbench/app/wechatEnrollmentModel.ts`
(`enrollmentText`), `products/maka/channels/src/whatsapp_personal.rs`
(`Companion::launch`, `command`), and
`products/maka/whatsapp-device/README.md`. A QR-capable UI or synthetic companion
test does not establish real-account pairing/delivery.

## Native account setup, owner approval and Maka Bot

The native UI is account-oriented rather than Electron's one settings entry
per platform. Its actual sequence is:

1. Open Channels → **Add channel account**. A new draft is disabled, has no Bot
   installation selected and defaults to the first provider (personal WhatsApp
   at the pinned baseline). Select the intended provider explicitly. Saved
   accounts expose Edit; provider selection is locked after first save.
2. Select **Bot installation** from existing enabled native agent installations
   configured with `bot: true`. An empty list is reported as **No bot
   installations available**; this form does not create an installation.
3. Enter configuration. For token-based setup choose **Replace credentials**
   before entering secrets; the initial **Keep credentials** choice does not
   expose secret inputs. Credentials are write-only, with keep/replace/delete
   choices. Save explicitly; Cancel/discard and remove confirmation are separate
   controls. For QR paths, save first and complete enrollment before enabling.
4. Enable and Save when ready; Refresh to inspect runtime status. Native does
   not have Electron's credential-test / Test and connect / Restart listener
   action stack or its initial identity/last-test metadata block. Saving valid
   fields alone does not prove remote credentials or message delivery work.
5. Send a text message from the intended platform conversation/user. It creates
   an **Owner pairing** request, not a Bot turn. Refresh, verify both sender ID
   and conversation ID, then choose **Approve owner**. **Revoke owner** removes
   that permission. Approval is for the exact pair, not all chats of the user.
6. Send a **new message after approval**. The first unapproved text is not queued
   for later replay. Changing installation/configuration or replacing/deleting
   credentials resets pairing; simply toggling Enabled does not reset it in the
   pinned store implementation.
7. The selected installation's **Maka Bot** is the persistent agent conversation,
   not Telegram's BotFather bot or another platform credential. Open Maka Bot
   from the workspace navigation and configure its model as needed; Channels
   itself has no model selector. Admission can open the registered Bot session,
   but it cannot manufacture a usable model connection. External replies come
   from that turn's explicit `SendUser` messages, not every assistant transcript
   fragment. A silent turn therefore need not yield an external reply.

Concrete native evidence:

- `products/maka/workbench/app/ChannelSettings.tsx` — `ChannelSettings`,
  `ChannelAccounts`, `ChannelForm` (initial controls, credentials, approval).
- `products/maka/workbench/app/channelSettingsState.ts` — `createChannelSettings`,
  `choose`, `changeProvider`, `save`, `pair`;
  `products/maka/workbench/app/channelSettingsModel.ts` — `channelValidation`.
- `plugins/settings/native/src/channels.rs` — `installations`, `read`, `save`;
  `plugins/settings/store/src/channels.rs` — `save_channel`, `pair_channel`,
  `channel_admit`, `channel_authorized` (reset and exact-pair admission rules).
- `plugins/agent/native/src/owner/channels.rs` — `run_channel`, `channel_dispatch`;
  `plugins/agent/native/src/owner/bot.rs` — `Bot`, `SEND_USER`, `open_bot`.
- `products/maka/workbench/app/WorkspaceBrowser.tsx` — `WorkspaceBrowser`
  (Maka Bot navigation); `products/maka/workbench/app/App.tsx` — `openBot`;
  `products/maka/workbench/app/ModelSelect.tsx` — `ModelSelect`;
  `products/maka/workbench/app/botTranscriptCore.ts` — `createBotTranscriptCore`.

Electron does **not** have this native Approve owner/Revoke owner sequence in
the audited channel settings. Its Allowed user IDs is not equivalent: Apache
`packages/runtime/src/bots/base-adapter.ts::emitIncomingMessage` filters a
nonempty allowlist, and Apache quick Feishu/WeChat seeds it from authorization.
The fork base adapter does not contain that shared gate; filtering is
provider-specific (for example `simple-bridge.ts::isAllowedUser`,
`feishu-bridge.ts::feishuMessageToEvent`, `wecom-bridge.ts::wecomTextFrameToEvent`
under `packages/runtime/src/bots`). Do not infer native-style owner approval
from an Electron token test or QR confirmation.

## Differences still present at the native baseline

| Area | Implemented native surface | Remaining difference / limitation |
| --- | --- | --- |
| Quick provisioning | QR enrollment for `wechat`, `wechat_bridge`, `whatsapp_personal` only, selected by `supportsChannelQr` in `products/maka/workbench/app/wechatEnrollmentState.ts` | No DingTalk, Feishu/Lark, WeCom or QQ scan-to-create/bind wizard. These native providers require manually provisioned credentials. |
| Guidance and networking | Schema-driven config/secret fields from `driver.rs::PROVIDERS` | No per-provider official-guide links or Electron Telegram/Discord proxy/TUN onboarding copy/fields. Feishu/Lark uses a domain input rather than a quick-flow brand toggle. |
| QQ transport | Native `qq` exposes `connectionMode` and optional intents; webhook is the default and Gateway is explicit | This is not Electron's Gateway-only setup flow. Webhook mode also needs external HTTPS reachability and console registration; the local bind field does not provide either. See [QQ Gateway availability and configuration](qq-gateway-availability.md) for the separate eligibility audit. |
| Connection UX | Explicit Save/Refresh, statuses, cancellation and pending-action recovery; QR completion still requires enable/approval as applicable | No autosave or full Electron test/restart/status-metadata parity. QR confirmation, stored credentials, running transport, approved owner and a delivered reply remain separate facts. |
| Routing | Existing installation → persistent Maka Bot → `SendUser` reply to admitted source | No reproduction of Apache's task/WorkHub/personal-assistant channel mode selectors. Platform bot creation and native Bot installation are different operations. |
| Personal WhatsApp | Optional Host companion with QR linking and stored session | Explicit external dependency install remains necessary; unofficial protocol risk remains. Business Cloud is not a replacement for this flow. |
| Message scope | Native channel path admits nonblank text and sends text replies | `run_channel` acknowledges/skips blank-text deliveries; do not promise media-only conversations, media upload/download or Electron's non-text acknowledgement UX. `products/maka/channels/README.md` defines protocol scope. |

The runtime inventory (`packages/runtime/src/bots/bot-registry.ts` in each
Electron tree, `products/maka/channels/src/driver.rs` natively) proves available
adapters, not visible onboarding parity. Likewise `BOT_LABELS` support levels and
`BOT_DELIVERY_PROVIDERS` scheduled-delivery eligibility answer different questions.
Neither is a substitute for following the rendered controls and their handlers.

## Rechecking this audit

Use the exact trees rather than the dirty worktree for reproducible comparisons:

```sh
git show eeeae5128c:apps/desktop/src/renderer/settings/bot-chat-detail.tsx
git show de242b43b4:apps/desktop/src/renderer/settings/bot-chat-detail.tsx
git diff eeeae5128c de242b43b4 -- packages/core/src/bot-onboarding.ts
git diff eeeae5128c de242b43b4 -- apps/desktop/src/main/bot-onboarding-main.ts
git show 28aa491d4cc91b8af87266d884fb9ffa4a24fcec:products/maka/workbench/app/ChannelSettings.tsx
```

Existing behavioral checks include Electron's `apps/desktop/e2e/bot-onboarding.spec.ts`
and `apps/desktop/src/main/__tests__/bot-onboarding-main.test.ts` in the historical
trees, and native `products/maka/workbench/tests/channel-settings.test.mjs`,
`plugins/settings/native/src/wechat_enrollment/tests.rs`, and
`products/maka/cli/tests/integration/native_channels.rs`. They are test entry
points, not a claim that they were run for this documentation-only audit or that
they prove live third-party authorization. Final visual and account acceptance
still requires observing the intended build and separately authorized accounts.
