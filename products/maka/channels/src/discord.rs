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

use std::{collections::VecDeque, time::Duration};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot, watch},
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use url::Url;

use crate::{
    CancellationToken, Delivery, Endpoint, Error, IncomingMessage, Platform, ReplyTarget, Result,
    Secret, SentMessage, TextSender,
    http::{Http, MAX_BODY},
    required, text_limit,
};

/// GUILDS | GUILD_MESSAGES | DIRECT_MESSAGES | MESSAGE_CONTENT.
/// MESSAGE_CONTENT must also be enabled/approved in the Discord developer portal.
pub const MESSAGE_INTENTS: u64 = 1 | (1 << 9) | (1 << 12) | (1 << 15);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GatewayStatus {
    Stopped,
    Connecting,
    Online,
    Reconnecting { attempt: u32, reason: String },
    Failed { reason: String },
}

struct Session {
    id: Secret,
    resume_url: Url,
    sequence: u64,
}

struct IdentifyBudget {
    remaining: u64,
    reset_at: Instant,
}

/// Owns one Discord shard (0/1) and its in-memory resume state. Run continuously in a
/// dedicated host task; use sender() for concurrent REST replies, not a mutex around run.
pub struct Discord {
    sender: DiscordSender,
    intents: u64,
    gateway: Option<Url>,
    session: Option<Session>,
    last_identify: Option<Instant>,
    identify_budget: Option<IdentifyBudget>,
    status: watch::Sender<GatewayStatus>,
}

#[derive(Clone)]
pub struct DiscordSender {
    http: Http,
    token: Secret,
}

impl Discord {
    pub fn new(token: Secret, intents: u64) -> Result<Self> {
        Self::with_endpoint(
            token,
            intents,
            Endpoint::new("https://discord.com/api/v10/")?,
        )
    }

    pub fn with_endpoint(token: Secret, intents: u64, endpoint: Endpoint) -> Result<Self> {
        let (status, _) = watch::channel(GatewayStatus::Stopped);
        Ok(Self {
            sender: DiscordSender {
                http: Http::new(endpoint)?,
                token,
            },
            intents,
            gateway: None,
            session: None,
            last_identify: None,
            identify_budget: None,
            status,
        })
    }

    pub fn sender(&self) -> DiscordSender {
        self.sender.clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<GatewayStatus> {
        self.status.subscribe()
    }

    /// Reconnects transient failures with capped backoff and resumes the last host-acknowledged
    /// sequence. Fatal authentication/intents/sharding errors return immediately. A saturated
    /// queue returns Backpressure without advancing the rejected event's sequence.
    /// Cancellation interrupts connect, HTTP discovery, heartbeat, backoff and socket writes.
    pub async fn run(
        &mut self,
        messages: mpsc::Sender<Delivery>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(()),
            result = self.run_inner(&messages) => result,
        };
        self.status.send_replace(match &result {
            Ok(()) => GatewayStatus::Stopped,
            Err(error) => GatewayStatus::Failed {
                reason: error.to_string(),
            },
        });
        result
    }

    async fn run_inner(&mut self, messages: &mpsc::Sender<Delivery>) -> Result<()> {
        let mut attempt = 0u32;
        loop {
            self.status.send_replace(GatewayStatus::Connecting);
            let started = Instant::now();
            let result = self.connection(messages).await;
            if let Err(Error::GatewayClosed(1000 | 1001 | 4007 | 4009)) = &result {
                self.session = None;
            }
            let (delay, reason) = match result {
                Ok(reconnect) => (reconnect, "gateway requested reconnect".to_owned()),
                Err(error) if retryable(&error) => {
                    if started.elapsed() >= Duration::from_secs(60) {
                        attempt = 0;
                    }
                    let delay = match &error {
                        Error::RateLimited { retry_after } => *retry_after,
                        _ => Duration::from_secs(1u64 << attempt.min(5)),
                    };
                    (delay, error.to_string())
                }
                Err(error) => return Err(error),
            };
            attempt = attempt.saturating_add(1);
            self.status
                .send_replace(GatewayStatus::Reconnecting { attempt, reason });
            sleep(delay).await;
        }
    }

    async fn discover(&mut self) -> Result<Url> {
        if let Some(session) = &self.session {
            return Ok(session.resume_url.clone());
        }
        if let Some(budget) = &self.identify_budget {
            if Instant::now() >= budget.reset_at {
                self.identify_budget = None;
                self.gateway = None;
            } else if budget.remaining == 0 {
                return Err(Error::RateLimited {
                    retry_after: budget.reset_at.saturating_duration_since(Instant::now()),
                });
            }
        }
        if let Some(gateway) = &self.gateway {
            return Ok(gateway.clone());
        }
        let response = Http::json(
            self.sender
                .http
                .client
                .get(self.sender.http.endpoint.url(&["gateway", "bot"])?)
                .header(
                    "Authorization",
                    format!("Bot {}", self.sender.token.expose()),
                ),
        )
        .await?;
        if response["shards"].as_u64().is_some_and(|shards| shards > 1) {
            return Err(Error::Protocol(
                "this worker supports one Discord shard; sharding required",
            ));
        }
        if let Some(limit) = response.get("session_start_limit") {
            let remaining = limit["remaining"]
                .as_u64()
                .ok_or(Error::Protocol("invalid Discord identify budget"))?;
            let millis = limit["reset_after"]
                .as_u64()
                .filter(|millis| *millis > 0)
                .ok_or(Error::Protocol("invalid Discord session reset delay"))?;
            let reset_at = Instant::now()
                .checked_add(Duration::from_millis(millis))
                .ok_or(Error::Protocol("Discord session reset delay overflow"))?;
            self.identify_budget = Some(IdentifyBudget {
                remaining,
                reset_at,
            });
            if remaining == 0 {
                return Err(Error::RateLimited {
                    retry_after: Duration::from_millis(millis),
                });
            }
        }
        let gateway = self.gateway_url(required(&response, "url")?)?;
        self.gateway = Some(gateway.clone());
        Ok(gateway)
    }

    fn gateway_url(&self, value: &str) -> Result<Url> {
        let mut url = Url::parse(value).map_err(|_| Error::Protocol("invalid gateway URL"))?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err(Error::Protocol("invalid gateway URL authority"));
        }
        if self.sender.http.endpoint.as_str().starts_with("http:") {
            let host = url.host_str().and_then(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .ok()
            });
            if url.scheme() != "ws" || !host.is_some_and(|address| address.is_loopback()) {
                return Err(Error::Protocol(
                    "local Discord fixture advertised a non-loopback gateway",
                ));
            }
        } else if url.scheme() != "wss"
            || !url
                .host_str()
                .is_some_and(|host| host == "discord.gg" || host.ends_with(".discord.gg"))
        {
            return Err(Error::Protocol("untrusted Discord gateway host"));
        }
        url.set_query(Some("v=10&encoding=json"));
        Ok(url)
    }

    async fn connection(&mut self, messages: &mpsc::Sender<Delivery>) -> Result<Duration> {
        let url = self.discover().await?;
        if self.session.is_none()
            && let Some(last) = self.last_identify
        {
            sleep_until(last + Duration::from_secs(5)).await;
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_BODY))
            .max_frame_size(Some(MAX_BODY));
        let (mut socket, _) = timeout(
            Duration::from_secs(15),
            connect_async_with_config(url.as_str(), Some(config), false),
        )
        .await
        .map_err(|_| Error::HandshakeTimeout)??;
        let hello = timeout(Duration::from_secs(15), read_payload(&mut socket))
            .await
            .map_err(|_| Error::HandshakeTimeout)??;
        if hello["op"] != 10 {
            return Err(Error::Protocol("Discord gateway did not send Hello"));
        }
        let heartbeat_ms = hello["d"]["heartbeat_interval"]
            .as_u64()
            .filter(|interval| *interval > 0 && *interval <= 300_000)
            .ok_or(Error::Protocol("invalid Discord heartbeat interval"))?;
        let interval = Duration::from_millis(heartbeat_ms);
        let mut heartbeat_at =
            Instant::now() + Duration::from_millis(fastrand::u64(0..heartbeat_ms));
        let mut awaiting_ack = false;
        let identify = match &self.session {
            Some(session) => {
                json!({"op":6,"d":{"token":self.sender.token.expose(),"session_id":session.id.expose(),"seq":session.sequence}})
            }
            None => {
                self.last_identify = Some(Instant::now());
                if let Some(budget) = &mut self.identify_budget {
                    budget.remaining = budget.remaining.saturating_sub(1);
                }
                json!({"op":2,"d":{"token":self.sender.token.expose(),"intents":self.intents,
                    "properties":{"os":std::env::consts::OS,"browser":"maka","device":"maka"},"shard":[0,1]}})
            }
        };
        write_payload(&mut socket, identify).await?;
        let ready_deadline = Instant::now() + Duration::from_secs(30);
        let mut ready = false;
        let mut received_sequence = self.session.as_ref().map(|session| session.sequence);
        let mut pending: VecDeque<(u64, oneshot::Receiver<bool>, Instant)> = VecDeque::new();
        loop {
            tokio::select! {
                biased;
                result = async {
                    let (_, receiver, deadline) = pending.front_mut().expect("guarded pending admission");
                    tokio::time::timeout_at(*deadline, receiver).await
                }, if !pending.is_empty() => {
                    if !matches!(result, Ok(Ok(true))) { return Err(Error::Backpressure); }
                    let (sequence, _, _) = pending.pop_front().expect("admission was pending");
                    if let Some(session) = &mut self.session {
                        session.sequence = if pending.is_empty() { received_sequence.unwrap_or(sequence) } else { sequence };
                    }
                }
                _ = sleep_until(ready_deadline), if !ready => return Err(Error::HandshakeTimeout),
                _ = sleep_until(heartbeat_at) => {
                    if awaiting_ack { return Err(Error::HeartbeatTimeout); }
                    write_payload(&mut socket, json!({"op":1,"d":received_sequence})).await?;
                    awaiting_ack = true;
                    heartbeat_at = Instant::now() + interval;
                }
                payload = read_payload(&mut socket) => {
                    let payload = payload?;
                    match payload["op"].as_u64().ok_or(Error::Protocol("Discord opcode missing"))? {
                        0 => {
                            let sequence = payload["s"].as_u64().ok_or(Error::Protocol("Discord dispatch sequence missing"))?;
                            let event = required(&payload, "t")?;
                            if self.session.as_ref().is_some_and(|session| sequence <= session.sequence)
                                && !matches!(event, "READY" | "RESUMED") { continue; }
                            received_sequence = Some(received_sequence.map_or(sequence, |previous| previous.max(sequence)));
                            match event {
                                "READY" => {
                                    self.session = Some(Session {
                                        id: Secret::new(required(&payload["d"], "session_id")?)?,
                                        resume_url: self.gateway_url(required(&payload["d"], "resume_gateway_url")?)?, sequence,
                                    });
                                    ready = true;
                                    self.status.send_replace(GatewayStatus::Online);
                                }
                                "RESUMED" => {
                                    if self.session.is_none() { return Err(Error::Protocol("Discord resumed without session")); }
                                    ready = true;
                                    self.status.send_replace(GatewayStatus::Online);
                                }
                                "MESSAGE_CREATE" => {
                                    if !ready { return Err(Error::Protocol("Discord message before Ready/Resumed")); }
                                    if let Some(message) = parse_message(&payload["d"])? {
                                        if pending.len() >= 64 { return Err(Error::Backpressure); }
                                        let (ack, receiver) = oneshot::channel();
                                        messages.try_send(Delivery {message, ack}).map_err(|_| Error::Backpressure)?;
                                        pending.push_back((sequence, receiver, Instant::now() + Duration::from_secs(30)));
                                    }
                                }
                                _ => {}
                            }
                            if pending.is_empty()
                                && let Some(session) = &mut self.session { session.sequence = sequence; }
                        }
                        1 => {
                            write_payload(&mut socket, json!({"op":1,"d":received_sequence})).await?;
                            awaiting_ack = true;
                            heartbeat_at = Instant::now() + interval;
                        }
                        7 => return Ok(Duration::from_secs(1)),
                        9 => {
                            let resumable = payload["d"].as_bool().ok_or(Error::Protocol("invalid Discord session flag"))?;
                            if !resumable { self.session = None; }
                            return Ok(Duration::from_millis(fastrand::u64(1000..=5000)));
                        }
                        11 => awaiting_ack = false,
                        _ => return Err(Error::Protocol("unexpected Discord gateway opcode")),
                    }
                }
            }
        }
    }
}

impl DiscordSender {
    pub async fn identity(&self) -> Result<Value> {
        Http::json(
            self.http
                .client
                .get(self.http.endpoint.url(&["users", "@me"])?)
                .header("Authorization", format!("Bot {}", self.token.expose())),
        )
        .await
    }

    pub async fn typing(&self, channel_id: &str) -> Result<()> {
        let request = self
            .http
            .post(&["channels", channel_id, "typing"], &json!({}))?
            .header("Authorization", format!("Bot {}", self.token.expose()));
        Http::json(request).await?;
        Ok(())
    }
}

impl TextSender for DiscordSender {
    async fn send_text(&mut self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        text_limit(text, 2000)?;
        let ReplyTarget::Discord {
            channel_id,
            message_id,
        } = target
        else {
            return Err(Error::Invalid("not a Discord target"));
        };
        if message_id.is_empty() {
            return Err(Error::Invalid("empty Discord reply ID"));
        }
        let response = Http::json(
            self.http
                .post(
                    &["channels", channel_id, "messages"],
                    &json!({
                        "content":text,"allowed_mentions":{"parse":[],"replied_user":false},
                        "message_reference":{"message_id":message_id,"fail_if_not_exists":false}
                    }),
                )?
                .header("Authorization", format!("Bot {}", self.token.expose())),
        )
        .await?;
        Ok(SentMessage {
            id: required(&response, "id")?.into(),
        })
    }
}

fn parse_message(data: &Value) -> Result<Option<IncomingMessage>> {
    if data["author"]["bot"] == true || data.get("webhook_id").is_some() {
        return Ok(None);
    }
    let id = required(data, "id")?.to_owned();
    Ok(Some(IncomingMessage {
        platform: Platform::Discord,
        conversation_id: required(data, "channel_id")?.into(),
        id: id.clone(),
        sender_id: required(&data["author"], "id")?.into(),
        text: data["content"].as_str().unwrap_or("").into(),
        has_attachments: data["attachments"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        reply_target: ReplyTarget::Discord {
            channel_id: required(data, "channel_id")?.into(),
            message_id: id,
        },
    }))
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn read_payload(socket: &mut Socket) -> Result<Value> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Text(text))) => return Ok(serde_json::from_str(&text)?),
            Some(Ok(Message::Ping(_))) => socket.flush().await?,
            Some(Ok(Message::Pong(_))) => {}
            Some(Ok(Message::Close(frame))) => {
                return Err(Error::GatewayClosed(
                    frame.map_or(1006, |frame| u16::from(frame.code)),
                ));
            }
            Some(Ok(_)) => {
                return Err(Error::Protocol(
                    "Discord gateway requires uncompressed JSON text",
                ));
            }
            Some(Err(error)) => return Err(error.into()),
            None => return Err(Error::GatewayClosed(1006)),
        }
    }
}

async fn write_payload(socket: &mut Socket, payload: Value) -> Result<()> {
    timeout(
        Duration::from_secs(10),
        socket.send(Message::Text(payload.to_string().into())),
    )
    .await
    .map_err(|_| Error::HeartbeatTimeout)??;
    Ok(())
}

fn retryable(error: &Error) -> bool {
    match error {
        Error::GatewayClosed(code) => !matches!(code, 4004 | 4010..=4014),
        Error::Http(error) => error.is_timeout() || error.is_connect() || error.is_body(),
        Error::HttpStatus(code) => *code >= 500,
        Error::WebSocket(
            tokio_tungstenite::tungstenite::Error::Io(_)
            | tokio_tungstenite::tungstenite::Error::ConnectionClosed
            | tokio_tungstenite::tungstenite::Error::AlreadyClosed,
        ) => true,
        Error::WebSocket(tokio_tungstenite::tungstenite::Error::Protocol(
            tokio_tungstenite::tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
        )) => true,
        Error::HeartbeatTimeout | Error::HandshakeTimeout | Error::RateLimited { .. } => true,
        _ => false,
    }
}
