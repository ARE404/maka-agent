# WhatsApp linked-device companion

This optional personal-account adapter preserves the behavior of the Maka fork
at `de242b43b4`, using **Baileys 6.7.23**, not the WhatsApp Business Cloud API.
It handles text and image/video captions, quoting replies, post-admission read
receipts, QR rotation, pairing restarts, and credential/Signal-key rotation.
It does not download media or replay history. No public HTTP listener is used.

## Explicit installation

The Maka distribution includes this adapter and its installer, **not Baileys,
libsignal or Node.js**. The exact fork dependency `libsignal` declares GPL-3.0;
its code is not included in Maka's default Apache distribution. Dependencies
are installed separately by the user. Review their licenses before installing.
The lockfile retains all transitive versions and integrity hashes, including
libsignal commit `bcea72df9ec34d9d9140ab30619cf479c7c144c7`.

Install Node.js 24+ and make `node` available to the Maka Host. From this directory:

```sh
node install.mjs
node main.mjs --self-test
```

This explicitly runs locked `npm ci` with lifecycle scripts and optional media
packages disabled, then imports real Baileys without connecting to WhatsApp.
The default install directory is `~/.maka/whatsapp-device`. To choose another:

```sh
node install.mjs --destination /absolute/private/whatsapp-device
MAKA_WHATSAPP_DEVICE_HOME=/absolute/private/whatsapp-device node main.mjs --self-test
```

Set `MAKA_WHATSAPP_DEVICE_HOME` in the Host's environment as well. Installation
refuses an existing destination; upgrades use a new directory, verified before
switching the environment. There is no implicit download/install at runtime.
An installation failure removes staging, not an existing installation.
`--offline` requires all locked archives to already be in npm's cache.

## Private protocol

The Host launches `node <bundle>/whatsapp-device/main.mjs`. macOS app bundles
place this directory in `Contents/Resources`; CLI archives place it beside `maka`.
Only UTF-8 NDJSON events are written to stdout; dependency console logging is
suppressed to prevent Signal secrets or library logs from contaminating it.

Input: `start {auth}`, `send {id,chatId,text,replyTo}`, `ack {id}`,
`auth_saved {id}`. Output: `qr {value}`, `auth {id,auth}`, `open {accountId}`,
`message {id,chatId,senderId,text}`, `sent {id}`, `closed {reason}`.
Auth is `{version:1,creds,keys}`, encoded with Baileys BufferJSON. The Host must
save each auth snapshot durably before returning its `auth_saved` ID. This also
applies after pairing; key writes await that acknowledgement. The companion
never writes auth to disk. Never log auth/QR frames. The Host owns private Vault
storage, channel policy, cancellation and retries after transport closures.

`ack` marks an inbound message read only after Host admission. A bounded quote
cache remains after acknowledgement; unknown/expired/cross-chat reply targets
fail instead of silently sending an unquoted reply. `sent.id` is the original
Host request ID, not the generated WhatsApp message ID. A failed send closes
the session and never emits `sent`. `logged_out` requires the Host to clear
stored auth. `dependency_missing` includes an actionable diagnostic message.
EOF and signals end the socket without logging out the linked device.

## Synthetic verification

```sh
node --test products/maka/whatsapp-device/tests/*.test.mjs
```

Synthetic tests inject sockets in-process only; production has no fake-socket
environment switch. `--self-test` exercises actual installed imports without
opening a socket. Real QR pairing/delivery requires a separately authorized
account and is not claimed by these tests.
