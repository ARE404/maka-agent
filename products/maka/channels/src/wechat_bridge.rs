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

use std::{net::IpAddr, time::Duration};

use reqwest::{Client, RequestBuilder, Url, header};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::{
    CancellationToken, Delivery, Error, IncomingMessage, Platform, ReplyTarget, Result, Secret,
    SentMessage, TextSender,
};

const MAX_EVENT_BYTES: usize = 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct WechatBridge {
    client: Client,
    base_url: Url,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BridgeHealth {
    pub wxid: Option<String>,
    pub alias: Option<String>,
    pub nickname: Option<String>,
    pub can_send: bool,
}

#[derive(Debug)]
pub struct BridgeQrCode {
    pub qrcode: Option<Secret>,
    pub expired: bool,
    pub logged_in: bool,
}

#[derive(Debug)]
pub struct BridgeCursor {
    since_epoch_seconds: u64,
    last_event_id: Option<String>,
}

impl BridgeCursor {
    pub fn new(since_epoch_seconds: u64) -> Self {
        Self {
            since_epoch_seconds,
            last_event_id: None,
        }
    }

    pub fn since_epoch_seconds(&self) -> u64 {
        self.since_epoch_seconds
    }
}

impl WechatBridge {
    pub fn new(base_url: &str, bearer: Option<Secret>) -> Result<Self> {
        let mut base_url = loopback_url(base_url)?;
        if base_url.host_str() == Some("localhost") {
            base_url
                .set_host(Some("127.0.0.1"))
                .map_err(|_| Error::Invalid("invalid loopback host"))?;
        }
        let mut headers = header::HeaderMap::new();
        if let Some(bearer) = bearer {
            let mut authorization =
                header::HeaderValue::from_str(&format!("Bearer {}", bearer.expose().trim()))
                    .map_err(|_| Error::Invalid("invalid bridge bearer credential"))?;
            authorization.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, authorization);
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(REQUEST_TIMEOUT)
            .default_headers(headers)
            .build()?;
        Ok(Self { client, base_url })
    }

    fn url(&self, path: &str) -> Url {
        let mut url = self.base_url.clone();
        url.set_path(&format!(
            "{}{path}",
            self.base_url.path().trim_end_matches('/')
        ));
        url
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.client
            .get(self.url(path))
            .header(header::ACCEPT, "application/json")
            .timeout(REQUEST_TIMEOUT)
    }

    pub async fn health(&self) -> Result<BridgeHealth> {
        let payload = bridge_json(self.get("/health")).await?;
        let field = |key: &str| {
            string(&payload, &[key])
                .or_else(|| string(&payload["self"], &[key]))
                .map(str::to_owned)
        };
        let send_status = string(&payload, &["send_status", "sendStatus"]);
        Ok(BridgeHealth {
            wxid: field("wxid"),
            alias: field("alias"),
            nickname: field("nickname"),
            can_send: !matches!(send_status, Some("unavailable" | "blocked")),
        })
    }

    pub async fn qr_code(&self) -> Result<BridgeQrCode> {
        let payload = match bridge_json(self.get("/api/weixin/qrcode")).await {
            Err(Error::HttpStatus(404)) => bridge_json(self.get("/qrcode")).await?,
            result => result?,
        };
        let qrcode = string(
            &payload,
            &["qrcode", "qrCode", "qrcode_img_content", "qrUrl"],
        )
        .map(Secret::new)
        .transpose()?;
        Ok(BridgeQrCode {
            qrcode,
            expired: payload["expired"] == true || payload["status"] == "expired",
            logged_in: payload["loggedIn"] == true || payload["logged_in"] == true,
        })
    }

    pub async fn receive(
        &self,
        cursor: &mut BridgeCursor,
        sender: mpsc::Sender<Delivery>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = self.receive_inner(cursor, &sender) => result,
        }
    }

    async fn receive_inner(
        &self,
        cursor: &mut BridgeCursor,
        sender: &mpsc::Sender<Delivery>,
    ) -> Result<()> {
        let mut url = self.url("/messages/stream");
        url.query_pairs_mut()
            .append_pair("since", &cursor.since_epoch_seconds.to_string());
        let mut request = self
            .client
            .get(url)
            .header(header::ACCEPT, "text/event-stream");
        if let Some(event_id) = &cursor.last_event_id {
            request = request.header("Last-Event-ID", event_id);
        }
        let mut response = tokio::time::timeout(REQUEST_TIMEOUT, request.send())
            .await
            .map_err(|_| Error::HandshakeTimeout)??;
        if !response.status().is_success() {
            return Err(Error::HttpStatus(response.status().as_u16()));
        }
        if !response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
            })
        {
            return Err(Error::Protocol("bridge stream is not SSE"));
        }
        let mut decoder = SseDecoder::default();
        while let Some(chunk) = response.chunk().await? {
            for byte in chunk {
                if let Some(event) = decoder.push(byte)? {
                    let Some(data) = event.data.filter(|data| !data.trim().is_empty()) else {
                        continue;
                    };
                    let payload: Value = serde_json::from_str(&data)
                        .map_err(|_| Error::Protocol("invalid bridge SSE JSON"))?;
                    let items = match &payload {
                        Value::Array(items) => items.as_slice(),
                        item => std::slice::from_ref(item),
                    };
                    let mut messages = Vec::new();
                    let mut since = cursor.since_epoch_seconds;
                    for item in items {
                        if let Some(message) = incoming(item) {
                            if let Some(timestamp) = timestamp_seconds(item) {
                                since = since.max(timestamp);
                            }
                            messages.push(message);
                        }
                    }
                    for message in messages {
                        let (ack, accepted) = oneshot::channel();
                        sender
                            .send(Delivery { message, ack })
                            .await
                            .map_err(|_| Error::Backpressure)?;
                        if accepted.await != Ok(true) {
                            return Err(Error::Backpressure);
                        }
                    }
                    cursor.since_epoch_seconds = since;
                    if let Some(event_id) = event.id {
                        cursor.last_event_id = if event_id.is_empty() {
                            None
                        } else {
                            Some(event_id)
                        };
                    }
                }
            }
        }
        Ok(())
    }
}

impl TextSender for WechatBridge {
    async fn send_text(&mut self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        let ReplyTarget::WechatBridge { chat_id } = target else {
            return Err(Error::Invalid("reply target is not a local WeChat bridge"));
        };
        if chat_id.trim().is_empty() || text.trim().is_empty() || text.len() > MAX_EVENT_BYTES {
            return Err(Error::Invalid("empty bridge target or invalid text length"));
        }
        let payload = bridge_json(
            self.client
                .post(self.url("/send"))
                .header(header::ACCEPT, "application/json")
                .timeout(REQUEST_TIMEOUT)
                .json(&json!({"wxid": chat_id, "text": text})),
        )
        .await?;
        if payload["status"] == "failed" || payload["ok"] == false || payload["success"] == false {
            return Err(Error::Protocol("bridge rejected outgoing message"));
        }
        let id = ["messageId", "id", "svrId"]
            .iter()
            .find_map(|key| crate::identifier(&payload[*key]).ok())
            .or_else(|| string(&payload, &["status"]).map(str::to_owned))
            .unwrap_or_else(|| "wechat-submitted".to_owned());
        Ok(SentMessage { id })
    }
}

fn loopback_url(input: &str) -> Result<Url> {
    if input.trim().is_empty() || input.len() > 256 {
        return Err(Error::Invalid("explicit local bridge URL required"));
    }
    let url = Url::parse(input.trim()).map_err(|_| Error::Invalid("invalid bridge URL"))?;
    let host = url
        .host_str()
        .ok_or(Error::Invalid("missing bridge host"))?;
    let loopback = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    if url.scheme() != "http"
        || !loopback
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Invalid(
            "bridge requires HTTP loopback without credentials, query, or fragment",
        ));
    }
    Ok(url)
}

async fn bridge_json(request: RequestBuilder) -> Result<Value> {
    let payload = crate::http::Http::json(request).await?;
    if !payload.is_object() {
        return Err(Error::Protocol("bridge response must be a JSON object"));
    }
    Ok(payload)
}

fn string<'a>(payload: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        payload[*key]
            .as_str()
            .filter(|value| !value.trim().is_empty())
    })
}

fn timestamp_seconds(payload: &Value) -> Option<u64> {
    let timestamp = ["timestamp", "createTime", "createdAt"]
        .iter()
        .find_map(|key| payload[*key].as_u64())?;
    Some(if timestamp > 10_000_000_000 {
        timestamp / 1000
    } else {
        timestamp
    })
}

fn incoming(payload: &Value) -> Option<IncomingMessage> {
    if payload["fromSelf"] == true || payload["isSelf"] == true {
        return None;
    }
    let chat_id = string(payload, &["chatId", "roomId", "toWxid", "talker"])?;
    let is_group =
        payload["isGroup"] == true || payload["is_group"] == true || chat_id.ends_with("@chatroom");
    let mentioned =
        payload["isMentioned"] == true || payload["isAt"] == true || payload["atMe"] == true;
    if is_group && !mentioned {
        return None;
    }
    let sender = string(payload, &["senderId", "fromWxid", "sender", "wxid"]);
    let sender_id = match sender {
        Some(sender) => sender,
        None if !is_group => chat_id,
        None => return None,
    };
    let id = string(payload, &["messageId", "msgId", "id", "svrId"])?;
    let text = string(payload, &["body", "text", "content", "message"]).unwrap_or("");
    let has_attachments = payload["hasMedia"] == true
        || matches!(
            string(payload, &["messageKind", "mediaType", "type"]),
            Some("image" | "audio" | "voice" | "video" | "file" | "attachment" | "emoticon")
        );
    if text.is_empty() && !has_attachments {
        return None;
    }
    Some(IncomingMessage {
        platform: Platform::WechatBridge,
        conversation_id: chat_id.to_owned(),
        id: id.to_owned(),
        sender_id: sender_id.to_owned(),
        text: text.to_owned(),
        has_attachments,
        reply_target: ReplyTarget::WechatBridge {
            chat_id: chat_id.to_owned(),
        },
    })
}

#[derive(Default)]
struct SseDecoder {
    line: Vec<u8>,
    data: Vec<String>,
    id: Option<String>,
    size: usize,
    after_cr: bool,
    first_line: bool,
}

struct SseEvent {
    data: Option<String>,
    id: Option<String>,
}

impl SseDecoder {
    fn push(&mut self, byte: u8) -> Result<Option<SseEvent>> {
        if self.after_cr && byte == b'\n' {
            self.after_cr = false;
            return Ok(None);
        }
        self.after_cr = byte == b'\r';
        self.size += 1;
        if self.size > MAX_EVENT_BYTES {
            return Err(Error::ResponseTooLarge);
        }
        if byte != b'\r' && byte != b'\n' {
            self.line.push(byte);
            return Ok(None);
        }
        let line = std::mem::take(&mut self.line);
        let line =
            std::str::from_utf8(&line).map_err(|_| Error::Protocol("bridge SSE is not UTF-8"))?;
        let line = if !self.first_line {
            self.first_line = true;
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        };
        if line.is_empty() {
            self.size = 0;
            let data = (!self.data.is_empty()).then(|| self.data.join("\n"));
            self.data.clear();
            return Ok(Some(SseEvent {
                data,
                id: self.id.take(),
            }));
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => self.data.push(value.to_owned()),
            "id" if !value.chars().any(char::is_control) => self.id = Some(value.to_owned()),
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
#[path = "wechat_bridge/tests.rs"]
mod tests;
