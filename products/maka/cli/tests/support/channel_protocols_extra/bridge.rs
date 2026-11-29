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

use super::{ACCESS, Provider, Result, WireRequest};
use futures_util::stream;
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    Request, Response,
    body::{Bytes, Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc};
use tokio::{
    net::TcpListener,
    sync::{Mutex, mpsc},
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;

type Body = UnsyncBoxBody<Bytes, Infallible>;

pub struct BridgePeer {
    pub base: String,
    pub requests: mpsc::Receiver<WireRequest>,
    streams: mpsc::Receiver<()>,
    events: mpsc::Sender<String>,
    stop: CancellationToken,
    task: JoinHandle<Result<()>>,
}

impl Drop for BridgePeer {
    fn drop(&mut self) {
        self.stop.cancel();
        self.task.abort();
    }
}

impl BridgePeer {
    pub async fn open() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| error.to_string())?;
        let base = format!(
            "http://{}",
            listener.local_addr().map_err(|error| error.to_string())?
        );
        let (record, requests) = mpsc::channel(128);
        let (connected, streams) = mpsc::channel(16);
        let (events, incoming) = mpsc::channel::<String>(16);
        let incoming = Arc::new(Mutex::new(incoming));
        let stop = CancellationToken::new();
        let cancellation = stop.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            let outcome = loop {
                tokio::select! {
                    _ = cancellation.cancelled() => break Ok(()),
                    completed = connections.join_next(), if !connections.is_empty() => {
                        match completed {
                            Some(Ok(Ok(()))) => {},
                            other => break Err(format!("bridge fixture connection failed: {other:?}")),
                        }
                    }
                    accepted = listener.accept() => {
                        let (socket, _) = match accepted {
                            Ok(accepted) => accepted,
                            Err(error) => break Err(error.to_string()),
                        };
                        let record = record.clone();
                        let incoming = incoming.clone();
                        let connected = connected.clone();
                        connections.spawn(async move {
                            let service = service_fn(move |request: Request<Incoming>| {
                                let record = record.clone();
                                let incoming = incoming.clone();
                                let connected = connected.clone();
                                async move {
                                    let (parts, body) = request.into_parts();
                                    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
                                    let request = WireRequest {
                                        method: parts.method.to_string(),
                                        path: parts.uri.path().into(),
                                        headers: parts.headers.iter().map(|(name, value)| {
                                            Ok((name.to_string(), value.to_str().map_err(|error| error.to_string())?.into()))
                                        }).collect::<Result<_>>()?,
                                        body: if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).map_err(|error| error.to_string())? },
                                    };
                                    assert_eq!(request.headers["authorization"], format!("Bearer {ACCESS}"));
                                    record.try_send(request.clone()).map_err(|error| error.to_string())?;
                                    let (content_type, status, body): (&str, u16, Body) = match (request.method.as_str(), request.path.as_str()) {
                                        ("GET", "/messages/stream") => {
                                            assert!(parts.uri.query().is_some_and(|query| query.starts_with("since=")));
                                            connected.try_send(()).map_err(|error| error.to_string())?;
                                            let stream = stream::unfold((true, incoming), |(initial, incoming)| async move {
                                                let value = if initial {
                                                    Some(": synthetic bridge connected\n\n".to_owned())
                                                } else {
                                                    incoming.lock().await.recv().await
                                                };
                                                value.map(|value| (Ok::<_, Infallible>(Frame::data(Bytes::from(value))), (false, incoming)))
                                            });
                                            ("text/event-stream", 200, StreamBody::new(stream).boxed_unsync())
                                        }
                                        ("GET", "/health") => ("application/json", 200, full(json!({"self":{"wxid":"synthetic-bot"},"send_status":"ok"}))),
                                        ("GET", "/api/weixin/qrcode") => ("application/json", 200, full(json!({"loggedIn":true}))),
                                        ("POST", "/send") => ("application/json", 200, full(json!({"messageId":"synthetic-sent"}))),
                                        _ => ("application/json", 404, full(json!({"error":"unexpected synthetic bridge request"}))),
                                    };
                                    Response::builder().status(status).header("content-type", content_type).body(body).map_err(|error| error.to_string())
                                }
                            });
                            match http1::Builder::new().serve_connection(TokioIo::new(socket), service).await {
                                Ok(()) => Ok(()),
                                Err(error) if error.is_incomplete_message() || error.is_closed() => Ok(()),
                                Err(error) => Err(error.to_string()),
                            }
                        });
                    }
                }
            };
            connections.abort_all();
            while let Some(result) = connections.join_next().await {
                match result {
                    Ok(Ok(())) => {}
                    Err(error) if error.is_cancelled() => {}
                    other => return Err(format!("bridge fixture cleanup failed: {other:?}")),
                }
            }
            outcome
        });
        Ok(Self {
            base,
            requests,
            streams,
            events,
            stop,
            task,
        })
    }

    pub async fn ready(&mut self) -> Result<()> {
        self.streams
            .recv()
            .await
            .ok_or_else(|| "bridge closed before stream ready".into())
    }

    pub async fn emit(&self, message: u64, sequence: u64, sender: &str, text: &str) -> Result<()> {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_secs();
        let event = json!({"chatId":Provider::WechatBridge.conversation(),"senderId":sender,"messageId":message.to_string(),"body":text,"timestamp":timestamp});
        self.events
            .send(format!("id: synthetic-{sequence}\ndata: {event}\n\n"))
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn shutdown(mut self) -> Result<()> {
        self.stop.cancel();
        (&mut self.task).await.map_err(|error| error.to_string())?
    }
}

fn full(value: Value) -> Body {
    Full::new(Bytes::from(value.to_string())).boxed_unsync()
}
