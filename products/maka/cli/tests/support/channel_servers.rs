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

use futures_util::{SinkExt, StreamExt, future::BoxFuture};
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use tokio::{
    net::TcpListener,
    sync::{Mutex, mpsc},
    task::{JoinHandle, JoinSet},
};
use tokio_tungstenite::{accept_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

pub type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone)]
pub struct WireRequest {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
}

pub struct WireReply {
    pub status: u16,
    pub body: Value,
}

impl WireReply {
    pub fn ok(body: Value) -> Self {
        Self { status: 200, body }
    }

    pub fn missing() -> Self {
        Self {
            status: 404,
            body: json!({"error":"unexpected synthetic protocol request"}),
        }
    }
}

pub type Handler = Arc<dyn Fn(WireRequest) -> BoxFuture<'static, WireReply> + Send + Sync>;

pub struct HttpPeer {
    pub base: String,
    pub requests: mpsc::Receiver<WireRequest>,
    stop: CancellationToken,
    task: JoinHandle<Result<()>>,
}

impl HttpPeer {
    pub async fn open(handler: Handler) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| error.to_string())?;
        let base = format!(
            "http://{}",
            listener.local_addr().map_err(|error| error.to_string())?
        );
        let stop = CancellationToken::new();
        let cancellation = stop.clone();
        let (record, requests) = mpsc::channel(128);
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            let outcome = loop {
                tokio::select! {
                    _ = cancellation.cancelled() => break Ok(()),
                    completed = connections.join_next(), if !connections.is_empty() => {
                        match completed {
                            Some(Ok(Ok(()))) => {},
                            other => break Err(format!("synthetic HTTP connection failed: {other:?}")),
                        }
                    },
                    accepted = listener.accept() => {
                        let (stream, _) = match accepted {
                            Ok(accepted) => accepted,
                            Err(error) => break Err(error.to_string()),
                        };
                        let handler = handler.clone();
                        let record = record.clone();
                        connections.spawn(async move {
                            let service = service_fn(move |request: Request<Incoming>| {
                                let handler = handler.clone();
                                let record = record.clone();
                                async move {
                                    let (parts, body) = request.into_parts();
                                    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
                                    let request = WireRequest {
                                        method: parts.method.to_string(),
                                        path: parts.uri.path().into(),
                                        headers: parts.headers.iter().map(|(name, value)| {
                                            Ok((name.to_string(), value.to_str().map_err(|error| error.to_string())?.into()))
                                        }).collect::<Result<_>>()?,
                                        body: if bytes.is_empty() { Value::Null } else {
                                            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?
                                        },
                                    };
                                    record.try_send(request.clone()).map_err(|error| format!("protocol capture capacity: {error}"))?;
                                    let reply = handler(request).await;
                                    Response::builder()
                                        .status(reply.status)
                                        .header("content-type", "application/json")
                                        .body(Full::new(hyper::body::Bytes::from(reply.body.to_string())))
                                        .map_err(|error| error.to_string())
                                }
                            });
                            match http1::Builder::new().serve_connection(TokioIo::new(stream), service).await {
                                Ok(()) => Ok(()),
                                Err(error) if error.is_incomplete_message() || error.is_closed() => Ok(()),
                                Err(error) => Err(error.to_string()),
                            }
                        });
                    }
                }
            };
            connections.abort_all();
            while let Some(completed) = connections.join_next().await {
                match completed {
                    Ok(Ok(())) => {}
                    Err(error) if error.is_cancelled() => {}
                    other => return Err(format!("synthetic HTTP cleanup: {other:?}")),
                }
            }
            outcome
        });
        Ok(Self {
            base,
            requests,
            stop,
            task,
        })
    }

    pub async fn shutdown(self) -> Result<()> {
        self.stop.cancel();
        self.task.await.map_err(|error| error.to_string())?
    }
}

pub struct PollInbox {
    send: mpsc::Sender<Value>,
    receive: Arc<Mutex<mpsc::Receiver<Value>>>,
}

impl PollInbox {
    pub fn new() -> Self {
        let (send, receive) = mpsc::channel(16);
        Self {
            send,
            receive: Arc::new(Mutex::new(receive)),
        }
    }

    pub fn receiver(&self) -> Arc<Mutex<mpsc::Receiver<Value>>> {
        self.receive.clone()
    }

    pub async fn push(&self, value: Value) -> Result<()> {
        self.send
            .send(value)
            .await
            .map_err(|error| error.to_string())
    }
}

pub struct Gateway {
    pub url: String,
    pub received: mpsc::Receiver<Value>,
    send: mpsc::Sender<Value>,
    stop: CancellationToken,
    task: JoinHandle<Result<()>>,
}

impl Gateway {
    pub async fn open(hello: Value, ready: Value) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| error.to_string())?;
        let url = format!(
            "ws://{}",
            listener.local_addr().map_err(|error| error.to_string())?
        );
        let stop = CancellationToken::new();
        let cancellation = stop.clone();
        let (send, mut outgoing) = mpsc::channel::<Value>(16);
        let (record, received) = mpsc::channel(128);
        let task = tokio::spawn(async move {
            let work = async {
                loop {
                    let (stream, _) = listener.accept().await.map_err(|error| error.to_string())?;
                    let mut socket = accept_async(stream)
                        .await
                        .map_err(|error| error.to_string())?;
                    socket
                        .send(Message::Text(hello.to_string().into()))
                        .await
                        .map_err(|error| error.to_string())?;
                    let mut identified = false;
                    loop {
                        tokio::select! {
                            message = outgoing.recv(), if identified => {
                                let message = message.ok_or("synthetic gateway sender closed")?;
                                socket.send(Message::Text(message.to_string().into())).await.map_err(|error| error.to_string())?;
                            },
                            message = socket.next() => {
                                match message {
                                    Some(Ok(Message::Text(text))) => {
                                        let value: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
                                        record.try_send(value.clone()).map_err(|error| error.to_string())?;
                                        match value["op"].as_u64() {
                                            Some(2) => {
                                                if identified { return Err("duplicate gateway IDENTIFY".into()); }
                                                socket.send(Message::Text(ready.to_string().into())).await.map_err(|error| error.to_string())?;
                                                identified = true;
                                            },
                                            Some(1) => {
                                                socket.send(Message::Text(json!({"op":11,"d":null}).to_string().into())).await.map_err(|error| error.to_string())?;
                                            },
                                            other => return Err(format!("unexpected gateway opcode {other:?}")),
                                        }
                                    },
                                    Some(Ok(Message::Ping(data))) => socket.send(Message::Pong(data)).await.map_err(|error| error.to_string())?,
                                    Some(Ok(Message::Close(_))) | None => break,
                                    Some(Ok(_)) => {},
                                    Some(Err(tokio_tungstenite::tungstenite::Error::Protocol(
                                        tokio_tungstenite::tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
                                    ))) => break,
                                    Some(Err(error)) => return Err(error.to_string()),
                                }
                            }
                        }
                    }
                }
            };
            tokio::select! {
                result = work => result,
                _ = cancellation.cancelled() => Ok(()),
            }
        });
        Ok(Self {
            url,
            received,
            send,
            stop,
            task,
        })
    }

    pub async fn push(&self, event: Value) -> Result<()> {
        self.send
            .send(event)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn shutdown(self) -> Result<()> {
        self.stop.cancel();
        self.task.await.map_err(|error| error.to_string())?
    }
}
