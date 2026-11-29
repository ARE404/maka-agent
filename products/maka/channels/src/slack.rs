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

use std::time::Duration;

use futures_util::{SinkExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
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

#[derive(Clone)]
pub struct Slack {
    http: Http,
    bot_token: Secret,
    app_token: Secret,
}

impl Slack {
    pub fn new(bot_token: Secret, app_token: Secret) -> Result<Self> {
        Self::with_endpoint(
            bot_token,
            app_token,
            Endpoint::new("https://slack.com/api/")?,
        )
    }

    pub fn with_endpoint(bot_token: Secret, app_token: Secret, endpoint: Endpoint) -> Result<Self> {
        Ok(Self {
            http: Http::new(endpoint)?,
            bot_token,
            app_token,
        })
    }

    async fn call(&self, method: &str, token: &Secret, body: Value) -> Result<Value> {
        let response = Http::json(
            self.http
                .post(&[method], &body)?
                .bearer_auth(token.expose()),
        )
        .await?;
        if response["ok"] != true {
            return Err(match response["error"].as_str() {
                Some("invalid_auth" | "not_authed" | "token_revoked" | "account_inactive") => {
                    Error::AuthenticationExpired
                }
                Some("ratelimited") => Error::RateLimited {
                    retry_after: Duration::from_secs(60),
                },
                _ => Error::Protocol("Slack API request failed"),
            });
        }
        Ok(response)
    }

    pub async fn identity(&self) -> Result<Value> {
        self.call("auth.test", &self.bot_token, json!({})).await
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
        let opened = self
            .call("apps.connections.open", &self.app_token, json!({}))
            .await?;
        let endpoint = required(&opened, "url")?;
        validate_socket(endpoint, &self.http.endpoint)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(2 * 1024 * 1024))
            .max_frame_size(Some(2 * 1024 * 1024));
        let (socket, _) = timeout(
            IO_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(endpoint, Some(config), false),
        )
        .await
        .map_err(|_| Error::HandshakeTimeout)??;
        Self::receive_socket(socket, sender).await
    }

    async fn receive_socket<Stream>(
        mut socket: tokio_tungstenite::WebSocketStream<Stream>,
        sender: mpsc::Sender<Delivery>,
    ) -> Result<()>
    where
        Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let mut pending: FuturesUnordered<BoxFuture<'static, Option<Message>>> =
            FuturesUnordered::new();
        let mut heartbeat = tokio::time::interval(Duration::from_secs(20));
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut hello = false;
        let handshake_deadline = Instant::now() + IO_TIMEOUT;
        let mut last_received = Instant::now();
        loop {
            tokio::select! {
                _ = sender.closed() => return Err(Error::Backpressure),
                _ = tokio::time::sleep_until(handshake_deadline), if !hello => return Err(Error::HandshakeTimeout),
                _ = heartbeat.tick() => {
                    if last_received.elapsed() > Duration::from_secs(60) {
                        return Err(Error::HeartbeatTimeout);
                    }
                    timeout(IO_TIMEOUT, socket.send(Message::Ping(Vec::new().into())))
                        .await.map_err(|_| Error::HeartbeatTimeout)??;
                }
                Some(ack) = pending.next(), if !pending.is_empty() => {
                    if let Some(ack) = ack {
                        timeout(IO_TIMEOUT, socket.send(ack)).await.map_err(|_| Error::HeartbeatTimeout)??;
                    }
                }
                frame = socket.next() => {
                    last_received = Instant::now();
                    let frame = frame.ok_or(Error::GatewayClosed(1006))??;
                    match frame {
                        Message::Text(text) => {
                            let envelope: Value = serde_json::from_str(&text)?;
                            match envelope["type"].as_str() {
                                Some("hello") => hello = true,
                                Some("disconnect") => return Err(Error::GatewayClosed(1000)),
                                _ if !hello => return Err(Error::Protocol("Slack event arrived before hello")),
                                _ => {
                                    let envelope_id = required(&envelope, "envelope_id")?.to_owned();
                                    let acknowledgement = Message::Text(json!({"envelope_id": envelope_id}).to_string().into());
                                    if let Some(message) = incoming(&envelope)? {
                                        if pending.len() >= MAX_PENDING { return Err(Error::Backpressure); }
                                        let (ack, admitted) = oneshot::channel();
                                        sender.try_send(Delivery { message, ack }).map_err(|_| Error::Backpressure)?;
                                        pending.push(Box::pin(async move {
                                            match timeout(ACK_TIMEOUT, admitted).await {
                                                Ok(Ok(true)) => Some(acknowledgement),
                                                _ => None,
                                            }
                                        }));
                                    } else {
                                        timeout(IO_TIMEOUT, socket.send(acknowledgement)).await.map_err(|_| Error::HeartbeatTimeout)??;
                                    }
                                }
                            }
                        }
                        Message::Ping(_) => { timeout(IO_TIMEOUT, socket.flush()).await.map_err(|_| Error::HeartbeatTimeout)??; }
                        Message::Pong(_) => {}
                        Message::Close(frame) => return Err(Error::GatewayClosed(frame.map_or(1000, |frame| frame.code.into()))),
                        _ => return Err(Error::Protocol("unexpected Slack socket frame")),
                    }
                }
            }
        }
    }
}

impl TextSender for Slack {
    async fn send_text(&mut self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        text_limit(text, 40_000)?;
        let ReplyTarget::Slack {
            channel_id,
            thread_ts,
        } = target
        else {
            return Err(Error::Invalid("not a Slack reply target"));
        };
        if channel_id.is_empty() || thread_ts.is_empty() {
            return Err(Error::Invalid("empty Slack reply target"));
        }
        let response = self
            .call(
                "chat.postMessage",
                &self.bot_token,
                json!({
                    "channel": channel_id, "thread_ts": thread_ts, "text": text,
                }),
            )
            .await?;
        Ok(SentMessage {
            id: required(&response, "ts")?.to_owned(),
        })
    }
}

fn incoming(envelope: &Value) -> Result<Option<IncomingMessage>> {
    if envelope["type"] != "events_api" || envelope["payload"]["type"] != "event_callback" {
        return Ok(None);
    }
    let event = &envelope["payload"]["event"];
    if !matches!(event["type"].as_str(), Some("message" | "app_mention"))
        || event["bot_id"].is_string()
        || event["bot_profile"].is_object()
        || event["subtype"]
            .as_str()
            .is_some_and(|subtype| subtype != "file_share")
    {
        return Ok(None);
    }
    let text = event["text"].as_str().unwrap_or_default();
    let has_attachments = event["files"]
        .as_array()
        .is_some_and(|files| !files.is_empty())
        || event["attachments"]
            .as_array()
            .is_some_and(|attachments| !attachments.is_empty());
    if text.trim().is_empty() && !has_attachments {
        return Ok(None);
    }
    let timestamp = required(event, "ts")?;
    Ok(Some(IncomingMessage {
        platform: Platform::Slack,
        conversation_id: required(event, "channel")?.to_owned(),
        id: timestamp.to_owned(),
        sender_id: required(event, "user")?.to_owned(),
        text: text.to_owned(),
        has_attachments,
        reply_target: ReplyTarget::Slack {
            channel_id: required(event, "channel")?.to_owned(),
            thread_ts: event["thread_ts"]
                .as_str()
                .filter(|value| !value.is_empty())
                .unwrap_or(timestamp)
                .to_owned(),
        },
    }))
}

fn validate_socket(endpoint: &str, base: &Endpoint) -> Result<()> {
    let url =
        reqwest::Url::parse(endpoint).map_err(|_| Error::Protocol("invalid Slack socket URL"))?;
    let host = url.host_str().unwrap_or_default();
    let local = host
        .trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback());
    let allowed = if base.as_str().starts_with("http://") {
        url.scheme() == "ws" && local
    } else {
        url.scheme() == "wss" && (host == "slack.com" || host.ends_with(".slack.com"))
    };
    if !allowed
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Protocol("untrusted Slack socket URL"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "slack_tests.rs"]
mod tests;
