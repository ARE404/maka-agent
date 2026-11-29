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
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use serde::Deserialize;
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
    CancellationToken, Delivery, Error, IncomingMessage, Platform, ReplyTarget, Result, Secret,
    SentMessage, TextSender, text_limit,
};

const MAX_PENDING: usize = 64;
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

struct SendCommand {
    chat_id: String,
    text: String,
    result: oneshot::Sender<Result<SentMessage>>,
}

struct PendingSend {
    expires_at: Instant,
    result: oneshot::Sender<Result<SentMessage>>,
}

type ActiveSender = Arc<Mutex<Option<mpsc::Sender<SendCommand>>>>;

struct ConnectionLease(ActiveSender);

impl Drop for ConnectionLease {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.lock() {
            *active = None;
        }
    }
}

#[derive(Clone)]
pub struct WeCom {
    bot_id: String,
    secret: Secret,
    endpoint: String,
    active: ActiveSender,
    heartbeat_interval: Duration,
}

impl WeCom {
    pub fn new(bot_id: String, secret: Secret) -> Result<Self> {
        Self::with_url(bot_id, secret, "wss://openws.work.weixin.qq.com")
    }

    pub fn with_url(bot_id: String, secret: Secret, endpoint: &str) -> Result<Self> {
        if bot_id.trim().is_empty() {
            return Err(Error::Invalid("WeCom bot ID is required"));
        }
        let url = reqwest::Url::parse(endpoint)
            .map_err(|_| Error::Invalid("invalid WeCom WebSocket endpoint"))?;
        let loopback = url
            .host_str()
            .and_then(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .ok()
            })
            .is_some_and(|address| address.is_loopback());
        if !(url.scheme() == "wss" || (url.scheme() == "ws" && loopback))
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::Invalid(
                "WeCom endpoint must be WSS or literal loopback WS",
            ));
        }
        Ok(Self {
            bot_id,
            secret,
            endpoint: url.into(),
            active: Arc::new(Mutex::new(None)),
            heartbeat_interval: Duration::from_secs(30),
        })
    }

    pub async fn receive(
        &self,
        tx: mpsc::Sender<Delivery>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let (sender, receiver) = mpsc::channel(MAX_PENDING);
        {
            let mut active = self
                .active
                .lock()
                .map_err(|_| Error::Protocol("WeCom connection state poisoned"))?;
            if active.is_some() {
                return Err(Error::Invalid("WeCom receive is already running"));
            }
            *active = Some(sender);
        }
        let _lease = ConnectionLease(Arc::clone(&self.active));
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            _ = tx.closed() => Err(Error::Backpressure),
            result = self.connection(&tx, receiver) => result,
        }
    }

    async fn connection(
        &self,
        tx: &mpsc::Sender<Delivery>,
        commands: mpsc::Receiver<SendCommand>,
    ) -> Result<()> {
        let config = WebSocketConfig::default()
            .max_message_size(Some(2 * 1024 * 1024))
            .max_frame_size(Some(2 * 1024 * 1024));
        let (socket, _) = timeout(
            IO_TIMEOUT,
            connect_async_with_config(&self.endpoint, Some(config), false),
        )
        .await
        .map_err(|_| Error::HandshakeTimeout)??;
        self.session(socket, tx, commands).await
    }

    async fn session<Transport>(
        &self,
        mut socket: WebSocketStream<Transport>,
        tx: &mpsc::Sender<Delivery>,
        mut commands: mpsc::Receiver<SendCommand>,
    ) -> Result<()>
    where
        Transport: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let auth_id = request_id("aibot_subscribe");
        timeout(
            IO_TIMEOUT,
            socket.send(Message::Text(
                json!({
                    "cmd": "aibot_subscribe", "headers": {"req_id": auth_id},
                    "body": {"bot_id": self.bot_id, "secret": self.secret.expose()},
                })
                .to_string()
                .into(),
            )),
        )
        .await
        .map_err(|_| Error::HandshakeTimeout)??;
        timeout(IO_TIMEOUT, async {
            loop {
                match socket.next().await.ok_or(Error::GatewayClosed(1006))?? {
                    Message::Text(text) => {
                        let frame: Frame = serde_json::from_str(&text)?;
                        if !frame.cmd.is_empty() || frame.headers.req_id != auth_id {
                            return Err(Error::Protocol(
                                "unexpected WeCom frame before authentication",
                            ));
                        }
                        return match frame.errcode {
                            Some(0) => Ok(()),
                            Some(code) => Err(Error::Api { code }),
                            None => Err(Error::Protocol("WeCom authentication lacks status")),
                        };
                    }
                    Message::Ping(_) => socket.flush().await?,
                    Message::Close(close) => {
                        return Err(Error::GatewayClosed(
                            close.map_or(1000, |close| close.code.into()),
                        ));
                    }
                    _ => {}
                }
            }
        })
        .await
        .map_err(|_| Error::HandshakeTimeout)??;

        let mut pending: HashMap<String, PendingSend> = HashMap::new();
        let mut admissions = FuturesUnordered::new();
        let mut heartbeat = interval_at(
            Instant::now() + self.heartbeat_interval,
            self.heartbeat_interval,
        );
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut expiry = interval_at(
            Instant::now() + Duration::from_secs(1),
            Duration::from_secs(1),
        );
        let mut pending_ping: Option<String> = None;
        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    if pending_ping.is_some() {
                        return Err(Error::HeartbeatTimeout);
                    }
                    let req_id = request_id("ping");
                    timeout(IO_TIMEOUT, socket.send(Message::Text(json!({
                        "cmd": "ping", "headers": {"req_id": req_id},
                    }).to_string().into()))).await.map_err(|_| Error::HeartbeatTimeout)??;
                    pending_ping = Some(req_id);
                }
                _ = expiry.tick() => {
                    let now = Instant::now();
                    let expired: Vec<_> = pending.iter().filter(|(_, send)| send.expires_at <= now || send.result.is_closed())
                        .map(|(req_id, _)| req_id.clone()).collect();
                    for req_id in expired {
                        if let Some(send) = pending.remove(&req_id) {
                            let _ = send.result.send(Err(Error::Protocol("WeCom send acknowledgement timed out")));
                        }
                    }
                }
                accepted = admissions.next(), if !admissions.is_empty() => {
                    if accepted != Some(true) {
                        return Err(Error::Backpressure);
                    }
                }
                command = commands.recv() => {
                    let command = command.ok_or(Error::Cancelled)?;
                    if command.result.is_closed() {
                        continue;
                    }
                    if pending.len() >= MAX_PENDING {
                        let _ = command.result.send(Err(Error::Backpressure));
                        continue;
                    }
                    let req_id = request_id("aibot_send_msg");
                    let frame = json!({
                        "cmd": "aibot_send_msg", "headers": {"req_id": req_id},
                        "body": {"chatid": command.chat_id, "msgtype": "markdown", "markdown": {"content": command.text}},
                    });
                    pending.insert(req_id, PendingSend { expires_at: Instant::now() + SEND_TIMEOUT, result: command.result });
                    timeout(IO_TIMEOUT, socket.send(Message::Text(frame.to_string().into())))
                        .await.map_err(|_| Error::HeartbeatTimeout)??;
                }
                incoming = socket.next() => {
                    let frame: Frame = match incoming.ok_or(Error::GatewayClosed(1006))?? {
                        Message::Text(text) => serde_json::from_str(&text)?,
                        Message::Ping(_) => {
                            timeout(IO_TIMEOUT, socket.flush()).await.map_err(|_| Error::HeartbeatTimeout)??;
                            continue;
                        }
                        Message::Close(close) => return Err(Error::GatewayClosed(close.map_or(1000, |close| close.code.into()))),
                        _ => continue,
                    };
                    match frame.cmd.as_str() {
                        "aibot_msg_callback" => {
                            if let Some(message) = normalize(frame.body)? {
                                if admissions.len() >= MAX_PENDING {
                                    return Err(Error::Backpressure);
                                }
                                let (ack, admitted) = oneshot::channel();
                                tx.try_send(Delivery { message, ack }).map_err(|_| Error::Backpressure)?;
                                admissions.push(async move {
                                    matches!(timeout(Duration::from_secs(30), admitted).await, Ok(Ok(true)))
                                });
                            }
                        }
                        "aibot_event_callback" if frame.body["event"]["eventtype"] == "disconnected_event" => {
                            return Err(Error::AuthenticationExpired);
                        }
                        "aibot_event_callback" => {}
                        "" => {
                            if pending_ping.as_deref() == Some(&frame.headers.req_id) {
                                if frame.errcode == Some(0) {
                                    pending_ping = None;
                                }
                            } else if let Some(send) = pending.remove(&frame.headers.req_id) {
                                let result = match frame.errcode {
                                    Some(0) => Ok(SentMessage { id: frame.headers.req_id }),
                                    Some(code) => Err(Error::Api { code }),
                                    None => Err(Error::Protocol("WeCom send acknowledgement lacks status")),
                                };
                                let _ = send.result.send(result);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

impl TextSender for WeCom {
    async fn send_text(&mut self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        text_limit(text, 4096)?;
        if text.len() > 4096 {
            return Err(Error::Invalid("WeCom markdown exceeds byte limit"));
        }
        let ReplyTarget::Wecom { chat_id } = target else {
            return Err(Error::Invalid("not a WeCom reply target"));
        };
        if chat_id.trim().is_empty() {
            return Err(Error::Invalid("WeCom chat ID is required"));
        }
        let sender = self
            .active
            .lock()
            .map_err(|_| Error::Protocol("WeCom connection state poisoned"))?
            .clone()
            .ok_or(Error::GatewayClosed(1006))?;
        let (result, received) = oneshot::channel();
        sender
            .try_send(SendCommand {
                chat_id: chat_id.clone(),
                text: text.to_owned(),
                result,
            })
            .map_err(|_| Error::Backpressure)?;
        timeout(IO_TIMEOUT + SEND_TIMEOUT, received)
            .await
            .map_err(|_| Error::Protocol("WeCom send acknowledgement timed out"))?
            .map_err(|_| Error::GatewayClosed(1006))?
    }
}

fn request_id(command: &str) -> String {
    format!("{command}_{}", uuid::Uuid::new_v4())
}

fn normalize(body: Value) -> Result<Option<IncomingMessage>> {
    let payload: BotMessage = serde_json::from_value(body)?;
    if payload.msgid.trim().is_empty() || payload.from.userid.trim().is_empty() {
        return Err(Error::Protocol("WeCom message lacks message or sender ID"));
    }
    let conversation_id = payload
        .conversation_id()
        .ok_or(Error::Protocol("invalid WeCom conversation"))?
        .to_owned();
    let has_attachments = payload.msgtype != "text";
    let text = payload.text.map(|text| text.content).unwrap_or_default();
    if text.is_empty() && !has_attachments {
        return Ok(None);
    }
    Ok(Some(IncomingMessage {
        platform: Platform::Wecom,
        id: payload.msgid,
        sender_id: payload.from.userid,
        text,
        has_attachments,
        reply_target: ReplyTarget::Wecom {
            chat_id: conversation_id.clone(),
        },
        conversation_id,
    }))
}

#[derive(Deserialize)]
struct Frame {
    #[serde(default)]
    cmd: String,
    headers: Headers,
    errcode: Option<i64>,
    #[serde(default)]
    body: Value,
}

#[derive(Deserialize)]
struct Headers {
    req_id: String,
}

#[derive(Deserialize)]
struct BotMessage {
    msgid: String,
    msgtype: String,
    chattype: String,
    chatid: Option<String>,
    from: Sender,
    text: Option<TextContent>,
}

#[derive(Deserialize)]
struct Sender {
    userid: String,
}

#[derive(Deserialize)]
struct TextContent {
    content: String,
}

impl BotMessage {
    fn conversation_id(&self) -> Option<&str> {
        let target = match self.chattype.as_str() {
            "single" => self.from.userid.as_str(),
            "group" => self.chatid.as_deref()?,
            _ => return None,
        };
        (!target.trim().is_empty()).then_some(target)
    }
}

#[cfg(test)]
#[path = "wecom/tests.rs"]
mod tests;
