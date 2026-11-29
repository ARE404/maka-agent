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

use super::{APP, Provider, Result, SECRET};
use futures_util::{SinkExt, StreamExt};
use prost::Message as ProstMessage;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tokio_tungstenite::{accept_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

#[path = "feishu_frame.rs"]
mod feishu_frame;
use feishu_frame::Frame;

struct Outgoing {
    frame: Message,
    acknowledgement: Option<String>,
    sent: oneshot::Sender<()>,
}

pub struct SocketPeer {
    pub url: String,
    provider: Provider,
    connected: mpsc::Receiver<()>,
    replies: mpsc::Receiver<Value>,
    outgoing: mpsc::Sender<Outgoing>,
    stop: CancellationToken,
    task: JoinHandle<Result<()>>,
}

impl Drop for SocketPeer {
    fn drop(&mut self) {
        self.stop.cancel();
        self.task.abort();
    }
}

impl SocketPeer {
    pub async fn open(provider: Provider) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| error.to_string())?;
        let address = listener.local_addr().map_err(|error| error.to_string())?;
        let suffix = if provider == Provider::Feishu {
            "/?service_id=1"
        } else {
            "/"
        };
        let url = format!("ws://{address}{suffix}");
        let (outgoing, mut events) = mpsc::channel::<Outgoing>(16);
        let (connected, connections) = mpsc::channel(16);
        let (replies, received) = mpsc::channel(128);
        let stop = CancellationToken::new();
        let cancellation = stop.clone();
        let task = tokio::spawn(async move {
            let work = async {
                loop {
                    let (stream, _) = listener.accept().await.map_err(|error| error.to_string())?;
                    let mut socket = accept_async(stream)
                        .await
                        .map_err(|error| error.to_string())?;
                    let mut authenticated = provider != Provider::Wecom;
                    let mut pending = BTreeSet::new();
                    if provider == Provider::Slack {
                        socket
                            .send(Message::Text(json!({"type":"hello"}).to_string().into()))
                            .await
                            .map_err(|error| error.to_string())?;
                    }
                    if authenticated {
                        connected.try_send(()).map_err(|error| error.to_string())?;
                    }
                    loop {
                        tokio::select! {
                            event = events.recv(), if authenticated => {
                                let event = event.ok_or("fixture sender closed")?;
                                socket.send(event.frame).await.map_err(|error| error.to_string())?;
                                if let Some(acknowledgement) = event.acknowledgement {
                                    assert!(pending.insert(acknowledgement), "duplicate fixture envelope ID");
                                }
                                event.sent.send(()).map_err(|_| "fixture emit waiter dropped")?;
                            }
                            incoming = socket.next() => {
                                match incoming {
                                    Some(Ok(Message::Text(text))) => {
                                        let frame: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
                                        match provider {
                                            Provider::Wecom => {
                                                let command = frame["cmd"].as_str().ok_or("missing WeCom command")?;
                                                match command {
                                                    "aibot_subscribe" => {
                                                        assert!(!authenticated, "duplicate WeCom authentication");
                                                        assert_eq!(frame["body"], json!({"bot_id":APP,"secret":SECRET}));
                                                        authenticated = true;
                                                    }
                                                    "ping" => assert!(authenticated),
                                                    "aibot_send_msg" => {
                                                        assert!(authenticated);
                                                        replies.try_send(frame.clone()).map_err(|error| error.to_string())?;
                                                    }
                                                    _ => return Err(format!("unexpected WeCom command {command}")),
                                                }
                                                let response = json!({"headers":{"req_id":frame["headers"]["req_id"]},"errcode":0,"errmsg":"ok"});
                                                socket.send(Message::Text(response.to_string().into())).await.map_err(|error| error.to_string())?;
                                                if command == "aibot_subscribe" {
                                                    connected.try_send(()).map_err(|error| error.to_string())?;
                                                }
                                            }
                                            Provider::Slack => {
                                                let envelope = frame["envelope_id"].as_str().ok_or("missing Slack ACK envelope")?;
                                                assert!(pending.remove(envelope), "unexpected Slack ACK {frame}");
                                            }
                                            Provider::Dingtalk => {
                                                let envelope = frame["headers"]["messageId"].as_str().ok_or("missing DingTalk ACK envelope")?;
                                                assert!(pending.remove(envelope), "unexpected DingTalk ACK {frame}");
                                                assert_eq!(frame["code"], 200, "DingTalk durable admission failed");
                                            }
                                            _ => return Err("unexpected text websocket frame".into()),
                                        }
                                    }
                                    Some(Ok(Message::Binary(bytes))) if provider == Provider::Feishu => {
                                        let frame = Frame::decode(bytes).map_err(|error| error.to_string())?;
                                        if frame.method == 1 {
                                            assert!(pending.remove(&frame.seq_id.to_string()), "unexpected Feishu ACK");
                                        }
                                        if let Some(response) = frame.respond() {
                                            socket.send(Message::Binary(response.encode_to_vec().into())).await.map_err(|error| error.to_string())?;
                                        }
                                    }
                                    Some(Ok(Message::Ping(bytes))) => socket.send(Message::Pong(bytes)).await.map_err(|error| error.to_string())?,
                                    Some(Ok(Message::Pong(_))) => {},
                                    Some(Ok(Message::Close(_))) | None => break,
                                    Some(Err(tokio_tungstenite::tungstenite::Error::Protocol(
                                        tokio_tungstenite::tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
                                    ))) => break,
                                    Some(Err(error)) => return Err(error.to_string()),
                                    Some(Ok(_)) => return Err("unexpected websocket frame".into()),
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
            provider,
            connected: connections,
            replies: received,
            outgoing,
            stop,
            task,
        })
    }

    pub async fn ready(&mut self) -> Result<()> {
        self.connected
            .recv()
            .await
            .ok_or_else(|| "protocol socket closed before ready".into())
    }

    pub async fn emit(&self, message: u64, sequence: u64, sender: &str, text: &str) -> Result<()> {
        let envelope = format!("{message}-{sequence}");
        let (frame, acknowledgement) = match self.provider {
            Provider::Wecom => (Message::Text(json!({
                "cmd":"aibot_msg_callback","headers":{"req_id":envelope},"body":{
                    "msgid":message.to_string(),"msgtype":"text","chattype":"group",
                    "chatid":self.provider.conversation(),"from":{"userid":sender},"text":{"content":text}
                }
            }).to_string().into()), None),
            Provider::Dingtalk => (Message::Text(json!({
                "type":"CALLBACK","headers":{"topic":"/v1.0/im/bot/messages/get","messageId":envelope},
                "data":json!({"msgId":message.to_string(),"senderId":sender,"senderStaffId":sender,
                    "conversationId":self.provider.conversation(),"conversationType":"2","msgtype":"text","text":{"content":text}}).to_string()
            }).to_string().into()), Some(envelope)),
            Provider::Slack => (Message::Text(json!({"type":"events_api","envelope_id":envelope,"payload":{
                "type":"event_callback","event_id":message.to_string(),"event":{
                    "type":"message","user":sender,"channel":self.provider.conversation(),"channel_type":"im",
                    "ts":format!("{message}.002"),"thread_ts":format!("{message}.001"),"text":text
                }
            }}).to_string().into()), Some(envelope)),
            Provider::Feishu => (Message::Binary(Frame::event(message, sequence, sender, text).encode_to_vec().into()), Some(sequence.to_string())),
            _ => unreachable!(),
        };
        let (sent, delivered) = oneshot::channel();
        self.outgoing
            .send(Outgoing {
                frame,
                acknowledgement,
                sent,
            })
            .await
            .map_err(|error| error.to_string())?;
        delivered.await.map_err(|error| error.to_string())
    }

    pub async fn next_reply(&mut self) -> Result<Value> {
        self.replies
            .recv()
            .await
            .ok_or_else(|| "WeCom socket closed before reply".into())
    }

    pub fn assert_no_extra_replies(&mut self) {
        assert!(
            self.replies.try_recv().is_err(),
            "unexpected extra WeCom reply"
        );
    }

    pub async fn shutdown(mut self) -> Result<()> {
        self.stop.cancel();
        (&mut self.task).await.map_err(|error| error.to_string())?
    }
}
