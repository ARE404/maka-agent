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

use std::collections::HashMap;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use prost::Message as ProstMessage;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior, timeout};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

use crate::{
    CancellationToken, Delivery, Endpoint, Error, IncomingMessage, Platform, ReplyTarget, Result,
    Secret, SentMessage, TextSender, http::Http, required, text_limit,
};

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const ACK_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_PENDING: usize = 64;
const MAX_PAYLOAD: usize = 1024 * 1024;
const MAX_PARTIAL_BYTES: usize = 8 * MAX_PAYLOAD;
const MAX_PARTIAL_MESSAGES: usize = 128;
const FRAGMENT_TTL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Domain {
    Feishu,
    Lark,
}

#[derive(Clone)]
pub struct Feishu {
    http: Http,
    app_id: String,
    app_secret: Secret,
    token: Option<(Secret, Instant)>,
}

impl Feishu {
    pub fn new(app_id: String, app_secret: Secret, domain: Domain) -> Result<Self> {
        let endpoint = match domain {
            Domain::Feishu => "https://open.feishu.cn/",
            Domain::Lark => "https://open.larksuite.com/",
        };
        Self::with_endpoint(app_id, app_secret, Endpoint::new(endpoint)?)
    }

    pub fn with_endpoint(app_id: String, app_secret: Secret, endpoint: Endpoint) -> Result<Self> {
        if app_id.trim().is_empty() || app_id.chars().any(char::is_control) {
            return Err(Error::Invalid("invalid Feishu app ID"));
        }
        Ok(Self {
            http: Http::new(endpoint)?,
            app_id,
            app_secret,
            token: None,
        })
    }

    pub async fn verify_credentials(&mut self) -> Result<()> {
        self.access_token().await.map(|_| ())
    }

    async fn access_token(&mut self) -> Result<&Secret> {
        if !self
            .token
            .as_ref()
            .is_some_and(|(_, expires)| *expires > Instant::now())
        {
            let body = json!({"app_id": self.app_id, "app_secret": self.app_secret.expose()});
            let response = api_response(
                Http::json(self.http.post(
                    &["open-apis", "auth", "v3", "tenant_access_token", "internal"],
                    &body,
                )?)
                .await?,
            )?;
            let token = Secret::new(required(&response, "tenant_access_token")?)?;
            let expires = response["expire"]
                .as_u64()
                .filter(|seconds| (1..=86400).contains(seconds))
                .ok_or(Error::Protocol("invalid Feishu token lifetime"))?;
            self.token = Some((
                token,
                Instant::now() + Duration::from_secs(expires.saturating_sub(30)),
            ));
        }
        Ok(&self.token.as_ref().expect("access token initialized").0)
    }

    pub async fn receive(
        &self,
        sender: mpsc::Sender<Delivery>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = self.receive_connection(sender) => result,
        }
    }

    async fn receive_connection(&self, sender: mpsc::Sender<Delivery>) -> Result<()> {
        let response = api_response(
            Http::json(
                self.http
                    .post(
                        &["callback", "ws", "endpoint"],
                        &json!({
                            "AppID": self.app_id, "AppSecret": self.app_secret.expose(),
                        }),
                    )?
                    .header("locale", "zh"),
            )
            .await?,
        )?;
        let endpoint = required(&response["data"], "URL")?;
        let service = validate_socket(endpoint, &self.http.endpoint)?;
        let ping_period = ping_interval(&response["data"]["ClientConfig"])?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_PAYLOAD + 64 * 1024))
            .max_frame_size(Some(MAX_PAYLOAD + 64 * 1024));
        let (socket, _) = timeout(
            IO_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(endpoint, Some(config), false),
        )
        .await
        .map_err(|_| Error::HandshakeTimeout)??;
        Self::receive_socket(socket, sender, service, ping_period).await
    }

    async fn receive_socket<Stream>(
        mut socket: tokio_tungstenite::WebSocketStream<Stream>,
        sender: mpsc::Sender<Delivery>,
        service: i32,
        mut ping_period: Duration,
    ) -> Result<()>
    where
        Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let mut pending: FuturesUnordered<BoxFuture<'static, Frame>> = FuturesUnordered::new();
        let mut fragments = Fragments::default();
        let mut heartbeat = tokio::time::interval(ping_period);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut cleanup = tokio::time::interval(FRAGMENT_TTL);
        cleanup.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last_pong = Instant::now();
        loop {
            tokio::select! {
                _ = sender.closed() => return Err(Error::Backpressure),
                _ = cleanup.tick() => fragments.expire(),
                _ = heartbeat.tick() => {
                    if last_pong.elapsed() > ping_period * 2 + IO_TIMEOUT { return Err(Error::HeartbeatTimeout); }
                    timeout(IO_TIMEOUT, socket.send(Message::Binary(Frame::ping(service).encode_to_vec().into())))
                        .await.map_err(|_| Error::HeartbeatTimeout)??;
                }
                Some(frame) = pending.next(), if !pending.is_empty() => {
                    timeout(IO_TIMEOUT, socket.send(Message::Binary(frame.encode_to_vec().into())))
                        .await.map_err(|_| Error::HeartbeatTimeout)??;
                }
                frame = socket.next() => {
                    match frame.ok_or(Error::GatewayClosed(1006))?? {
                        Message::Binary(bytes) => {
                            let mut frame = Frame::decode(bytes).map_err(|_| Error::Protocol("invalid Feishu protobuf frame"))?;
                            if frame.method == 0 {
                                if frame.header("type") == Some("pong") {
                                    last_pong = Instant::now();
                                    if let Some(payload) = frame.payload.as_ref().filter(|payload| !payload.is_empty()) {
                                        let config: Value = serde_json::from_slice(payload)?;
                                        if config.get("PingInterval").is_some() {
                                            ping_period = ping_interval(&config)?;
                                            heartbeat = tokio::time::interval_at(Instant::now() + ping_period, ping_period);
                                            heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
                                        }
                                    }
                                }
                                continue;
                            }
                            if frame.method != 1 || frame.header("type") != Some("event") { continue; }
                            if !fragments.assemble(&mut frame).map_err(Error::Protocol)? { continue; }
                            let started = Instant::now();
                            let payload = frame.payload.as_deref().ok_or(Error::Protocol("missing Feishu event payload"))?;
                            let event: Value = serde_json::from_slice(payload)?;
                            if let Some(message) = incoming(&event)? {
                                if pending.len() >= MAX_PENDING { return Err(Error::Backpressure); }
                                let (ack, admitted) = oneshot::channel();
                                sender.try_send(Delivery { message, ack }).map_err(|_| Error::Backpressure)?;
                                pending.push(Box::pin(async move {
                                    let code = if matches!(timeout(ACK_TIMEOUT, admitted).await, Ok(Ok(true))) { 200 } else { 500 };
                                    frame.response(code, started)
                                }));
                            } else {
                                timeout(IO_TIMEOUT, socket.send(Message::Binary(frame.response(200, started).encode_to_vec().into())))
                                    .await.map_err(|_| Error::HeartbeatTimeout)??;
                            }
                        }
                        Message::Ping(_) => { timeout(IO_TIMEOUT, socket.flush()).await.map_err(|_| Error::HeartbeatTimeout)??; }
                        Message::Pong(_) => {}
                        Message::Close(frame) => return Err(Error::GatewayClosed(frame.map_or(1000, |frame| frame.code.into()))),
                        _ => return Err(Error::Protocol("unexpected Feishu socket frame")),
                    }
                }
            }
        }
    }
}

impl TextSender for Feishu {
    async fn send_text(&mut self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        text_limit(text, 20_000)?;
        let ReplyTarget::Feishu {
            message_id,
            chat_id,
        } = target
        else {
            return Err(Error::Invalid("not a Feishu reply target"));
        };
        if message_id.is_empty() || chat_id.is_empty() {
            return Err(Error::Invalid("empty Feishu reply target"));
        }
        let content = json!({"text": text}).to_string();
        if content.len() > 30 * 1024 {
            return Err(Error::Invalid("Feishu text exceeds byte limit"));
        }
        let request = self.http.post(
            &["open-apis", "im", "v1", "messages", message_id, "reply"],
            &json!({
                "msg_type": "text", "content": content,
            }),
        )?;
        let request = request.bearer_auth(self.access_token().await?.expose());
        let response = api_response(Http::json(request).await?);
        if matches!(&response, Err(Error::AuthenticationExpired)) {
            self.token = None;
        }
        Ok(SentMessage {
            id: required(&response?["data"], "message_id")?.to_owned(),
        })
    }
}

fn api_response(response: Value) -> Result<Value> {
    match response["code"].as_i64() {
        Some(0) => Ok(response),
        Some(514 | 99991661 | 99991663 | 99991664 | 99991668) => Err(Error::AuthenticationExpired),
        Some(code) => Err(Error::Api { code }),
        None => Err(Error::Protocol("Feishu response missing code")),
    }
}

fn ping_interval(config: &Value) -> Result<Duration> {
    if config.get("PingInterval").is_none() {
        return Ok(Duration::from_secs(120));
    }
    config["PingInterval"]
        .as_u64()
        .filter(|seconds| (1..=3600).contains(seconds))
        .map(Duration::from_secs)
        .ok_or(Error::Protocol("invalid Feishu ping interval"))
}

fn validate_socket(endpoint: &str, base: &Endpoint) -> Result<i32> {
    let url =
        reqwest::Url::parse(endpoint).map_err(|_| Error::Protocol("invalid Feishu socket URL"))?;
    let host = url.host_str().unwrap_or_default();
    let local = host
        .trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback());
    let allowed = if base.as_str().starts_with("http://") {
        url.scheme() == "ws" && local
    } else {
        url.scheme() == "wss"
            && ["feishu.cn", "larksuite.com"]
                .iter()
                .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
    };
    if !allowed
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Protocol("untrusted Feishu socket URL"));
    }
    url.query_pairs()
        .find(|(key, _)| key == "service_id")
        .and_then(|(_, value)| value.parse::<i32>().ok())
        .filter(|service| *service > 0)
        .ok_or(Error::Protocol("missing Feishu socket service ID"))
}

fn incoming(envelope: &Value) -> Result<Option<IncomingMessage>> {
    if envelope["header"]["event_type"] != "im.message.receive_v1" {
        return Ok(None);
    }
    let event = &envelope["event"];
    if event["sender"]["sender_type"] != "user" {
        return Ok(None);
    }
    let message = &event["message"];
    let kind = required(message, "message_type")?;
    let (mut text, has_attachments) = if kind == "text" {
        let content: Value = serde_json::from_str(required(message, "content")?)?;
        (
            content["text"]
                .as_str()
                .ok_or(Error::Protocol("missing Feishu text content"))?
                .to_owned(),
            false,
        )
    } else if kind == "post" {
        let content: Value = serde_json::from_str(required(message, "content")?)?;
        post_text(&content)?
    } else {
        (String::new(), true)
    };
    if let Some(mentions) = message["mentions"].as_array() {
        for mention in mentions {
            if let (Some(key), Some(name)) = (
                mention["key"].as_str().filter(|key| !key.is_empty()),
                mention["name"].as_str(),
            ) {
                text = text.replace(key, &format!("@{name}"));
            }
        }
    }
    if text.trim().is_empty() && !has_attachments {
        return Ok(None);
    }
    Ok(Some(IncomingMessage {
        platform: Platform::Feishu,
        conversation_id: required(message, "chat_id")?.to_owned(),
        id: required(message, "message_id")?.to_owned(),
        sender_id: required(&event["sender"]["sender_id"], "open_id")?.to_owned(),
        text,
        has_attachments,
        reply_target: ReplyTarget::Feishu {
            chat_id: required(message, "chat_id")?.to_owned(),
            message_id: required(message, "message_id")?.to_owned(),
        },
    }))
}

fn post_text(content: &Value) -> Result<(String, bool)> {
    let mut lines = Vec::new();
    if let Some(title) = content["title"].as_str().filter(|title| !title.is_empty()) {
        lines.push(title.to_owned());
    }
    let paragraphs = content["content"]
        .as_array()
        .ok_or(Error::Protocol("invalid Feishu post content"))?;
    let mut has_attachments = false;
    for paragraph in paragraphs {
        let elements = paragraph
            .as_array()
            .ok_or(Error::Protocol("invalid Feishu post paragraph"))?;
        let mut line = String::new();
        for element in elements {
            match element["tag"].as_str() {
                Some("text" | "a" | "md") => {
                    line.push_str(element["text"].as_str().unwrap_or_default())
                }
                Some("at") => {
                    line.push('@');
                    line.push_str(
                        element["user_name"]
                            .as_str()
                            .or(element["user_id"].as_str())
                            .unwrap_or_default(),
                    );
                }
                Some("img" | "media" | "emotion") => has_attachments = true,
                _ => has_attachments = true,
            }
        }
        lines.push(line);
    }
    Ok((lines.join("\n"), has_attachments))
}

#[derive(Clone, PartialEq, prost::Message)]
struct Header {
    #[prost(string, required, tag = "1")]
    key: String,
    #[prost(string, required, tag = "2")]
    value: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Frame {
    #[prost(uint64, required, tag = "1")]
    seq_id: u64,
    #[prost(uint64, required, tag = "2")]
    log_id: u64,
    #[prost(int32, required, tag = "3")]
    service: i32,
    #[prost(int32, required, tag = "4")]
    method: i32,
    #[prost(message, repeated, tag = "5")]
    headers: Vec<Header>,
    #[prost(string, optional, tag = "6")]
    payload_encoding: Option<String>,
    #[prost(string, optional, tag = "7")]
    payload_type: Option<String>,
    #[prost(bytes = "vec", optional, tag = "8")]
    payload: Option<Vec<u8>>,
    #[prost(string, optional, tag = "9")]
    log_id_new: Option<String>,
}

impl Frame {
    fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|header| header.key == key)
            .map(|header| header.value.as_str())
    }

    fn ping(service: i32) -> Self {
        Self {
            service,
            headers: vec![Header {
                key: "type".into(),
                value: "ping".into(),
            }],
            ..Self::default()
        }
    }

    fn response(mut self, code: u16, started: Instant) -> Self {
        self.headers.retain(|header| header.key != "biz_rt");
        self.headers.push(Header {
            key: "biz_rt".into(),
            value: started.elapsed().as_millis().to_string(),
        });
        self.payload = Some(
            serde_json::json!({"code": code, "headers": null, "data": null})
                .to_string()
                .into_bytes(),
        );
        self
    }
}

struct PartialMessage {
    started: Instant,
    parts: Vec<Option<Vec<u8>>>,
    size: usize,
}

#[derive(Default)]
struct Fragments {
    messages: HashMap<String, PartialMessage>,
    size: usize,
}

impl Fragments {
    fn expire(&mut self) {
        self.messages
            .retain(|_, partial| partial.started.elapsed() < FRAGMENT_TTL);
        self.size = self.messages.values().map(|partial| partial.size).sum();
    }

    fn assemble(&mut self, frame: &mut Frame) -> std::result::Result<bool, &'static str> {
        self.expire();
        let count: usize = frame
            .header("sum")
            .unwrap_or("1")
            .parse()
            .map_err(|_| "invalid fragment count")?;
        let index: usize = frame
            .header("seq")
            .unwrap_or("0")
            .parse()
            .map_err(|_| "invalid fragment sequence")?;
        if count == 0 || count > 256 || index >= count {
            return Err("invalid fragment range");
        }
        let payload = frame.payload.take().ok_or("missing event payload")?;
        if payload.len() > MAX_PAYLOAD {
            return Err("event payload too large");
        }
        if count == 1 {
            frame.payload = Some(payload);
            return Ok(true);
        }
        let message_id = frame
            .header("message_id")
            .filter(|value| !value.is_empty())
            .ok_or("missing fragment message ID")?;
        if !self.messages.contains_key(message_id) && self.messages.len() >= MAX_PARTIAL_MESSAGES {
            return Err("too many partial messages");
        }
        let partial = self
            .messages
            .entry(message_id.to_owned())
            .or_insert_with(|| PartialMessage {
                started: Instant::now(),
                parts: vec![None; count],
                size: 0,
            });
        if partial.parts.len() != count {
            return Err("fragment count changed");
        }
        if let Some(previous) = &partial.parts[index] {
            if previous != &payload {
                return Err("conflicting fragment");
            }
            return Ok(false);
        }
        if partial.size + payload.len() > MAX_PAYLOAD
            || self.size + payload.len() > MAX_PARTIAL_BYTES
        {
            return Err("fragment budget exceeded");
        }
        partial.size += payload.len();
        self.size += payload.len();
        partial.parts[index] = Some(payload);
        if partial.parts.iter().any(Option::is_none) {
            return Ok(false);
        }
        let partial = self
            .messages
            .remove(message_id)
            .expect("inserted partial message");
        self.size -= partial.size;
        let mut assembled = Vec::with_capacity(partial.size);
        for part in partial.parts.into_iter().flatten() {
            assembled.extend(part);
        }
        frame.payload = Some(assembled);
        Ok(true)
    }
}

#[cfg(test)]
#[path = "feishu_tests.rs"]
mod tests;
