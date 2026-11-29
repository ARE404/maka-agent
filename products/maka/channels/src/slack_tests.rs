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

use super::*;
use axum::{
    Json, Router,
    http::{HeaderMap, Uri},
    routing::post,
};
use tokio::{net::TcpListener, task::JoinHandle};

struct HttpFixture {
    endpoint: Endpoint,
    requests: mpsc::UnboundedReceiver<(String, String, Value)>,
    task: JoinHandle<()>,
}

impl Drop for HttpFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn http_fixture(socket_url: String) -> HttpFixture {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::localhost(listener.local_addr().unwrap()).unwrap();
    let (requests, receiver) = mpsc::unbounded_channel();
    let app = Router::new().fallback(post(
        move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| {
            let requests = requests.clone();
            let socket_url = socket_url.clone();
            async move {
                requests
                    .send((
                        uri.path().into(),
                        headers["authorization"].to_str().unwrap().into(),
                        body,
                    ))
                    .unwrap();
                Json(match uri.path() {
                    "/apps.connections.open" => json!({"ok": true, "url": socket_url}),
                    "/auth.test" => json!({"ok": true, "user_id": "BOT"}),
                    "/chat.postMessage" => json!({"ok": true, "ts": "200.001"}),
                    _ => json!({"ok": false, "error": "invalid_auth"}),
                })
            }
        },
    ));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    HttpFixture {
        endpoint,
        requests: receiver,
        task,
    }
}

fn credentials() -> (Secret, Secret) {
    (
        Secret::new("synthetic-bot-token").unwrap(),
        Secret::new("synthetic-app-token").unwrap(),
    )
}

fn envelope() -> Value {
    json!({"type": "events_api", "envelope_id": "delivery-1", "payload": {
        "type": "event_callback", "event_id": "event-1", "event": {
            "type": "message", "user": "USER", "channel": "CHANNEL", "channel_type": "im",
            "ts": "100.002", "thread_ts": "100.001", "text": "hello"
        }
    }})
}

#[tokio::test]
async fn socket_handshake_durable_ack_thread_reply_and_refresh() {
    timeout(Duration::from_secs(8), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut fixture = http_fixture(format!("ws://{}/socket?ticket=synthetic", listener.local_addr().unwrap())).await;
        let (bot_token, app_token) = credentials();
        let mut adapter = Slack::with_endpoint(bot_token, app_token, fixture.endpoint.clone()).unwrap();
        let (ping_seen, pending_ping) = oneshot::channel();
        let server = tokio::spawn(async move {
            let mut ping_seen = Some(ping_seen);
            for connection in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                socket.send(Message::Text(json!({"type":"hello"}).to_string().into())).await.unwrap();
                if connection == 1 {
                    socket.send(Message::Text(json!({"type":"disconnect", "reason":"refresh_requested"}).to_string().into())).await.unwrap();
                    break;
                }
                socket.send(Message::Text(envelope().to_string().into())).await.unwrap();
                socket.send(Message::Ping(b"admission-pending".to_vec().into())).await.unwrap();
                loop {
                    match socket.next().await.unwrap().unwrap() {
                        Message::Pong(bytes) if bytes.as_ref() == b"admission-pending" => break,
                        Message::Ping(_) => socket.flush().await.unwrap(),
                        other => panic!("acknowledged before admission: {other:?}"),
                    }
                }
                ping_seen.take().unwrap().send(()).unwrap();
                loop {
                    match socket.next().await.unwrap().unwrap() {
                        Message::Text(text) => {
                            assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!({"envelope_id":"delivery-1"}));
                            break;
                        }
                        Message::Ping(_) => socket.flush().await.unwrap(),
                        other => panic!("unexpected frame {other:?}"),
                    }
                }
                socket.send(Message::Text(json!({"type":"disconnect", "reason":"refresh_requested"}).to_string().into())).await.unwrap();
            }
        });
        let (sender, mut receiver) = mpsc::channel(4);
        let cancellation = CancellationToken::new();
        let receiving = adapter.clone();
        let receive_sender = sender.clone();
        let receive_cancel = cancellation.clone();
        let receive = tokio::spawn(async move { receiving.receive(receive_sender, &receive_cancel).await });
        let delivery = receiver.recv().await.unwrap();
        assert_eq!(delivery.message.id, "100.002");
        assert_eq!(delivery.message.sender_id, "USER");
        assert_eq!(delivery.message.conversation_id, "CHANNEL");
        assert!(matches!(&delivery.message.reply_target, ReplyTarget::Slack { thread_ts, .. } if thread_ts == "100.001"));
        pending_ping.await.unwrap();
        delivery.ack.send(true).unwrap();
        assert!(matches!(receive.await.unwrap(), Err(Error::GatewayClosed(1000))));
        let sent = adapter.send_text(&delivery.message.reply_target, "reply").await.unwrap();
        assert_eq!(sent.id, "200.001");
        assert!(matches!(adapter.receive(sender, &cancellation).await, Err(Error::GatewayClosed(1000))));
        server.await.unwrap();
        let bootstrap = fixture.requests.recv().await.unwrap();
        assert_eq!(bootstrap.0, "/apps.connections.open");
        assert_eq!(bootstrap.1, "Bearer synthetic-app-token");
        let send = fixture.requests.recv().await.unwrap();
        assert_eq!(send.0, "/chat.postMessage");
        assert_eq!(send.1, "Bearer synthetic-bot-token");
        assert_eq!(send.2, json!({"channel":"CHANNEL", "thread_ts":"100.001", "text":"reply"}));
        assert_eq!(fixture.requests.recv().await.unwrap().0, "/apps.connections.open");
    }).await.unwrap();
}

#[tokio::test]
async fn failed_admission_is_not_acked_and_cancellation_closes_socket() {
    timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fixture = http_fixture(format!("ws://{}/socket", listener.local_addr().unwrap())).await;
        let (bot_token, app_token) = credentials();
        let adapter = Slack::with_endpoint(bot_token, app_token, fixture.endpoint.clone()).unwrap();
        let (sender, mut receiver) = mpsc::channel(1);
        let cancellation = CancellationToken::new();
        let receive_cancel = cancellation.clone();
        let receive = tokio::spawn(async move { adapter.receive(sender, &receive_cancel).await });
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::Text(json!({"type":"hello"}).to_string().into()))
            .await
            .unwrap();
        socket
            .send(Message::Text(envelope().to_string().into()))
            .await
            .unwrap();
        receiver.recv().await.unwrap().ack.send(false).unwrap();
        socket
            .send(Message::Ping(b"probe".to_vec().into()))
            .await
            .unwrap();
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Pong(_) => break,
                Message::Ping(_) => socket.flush().await.unwrap(),
                other => panic!("unexpected success ACK: {other:?}"),
            }
        }
        cancellation.cancel();
        assert!(matches!(receive.await.unwrap(), Err(Error::Cancelled)));
        assert!(!matches!(socket.next().await, Some(Ok(Message::Text(_)))));
    })
    .await
    .unwrap();
}

#[test]
fn normalization_ignores_bot_edits_and_retains_top_level_thread() {
    let mut value = envelope();
    value["payload"]["event"]
        .as_object_mut()
        .unwrap()
        .remove("thread_ts");
    assert!(
        matches!(incoming(&value).unwrap().unwrap().reply_target, ReplyTarget::Slack {thread_ts, ..} if thread_ts == "100.002")
    );
    value["payload"]["event"]["bot_id"] = json!("BOT");
    assert!(incoming(&value).unwrap().is_none());
    value["payload"]["event"]
        .as_object_mut()
        .unwrap()
        .remove("bot_id");
    value["payload"]["event"]["subtype"] = json!("message_changed");
    assert!(incoming(&value).unwrap().is_none());
    value["payload"]["event"]["subtype"] = json!("file_share");
    value["payload"]["event"]["files"] = json!([{"id":"FILE"}]);
    assert!(incoming(&value).unwrap().unwrap().has_attachments);
}

#[test]
fn socket_discovery_rejects_untrusted_and_insecure_production_urls() {
    let production = Endpoint::new("https://slack.com/api/").unwrap();
    for endpoint in [
        "ws://wss.slack.com/socket",
        "wss://slack.com.attacker.invalid/socket",
        "wss://token@wss.slack.com/socket",
        "ws://127.0.0.1/socket",
    ] {
        assert!(validate_socket(endpoint, &production).is_err());
    }
    assert!(
        validate_socket(
            "wss://wss-primary.slack.com/socket?ticket=synthetic",
            &production
        )
        .is_ok()
    );
}

#[tokio::test]
async fn api_failure_is_reported_without_retrying_or_exposing_credentials() {
    let mut fixture = http_fixture("ws://127.0.0.1/unused".into()).await;
    let (bot_token, app_token) = credentials();
    let adapter = Slack::with_endpoint(bot_token, app_token, fixture.endpoint.clone()).unwrap();
    let error = adapter
        .call("failure", &adapter.bot_token, json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::AuthenticationExpired));
    assert!(!format!("{error:?}").contains("synthetic-bot-token"));
    assert_eq!(fixture.requests.recv().await.unwrap().0, "/failure");
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test]
async fn duplex_socket_keeps_ping_alive_until_durable_admission() {
    timeout(Duration::from_secs(5), async {
        let (client, server) = tokio::io::duplex(16 * 1024);
        let client = tokio_tungstenite::WebSocketStream::from_raw_socket(
            client,
            tokio_tungstenite::tungstenite::protocol::Role::Client,
            None,
        )
        .await;
        let mut server = tokio_tungstenite::WebSocketStream::from_raw_socket(
            server,
            tokio_tungstenite::tungstenite::protocol::Role::Server,
            None,
        )
        .await;
        let (sender, mut receiver) = mpsc::channel(1);
        let receive = tokio::spawn(Slack::receive_socket(client, sender));
        server
            .send(Message::Text(json!({"type":"hello"}).to_string().into()))
            .await
            .unwrap();
        server
            .send(Message::Text(envelope().to_string().into()))
            .await
            .unwrap();
        let delivery = receiver.recv().await.unwrap();
        server
            .send(Message::Ping(b"before-admission".to_vec().into()))
            .await
            .unwrap();
        loop {
            match server.next().await.unwrap().unwrap() {
                Message::Pong(bytes) if bytes.as_ref() == b"before-admission" => break,
                Message::Ping(_) => server.flush().await.unwrap(),
                unexpected => panic!("success ACK before durable admission: {unexpected:?}"),
            }
        }
        delivery.ack.send(true).unwrap();
        loop {
            match server.next().await.unwrap().unwrap() {
                Message::Text(text) => {
                    assert_eq!(
                        serde_json::from_str::<Value>(&text).unwrap(),
                        json!({"envelope_id":"delivery-1"})
                    );
                    break;
                }
                Message::Ping(_) => server.flush().await.unwrap(),
                unexpected => panic!("unexpected frame: {unexpected:?}"),
            }
        }
        server
            .send(Message::Text(
                json!({"type":"disconnect","reason":"refresh_requested"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        assert!(matches!(
            receive.await.unwrap(),
            Err(Error::GatewayClosed(1000))
        ));
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn duplex_socket_requires_hello_within_handshake_deadline() {
    let (client, _server) = tokio::io::duplex(1024);
    let client = tokio_tungstenite::WebSocketStream::from_raw_socket(
        client,
        tokio_tungstenite::tungstenite::protocol::Role::Client,
        None,
    )
    .await;
    let (sender, _receiver) = mpsc::channel(1);
    assert!(matches!(
        Slack::receive_socket(client, sender).await,
        Err(Error::HandshakeTimeout)
    ));
}

#[tokio::test]
async fn cancellation_prevents_bootstrap_request() {
    let (bot_token, app_token) = credentials();
    let adapter = Slack::with_endpoint(
        bot_token,
        app_token,
        Endpoint::new("http://127.0.0.1:1/").unwrap(),
    )
    .unwrap();
    let (sender, _receiver) = mpsc::channel(1);
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    assert!(matches!(
        adapter.receive(sender, &cancellation).await,
        Err(Error::Cancelled)
    ));
}
