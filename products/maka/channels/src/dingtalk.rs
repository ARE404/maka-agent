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
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, oneshot},
    time::{Instant, interval_at, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

use crate::{
    CancellationToken, Delivery, Endpoint, Error, IncomingMessage, Platform, ReplyTarget, Result,
    Secret, SentMessage, TextSender, http::Http, required, text_limit,
};

const BOT_TOPIC: &str = "/v1.0/im/bot/messages/get";
const GROUP_SEND: &str = "/v1.0/robot/groupMessages/send";
const DIRECT_SEND: &str = "/v1.0/robot/oToMessages/batchSend";
const MAX_PENDING: usize = 64;
const IO_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Conversation {
    Group {
        conversation_id: String,
    },
    Direct {
        conversation_id: String,
        staff_id: String,
    },
}

#[derive(Clone)]
struct CachedToken {
    value: Secret,
    expires_at: Instant,
}

#[derive(Clone)]
pub struct DingTalk {
    http: Http,
    app_id: String,
    secret: Secret,
    robot_code: String,
    token: Arc<Mutex<Option<CachedToken>>>,
    heartbeat_interval: Duration,
}

impl DingTalk {
    pub fn new(app_id: String, secret: Secret) -> Result<Self> {
        Self::with_endpoint(app_id, secret, Endpoint::new("https://api.dingtalk.com")?)
    }

    pub fn with_endpoint(app_id: String, secret: Secret, endpoint: Endpoint) -> Result<Self> {
        if app_id.trim().is_empty() {
            return Err(Error::Invalid("DingTalk app ID is required"));
        }
        Ok(Self {
            http: Http::new(endpoint)?,
            robot_code: app_id.clone(),
            app_id,
            secret,
            token: Arc::new(Mutex::new(None)),
            heartbeat_interval: Duration::from_secs(30),
        })
    }

    pub fn with_robot_code(mut self, robot_code: String) -> Result<Self> {
        if robot_code.trim().is_empty() {
            return Err(Error::Invalid("DingTalk robot code is required"));
        }
        self.robot_code = robot_code;
        Ok(self)
    }

    pub async fn receive(
        &self,
        tx: mpsc::Sender<Delivery>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            _ = tx.closed() => Err(Error::Backpressure),
            result = self.connection(&tx) => result,
        }
    }

    async fn connection(&self, tx: &mpsc::Sender<Delivery>) -> Result<()> {
        let opened = Http::json(
            self.http
                .post(
                    &["v1.0", "gateway", "connections", "open"],
                    &json!({
                        "clientId": self.app_id,
                        "clientSecret": self.secret.expose(),
                        "subscriptions": [{"type": "CALLBACK", "topic": BOT_TOPIC}],
                        "ua": "maka-channels/0.3.0",
                    }),
                )?
                .timeout(IO_TIMEOUT),
        )
        .await?;
        let endpoint = required(&opened, "endpoint")?;
        let mut url = self.stream_url(endpoint)?;
        url.query_pairs_mut()
            .append_pair("ticket", required(&opened, "ticket")?);
        let config = WebSocketConfig::default()
            .max_message_size(Some(2 * 1024 * 1024))
            .max_frame_size(Some(2 * 1024 * 1024));
        let (socket, _) = timeout(
            IO_TIMEOUT,
            connect_async_with_config(url.as_str(), Some(config), false),
        )
        .await
        .map_err(|_| Error::HandshakeTimeout)??;
        self.session(socket, tx).await
    }

    async fn session<Transport>(
        &self,
        mut socket: WebSocketStream<Transport>,
        tx: &mpsc::Sender<Delivery>,
    ) -> Result<()>
    where
        Transport: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let mut pending = FuturesUnordered::new();
        let mut heartbeat = interval_at(
            Instant::now() + self.heartbeat_interval,
            self.heartbeat_interval,
        );
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut pending_ping: Option<Vec<u8>> = None;
        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    if pending_ping.is_some() {
                        return Err(Error::HeartbeatTimeout);
                    }
                    let payload = uuid::Uuid::new_v4().as_bytes().to_vec();
                    timeout(IO_TIMEOUT, socket.send(Message::Ping(payload.clone().into())))
                        .await.map_err(|_| Error::HeartbeatTimeout)??;
                    pending_ping = Some(payload);
                }
                admission = pending.next(), if !pending.is_empty() => {
                    let (message_id, accepted): (String, bool) = admission.ok_or(Error::Protocol("missing admission"))?;
                    let code = if accepted { 200 } else { 500 };
                    timeout(IO_TIMEOUT, socket.send(Message::Text(acknowledgement(&message_id, code, json!({})).to_string().into())))
                        .await.map_err(|_| Error::HeartbeatTimeout)??;
                }
                incoming = socket.next() => {
                    let incoming = incoming.ok_or(Error::GatewayClosed(1006))??;
                    let frame: StreamFrame = match incoming {
                        Message::Text(text) => serde_json::from_str(&text)?,
                        Message::Ping(_) => {
                            timeout(IO_TIMEOUT, socket.flush()).await.map_err(|_| Error::HeartbeatTimeout)??;
                            continue;
                        }
                        Message::Pong(payload) => {
                            if pending_ping.as_deref() == Some(payload.as_ref()) {
                                pending_ping = None;
                            }
                            continue;
                        }
                        Message::Close(close) => return Err(Error::GatewayClosed(close.map_or(1000, |close| close.code.into()))),
                        _ => continue,
                    };
                    if frame.kind == "SYSTEM" && frame.headers.topic == "disconnect" {
                        return Err(Error::GatewayClosed(1000));
                    }
                    if frame.headers.message_id.is_empty() {
                        return Err(Error::Protocol("DingTalk frame lacks message ID"));
                    }
                    let response = match (frame.kind.as_str(), frame.headers.topic.as_str()) {
                        ("SYSTEM", "ping") => {
                            let data: Value = serde_json::from_str(&frame.data)?;
                            acknowledgement(&frame.headers.message_id, 200, json!({"opaque": required(&data, "opaque")?}))
                        }
                        ("CALLBACK", BOT_TOPIC) => {
                            if let Some(message) = normalize(&frame)? {
                                if pending.len() >= MAX_PENDING {
                                    return Err(Error::Backpressure);
                                }
                                let (ack, admitted) = oneshot::channel();
                                tx.try_send(Delivery { message, ack }).map_err(|_| Error::Backpressure)?;
                                pending.push(async move {
                                    let accepted = matches!(timeout(Duration::from_secs(30), admitted).await, Ok(Ok(true)));
                                    (frame.headers.message_id, accepted)
                                });
                                continue;
                            }
                            acknowledgement(&frame.headers.message_id, 200, json!({}))
                        }
                        _ => acknowledgement(&frame.headers.message_id, 404, json!({})),
                    };
                    timeout(IO_TIMEOUT, socket.send(Message::Text(response.to_string().into())))
                        .await.map_err(|_| Error::HeartbeatTimeout)??;
                }
            }
        }
    }

    fn stream_url(&self, endpoint: &str) -> Result<reqwest::Url> {
        let url = reqwest::Url::parse(endpoint)
            .map_err(|_| Error::Protocol("invalid DingTalk stream endpoint"))?;
        let base = reqwest::Url::parse(self.http.endpoint.as_str())
            .map_err(|_| Error::Invalid("invalid API endpoint"))?;
        let valid_host = if base.scheme() == "http" {
            url.scheme() == "ws" && url.host_str() == base.host_str()
        } else {
            url.scheme() == "wss"
                && url.port_or_known_default() == Some(443)
                && url
                    .host_str()
                    .is_some_and(|host| host == "dingtalk.com" || host.ends_with(".dingtalk.com"))
        };
        if !valid_host
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.query_pairs().any(|(key, _)| key == "ticket")
        {
            return Err(Error::Protocol("untrusted DingTalk stream endpoint"));
        }
        Ok(url)
    }

    pub async fn verify_credentials(&mut self) -> Result<()> {
        self.access_token().await.map(|_| ())
    }

    async fn access_token(&mut self) -> Result<Secret> {
        let cached = self
            .token
            .lock()
            .map_err(|_| Error::Protocol("DingTalk token cache poisoned"))?
            .clone();
        if let Some(token) = cached
            && token.expires_at > Instant::now()
        {
            return Ok(token.value);
        }
        let response = Http::json(
            self.http
                .post(
                    &["v1.0", "oauth2", "accessToken"],
                    &json!({
                        "appKey": self.app_id, "appSecret": self.secret.expose(),
                    }),
                )?
                .timeout(IO_TIMEOUT),
        )
        .await?;
        let value = Secret::new(required(&response, "accessToken")?)?;
        let seconds = response["expireIn"]
            .as_u64()
            .filter(|seconds| *seconds > 0 && *seconds <= 86400)
            .ok_or(Error::Protocol("invalid DingTalk token expiry"))?;
        *self
            .token
            .lock()
            .map_err(|_| Error::Protocol("DingTalk token cache poisoned"))? = Some(CachedToken {
            value: value.clone(),
            expires_at: Instant::now() + Duration::from_secs(seconds - (seconds / 10).min(300)),
        });
        Ok(value)
    }
}

impl TextSender for DingTalk {
    async fn send_text(&mut self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        text_limit(text, 4000)?;
        let ReplyTarget::Dingtalk { conversation } = target else {
            return Err(Error::Invalid("not a DingTalk reply target"));
        };
        let (path, body) = send_body(conversation, &self.robot_code, text)
            .ok_or(Error::Invalid("invalid DingTalk reply route"))?;
        let token = self.access_token().await?;
        let segments: Vec<_> = path.trim_start_matches('/').split('/').collect();
        let result = Http::json(
            self.http
                .post(&segments, &body)?
                .header("x-acs-dingtalk-access-token", token.expose())
                .timeout(IO_TIMEOUT),
        )
        .await;
        if matches!(result, Err(Error::HttpStatus(401))) {
            let mut cached = self
                .token
                .lock()
                .map_err(|_| Error::Protocol("DingTalk token cache poisoned"))?;
            if cached
                .as_ref()
                .is_some_and(|cached| cached.value.expose() == token.expose())
            {
                *cached = None;
            }
        }
        let response = result?;
        if response
            .get("code")
            .is_some_and(|code| code != "0" && code != 0)
            || response
                .get("errcode")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0)
            || ["invalidStaffIdList", "flowControlledStaffIdList"]
                .iter()
                .any(|key| {
                    response[*key]
                        .as_array()
                        .is_some_and(|values| !values.is_empty())
                })
        {
            return Err(Error::Protocol("DingTalk message was rejected"));
        }
        Ok(SentMessage {
            id: required(&response, "processQueryKey")?.to_owned(),
        })
    }
}

fn normalize(frame: &StreamFrame) -> Result<Option<IncomingMessage>> {
    let payload: BotMessage = serde_json::from_str(&frame.data)?;
    let Some(conversation) = payload.reply_route() else {
        return Err(Error::Protocol(
            "DingTalk message has no supported reply route",
        ));
    };
    if payload.sender_id.trim().is_empty() || payload.conversation_id.trim().is_empty() {
        return Err(Error::Protocol(
            "DingTalk message lacks sender or conversation",
        ));
    }
    let has_attachments = payload.msgtype != "text";
    let text = payload.text.map(|text| text.content).unwrap_or_default();
    if text.is_empty() && !has_attachments {
        return Ok(None);
    }
    Ok(Some(IncomingMessage {
        platform: Platform::Dingtalk,
        id: if payload.msg_id.is_empty() {
            frame.headers.message_id.clone()
        } else {
            payload.msg_id
        },
        sender_id: payload.sender_id,
        conversation_id: payload.conversation_id,
        text,
        has_attachments,
        reply_target: ReplyTarget::Dingtalk { conversation },
    }))
}

#[derive(Deserialize)]
struct StreamFrame {
    #[serde(rename = "type")]
    kind: String,
    headers: StreamHeaders,
    #[serde(default)]
    data: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamHeaders {
    topic: String,
    #[serde(default)]
    message_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BotMessage {
    #[serde(default)]
    msg_id: String,
    sender_id: String,
    #[serde(default)]
    sender_staff_id: String,
    conversation_id: String,
    conversation_type: String,
    msgtype: String,
    text: Option<TextContent>,
}

#[derive(Deserialize)]
struct TextContent {
    content: String,
}

impl BotMessage {
    fn reply_route(&self) -> Option<Conversation> {
        match self.conversation_type.as_str() {
            "2" if !self.conversation_id.trim().is_empty() => Some(Conversation::Group {
                conversation_id: self.conversation_id.clone(),
            }),
            "1" if !self.sender_staff_id.trim().is_empty() => Some(Conversation::Direct {
                conversation_id: self.conversation_id.clone(),
                staff_id: self.sender_staff_id.clone(),
            }),
            _ => None,
        }
    }
}

fn send_body(route: &Conversation, robot_code: &str, text: &str) -> Option<(&'static str, Value)> {
    let target = match route {
        Conversation::Group { conversation_id } => conversation_id,
        Conversation::Direct { staff_id, .. } => staff_id,
    }
    .trim();
    if target.is_empty() {
        return None;
    }
    let mut body = json!({
        "robotCode": robot_code,
        "msgKey": "sampleText",
        "msgParam": json!({"content": text}).to_string(),
    });
    let path = match route {
        Conversation::Group { .. } => {
            body["openConversationId"] = json!(target);
            GROUP_SEND
        }
        Conversation::Direct { .. } => {
            body["userIds"] = json!([target]);
            DIRECT_SEND
        }
    };
    Some((path, body))
}

fn acknowledgement(message_id: &str, code: u16, data: Value) -> Value {
    json!({
        "code": code,
        "headers": {"messageId": message_id, "contentType": "application/json"},
        "message": if code == 200 { "OK" } else { "processing failed" },
        "data": data.to_string(),
    })
}

#[cfg(test)]
#[path = "dingtalk/tests.rs"]
mod tests;
