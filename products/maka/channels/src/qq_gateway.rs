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

use std::{collections::VecDeque, net::IpAddr, sync::Arc, time::Duration};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Mutex, mpsc, oneshot},
    time::{Instant, sleep_until, timeout, timeout_at},
};
use tokio_tungstenite::{
    WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use url::Url;

use crate::{
    CancellationToken, Delivery, Endpoint, Error, Result, Secret,
    http::MAX_BODY,
    qq::{Qq, parse_dispatch},
    required,
};

pub const MESSAGE_INTENTS: u64 = (1 << 12) | (1 << 25) | (1 << 30);

struct Session {
    id: Secret,
    sequence: u64,
}

enum Phase {
    Identifying,
    Resuming,
    Ready,
}

pub struct QqGateway {
    sender: Arc<Mutex<Qq>>,
    intents: u64,
    local: bool,
    session: Option<Session>,
    last_identify: Option<Instant>,
    refresh_token: bool,
}

impl QqGateway {
    pub fn new(app_id: impl Into<String>, secret: Secret, intents: u64) -> Result<Self> {
        Self::with_endpoints(
            app_id,
            secret,
            intents,
            Endpoint::new("https://api.sgroup.qq.com/")?,
            Endpoint::new("https://bots.qq.com/app/")?,
        )
    }

    pub fn with_endpoints(
        app_id: impl Into<String>,
        secret: Secret,
        intents: u64,
        api: Endpoint,
        token_endpoint: Endpoint,
    ) -> Result<Self> {
        let local = api.as_str().starts_with("http:");
        if local != token_endpoint.as_str().starts_with("http:") {
            return Err(Error::Invalid(
                "QQ fixture endpoints must both be loopback HTTP",
            ));
        }
        Ok(Self {
            sender: Arc::new(Mutex::new(Qq::with_endpoints(
                app_id,
                secret,
                api,
                token_endpoint,
            )?)),
            intents,
            local,
            session: None,
            last_identify: None,
            refresh_token: false,
        })
    }

    pub fn sender(&self) -> Arc<Mutex<Qq>> {
        self.sender.clone()
    }

    pub async fn run(
        &mut self,
        messages: mpsc::Sender<Delivery>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(()),
            result = self.connection(&messages) => result,
        };
        match result {
            Err(Error::GatewayClosed(code)) => self.closed(code),
            other => other,
        }
    }

    async fn connection(&mut self, messages: &mpsc::Sender<Delivery>) -> Result<()> {
        if self.session.is_none()
            && let Some(last) = self.last_identify
        {
            sleep_until(last + Duration::from_secs(5)).await;
        }
        let (discovery, token, refresh_at) = self
            .sender
            .lock()
            .await
            .gateway_connection(self.refresh_token)
            .await?;
        self.refresh_token = false;
        if discovery["shards"]
            .as_u64()
            .is_some_and(|shards| shards > 1)
        {
            return Err(Error::Invalid("QQ Gateway worker supports one shard only"));
        }
        if self.session.is_none()
            && discovery["session_start_limit"]["remaining"].as_u64() == Some(0)
        {
            let millis = discovery["session_start_limit"]["reset_after"]
                .as_u64()
                .filter(|millis| *millis > 0 && *millis <= 86_400_000)
                .ok_or(Error::Protocol("invalid QQ session reset delay"))?;
            return Err(Error::RateLimited {
                retry_after: Duration::from_millis(millis),
            });
        }
        let url = gateway_url(required(&discovery, "url")?, self.local)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_BODY))
            .max_frame_size(Some(MAX_BODY));
        let (socket, _) = timeout(
            Duration::from_secs(15),
            connect_async_with_config(url.as_str(), Some(config), false),
        )
        .await
        .map_err(|_| Error::HandshakeTimeout)??;
        self.receive(socket, token, refresh_at, messages).await
    }

    async fn receive<Stream: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        mut socket: WebSocketStream<Stream>,
        token: Secret,
        refresh_at: Instant,
        messages: &mpsc::Sender<Delivery>,
    ) -> Result<()> {
        let hello = timeout(Duration::from_secs(15), read_payload(&mut socket))
            .await
            .map_err(|_| Error::HandshakeTimeout)??;
        if hello["op"] != 10 {
            return Err(Error::Protocol("QQ Gateway did not send Hello"));
        }
        let heartbeat_ms = hello["d"]["heartbeat_interval"]
            .as_u64()
            .filter(|millis| *millis > 0 && *millis <= 300_000)
            .ok_or(Error::Protocol("invalid QQ heartbeat interval"))?;
        let interval = Duration::from_millis(heartbeat_ms);
        let mut heartbeat_at = Instant::now() + interval;
        let mut ack_deadline = None;
        let authorization = format!("QQBot {}", token.expose());
        let mut phase = match &self.session {
            Some(session) => {
                write_payload(&mut socket, json!({"op":6,"d":{"token":authorization,"session_id":session.id.expose(),"seq":session.sequence}})).await?;
                Phase::Resuming
            }
            None => {
                self.last_identify = Some(Instant::now());
                write_payload(
                    &mut socket,
                    json!({"op":2,"d":{"token":authorization,"intents":self.intents,"shard":[0,1],
                    "properties":{"$os":std::env::consts::OS,"$browser":"maka","$device":"maka"}}}),
                )
                .await?;
                Phase::Identifying
            }
        };
        let ready_deadline = Instant::now() + Duration::from_secs(30);
        let mut received_sequence = self.session.as_ref().map(|session| session.sequence);
        let mut pending: VecDeque<(u64, oneshot::Receiver<bool>, Instant)> = VecDeque::new();
        loop {
            tokio::select! {
                biased;
                result = async {
                    let (_, receiver, deadline) = pending.front_mut().expect("pending guarded");
                    timeout_at(*deadline, receiver).await
                }, if !pending.is_empty() => {
                    if !matches!(result, Ok(Ok(true))) { return Err(Error::Backpressure); }
                    let (sequence, _, _) = pending.pop_front().expect("pending admission");
                    if let Some(session) = &mut self.session {
                        session.sequence = if pending.is_empty() { received_sequence.unwrap_or(sequence) } else { sequence };
                    }
                }
                _ = sleep_until(refresh_at) => return Ok(()),
                _ = sleep_until(ready_deadline), if !matches!(phase, Phase::Ready) => return Err(Error::HandshakeTimeout),
                _ = sleep_until(ack_deadline.unwrap_or(heartbeat_at)), if ack_deadline.is_some() => return Err(Error::HeartbeatTimeout),
                _ = sleep_until(heartbeat_at) => {
                    write_payload(&mut socket, json!({"op":1,"d":received_sequence})).await?;
                    ack_deadline.get_or_insert(Instant::now() + interval);
                    heartbeat_at = Instant::now() + interval;
                }
                payload = read_payload(&mut socket) => {
                    let payload = payload?;
                    match payload["op"].as_u64().ok_or(Error::Protocol("QQ opcode missing"))? {
                        0 => {
                            let sequence = payload["s"].as_u64().ok_or(Error::Protocol("QQ sequence missing"))?;
                            let event = required(&payload, "t")?;
                            if received_sequence.is_some_and(|previous| sequence <= previous) && !matches!(event, "READY" | "RESUMED") { continue; }
                            match event {
                                "READY" => {
                                    if !matches!(phase, Phase::Identifying) { return Err(Error::Protocol("unexpected QQ Ready")); }
                                    self.session = Some(Session { id: Secret::new(required(&payload["d"], "session_id")?)?, sequence });
                                    phase = Phase::Ready;
                                }
                                "RESUMED" => {
                                    if !matches!(phase, Phase::Resuming) { return Err(Error::Protocol("unexpected QQ Resumed")); }
                                    phase = Phase::Ready;
                                }
                                _ => {
                                    if matches!(phase, Phase::Identifying) { return Err(Error::Protocol("QQ dispatch before Ready")); }
                                    if let Some(message) = parse_dispatch(&payload)? {
                                        if pending.len() >= 64 { return Err(Error::Backpressure); }
                                        let (ack, receiver) = oneshot::channel();
                                        messages.try_send(Delivery { message, ack }).map_err(|_| Error::Backpressure)?;
                                        pending.push_back((sequence, receiver, Instant::now() + Duration::from_secs(30)));
                                    }
                                }
                            }
                            received_sequence = Some(received_sequence.map_or(sequence, |previous| previous.max(sequence)));
                            if pending.is_empty() && let Some(session) = &mut self.session {
                                session.sequence = received_sequence.expect("dispatch sequence set");
                            }
                        }
                        1 => {
                            write_payload(&mut socket, json!({"op":1,"d":received_sequence})).await?;
                            ack_deadline.get_or_insert(Instant::now() + interval);
                        }
                        7 => return Ok(()),
                        9 => {
                            let resumable = payload["d"].as_bool().ok_or(Error::Protocol("invalid QQ session flag"))?;
                            if !resumable { self.session = None; }
                            return Err(Error::RateLimited { retry_after: Duration::from_secs(3) });
                        }
                        11 => ack_deadline = None,
                        _ => return Err(Error::Protocol("unexpected QQ Gateway opcode")),
                    }
                }
            }
        }
    }

    fn closed(&mut self, code: u16) -> Result<()> {
        match code {
            4004 => self.refresh_token = true,
            4006 | 4007 | 4009 | 4900..=4913 => {
                self.session = None;
                self.refresh_token = true;
            }
            4008 => {
                return Err(Error::RateLimited {
                    retry_after: Duration::from_secs(60),
                });
            }
            4914 | 4915 => return Err(Error::AuthenticationExpired),
            4001 | 4002 | 4010..=4014 => {
                return Err(Error::Invalid("QQ Gateway rejected protocol or intents"));
            }
            _ => return Err(Error::GatewayClosed(code)),
        }
        Ok(())
    }
}

fn gateway_url(value: &str, local: bool) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| Error::Protocol("invalid QQ Gateway URL"))?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(Error::Protocol("invalid QQ Gateway authority"));
    }
    let trusted = if local {
        url.scheme() == "ws"
            && url
                .host_str()
                .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
                .is_some_and(|address| address.is_loopback())
    } else {
        url.scheme() == "wss"
            && url.port_or_known_default() == Some(443)
            && matches!(url.host_str(), Some("api.bot.qq.com" | "api.sgroup.qq.com"))
    };
    if !trusted {
        return Err(Error::Protocol("untrusted QQ Gateway host"));
    }
    Ok(url)
}

async fn write_payload<Stream: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<Stream>,
    payload: Value,
) -> Result<()> {
    timeout(
        Duration::from_secs(15),
        socket.send(Message::Text(payload.to_string().into())),
    )
    .await
    .map_err(|_| Error::HandshakeTimeout)??;
    Ok(())
}

async fn read_payload<Stream: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<Stream>,
) -> Result<Value> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Text(text))) => return Ok(serde_json::from_str(&text)?),
            Some(Ok(Message::Close(frame))) => {
                return Err(Error::GatewayClosed(
                    frame.map_or(1006, |frame| frame.code.into()),
                ));
            }
            Some(Ok(Message::Ping(_))) => {
                timeout(Duration::from_secs(15), socket.flush())
                    .await
                    .map_err(|_| Error::HandshakeTimeout)??;
            }
            Some(Ok(Message::Pong(_))) => {}
            Some(Ok(_)) => return Err(Error::Protocol("QQ Gateway expected JSON text")),
            Some(Err(error)) => return Err(error.into()),
            None => return Err(Error::GatewayClosed(1006)),
        }
    }
}

#[cfg(test)]
mod tests;
