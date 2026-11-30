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

use std::{
    num::NonZeroU32,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use ed25519_dalek::{Signature, Signer, SigningKey};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::mpsc, time::Instant};

use crate::{
    CancellationToken, Delivery, Endpoint, Error, IncomingMessage, Platform, ReplyTarget, Result,
    Secret, SentMessage, TextSender,
    http::{Http, MAX_BODY},
    required, text_limit,
};

/// QQ's four distinct destination namespaces; guild DMs use a guild ID, not channel ID.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Conversation {
    Channel(String),
    Direct(String),
    Group(String),
    User(String),
}

/// Verified callback output. Send response only after the host accepts message.
#[derive(Debug)]
pub struct Callback {
    pub response: Value,
    pub message: Option<IncomingMessage>,
}

#[derive(Clone)]
pub struct Webhook {
    app_id: String,
    key: SigningKey,
}

impl Webhook {
    pub fn new(app_id: impl Into<String>, secret: &Secret) -> Result<Self> {
        let app_id = app_id.into();
        if app_id.is_empty() {
            return Err(Error::Invalid("QQ app ID is empty"));
        }
        let mut seed = [0; 32];
        for (index, byte) in seed.iter_mut().enumerate() {
            *byte = secret.expose().as_bytes()[index % secret.expose().len()];
        }
        Ok(Self {
            app_id,
            key: SigningKey::from_bytes(&seed),
        })
    }

    /// Verify the original bytes, never reserialized JSON. Dispatch timestamps must be
    /// within five minutes of now. The documented opcode-13 URL challenge is unsigned.
    /// If a challenge supplies signature headers, they must verify too.
    pub fn handle(&self, headers: &HeaderMap, body: &[u8], now: SystemTime) -> Result<Callback> {
        if body.len() > MAX_BODY {
            return Err(Error::ResponseTooLarge);
        }
        if headers
            .get("x-bot-appid")
            .and_then(|value| value.to_str().ok())
            != Some(&self.app_id)
        {
            return Err(Error::Signature);
        }
        let payload: Value = serde_json::from_slice(body)?;
        let opcode = payload["op"]
            .as_u64()
            .ok_or(Error::Protocol("QQ opcode missing"))?;
        if opcode != 13
            || headers.contains_key("x-signature-ed25519")
            || headers.contains_key("x-signature-timestamp")
        {
            let timestamp = headers
                .get("x-signature-timestamp")
                .and_then(|value| value.to_str().ok())
                .ok_or(Error::Signature)?;
            let seconds = timestamp.parse::<u64>().map_err(|_| Error::Signature)?;
            let now = now
                .duration_since(UNIX_EPOCH)
                .map_err(|_| Error::Signature)?
                .as_secs();
            if now.abs_diff(seconds) > 300 {
                return Err(Error::Signature);
            }
            let signature = headers
                .get("x-signature-ed25519")
                .and_then(|value| value.to_str().ok())
                .ok_or(Error::Signature)?;
            let signature = hex::decode(signature).map_err(|_| Error::Signature)?;
            let signature = Signature::from_slice(&signature).map_err(|_| Error::Signature)?;
            let mut signed = Vec::with_capacity(timestamp.len() + body.len());
            signed.extend_from_slice(timestamp.as_bytes());
            signed.extend_from_slice(body);
            self.key
                .verifying_key()
                .verify_strict(&signed, &signature)
                .map_err(|_| Error::Signature)?;
        }
        match opcode {
            13 => {
                let token = required(&payload["d"], "plain_token")?;
                let timestamp = required(&payload["d"], "event_ts")?;
                let signed = format!("{timestamp}{token}");
                Ok(Callback {
                    response: json!({"plain_token":token,"signature":hex::encode(self.key.sign(signed.as_bytes()).to_bytes())}),
                    message: None,
                })
            }
            0 => Ok(Callback {
                response: json!({"op":12,"d":0}),
                message: parse_dispatch(&payload)?,
            }),
            _ => Err(Error::Protocol("unsupported QQ webhook opcode")),
        }
    }

    /// Serve POST / on an already-bound loopback socket. Put TLS/reverse proxy in the host.
    /// A full/closed queue, rejected admission or five-second admission timeout returns 503.
    /// The host must acknowledge Delivery only after durable admission/deduplication.
    pub async fn serve(
        self,
        listener: TcpListener,
        messages: mpsc::Sender<Delivery>,
        cancel: CancellationToken,
    ) -> Result<()> {
        if !listener.local_addr()?.ip().is_loopback() {
            return Err(Error::Invalid(
                "QQ HTTP listener must be loopback behind TLS",
            ));
        }
        let router = Router::new()
            .route("/", post(callback))
            .layer(DefaultBodyLimit::max(MAX_BODY))
            .with_state((self, messages, cancel.clone()));
        axum::serve(listener, router)
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await?;
        Ok(())
    }
}

async fn callback(
    State((webhook, messages, cancel)): State<(Webhook, mpsc::Sender<Delivery>, CancellationToken)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match webhook.handle(&headers, &body, SystemTime::now()) {
        Ok(callback) => {
            if let Some(message) = callback.message {
                let (ack, admitted) = tokio::sync::oneshot::channel();
                if messages.try_send(Delivery { message, ack }).is_err() {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                let accepted = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => false,
                    result = tokio::time::timeout(Duration::from_secs(5), admitted) => matches!(result, Ok(Ok(true))),
                };
                if !accepted {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
            }
            Json(callback.response).into_response()
        }
        Err(Error::Signature) => StatusCode::UNAUTHORIZED.into_response(),
        Err(Error::ResponseTooLarge) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

pub(crate) fn parse_dispatch(payload: &Value) -> Result<Option<IncomingMessage>> {
    let kind = required(payload, "t")?;
    let data = &payload["d"];
    if data["author"]["bot"] == true {
        return Ok(None);
    }
    let (conversation, sender) = match kind {
        "AT_MESSAGE_CREATE" | "MESSAGE_CREATE" => (
            Conversation::Channel(required(data, "channel_id")?.into()),
            required(&data["author"], "id")?,
        ),
        "DIRECT_MESSAGE_CREATE" => (
            Conversation::Direct(required(data, "guild_id")?.into()),
            required(&data["author"], "id")?,
        ),
        "GROUP_AT_MESSAGE_CREATE" => (
            Conversation::Group(required(data, "group_openid")?.into()),
            required(&data["author"], "member_openid")?,
        ),
        "C2C_MESSAGE_CREATE" => {
            let sender = required(&data["author"], "user_openid")?;
            (Conversation::User(sender.into()), sender)
        }
        _ => return Ok(None),
    };
    let id = required(data, "id")?.to_owned();
    let reply_target = ReplyTarget::Qq {
        conversation,
        message_id: id.clone(),
        message_sequence: 1,
    };
    Ok(Some(IncomingMessage {
        conversation_id: reply_target.conversation_id(),
        platform: Platform::Qq,
        id: id.clone(),
        sender_id: sender.into(),
        text: data["content"].as_str().unwrap_or("").into(),
        has_attachments: data["attachments"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        reply_target,
    }))
}

struct AccessToken {
    value: Secret,
    refresh_at: Instant,
}

/// QQ REST sender. A single worker serializes token refresh and reply sequence allocation.
pub struct Qq {
    http: Http,
    token_endpoint: Endpoint,
    app_id: String,
    secret: Secret,
    access: Option<AccessToken>,
}

impl Qq {
    pub fn new(app_id: impl Into<String>, secret: Secret) -> Result<Self> {
        Self::with_endpoints(
            app_id,
            secret,
            Endpoint::new("https://api.sgroup.qq.com/")?,
            Endpoint::new("https://bots.qq.com/app/")?,
        )
    }

    /// token_endpoint is the base containing getAppAccessToken (normally /app/).
    pub fn with_endpoints(
        app_id: impl Into<String>,
        secret: Secret,
        api: Endpoint,
        token_endpoint: Endpoint,
    ) -> Result<Self> {
        let app_id = app_id.into();
        if app_id.trim().is_empty() {
            return Err(Error::Invalid("QQ app ID is empty"));
        }
        Ok(Self {
            http: Http::new(api)?,
            token_endpoint,
            app_id,
            secret,
            access: None,
        })
    }

    pub(crate) async fn gateway_connection(
        &mut self,
        refresh: bool,
    ) -> Result<(Value, Secret, Instant)> {
        if refresh {
            self.access = None;
        }
        let authorization = format!("QQBot {}", self.token().await?);
        let response = Http::json(
            self.http
                .client
                .get(self.http.endpoint.url(&["gateway", "bot"])?)
                .header("Authorization", authorization)
                .header("X-Union-Appid", &self.app_id),
        )
        .await;
        if matches!(response, Err(Error::HttpStatus(401))) {
            self.access = None;
        }
        let response = response?;
        check_code(&response)?;
        let access = self.access.as_ref().expect("token refreshed above");
        Ok((response, access.value.clone(), access.refresh_at))
    }

    pub async fn verify_credentials(&mut self) -> Result<()> {
        self.token().await.map(|_| ())
    }

    async fn token(&mut self) -> Result<&str> {
        if self
            .access
            .as_ref()
            .is_none_or(|access| Instant::now() >= access.refresh_at)
        {
            let response = Http::json(
                self.http
                    .client
                    .post(self.token_endpoint.url(&["getAppAccessToken"])?)
                    .json(&json!({
                        "appId":self.app_id,"clientSecret":self.secret.expose()
                    })),
            )
            .await?;
            check_code(&response)?;
            let value = Secret::new(required(&response, "access_token")?)?;
            let lifetime = response["expires_in"]
                .as_u64()
                .or_else(|| response["expires_in"].as_str()?.parse().ok())
                .filter(|seconds| *seconds > 0)
                .ok_or(Error::Protocol("invalid QQ token lifetime"))?;
            let refresh_at = Instant::now()
                .checked_add(Duration::from_secs(lifetime - (lifetime / 10).min(60)))
                .ok_or(Error::Protocol("QQ token lifetime overflow"))?;
            self.access = Some(AccessToken { value, refresh_at });
        }
        Ok(self
            .access
            .as_ref()
            .expect("token refreshed above")
            .value
            .expose())
    }

    /// Explicit sequence is required for multiple replies to the same QQ group/C2C input.
    /// Reuse the same sequence for an intentional retry; increment for a new reply.
    pub async fn send_reply(
        &mut self,
        target: &ReplyTarget,
        text: &str,
        sequence: NonZeroU32,
    ) -> Result<SentMessage> {
        text_limit(text, 4000)?;
        let ReplyTarget::Qq {
            conversation,
            message_id,
            ..
        } = target
        else {
            return Err(Error::Invalid("not a QQ target"));
        };
        if message_id.is_empty() {
            return Err(Error::Invalid("QQ reply message ID is empty"));
        }
        let segments = match conversation {
            Conversation::Channel(id) => vec!["channels", id, "messages"],
            Conversation::Direct(id) => vec!["dms", id, "messages"],
            Conversation::Group(id) => vec!["v2", "groups", id, "messages"],
            Conversation::User(id) => vec!["v2", "users", id, "messages"],
        };
        let mut body = json!({"content":text,"msg_id":message_id});
        if matches!(conversation, Conversation::Group(_) | Conversation::User(_)) {
            body["msg_type"] = json!(0);
            body["msg_seq"] = json!(sequence.get());
        }
        let request = self.http.post(&segments, &body)?;
        let auth = format!("QQBot {}", self.token().await?);
        let response = Http::json(
            request
                .header("Authorization", auth)
                .header("X-Union-Appid", &self.app_id),
        )
        .await;
        if matches!(response, Err(Error::HttpStatus(401))) {
            self.access = None;
        }
        let response = response?;
        check_code(&response)?;
        Ok(SentMessage {
            id: required(&response, "id")?.into(),
        })
    }
}

impl TextSender for Qq {
    async fn send_text(&mut self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        let ReplyTarget::Qq {
            message_sequence, ..
        } = target
        else {
            return Err(Error::Invalid("not a QQ target"));
        };
        let sequence = NonZeroU32::new(*message_sequence)
            .ok_or(Error::Invalid("QQ reply sequence must be positive"))?;
        self.send_reply(target, text, sequence).await
    }
}

fn check_code(response: &Value) -> Result<()> {
    if let Some(value) = response.get("code") {
        let code = value
            .as_i64()
            .ok_or(Error::Protocol("invalid QQ error code"))?;
        if code != 0 {
            return Err(Error::Api { code });
        }
    }
    Ok(())
}
