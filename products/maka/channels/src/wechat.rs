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

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use crate::{
    CancellationToken, Endpoint, Error, IncomingMessage, Platform, PollBatch, ReplyTarget, Result,
    Secret, SentMessage, TextSender, http::Http, identifier, required, text_limit,
};

const BASE: &str = "https://ilinkai.weixin.qq.com/";

/// The opaque polling token is distinct from the content to render as a QR code.
#[derive(Debug)]
pub struct QrCode {
    pub token: Secret,
    pub image_content: Secret,
}

#[derive(Debug)]
pub enum QrStatus {
    Waiting,
    Scanned,
    Expired,
    Confirmed(Session),
}

/// Host-owned login result; storing this in a vault is an explicit host responsibility.
#[derive(Debug)]
pub struct Session {
    pub token: Secret,
    pub bot_id: String,
    pub user_id: String,
    pub endpoint: Endpoint,
}

pub struct Login {
    http: Http,
}

impl Login {
    pub fn new() -> Result<Self> {
        Self::with_endpoint(Endpoint::new(BASE)?)
    }

    pub fn with_endpoint(endpoint: Endpoint) -> Result<Self> {
        Ok(Self {
            http: Http::new(endpoint)?,
        })
    }

    /// Request a QR payload only; this never opens a browser or scans a code.
    pub async fn qr_code(&self, cancel: &CancellationToken) -> Result<QrCode> {
        let request = self
            .http
            .client
            .get(
                self.http
                    .endpoint
                    .url(&["ilink", "bot", "get_bot_qrcode"])?,
            )
            .query(&[("bot_type", "3")]);
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            response = Http::json(request) => response?,
        };
        check_code(&response)?;
        Ok(QrCode {
            token: Secret::new(required(&response, "qrcode")?)?,
            image_content: Secret::new(required(&response, "qrcode_img_content")?)?,
        })
    }

    /// One server-side long poll; expiration is terminal for this code, not for Login.
    pub async fn poll_qr(&self, qr: &QrCode, cancel: &CancellationToken) -> Result<QrStatus> {
        let request = self
            .http
            .client
            .get(
                self.http
                    .endpoint
                    .url(&["ilink", "bot", "get_qrcode_status"])?,
            )
            .query(&[("qrcode", qr.token.expose())])
            .header("iLink-App-ClientVersion", "1");
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            response = Http::json(request) => response?,
        };
        check_code(&response)?;
        match required(&response, "status")? {
            "wait" => Ok(QrStatus::Waiting),
            "scaned" => Ok(QrStatus::Scanned),
            "expired" => Ok(QrStatus::Expired),
            "confirmed" => {
                let endpoint = match response["baseurl"].as_str().filter(|base| !base.is_empty()) {
                    Some(base) => Endpoint::new(base)?,
                    None => self.http.endpoint.clone(),
                };
                if !self
                    .http
                    .endpoint
                    .accepts_discovered(&endpoint, "weixin.qq.com")
                {
                    return Err(Error::Protocol("untrusted iLink login base URL"));
                }
                Ok(QrStatus::Confirmed(Session {
                    token: Secret::new(required(&response, "bot_token")?)?,
                    bot_id: required(&response, "ilink_bot_id")?.into(),
                    user_id: required(&response, "ilink_user_id")?.into(),
                    endpoint,
                }))
            }
            _ => Err(Error::Protocol("unknown iLink QR status")),
        }
    }
}

/// Direct iLink HTTP client, not a local bridge. Reply context stays in each message.
#[derive(Clone)]
pub struct Wechat {
    http: Http,
    token: Secret,
}

impl Wechat {
    pub fn from_session(session: Session) -> Result<Self> {
        Self::with_endpoint(session.token, session.endpoint)
    }

    pub fn new(token: Secret) -> Result<Self> {
        Self::with_endpoint(token, Endpoint::new(BASE)?)
    }

    pub fn with_endpoint(token: Secret, endpoint: Endpoint) -> Result<Self> {
        Ok(Self {
            http: Http::new(endpoint)?,
            token,
        })
    }

    async fn call(&self, method: &str, mut body: Value) -> Result<Value> {
        body["base_info"] = json!({"channel_version":"0.1.0"});
        let request = self
            .http
            .post(&["ilink", "bot", method], &body)?
            .bearer_auth(self.token.expose())
            .header("AuthorizationType", "ilink_bot_token")
            .header(
                "X-WECHAT-UIN",
                STANDARD.encode(fastrand::u32(..).to_string()),
            );
        let response = Http::json(request).await?;
        check_code(&response)?;
        Ok(response)
    }

    pub async fn poll(
        &self,
        cursor: &str,
        cancel: &CancellationToken,
    ) -> Result<PollBatch<String>> {
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            response = self.call("getupdates", json!({"get_updates_buf":cursor})) => response?,
        };
        let next_cursor = match response.get("get_updates_buf") {
            Some(Value::String(next)) => next.clone(),
            None => cursor.into(),
            _ => return Err(Error::Protocol("invalid iLink cursor")),
        };
        let mut messages = Vec::new();
        if let Some(raw_messages) = response.get("msgs") {
            for raw in raw_messages
                .as_array()
                .ok_or(Error::Protocol("invalid iLink message list"))?
            {
                if raw["message_type"] != 1 {
                    continue;
                }
                let items = raw["item_list"]
                    .as_array()
                    .ok_or(Error::Protocol("iLink item list missing"))?;
                let mut texts = Vec::new();
                let mut has_attachments = false;
                for item in items {
                    match item["type"].as_u64() {
                        Some(1) => texts.push(required(&item["text_item"], "text")?),
                        Some(3) => {
                            has_attachments = true;
                            if let Some(text) = item["voice_item"]["text"]
                                .as_str()
                                .filter(|text| !text.is_empty())
                            {
                                texts.push(text);
                            }
                        }
                        _ => has_attachments = true,
                    }
                }
                if texts.is_empty() && !has_attachments {
                    continue;
                }
                let user_id = required(raw, "from_user_id")?.to_owned();
                let context_token = Secret::new(required(raw, "context_token")?)?;
                messages.push(IncomingMessage {
                    platform: Platform::Wechat,
                    conversation_id: user_id.clone(),
                    id: identifier(&raw["message_id"])?,
                    sender_id: user_id.clone(),
                    text: texts.join("\n"),
                    has_attachments,
                    reply_target: ReplyTarget::Wechat {
                        user_id,
                        context_token,
                    },
                });
            }
        }
        Ok(PollBatch {
            messages,
            next_cursor,
        })
    }
}

impl TextSender for Wechat {
    async fn send_text(&mut self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        text_limit(text, 4000)?;
        let ReplyTarget::Wechat {
            user_id,
            context_token,
        } = target
        else {
            return Err(Error::Invalid("not an iLink target"));
        };
        if user_id.is_empty() {
            return Err(Error::Invalid("empty iLink user ID"));
        }
        let client_id = uuid::Uuid::new_v4().to_string();
        self.call(
            "sendmessage",
            json!({"msg":{
                "from_user_id":"","to_user_id":user_id,"client_id":client_id,
                "message_type":2,"message_state":2,"context_token":context_token.expose(),
                "item_list":[{"type":1,"text_item":{"text":text}}]
            }}),
        )
        .await?;
        Ok(SentMessage { id: client_id })
    }
}

fn check_code(response: &Value) -> Result<()> {
    if !response.is_object() {
        return Err(Error::Protocol("iLink response must be an object"));
    }
    for key in ["errcode", "ret"] {
        if let Some(value) = response.get(key) {
            let code = value
                .as_i64()
                .ok_or(Error::Protocol("invalid iLink error code"))?;
            if code == -14 {
                return Err(Error::AuthenticationExpired);
            }
            if code != 0 {
                return Err(Error::Api { code });
            }
        }
    }
    Ok(())
}
