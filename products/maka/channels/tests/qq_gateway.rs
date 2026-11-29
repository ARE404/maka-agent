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

#[path = "support/http.rs"]
mod support;

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use maka_channels::{
    CancellationToken, Delivery, Error, TextSender,
    qq::Conversation,
    qq_gateway::{MESSAGE_INTENTS, QqGateway},
};
use serde_json::{Value, json};
use support::{Reply, Server, secret};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream, accept_async,
    tungstenite::{
        Message,
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

type Socket = WebSocketStream<TcpStream>;

fn token(value: &str, lifetime: u64) -> Reply {
    Reply::Json(json!({"access_token":value,"expires_in":lifetime}))
}

fn discovery(listener: &TcpListener) -> Reply {
    Reply::Json(
        json!({"url":format!("ws://{}/", listener.local_addr().unwrap()),"shards":1,
        "session_start_limit":{"remaining":100,"reset_after":1000,"max_concurrency":1}}),
    )
}

fn gateway(server: &Server) -> QqGateway {
    QqGateway::with_endpoints(
        "test-app",
        secret("synthetic-secret"),
        MESSAGE_INTENTS,
        server.endpoint.clone(),
        server.endpoint.clone(),
    )
    .unwrap()
}

fn run(
    mut gateway: QqGateway,
    sender: mpsc::Sender<Delivery>,
    cancel: CancellationToken,
) -> JoinHandle<(QqGateway, maka_channels::Result<()>)> {
    tokio::spawn(async move {
        let result = gateway.run(sender, &cancel).await;
        (gateway, result)
    })
}

async fn completed(
    task: JoinHandle<(QqGateway, maka_channels::Result<()>)>,
) -> (QqGateway, maka_channels::Result<()>) {
    timeout(Duration::from_secs(8), task)
        .await
        .unwrap()
        .unwrap()
}

async fn send(socket: &mut Socket, payload: Value) {
    socket
        .send(Message::Text(payload.to_string().into()))
        .await
        .unwrap();
}

async fn next(socket: &mut Socket) -> Value {
    let message = timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

async fn accept(listener: &TcpListener, heartbeat_ms: u64) -> (Socket, Value) {
    let (stream, _) = timeout(Duration::from_secs(7), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut socket = accept_async(stream).await.unwrap();
    send(
        &mut socket,
        json!({"op":10,"d":{"heartbeat_interval":heartbeat_ms}}),
    )
    .await;
    let auth = next(&mut socket).await;
    (socket, auth)
}

async fn ready(socket: &mut Socket) {
    send(
        socket,
        json!({"op":0,"s":1,"t":"READY","d":{"session_id":"synthetic-session"}}),
    )
    .await;
}

async fn delivery(receiver: &mut mpsc::Receiver<Delivery>) -> Delivery {
    timeout(Duration::from_secs(3), receiver.recv())
        .await
        .unwrap()
        .unwrap()
}

async fn heartbeat(socket: &mut Socket, sequence: u64) {
    send(socket, json!({"op":1})).await;
    assert_eq!(next(socket).await, json!({"op":1,"d":sequence}));
    send(socket, json!({"op":11})).await;
}

fn message(sequence: u64) -> Value {
    json!({"op":0,"s":sequence,"t":"C2C_MESSAGE_CREATE","d":{"id":format!("message-{sequence}"),"author":{"user_openid":"peer"},"content":"hello"}})
}

#[tokio::test]
async fn identify_all_message_destinations_and_shared_rest_token() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut server = Server::start(vec![
        token("shared-token", 7200),
        discovery(&listener),
        Reply::Json(json!({"id":"reply"})),
    ])
    .await;
    let gateway = gateway(&server);
    let rest = gateway.sender();
    let (sender, mut receiver) = mpsc::channel(8);
    let task = run(gateway, sender, CancellationToken::new());
    let (mut socket, auth) = accept(&listener, 5000).await;
    assert_eq!(auth["op"], 2);
    assert_eq!(auth["d"]["token"], "QQBot shared-token");
    assert_eq!(auth["d"]["intents"], MESSAGE_INTENTS);
    assert_eq!(auth["d"]["shard"], json!([0, 1]));
    assert_eq!(
        server.request().await.body,
        json!({"appId":"test-app","clientSecret":"synthetic-secret"})
    );
    let request = server.request().await;
    assert_eq!(request.uri.path(), "/gateway/bot");
    assert_eq!(request.headers["authorization"], "QQBot shared-token");
    ready(&mut socket).await;
    for (index, (event, data, destination)) in [
        (
            "AT_MESSAGE_CREATE",
            json!({"channel_id":"channel","author":{"id":"member"}}),
            Conversation::Channel("channel".into()),
        ),
        (
            "DIRECT_MESSAGE_CREATE",
            json!({"guild_id":"guild","author":{"id":"member"}}),
            Conversation::Direct("guild".into()),
        ),
        (
            "GROUP_AT_MESSAGE_CREATE",
            json!({"group_openid":"group","author":{"member_openid":"member"}}),
            Conversation::Group("group".into()),
        ),
        (
            "C2C_MESSAGE_CREATE",
            json!({"author":{"user_openid":"peer"}}),
            Conversation::User("peer".into()),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut payload = message(index as u64 + 2);
        payload["t"] = json!(event);
        payload["d"] = data;
        payload["d"]["id"] = json!(format!("message-{index}"));
        payload["d"]["content"] = json!("hello");
        send(&mut socket, payload).await;
        let delivery = timeout(Duration::from_secs(2), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(&delivery.message.reply_target, maka_channels::ReplyTarget::Qq { conversation, message_sequence: 1, .. } if *conversation == destination)
        );
        heartbeat(&mut socket, index as u64 + 2).await;
        if index == 3 {
            rest.lock()
                .await
                .send_text(&delivery.message.reply_target, "reply")
                .await
                .unwrap();
            let request = server.request().await;
            assert_eq!(request.uri.path(), "/v2/users/peer/messages");
            assert_eq!(request.headers["authorization"], "QQBot shared-token");
            assert_eq!(request.body["msg_seq"], 1);
        }
        delivery.ack.send(true).unwrap();
    }
    send(&mut socket, json!({"op":7})).await;
    completed(task).await.1.unwrap();
    server.done();
}

#[tokio::test]
async fn resume_replays_unacknowledged_messages_before_resumed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut server = Server::start(vec![
        token("token", 7200),
        discovery(&listener),
        discovery(&listener),
        discovery(&listener),
    ])
    .await;
    let (sender, mut receiver) = mpsc::channel(8);
    let task = run(gateway(&server), sender.clone(), CancellationToken::new());
    let (mut socket, _) = accept(&listener, 5000).await;
    ready(&mut socket).await;
    send(&mut socket, message(2)).await;
    delivery(&mut receiver).await.ack.send(true).unwrap();
    heartbeat(&mut socket, 2).await;
    send(&mut socket, message(3)).await;
    let unacknowledged = delivery(&mut receiver).await;
    send(&mut socket, json!({"op":0,"s":4,"t":"IGNORED","d":{}})).await;
    heartbeat(&mut socket, 4).await;
    send(&mut socket, json!({"op":7})).await;
    let (gateway, result) = completed(task).await;
    result.unwrap();
    assert!(unacknowledged.ack.send(true).is_err());
    let task = run(gateway, sender.clone(), CancellationToken::new());
    let (mut socket, auth) = accept(&listener, 5000).await;
    assert_eq!(
        auth,
        json!({"op":6,"d":{"token":"QQBot token","session_id":"synthetic-session","seq":2}})
    );
    send(&mut socket, message(3)).await;
    let delivery = delivery(&mut receiver).await;
    assert_eq!(delivery.message.id, "message-3");
    delivery.ack.send(true).unwrap();
    send(&mut socket, json!({"op":0,"s":4,"t":"RESUMED","d":""})).await;
    heartbeat(&mut socket, 4).await;
    send(&mut socket, json!({"op":7})).await;
    let (gateway, result) = completed(task).await;
    result.unwrap();
    let task = run(gateway, sender, CancellationToken::new());
    let (mut socket, auth) = accept(&listener, 5000).await;
    assert_eq!(auth["d"]["seq"], 4);
    send(&mut socket, json!({"op":7})).await;
    completed(task).await.1.unwrap();
    for _ in 0..4 {
        server.request().await;
    }
    server.done();
}

#[tokio::test]
async fn missing_heartbeat_ack_and_negative_host_ack_fail() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Server::start(vec![token("token", 7200), discovery(&listener)]).await;
    let (sender, _) = mpsc::channel(1);
    let task = run(gateway(&server), sender, CancellationToken::new());
    let (mut socket, _) = accept(&listener, 20).await;
    ready(&mut socket).await;
    assert_eq!(next(&mut socket).await["op"], 1);
    assert!(matches!(
        completed(task).await.1,
        Err(Error::HeartbeatTimeout)
    ));

    let server = Server::start(vec![token("token", 7200), discovery(&listener)]).await;
    let (sender, mut receiver) = mpsc::channel(1);
    let task = run(gateway(&server), sender, CancellationToken::new());
    let (mut socket, _) = accept(&listener, 5000).await;
    ready(&mut socket).await;
    send(&mut socket, message(2)).await;
    delivery(&mut receiver).await.ack.send(false).unwrap();
    assert!(matches!(completed(task).await.1, Err(Error::Backpressure)));
}

#[tokio::test]
async fn expiry_refreshes_token_and_resumes_without_rest_send() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut server = Server::start(vec![
        token("first", 1),
        discovery(&listener),
        token("second", 7200),
        discovery(&listener),
    ])
    .await;
    let (sender, _) = mpsc::channel(1);
    let task = run(gateway(&server), sender.clone(), CancellationToken::new());
    let (mut socket, _) = accept(&listener, 5000).await;
    ready(&mut socket).await;
    heartbeat(&mut socket, 1).await;
    let (gateway, result) = completed(task).await;
    result.unwrap();
    let task = run(gateway, sender, CancellationToken::new());
    let (mut socket, auth) = accept(&listener, 5000).await;
    assert_eq!(auth["op"], 6);
    assert_eq!(auth["d"]["token"], "QQBot second");
    send(&mut socket, json!({"op":7})).await;
    completed(task).await.1.unwrap();
    server.request().await;
    server.request().await;
    assert_eq!(server.request().await.uri.path(), "/getAppAccessToken");
    assert_eq!(
        server.request().await.headers["authorization"],
        "QQBot second"
    );
    server.done();
}

#[tokio::test]
async fn invalid_session_requires_fresh_identify_and_token_close_refreshes() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Server::start(vec![
        token("first", 7200),
        discovery(&listener),
        discovery(&listener),
        token("second", 7200),
        discovery(&listener),
    ])
    .await;
    let (sender, _) = mpsc::channel(1);
    let task = run(gateway(&server), sender.clone(), CancellationToken::new());
    let (mut socket, _) = accept(&listener, 5000).await;
    ready(&mut socket).await;
    send(&mut socket, json!({"op":9,"d":false})).await;
    let (gateway, result) = completed(task).await;
    assert!(matches!(result, Err(Error::RateLimited { .. })));
    let task = run(gateway, sender.clone(), CancellationToken::new());
    let (mut socket, auth) = accept(&listener, 5000).await;
    assert_eq!(auth["op"], 2);
    ready(&mut socket).await;
    socket
        .send(Message::Close(Some(CloseFrame {
            code: CloseCode::from(4004),
            reason: "private reason must not escape".into(),
        })))
        .await
        .unwrap();
    let (gateway, result) = completed(task).await;
    result.unwrap();
    let task = run(gateway, sender, CancellationToken::new());
    let (mut socket, auth) = accept(&listener, 5000).await;
    assert_eq!(auth["op"], 6);
    assert_eq!(auth["d"]["token"], "QQBot second");
    socket
        .send(Message::Close(Some(CloseFrame {
            code: CloseCode::from(4915),
            reason: "private".into(),
        })))
        .await
        .unwrap();
    assert!(matches!(
        completed(task).await.1,
        Err(Error::AuthenticationExpired)
    ));
}

#[tokio::test]
async fn cancellation_interrupts_hello_and_queue_saturation_keeps_checkpoint() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Server::start(vec![token("token", 7200), discovery(&listener)]).await;
    let (sender, _) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let task = run(gateway(&server), sender, cancel.clone());
    let (stream, _) = timeout(Duration::from_secs(7), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let _socket = accept_async(stream).await.unwrap();
    cancel.cancel();
    completed(task).await.1.unwrap();

    let server = Server::start(vec![
        token("token", 7200),
        discovery(&listener),
        discovery(&listener),
    ])
    .await;
    let (sender, _receiver) = mpsc::channel(1);
    let task = run(gateway(&server), sender.clone(), CancellationToken::new());
    let (mut socket, _) = accept(&listener, 5000).await;
    ready(&mut socket).await;
    send(&mut socket, message(2)).await;
    send(&mut socket, message(3)).await;
    let (gateway, result) = completed(task).await;
    assert!(matches!(result, Err(Error::Backpressure)));
    let task = run(gateway, sender, CancellationToken::new());
    let (mut socket, auth) = accept(&listener, 5000).await;
    assert_eq!(auth["d"]["seq"], 1);
    send(&mut socket, json!({"op":7})).await;
    completed(task).await.1.unwrap();
}

#[tokio::test]
async fn rejects_untrusted_discovery_and_exhausted_identify_budget() {
    for url in [
        "ws://example.com/",
        "wss://api.bot.qq.com/",
        "ws://127.0.0.1@evil.example/",
        "ws://127.0.0.1/#private",
    ] {
        let server =
            Server::start(vec![token("token", 7200), Reply::Json(json!({"url":url}))]).await;
        let (sender, _) = mpsc::channel(1);
        assert!(matches!(
            gateway(&server)
                .run(sender, &CancellationToken::new())
                .await,
            Err(Error::Protocol(_))
        ));
    }
    let server = Server::start(vec![token("token",7200), Reply::Json(json!({"url":"ws://127.0.0.1:1/","session_start_limit":{"remaining":0,"reset_after":1000}}))]).await;
    let (sender, _) = mpsc::channel(1);
    assert!(
        matches!(gateway(&server).run(sender, &CancellationToken::new()).await, Err(Error::RateLimited { retry_after }) if retry_after == Duration::from_secs(1))
    );
}
