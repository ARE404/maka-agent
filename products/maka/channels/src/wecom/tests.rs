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
use serde_json::json;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_tungstenite::{WebSocketStream, accept_async};

async fn read<Transport: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<Transport>,
) -> Value {
    let incoming = timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(incoming.to_text().unwrap()).unwrap()
}

async fn write<Transport: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<Transport>,
    value: Value,
) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn authenticate(listener: &TcpListener) -> WebSocketStream<TcpStream> {
    let (tcp, _) = listener.accept().await.unwrap();
    let mut socket = accept_async(tcp).await.unwrap();
    let auth = read(&mut socket).await;
    assert_eq!(auth["cmd"], "aibot_subscribe");
    assert_eq!(
        auth["body"],
        json!({"bot_id": "bot", "secret": "synthetic-secret"})
    );
    write(
        &mut socket,
        json!({"headers": auth["headers"], "errcode": 0}),
    )
    .await;
    socket
}

async fn next_send<Transport: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<Transport>,
) -> Value {
    loop {
        let frame = read(socket).await;
        if frame["cmd"] == "ping" {
            write(socket, json!({"headers": frame["headers"], "errcode": 0})).await;
        } else {
            assert_eq!(frame["cmd"], "aibot_send_msg");
            return frame;
        }
    }
}

fn callback() -> Value {
    json!({"cmd": "aibot_msg_callback", "headers": {"req_id": "callback-1"}, "body": {
        "msgid": "stable-id", "msgtype": "text", "chattype": "single", "from": {"userid": "user"}, "text": {"content": "你好"},
    }})
}

async fn fixture() -> (WeCom, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adapter = WeCom::with_url(
        "bot".into(),
        Secret::new("synthetic-secret").unwrap(),
        &format!("ws://{}", listener.local_addr().unwrap()),
    )
    .unwrap();
    (adapter, listener)
}

fn receive(
    adapter: WeCom,
    cancel: CancellationToken,
) -> (mpsc::Receiver<Delivery>, JoinHandle<Result<()>>) {
    let (tx, rx) = mpsc::channel(8);
    let task = tokio::spawn(async move { adapter.receive(tx, &cancel).await });
    (rx, task)
}

#[test]
fn private_conversations_use_sender_and_groups_require_chatid() {
    let mut message: BotMessage = serde_json::from_value(json!({
        "msgid": "message-1", "msgtype": "text", "chattype": "single",
        "chatid": "ignored", "from": {"userid": "user-1"}, "text": {"content": "hi"}
    }))
    .unwrap();
    assert_eq!(message.conversation_id(), Some("user-1"));
    message.chattype = "group".into();
    assert_eq!(message.conversation_id(), Some("ignored"));
    message.chatid = None;
    assert_eq!(message.conversation_id(), None);
}

#[tokio::test]
async fn auth_inbound_keepalive_and_correlated_outbound_use_one_live_socket() {
    let (mut adapter, listener) = fixture().await;
    adapter.heartbeat_interval = Duration::from_millis(200);
    let (ping_seen, ping_received) = oneshot::channel();
    let (finish, finished) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut socket = authenticate(&listener).await;
        write(&mut socket, callback()).await;
        let ping = read(&mut socket).await;
        assert_eq!(ping["cmd"], "ping");
        write(
            &mut socket,
            json!({"headers": ping["headers"], "errcode": 0}),
        )
        .await;
        ping_seen.send(()).unwrap();
        let first = next_send(&mut socket).await;
        let second = next_send(&mut socket).await;
        assert_ne!(first["headers"]["req_id"], second["headers"]["req_id"]);
        for frame in [second, first] {
            assert_eq!(frame["body"]["chatid"], "user");
            assert_eq!(frame["body"]["msgtype"], "markdown");
            let rejected = frame["body"]["markdown"]["content"] == "reject";
            write(
                &mut socket,
                json!({"headers": frame["headers"], "errcode": if rejected { 40008 } else { 0 }}),
            )
            .await;
        }
        finished.await.unwrap();
    });
    let cancel = CancellationToken::new();
    let (mut incoming, task) = receive(adapter.clone(), cancel.clone());
    let delivery = timeout(Duration::from_secs(3), incoming.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivery.message.id, "stable-id");
    assert_eq!(delivery.message.conversation_id, "user");
    assert_eq!(delivery.message.text, "你好");
    timeout(Duration::from_secs(3), ping_received)
        .await
        .unwrap()
        .unwrap();
    delivery.ack.send(true).unwrap();
    let mut accepted_sender = adapter.clone();
    let mut rejected_sender = adapter.clone();
    let target = ReplyTarget::Wecom {
        chat_id: "user".into(),
    };
    let (accepted, rejected) = tokio::join!(
        accepted_sender.send_text(&target, "good"),
        rejected_sender.send_text(&target, "reject")
    );
    assert!(accepted.unwrap().id.starts_with("aibot_send_msg_"));
    assert!(matches!(rejected, Err(Error::Api { code: 40008 })));
    cancel.cancel();
    assert!(matches!(
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        adapter.send_text(&target, "after stop").await,
        Err(Error::GatewayClosed(_))
    ));
    finish.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn disconnected_pending_send_fails_and_next_connection_reauthenticates() {
    let (adapter, listener) = fixture().await;
    let (finish, finished) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut first = authenticate(&listener).await;
        write(&mut first, callback()).await;
        next_send(&mut first).await;
        drop(first);
        let mut second = authenticate(&listener).await;
        write(&mut second, callback()).await;
        let sent = next_send(&mut second).await;
        write(
            &mut second,
            json!({"headers": sent["headers"], "errcode": 0}),
        )
        .await;
        finished.await.unwrap();
    });
    for attempt in 0..2 {
        let cancel = CancellationToken::new();
        let (mut incoming, task) = receive(adapter.clone(), cancel.clone());
        let delivery = timeout(Duration::from_secs(3), incoming.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivery.message.id, "stable-id");
        delivery.ack.send(true).unwrap();
        let mut sender = adapter.clone();
        let sent = sender
            .send_text(
                &ReplyTarget::Wecom {
                    chat_id: "user".into(),
                },
                "reply",
            )
            .await;
        if attempt == 0 {
            assert!(sent.is_err());
            assert!(
                timeout(Duration::from_secs(3), task)
                    .await
                    .unwrap()
                    .unwrap()
                    .is_err()
            );
        } else {
            assert!(sent.is_ok());
            cancel.cancel();
            assert!(matches!(
                timeout(Duration::from_secs(1), task)
                    .await
                    .unwrap()
                    .unwrap(),
                Err(Error::Cancelled)
            ));
        }
    }
    finish.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn rejected_auth_never_delivers_messages_or_claims_send_success() {
    let (mut adapter, listener) = fixture().await;
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(tcp).await.unwrap();
        let auth = read(&mut socket).await;
        write(
            &mut socket,
            json!({"headers": auth["headers"], "errcode": 40014, "errmsg": "synthetic-secret"}),
        )
        .await;
    });
    let (mut incoming, task) = receive(adapter.clone(), CancellationToken::new());
    let error = timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(matches!(error, Error::Api { code: 40014 }));
    assert!(!format!("{error:?}").contains("synthetic-secret"));
    assert!(incoming.recv().await.is_none());
    assert!(
        adapter
            .send_text(
                &ReplyTarget::Wecom {
                    chat_id: "user".into()
                },
                "reply"
            )
            .await
            .is_err()
    );
    server.await.unwrap();
}

#[tokio::test]
async fn missing_heartbeat_ack_ends_connection() {
    let (mut adapter, listener) = fixture().await;
    adapter.heartbeat_interval = Duration::from_millis(20);
    let (finish, finished) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut socket = authenticate(&listener).await;
        let ping = read(&mut socket).await;
        assert_eq!(ping["cmd"], "ping");
        write(
            &mut socket,
            json!({"headers": {"req_id": "ping_unrelated"}, "errcode": 0}),
        )
        .await;
        finished.await.unwrap();
    });
    let (_incoming, task) = receive(adapter, CancellationToken::new());
    assert!(matches!(
        timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::HeartbeatTimeout)
    ));
    finish.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn takeover_event_stops_instead_of_fighting_new_connection() {
    let (adapter, listener) = fixture().await;
    let server = tokio::spawn(async move {
        let mut socket = authenticate(&listener).await;
        write(&mut socket, json!({"cmd": "aibot_event_callback", "headers": {"req_id": "disconnect"}, "body": {"event": {"eventtype": "disconnected_event"}}})).await;
    });
    let (_incoming, task) = receive(adapter, CancellationToken::new());
    assert!(matches!(
        timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::AuthenticationExpired)
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn cancellation_interrupts_auth_wait_and_releases_connection_lease() {
    let (adapter, listener) = fixture().await;
    let (auth_seen, auth_received) = oneshot::channel();
    let (finish, finished) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(tcp).await.unwrap();
        assert_eq!(read(&mut socket).await["cmd"], "aibot_subscribe");
        auth_seen.send(()).unwrap();
        finished.await.unwrap();
    });
    let cancel = CancellationToken::new();
    let (_incoming, task) = receive(adapter.clone(), cancel.clone());
    timeout(Duration::from_secs(3), auth_received)
        .await
        .unwrap()
        .unwrap();
    let (tx, _) = mpsc::channel(1);
    assert!(matches!(
        adapter.receive(tx, &CancellationToken::new()).await,
        Err(Error::Invalid(_))
    ));
    cancel.cancel();
    assert!(matches!(
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::Cancelled)
    ));
    assert!(adapter.active.lock().unwrap().is_none());
    finish.send(()).unwrap();
    server.await.unwrap();
}

#[test]
fn missing_message_id_is_rejected_and_external_plaintext_endpoints_are_forbidden() {
    let mut body = callback()["body"].clone();
    body["msgid"] = json!("");
    assert!(normalize(body).is_err());
    for endpoint in [
        "ws://example.com",
        "wss://user:secret@example.com",
        "wss://example.com?secret=value",
    ] {
        assert!(
            WeCom::with_url("bot".into(), Secret::new("synthetic").unwrap(), endpoint).is_err()
        );
    }
}

#[tokio::test]
async fn lost_send_ack_is_failure_not_success_and_does_not_replay_the_send() {
    let (adapter, listener) = fixture().await;
    let (finish, finished) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut socket = authenticate(&listener).await;
        write(&mut socket, callback()).await;
        next_send(&mut socket).await;
        tokio::select! {
            _ = finished => {},
            incoming = socket.next() => panic!("send must not be replayed: {incoming:?}"),
        }
    });
    let cancel = CancellationToken::new();
    let (mut incoming, task) = receive(adapter.clone(), cancel.clone());
    let delivery = timeout(Duration::from_secs(3), incoming.recv())
        .await
        .unwrap()
        .unwrap();
    delivery.ack.send(true).unwrap();
    let mut sender = adapter;
    let result = timeout(
        Duration::from_secs(8),
        sender.send_text(
            &ReplyTarget::Wecom {
                chat_id: "user".into(),
            },
            "one send only",
        ),
    )
    .await
    .unwrap();
    assert!(matches!(
        result,
        Err(Error::Protocol("WeCom send acknowledgement timed out"))
    ));
    finish.send(()).unwrap();
    server.await.unwrap();
    cancel.cancel();
    assert!(
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn rejected_admission_terminates_connection_without_protocol_ack() {
    let (adapter, listener) = fixture().await;
    let server = tokio::spawn(async move {
        let mut socket = authenticate(&listener).await;
        write(&mut socket, callback()).await;
        assert!(!matches!(
            timeout(Duration::from_secs(3), socket.next())
                .await
                .unwrap(),
            Some(Ok(Message::Text(_)))
        ));
    });
    let (mut incoming, task) = receive(adapter, CancellationToken::new());
    let delivery = timeout(Duration::from_secs(3), incoming.recv())
        .await
        .unwrap()
        .unwrap();
    delivery.ack.send(false).unwrap();
    assert!(matches!(
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::Backpressure)
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn memory_session_authenticates_and_correlates_reverse_order_send_receipts() {
    use tokio_tungstenite::tungstenite::protocol::Role;

    let (client, server) = tokio::io::duplex(8192);
    let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
    let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
    let mut adapter = WeCom::new("bot".into(), Secret::new("synthetic-secret").unwrap()).unwrap();
    adapter.heartbeat_interval = Duration::from_millis(200);
    let (command_sender, commands) = mpsc::channel(MAX_PENDING);
    *adapter.active.lock().unwrap() = Some(command_sender);
    let receiver = adapter.clone();
    let (tx, mut incoming) = mpsc::channel(4);
    let task = tokio::spawn(async move {
        let _lease = ConnectionLease(Arc::clone(&receiver.active));
        receiver.session(client, &tx, commands).await
    });
    let auth = read(&mut server).await;
    assert_eq!(auth["cmd"], "aibot_subscribe");
    assert_eq!(
        auth["body"],
        json!({"bot_id": "bot", "secret": "synthetic-secret"})
    );
    write(
        &mut server,
        json!({"headers": auth["headers"], "errcode": 0}),
    )
    .await;
    write(&mut server, callback()).await;
    let delivery = timeout(Duration::from_secs(1), incoming.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivery.message.id, "stable-id");
    assert_eq!(delivery.message.conversation_id, "user");
    let ping = read(&mut server).await;
    assert_eq!(ping["cmd"], "ping");
    write(
        &mut server,
        json!({"headers": ping["headers"], "errcode": 0}),
    )
    .await;
    delivery.ack.send(true).unwrap();
    let mut accepted_sender = adapter.clone();
    let mut rejected_sender = adapter.clone();
    let accepted = tokio::spawn(async move {
        accepted_sender
            .send_text(
                &ReplyTarget::Wecom {
                    chat_id: "user".into(),
                },
                "good",
            )
            .await
    });
    let rejected = tokio::spawn(async move {
        rejected_sender
            .send_text(
                &ReplyTarget::Wecom {
                    chat_id: "user".into(),
                },
                "reject",
            )
            .await
    });
    let first = next_send(&mut server).await;
    let second = next_send(&mut server).await;
    assert_ne!(first["headers"]["req_id"], second["headers"]["req_id"]);
    for frame in [second, first] {
        assert_eq!(frame["body"]["chatid"], "user");
        assert_eq!(frame["body"]["msgtype"], "markdown");
        let code = if frame["body"]["markdown"]["content"] == "reject" {
            40008
        } else {
            0
        };
        write(
            &mut server,
            json!({"headers": frame["headers"], "errcode": code}),
        )
        .await;
    }
    assert!(
        timeout(Duration::from_secs(1), accepted)
            .await
            .unwrap()
            .unwrap()
            .is_ok()
    );
    assert!(matches!(
        timeout(Duration::from_secs(1), rejected)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::Api { code: 40008 })
    ));
    write(&mut server, json!({"cmd": "aibot_event_callback", "headers": {"req_id": "takeover"}, "body": {"event": {"eventtype": "disconnected_event"}}})).await;
    assert!(matches!(
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::AuthenticationExpired)
    ));
    assert!(matches!(
        adapter
            .send_text(
                &ReplyTarget::Wecom {
                    chat_id: "user".into()
                },
                "after disconnect"
            )
            .await,
        Err(Error::GatewayClosed(_))
    ));
}

#[tokio::test]
async fn memory_session_rejects_auth_response_for_another_request() {
    use tokio_tungstenite::tungstenite::protocol::Role;

    let (client, server) = tokio::io::duplex(8192);
    let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
    let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
    let adapter = WeCom::new("bot".into(), Secret::new("synthetic-secret").unwrap()).unwrap();
    let (tx, mut incoming) = mpsc::channel(1);
    let (_commands, commands) = mpsc::channel(1);
    let task = tokio::spawn(async move { adapter.session(client, &tx, commands).await });
    read(&mut server).await;
    write(
        &mut server,
        json!({"headers": {"req_id": "wrong-auth-request"}, "errcode": 0}),
    )
    .await;
    assert!(matches!(
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::Protocol(_))
    ));
    assert!(incoming.recv().await.is_none());
}
