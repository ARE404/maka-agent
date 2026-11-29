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

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequest, Query, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::{net::TcpListener, sync::mpsc};

use crate::{
    CancellationToken, Delivery, Endpoint, Error, IncomingMessage, Platform, ReplyTarget, Result,
    Secret, SentMessage, TextSender,
    http::{Http, MAX_BODY},
    required, text_limit,
};

const GRAPH_ENDPOINT: &str = "https://graph.facebook.com/";
const ADMISSION_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    pub phone_number_id: String,
    pub business_account_id: String,
    pub api_version: String,
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        if !decimal_id(&self.phone_number_id) || !decimal_id(&self.business_account_id) {
            return Err(Error::Invalid(
                "WhatsApp requires numeric phone and business account IDs",
            ));
        }
        let version = self
            .api_version
            .strip_prefix('v')
            .and_then(|value| value.split_once('.'));
        if !version.is_some_and(|(major, minor)| decimal_id(major) && decimal_id(minor)) {
            return Err(Error::Invalid(
                "WhatsApp requires an explicit Graph API version, such as v25.0",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Credentials {
    pub access_token: Secret,
    pub app_secret: Secret,
    pub verify_token: Secret,
}

#[derive(Clone)]
pub struct WhatsApp {
    http: Http,
    config: Config,
    credentials: Credentials,
}

impl WhatsApp {
    pub fn new(config: Config, credentials: Credentials) -> Result<Self> {
        Self::with_endpoint(config, credentials, Endpoint::new(GRAPH_ENDPOINT)?)
    }

    pub fn with_endpoint(
        config: Config,
        credentials: Credentials,
        endpoint: Endpoint,
    ) -> Result<Self> {
        config.validate()?;
        let url = reqwest::Url::parse(endpoint.as_str())
            .map_err(|_| Error::Invalid("invalid WhatsApp endpoint"))?;
        let loopback = url.scheme() == "http"
            && url
                .host_str()
                .and_then(|host| {
                    host.trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .ok()
                })
                .is_some_and(|address| address.is_loopback());
        if endpoint.as_str() != GRAPH_ENDPOINT && !loopback {
            return Err(Error::Invalid(
                "WhatsApp endpoint must be official Graph or loopback HTTP",
            ));
        }
        Ok(Self {
            http: Http::new(endpoint)?,
            config,
            credentials,
        })
    }

    pub fn verify_challenge(
        &self,
        mode: &str,
        verify_token: &str,
        challenge: &str,
    ) -> Result<String> {
        if mode != "subscribe"
            || challenge.is_empty()
            || challenge.len() > 128
            || challenge.chars().any(char::is_control)
            || verify_token.len() > 4096
        {
            return Err(Error::Signature);
        }
        let mut expected = self.mac()?;
        expected.update(self.credentials.verify_token.expose().as_bytes());
        let mut supplied = self.mac()?;
        supplied.update(verify_token.as_bytes());
        supplied
            .verify_slice(&expected.finalize().into_bytes())
            .map_err(|_| Error::Signature)?;
        Ok(challenge.to_owned())
    }

    fn mac(&self) -> Result<Hmac<Sha256>> {
        Hmac::<Sha256>::new_from_slice(self.credentials.app_secret.expose().as_bytes())
            .map_err(|_| Error::Invalid("invalid WhatsApp app secret"))
    }

    pub fn webhook_messages(&self, signature: &str, body: &[u8]) -> Result<Vec<IncomingMessage>> {
        if body.len() > MAX_BODY {
            return Err(Error::ResponseTooLarge);
        }
        let encoded = signature.strip_prefix("sha256=").ok_or(Error::Signature)?;
        let mut digest = [0u8; 32];
        hex::decode_to_slice(encoded, &mut digest).map_err(|_| Error::Signature)?;
        let mut mac = self.mac()?;
        mac.update(body);
        mac.verify_slice(&digest).map_err(|_| Error::Signature)?;

        let payload: Value = serde_json::from_slice(body)?;
        if payload["object"] != "whatsapp_business_account" {
            return Err(Error::Protocol("unexpected WhatsApp webhook object"));
        }
        let entries = payload["entry"]
            .as_array()
            .ok_or(Error::Protocol("WhatsApp entries missing"))?;
        let mut messages = Vec::new();
        for entry in entries {
            if required(entry, "id")? != self.config.business_account_id {
                continue;
            }
            let changes = entry["changes"]
                .as_array()
                .ok_or(Error::Protocol("WhatsApp changes missing"))?;
            for change in changes {
                if change["field"] != "messages" {
                    continue;
                }
                let value = &change["value"];
                if value["messaging_product"] != "whatsapp" {
                    return Err(Error::Protocol("unexpected WhatsApp messaging product"));
                }
                if required(&value["metadata"], "phone_number_id")? != self.config.phone_number_id {
                    continue;
                }
                let Some(incoming) = value.get("messages") else {
                    continue;
                };
                let incoming = incoming
                    .as_array()
                    .ok_or(Error::Protocol("WhatsApp messages must be an array"))?;
                for message in incoming {
                    if message.get("group_id").is_some() {
                        return Err(Error::Protocol("WhatsApp group messages are not supported"));
                    }
                    let kind = required(message, "type")?;
                    let has_attachments =
                        matches!(kind, "audio" | "document" | "image" | "video" | "sticker");
                    let text = match kind {
                        "text" => required(&message["text"], "body")?,
                        "button" => required(&message["button"], "text")?,
                        "interactive" => match message["interactive"]["type"].as_str() {
                            Some("button_reply") => {
                                required(&message["interactive"]["button_reply"], "title")?
                            }
                            Some("list_reply") => {
                                required(&message["interactive"]["list_reply"], "title")?
                            }
                            _ => continue,
                        },
                        "image" | "video" | "document" => {
                            message[kind]["caption"].as_str().unwrap_or("")
                        }
                        "audio" | "sticker" => "",
                        _ => continue,
                    };
                    let sender_id = required(message, "from")?;
                    if !decimal_id(sender_id) {
                        return Err(Error::Protocol("invalid WhatsApp sender identifier"));
                    }
                    let message_id = required(message, "id")?;
                    messages.push(IncomingMessage {
                        platform: Platform::WhatsApp,
                        id: message_id.to_owned(),
                        conversation_id: format!("{}:{sender_id}", self.config.phone_number_id),
                        sender_id: sender_id.to_owned(),
                        text: text.to_owned(),
                        has_attachments,
                        reply_target: ReplyTarget::WhatsApp {
                            phone_number_id: self.config.phone_number_id.clone(),
                            user_id: sender_id.to_owned(),
                            message_id: message_id.to_owned(),
                        },
                    });
                }
            }
        }
        Ok(messages)
    }

    pub async fn send_text(&self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        text_limit(text, 4096)?;
        let ReplyTarget::WhatsApp {
            phone_number_id,
            user_id,
            message_id,
        } = target
        else {
            return Err(Error::Invalid("not a WhatsApp reply target"));
        };
        if phone_number_id != &self.config.phone_number_id
            || !decimal_id(user_id)
            || message_id.is_empty()
        {
            return Err(Error::Invalid(
                "invalid or cross-account WhatsApp reply target",
            ));
        }
        let body = json!({
            "messaging_product": "whatsapp", "recipient_type": "individual", "to": user_id,
            "type": "text", "text": {"body": text, "preview_url": false},
            "context": {"message_id": message_id},
        });
        let response = Http::json(
            self.http
                .post(
                    &[
                        &self.config.api_version,
                        &self.config.phone_number_id,
                        "messages",
                    ],
                    &body,
                )?
                .bearer_auth(self.credentials.access_token.expose()),
        )
        .await?;
        if let Some(error) = response.get("error") {
            return Err(Error::Api {
                code: error["code"]
                    .as_i64()
                    .ok_or(Error::Protocol("WhatsApp API error code missing"))?,
            });
        }
        if response["messaging_product"] != "whatsapp" {
            return Err(Error::Protocol("WhatsApp send response product missing"));
        }
        Ok(SentMessage {
            id: required(&response["messages"][0], "id")?.to_owned(),
        })
    }

    pub async fn run_webhook(
        &self,
        listener: TcpListener,
        deliveries: mpsc::Sender<Delivery>,
        cancellation: CancellationToken,
    ) -> Result<()> {
        if !listener.local_addr()?.ip().is_loopback() {
            return Err(Error::Invalid(
                "WhatsApp webhook must bind to loopback behind an HTTPS proxy",
            ));
        }
        let state = Arc::new(WebhookState {
            adapter: self.clone(),
            deliveries,
            cancellation: cancellation.clone(),
            admissions: tokio::sync::Semaphore::new(32),
        });
        let router = Router::new()
            .route("/webhook", get(challenge_handler).post(webhook_handler))
            .layer(DefaultBodyLimit::max(MAX_BODY))
            .with_state(state);
        axum::serve(listener, router)
            .with_graceful_shutdown(cancellation.cancelled_owned())
            .await?;
        Ok(())
    }
}

impl TextSender for WhatsApp {
    async fn send_text(&mut self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        WhatsApp::send_text(self, target, text).await
    }
}

fn decimal_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 64 && value.bytes().all(|byte| byte.is_ascii_digit())
}

struct WebhookState {
    adapter: WhatsApp,
    deliveries: mpsc::Sender<Delivery>,
    cancellation: CancellationToken,
    admissions: tokio::sync::Semaphore,
}

#[derive(Deserialize)]
struct ChallengeQuery {
    #[serde(rename = "hub.mode")]
    mode: Option<String>,
    #[serde(rename = "hub.verify_token")]
    verify_token: Option<String>,
    #[serde(rename = "hub.challenge")]
    challenge: Option<String>,
}

async fn challenge_handler(
    State(state): State<Arc<WebhookState>>,
    Query(query): Query<ChallengeQuery>,
) -> Response {
    let Some(mode) = query.mode.as_deref() else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(token) = query.verify_token.as_deref() else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(challenge) = query.challenge.as_deref() else {
        return StatusCode::FORBIDDEN.into_response();
    };
    match state.adapter.verify_challenge(mode, token, challenge) {
        Ok(challenge) => (StatusCode::OK, challenge).into_response(),
        Err(_) => StatusCode::FORBIDDEN.into_response(),
    }
}

async fn webhook_handler(State(state): State<Arc<WebhookState>>, request: Request) -> StatusCode {
    let Ok(_permit) = state.admissions.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    let mut signatures = request.headers().get_all("x-hub-signature-256").iter();
    let Some(signature) = signatures.next().and_then(|value| value.to_str().ok()) else {
        return StatusCode::FORBIDDEN;
    };
    if signatures.next().is_some() || signature.len() != 71 {
        return StatusCode::FORBIDDEN;
    }
    let signature = signature.to_owned();
    let body = tokio::select! {
        biased;
        _ = state.cancellation.cancelled() => return StatusCode::SERVICE_UNAVAILABLE,
        result = tokio::time::timeout(ADMISSION_TIMEOUT, Bytes::from_request(request, &())) => {
            match result {
                Ok(Ok(body)) => body,
                Ok(Err(error)) => return error.into_response().status(),
                Err(_) => return StatusCode::REQUEST_TIMEOUT,
            }
        }
    };
    let messages = match state.adapter.webhook_messages(&signature, &body) {
        Ok(messages) => messages,
        Err(Error::Signature) => return StatusCode::FORBIDDEN,
        Err(Error::ResponseTooLarge) => return StatusCode::PAYLOAD_TOO_LARGE,
        Err(_) => return StatusCode::BAD_REQUEST,
    };
    let admit = async {
        for message in messages {
            let (ack, accepted) = tokio::sync::oneshot::channel();
            if state
                .deliveries
                .send(Delivery { message, ack })
                .await
                .is_err()
                || !matches!(accepted.await, Ok(true))
            {
                return StatusCode::SERVICE_UNAVAILABLE;
            }
        }
        StatusCode::OK
    };
    tokio::select! {
        biased;
        _ = state.cancellation.cancelled() => StatusCode::SERVICE_UNAVAILABLE,
        result = tokio::time::timeout(ADMISSION_TIMEOUT, admit) => {
            result.unwrap_or(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

#[cfg(test)]
mod tests;
