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
    CancellationToken, Error, TextSender,
    discord::{Discord, GatewayStatus, MESSAGE_INTENTS},
};
use serde_json::{Value, json};
use support::{Reply, Server, secret};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::{
        Message,
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

type Socket = WebSocketStream<TcpStream>;

#[expect(
    clippy::result_large_err,
    reason = "Tungstenite fixes the handshake callback error type"
)]
async fn accept(listener: &TcpListener, interval: u64) -> Socket {
    let (stream, _) = timeout(Duration::from_secs(10), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut socket = accept_hdr_async(
        stream,
        |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
            assert_eq!(request.uri().query(), Some("v=10&encoding=json"));
            Ok(response)
        },
    )
    .await
    .unwrap();
    send(
        &mut socket,
        json!({"op":10,"d":{"heartbeat_interval":interval}}),
    )
    .await;
    socket
}

async fn send(socket: &mut Socket, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn read(socket: &mut Socket) -> Value {
    loop {
        let frame = timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match frame {
            Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            Message::Ping(_) => socket.flush().await.unwrap(),
            other => panic!("unexpected frame: {other:?}"),
        }
    }
}

async fn authentication(socket: &mut Socket) -> Value {
    loop {
        let payload = read(socket).await;
        if payload["op"] == 1 {
            send(socket, json!({"op":11,"d":null})).await;
        } else {
            return payload;
        }
    }
}

async fn ready(socket: &mut Socket, url: &str) {
    send(socket, json!({"op":0,"t":"READY","s":1,"d":{"session_id":"synthetic-session","resume_gateway_url":url,"user":{"id":"bot"}}})).await;
}

async fn incoming(socket: &mut Socket, sequence: u64, id: &str) {
    send(socket, json!({"op":0,"t":"MESSAGE_CREATE","s":sequence,"d":{
        "id":id,"channel_id":"channel","author":{"id":"user","bot":false},"content":"你好 🌍","attachments":[]
    }})).await;
}

async fn fatal(socket: &mut Socket, code: u16) {
    socket
        .send(Message::Close(Some(CloseFrame {
            code: CloseCode::from(code),
            reason: "synthetic failure".into(),
        })))
        .await
        .unwrap();
}

#[tokio::test]
async fn identify_heartbeat_resume_dispatch_and_rest_reply() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway_url = format!("ws://{}/", listener.local_addr().unwrap());
    let mut http = Server::start(vec![
        Reply::Json(json!({"url":gateway_url,"shards":1,"session_start_limit":{"remaining":10,"reset_after":60_000}})),
        Reply::Json(json!({"id":"sent"})), Reply::Raw(204, ""),
    ]).await;
    let (admitted, admission) = oneshot::channel();
    let gateway = tokio::spawn(async move {
        let mut socket = accept(&listener, 60_000).await;
        let identify = authentication(&mut socket).await;
        assert_eq!(identify["op"], 2);
        assert_eq!(identify["d"]["token"], "synthetic-token");
        assert_eq!(identify["d"]["intents"], MESSAGE_INTENTS);
        assert_eq!(identify["d"]["shard"], json!([0, 1]));
        assert_eq!(identify["d"]["properties"]["browser"], "maka");
        ready(&mut socket, &gateway_url).await;
        send(
            &mut socket,
            json!({"op":0,"t":"MESSAGE_CREATE","s":2,"d":{"author":{"bot":true}}}),
        )
        .await;
        send(
            &mut socket,
            json!({"op":0,"t":"MESSAGE_CREATE","s":3,"d":{"webhook_id":"synthetic-webhook"}}),
        )
        .await;
        incoming(&mut socket, 4, "first").await;
        admission.await.unwrap();
        send(&mut socket, json!({"op":1,"d":null})).await;
        let heartbeat = read(&mut socket).await;
        assert_eq!(heartbeat, json!({"op":1,"d":4}));
        send(&mut socket, json!({"op":11,"d":null})).await;
        send(&mut socket, json!({"op":7,"d":null})).await;
        let mut socket = accept(&listener, 60_000).await;
        let resume = authentication(&mut socket).await;
        assert_eq!(
            resume,
            json!({"op":6,"d":{"token":"synthetic-token","session_id":"synthetic-session","seq":4}})
        );
        send(&mut socket, json!({"op":0,"t":"RESUMED","s":5,"d":{}})).await;
        incoming(&mut socket, 6, "second").await;
        fatal(&mut socket, 4004).await;
    });
    let mut adapter = Discord::with_endpoint(
        secret("synthetic-token"),
        MESSAGE_INTENTS,
        http.endpoint.clone(),
    )
    .unwrap();
    let mut rest = adapter.sender();
    let status = adapter.subscribe();
    let (sender, mut events) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(async move { adapter.run(sender, &cancel).await });
    let delivery = timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivery.message.id, "first");
    assert_eq!(delivery.message.text, "你好 🌍");
    assert_eq!(*status.borrow(), GatewayStatus::Online);
    delivery.ack.send(true).unwrap();
    let request = http.request().await;
    assert_eq!(request.uri.path(), "/gateway/bot");
    assert_eq!(request.headers["authorization"], "Bot synthetic-token");
    assert_eq!(
        rest.send_text(&delivery.message.reply_target, "@everyone plain reply")
            .await
            .unwrap()
            .id,
        "sent"
    );
    let request = http.request().await;
    assert_eq!(request.uri.path(), "/channels/channel/messages");
    assert_eq!(request.headers["authorization"], "Bot synthetic-token");
    assert_eq!(
        request.body["allowed_mentions"],
        json!({"parse":[],"replied_user":false})
    );
    assert_eq!(request.body["message_reference"]["message_id"], "first");
    rest.typing("channel").await.unwrap();
    assert_eq!(http.request().await.uri.path(), "/channels/channel/typing");
    admitted.send(()).unwrap();
    let delivery = timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivery.message.id, "second");
    let _ = delivery.ack.send(true);
    assert!(matches!(
        timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::GatewayClosed(4004))
    ));
    assert!(matches!(*status.borrow(), GatewayStatus::Failed { .. }));
    gateway.await.unwrap();
    http.done();
}

#[tokio::test]
async fn missing_heartbeat_ack_reconnects_and_resumes() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway_url = format!("ws://{}/", listener.local_addr().unwrap());
    let mut http = Server::start(vec![Reply::Json(json!({"url":gateway_url}))]).await;
    let gateway = tokio::spawn(async move {
        let mut socket = accept(&listener, 40).await;
        assert_eq!(authentication(&mut socket).await["op"], 2);
        ready(&mut socket, &gateway_url).await;
        assert_eq!(read(&mut socket).await["op"], 1);
        let mut resumed = accept(&listener, 60_000).await;
        assert_eq!(authentication(&mut resumed).await["d"]["seq"], 1);
        fatal(&mut resumed, 4014).await;
    });
    let mut adapter = Discord::with_endpoint(
        secret("synthetic-token"),
        MESSAGE_INTENTS,
        http.endpoint.clone(),
    )
    .unwrap();
    let (sender, _events) = mpsc::channel(1);
    assert!(matches!(
        timeout(
            Duration::from_secs(5),
            adapter.run(sender, &CancellationToken::new())
        )
        .await
        .unwrap(),
        Err(Error::GatewayClosed(4014))
    ));
    gateway.await.unwrap();
    http.request().await;
    http.done();
}

#[tokio::test]
async fn invalid_session_false_reidentifies_instead_of_resuming() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway_url = format!("ws://{}/", listener.local_addr().unwrap());
    let mut http = Server::start(vec![Reply::Json(json!({"url":gateway_url}))]).await;
    let gateway = tokio::spawn(async move {
        let mut socket = accept(&listener, 60_000).await;
        assert_eq!(authentication(&mut socket).await["op"], 2);
        ready(&mut socket, &gateway_url).await;
        send(&mut socket, json!({"op":9,"d":false})).await;
        let mut socket = accept(&listener, 60_000).await;
        assert_eq!(authentication(&mut socket).await["op"], 2);
        fatal(&mut socket, 4004).await;
    });
    let mut adapter = Discord::with_endpoint(
        secret("synthetic-token"),
        MESSAGE_INTENTS,
        http.endpoint.clone(),
    )
    .unwrap();
    let (sender, _events) = mpsc::channel(1);
    assert!(matches!(
        timeout(
            Duration::from_secs(12),
            adapter.run(sender, &CancellationToken::new())
        )
        .await
        .unwrap(),
        Err(Error::GatewayClosed(4004))
    ));
    gateway.await.unwrap();
    http.request().await;
    http.done();
}

#[tokio::test]
async fn rejected_admission_does_not_advance_resume_checkpoint() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway_url = format!("ws://{}/", listener.local_addr().unwrap());
    let mut http = Server::start(vec![Reply::Json(json!({"url":gateway_url}))]).await;
    let (finish, finished) = oneshot::channel::<()>();
    let gateway = tokio::spawn(async move {
        let mut socket = accept(&listener, 60_000).await;
        authentication(&mut socket).await;
        ready(&mut socket, &gateway_url).await;
        incoming(&mut socket, 2, "retry-me").await;
        let mut socket = accept(&listener, 60_000).await;
        let resume = authentication(&mut socket).await;
        assert_eq!(resume["op"], 6);
        assert_eq!(resume["d"]["seq"], 1);
        send(&mut socket, json!({"op":0,"t":"RESUMED","s":1,"d":{}})).await;
        incoming(&mut socket, 2, "retry-me").await;
        finished.await.unwrap();
    });
    let mut adapter = Discord::with_endpoint(
        secret("synthetic-token"),
        MESSAGE_INTENTS,
        http.endpoint.clone(),
    )
    .unwrap();
    let (sender, mut events) = mpsc::channel(1);
    let first_sender = sender.clone();
    let first = tokio::spawn(async move {
        let result = adapter.run(first_sender, &CancellationToken::new()).await;
        (adapter, result)
    });
    let delivery = timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    delivery.ack.send(false).unwrap();
    let (mut adapter, result) = first.await.unwrap();
    assert!(matches!(result, Err(Error::Backpressure)));
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let second = tokio::spawn(async move { adapter.run(sender, &stop).await });
    let delivery = timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivery.message.id, "retry-me");
    delivery.ack.send(true).unwrap();
    cancel.cancel();
    second.await.unwrap().unwrap();
    finish.send(()).unwrap();
    gateway.await.unwrap();
    http.request().await;
    http.done();
}

#[tokio::test]
async fn cancellation_interrupts_discovery_and_backoff() {
    for (reply, wait_for_backoff) in [
        (Reply::Hang, false),
        (Reply::Status(429, json!({"retry_after":3600})), true),
    ] {
        let mut http = Server::start(vec![reply]).await;
        let mut adapter =
            Discord::with_endpoint(secret("synthetic"), MESSAGE_INTENTS, http.endpoint.clone())
                .unwrap();
        let mut status = adapter.subscribe();
        let (sender, _events) = mpsc::channel(1);
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let task = tokio::spawn(async move { adapter.run(sender, &stop).await });
        http.request().await;
        if wait_for_backoff {
            timeout(Duration::from_secs(2), async {
                while !matches!(
                    *status.borrow_and_update(),
                    GatewayStatus::Reconnecting { .. }
                ) {
                    status.changed().await.unwrap();
                }
            })
            .await
            .unwrap();
        }
        cancel.cancel();
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(*status.borrow(), GatewayStatus::Stopped);
        http.done();
    }
}

#[tokio::test]
async fn heartbeats_continue_while_host_admission_is_pending() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway_url = format!("ws://{}/", listener.local_addr().unwrap());
    let mut http = Server::start(vec![Reply::Json(json!({"url":gateway_url}))]).await;
    let (heartbeat, observed) = oneshot::channel();
    let (finish, finished) = oneshot::channel::<()>();
    let gateway = tokio::spawn(async move {
        let mut socket = accept(&listener, 60_000).await;
        authentication(&mut socket).await;
        ready(&mut socket, &gateway_url).await;
        incoming(&mut socket, 2, "pending").await;
        send(&mut socket, json!({"op":1,"d":null})).await;
        assert_eq!(read(&mut socket).await, json!({"op":1,"d":2}));
        send(&mut socket, json!({"op":11,"d":null})).await;
        heartbeat.send(()).unwrap();
        finished.await.unwrap();
    });
    let mut adapter =
        Discord::with_endpoint(secret("synthetic"), MESSAGE_INTENTS, http.endpoint.clone())
            .unwrap();
    let (sender, mut events) = mpsc::channel(1);
    let worker = tokio::spawn(async move { adapter.run(sender, &CancellationToken::new()).await });
    let delivery = timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(3), observed)
        .await
        .unwrap()
        .unwrap();
    delivery.ack.send(false).unwrap();
    assert!(matches!(worker.await.unwrap(), Err(Error::Backpressure)));
    finish.send(()).unwrap();
    gateway.await.unwrap();
    http.request().await;
    http.done();
}

#[tokio::test]
async fn exhausted_identify_budget_does_not_open_a_gateway() {
    let mut http = Server::start(vec![Reply::Json(json!({"url":"ws://127.0.0.1:1/","session_start_limit":{"remaining":0,"reset_after":3600000}}))]).await;
    let mut adapter =
        Discord::with_endpoint(secret("synthetic"), MESSAGE_INTENTS, http.endpoint.clone())
            .unwrap();
    let mut status = adapter.subscribe();
    let (sender, _events) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let worker = tokio::spawn(async move { adapter.run(sender, &stop).await });
    http.request().await;
    timeout(Duration::from_secs(2), async {
        while !matches!(
            *status.borrow_and_update(),
            GatewayStatus::Reconnecting { .. }
        ) {
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let GatewayStatus::Reconnecting { reason, .. } = status.borrow().clone() else {
        panic!("not backing off")
    };
    assert!(reason.contains("rate limited"));
    cancel.cancel();
    worker.await.unwrap().unwrap();
    http.done();
}

#[tokio::test]
async fn remote_gateway_cannot_escape_local_fixture() {
    let mut http = Server::start(vec![Reply::Json(
        json!({"url":"wss://gateway.discord.gg/"}),
    )])
    .await;
    let mut adapter =
        Discord::with_endpoint(secret("synthetic"), MESSAGE_INTENTS, http.endpoint.clone())
            .unwrap();
    let (sender, _events) = mpsc::channel(1);
    assert!(matches!(
        adapter.run(sender, &CancellationToken::new()).await,
        Err(Error::Protocol(_))
    ));
    http.request().await;
    http.done();
}
