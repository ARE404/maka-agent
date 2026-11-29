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
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Uri},
    routing::post,
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::handshake::server::{Request, Response},
};

type CapturedRequest = (String, HeaderMap, Value);

#[derive(Clone)]
struct HttpState {
    endpoint: String,
    requests: mpsc::Sender<CapturedRequest>,
    tickets: Arc<AtomicUsize>,
    send_response: Value,
}

async fn http_handler(
    State(state): State<HttpState>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    state
        .requests
        .send((uri.path().to_owned(), headers, body))
        .await
        .unwrap();
    Json(match uri.path() {
        "/v1.0/gateway/connections/open" => json!({
            "endpoint": state.endpoint, "ticket": format!("ticket-{}", state.tickets.fetch_add(1, Ordering::SeqCst) + 1),
        }),
        "/v1.0/oauth2/accessToken" => json!({"accessToken": "synthetic-token", "expireIn": 7200}),
        GROUP_SEND | DIRECT_SEND => state.send_response,
        _ => panic!("unexpected HTTP request"),
    })
}

async fn api(
    endpoint: String,
    send_response: Value,
) -> (Endpoint, mpsc::Receiver<CapturedRequest>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Endpoint::localhost(listener.local_addr().unwrap()).unwrap();
    let (requests, receiver) = mpsc::channel(16);
    let state = HttpState {
        endpoint,
        requests,
        tickets: Arc::new(AtomicUsize::new(0)),
        send_response,
    };
    let router = Router::new()
        .route("/{*path}", post(http_handler))
        .with_state(state);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, receiver, server)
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

async fn read<Transport: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<Transport>,
) -> Value {
    let message = timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

fn callback(envelope: &str) -> Value {
    json!({"type": "CALLBACK", "headers": {"topic": BOT_TOPIC, "messageId": envelope}, "data": json!({
        "msgId": "stable-message", "msgtype": "text", "senderId": "sender", "senderStaffId": "staff",
        "conversationId": "cid-direct", "conversationType": "1", "text": {"content": "你好"},
    }).to_string()})
}

#[test]
fn direct_messages_target_staff_not_encrypted_sender_or_conversation() {
    let payload: BotMessage = serde_json::from_value(json!({
        "msgId": "message-1", "senderId": "$:opaque", "senderStaffId": "staff-1",
        "conversationId": "cid-direct", "conversationType": "1", "msgtype": "text",
        "text": {"content": "hello"}
    }))
    .unwrap();
    let (path, body) = send_body(&payload.reply_route().unwrap(), "robot-1", "reply").unwrap();
    assert_eq!(path, DIRECT_SEND);
    assert_eq!(body["userIds"], json!(["staff-1"]));
    assert!(body.get("openConversationId").is_none());
    let mut missing_staff = payload;
    missing_staff.sender_staff_id.clear();
    assert!(missing_staff.reply_route().is_none());
}

#[test]
fn group_messages_keep_group_target_and_text_encoding() {
    let (path, body) = send_body(
        &Conversation::Group {
            conversation_id: "cid-group".into(),
        },
        "robot",
        "你好\n\"reply\"",
    )
    .unwrap();
    assert_eq!(path, GROUP_SEND);
    assert_eq!(body["openConversationId"], "cid-group");
    let content: Value = serde_json::from_str(body["msgParam"].as_str().unwrap()).unwrap();
    assert_eq!(content["content"], "你好\n\"reply\"");
    assert!(
        send_body(
            &Conversation::Direct {
                conversation_id: "cid-direct".into(),
                staff_id: "".into()
            },
            "robot",
            "reply"
        )
        .is_none()
    );
}

#[tokio::test]
#[allow(
    clippy::result_large_err,
    reason = "tungstenite requires an HTTP error response in its handshake callback"
)]
async fn stream_auth_fresh_ticket_reconnect_and_ack_after_admission_keep_ping_live() {
    let ws = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (base, mut requests, http_task) = api(
        format!("ws://{}/connect?existing=1", ws.local_addr().unwrap()),
        json!({}),
    )
    .await;
    let adapter =
        DingTalk::with_endpoint("app".into(), Secret::new("synthetic-secret").unwrap(), base)
            .unwrap();
    let (ping_seen, mut pings) = mpsc::channel(2);
    let server = tokio::spawn(async move {
        for attempt in 1..=2 {
            let (tcp, _) = ws.accept().await.unwrap();
            let mut socket = accept_hdr_async(tcp, move |request: &Request, response: Response| {
                assert_eq!(
                    request.uri().query(),
                    Some(format!("existing=1&ticket=ticket-{attempt}").as_str())
                );
                Ok(response)
            })
            .await
            .unwrap();
            write(&mut socket, callback(&format!("envelope-{attempt}"))).await;
            write(&mut socket, json!({"type": "SYSTEM", "headers": {"topic": "ping", "messageId": "ping-id"}, "data": "{\"opaque\":\"opaque-value\"}"})).await;
            let ping = read(&mut socket).await;
            assert_eq!(ping["headers"]["messageId"], "ping-id");
            assert_eq!(
                serde_json::from_str::<Value>(ping["data"].as_str().unwrap()).unwrap()["opaque"],
                "opaque-value"
            );
            ping_seen.send(()).await.unwrap();
            let ack = read(&mut socket).await;
            assert_eq!(ack["headers"]["messageId"], format!("envelope-{attempt}"));
            assert_eq!(ack["code"], if attempt == 1 { 200 } else { 500 });
            write(
                &mut socket,
                json!({"type": "SYSTEM", "headers": {"topic": "disconnect"}, "data": "{}"}),
            )
            .await;
        }
    });
    for attempt in 1..=2 {
        let receiver = adapter.clone();
        let (tx, mut incoming) = mpsc::channel(4);
        let task =
            tokio::spawn(async move { receiver.receive(tx, &CancellationToken::new()).await });
        let delivery = timeout(Duration::from_secs(3), incoming.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivery.message.id, "stable-message");
        assert_eq!(delivery.message.conversation_id, "cid-direct");
        assert_eq!(delivery.message.sender_id, "sender");
        assert!(
            matches!(delivery.message.reply_target, ReplyTarget::Dingtalk { conversation: Conversation::Direct { ref staff_id, .. } } if staff_id == "staff")
        );
        timeout(Duration::from_secs(3), pings.recv())
            .await
            .unwrap()
            .unwrap();
        delivery.ack.send(attempt == 1).unwrap();
        assert!(matches!(
            timeout(Duration::from_secs(3), task)
                .await
                .unwrap()
                .unwrap(),
            Err(Error::GatewayClosed(1000))
        ));
        let (path, _, body) = requests.recv().await.unwrap();
        assert_eq!(path, "/v1.0/gateway/connections/open");
        assert_eq!(body["clientSecret"], "synthetic-secret");
        assert_eq!(
            body["subscriptions"],
            json!([{"type": "CALLBACK", "topic": BOT_TOPIC}])
        );
    }
    server.await.unwrap();
    http_task.abort();
}

#[tokio::test]
async fn sends_group_and_direct_using_cached_oauth_token_without_blind_retries() {
    let (base, mut requests, http_task) = api(
        "ws://127.0.0.1:1".into(),
        json!({"processQueryKey": "accepted"}),
    )
    .await;
    let mut adapter =
        DingTalk::with_endpoint("app".into(), Secret::new("synthetic-secret").unwrap(), base)
            .unwrap()
            .with_robot_code("robot".into())
            .unwrap();
    let direct = ReplyTarget::Dingtalk {
        conversation: Conversation::Direct {
            conversation_id: "cid-private".into(),
            staff_id: "staff".into(),
        },
    };
    assert_eq!(
        adapter.send_text(&direct, "reply").await.unwrap().id,
        "accepted"
    );
    let (path, _, body) = requests.recv().await.unwrap();
    assert_eq!(path, "/v1.0/oauth2/accessToken");
    assert_eq!(
        body,
        json!({"appKey": "app", "appSecret": "synthetic-secret"})
    );
    let (path, headers, body) = requests.recv().await.unwrap();
    assert_eq!(path, DIRECT_SEND);
    assert_eq!(headers["x-acs-dingtalk-access-token"], "synthetic-token");
    assert_eq!(body["userIds"], json!(["staff"]));
    assert_eq!(body["robotCode"], "robot");
    let group = ReplyTarget::Dingtalk {
        conversation: Conversation::Group {
            conversation_id: "cid-group".into(),
        },
    };
    adapter.send_text(&group, "reply").await.unwrap();
    let (path, _, body) = requests.recv().await.unwrap();
    assert_eq!(path, GROUP_SEND);
    assert_eq!(body["openConversationId"], "cid-group");
    assert!(requests.try_recv().is_err());
    let mut cloned = adapter.clone();
    cloned.send_text(&group, "from clone").await.unwrap();
    assert_eq!(requests.recv().await.unwrap().0, GROUP_SEND);
    adapter.token.lock().unwrap().as_mut().unwrap().expires_at = Instant::now();
    cloned.send_text(&group, "after expiry").await.unwrap();
    assert_eq!(requests.recv().await.unwrap().0, "/v1.0/oauth2/accessToken");
    assert_eq!(requests.recv().await.unwrap().0, GROUP_SEND);
    http_task.abort();
}

#[tokio::test]
async fn partial_send_rejection_is_not_success() {
    let (base, mut requests, server) = api(
        "ws://127.0.0.1:1".into(),
        json!({"processQueryKey": "accepted", "invalidStaffIdList": ["staff"]}),
    )
    .await;
    let mut adapter =
        DingTalk::with_endpoint("app".into(), Secret::new("synthetic").unwrap(), base).unwrap();
    let target = ReplyTarget::Dingtalk {
        conversation: Conversation::Direct {
            conversation_id: "cid".into(),
            staff_id: "staff".into(),
        },
    };
    assert!(adapter.send_text(&target, "reply").await.is_err());
    requests.recv().await.unwrap();
    requests.recv().await.unwrap();
    assert!(requests.try_recv().is_err());
    server.abort();
}

#[tokio::test]
async fn cancellation_interrupts_http_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adapter = DingTalk::with_endpoint(
        "app".into(),
        Secret::new("synthetic").unwrap(),
        Endpoint::localhost(listener.local_addr().unwrap()).unwrap(),
    )
    .unwrap();
    let cancel = CancellationToken::new();
    let cancellation = cancel.clone();
    let (tx, _incoming) = mpsc::channel(1);
    let task = tokio::spawn(async move { adapter.receive(tx, &cancellation).await });
    let (_socket, _) = timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    cancel.cancel();
    assert!(matches!(
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::Cancelled)
    ));
}

#[test]
fn discovered_endpoint_must_not_leak_ticket_to_an_untrusted_host() {
    let adapter = DingTalk::new("app".into(), Secret::new("synthetic").unwrap()).unwrap();
    for endpoint in [
        "ws://wss-open-connection.dingtalk.com/connect",
        "wss://dingtalk.com.attacker.test/connect",
        "wss://user:password@wss-open-connection.dingtalk.com/connect",
        "wss://wss-open-connection.dingtalk.com/connect?ticket=old",
    ] {
        assert!(adapter.stream_url(endpoint).is_err());
    }
    assert!(
        adapter
            .stream_url("wss://wss-open-connection.dingtalk.com/connect")
            .is_ok()
    );
}

#[test]
fn missing_native_message_id_uses_stable_delivery_id_not_receive_time() {
    let mut frame: StreamFrame = serde_json::from_value(callback("stable-envelope")).unwrap();
    let mut body: Value = serde_json::from_str(&frame.data).unwrap();
    body.as_object_mut().unwrap().remove("msgId");
    frame.data = body.to_string();
    assert_eq!(normalize(&frame).unwrap().unwrap().id, "stable-envelope");
    body["msgtype"] = json!("picture");
    body.as_object_mut().unwrap().remove("text");
    frame.data = body.to_string();
    let image = normalize(&frame).unwrap().unwrap();
    assert!(image.has_attachments);
    assert!(image.text.is_empty());
}

#[tokio::test]
async fn silent_websocket_is_detected_and_returned_for_reconnect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (base, _requests, http_task) = api(
        format!("ws://{}", listener.local_addr().unwrap()),
        json!({}),
    )
    .await;
    let mut adapter =
        DingTalk::with_endpoint("app".into(), Secret::new("synthetic").unwrap(), base).unwrap();
    adapter.heartbeat_interval = Duration::from_millis(20);
    let (finish, finished) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
        assert!(matches!(
            socket.next().await.unwrap().unwrap(),
            Message::Ping(_)
        ));
        finished.await.unwrap();
    });
    let (tx, _incoming) = mpsc::channel(1);
    assert!(matches!(
        timeout(
            Duration::from_secs(3),
            adapter.receive(tx, &CancellationToken::new())
        )
        .await
        .unwrap(),
        Err(Error::HeartbeatTimeout)
    ));
    finish.send(()).unwrap();
    server.await.unwrap();
    http_task.abort();
}

#[tokio::test]
async fn full_host_queue_fails_without_acknowledging_unadmitted_delivery() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (base, _requests, http_task) = api(
        format!("ws://{}", listener.local_addr().unwrap()),
        json!({}),
    )
    .await;
    let adapter =
        DingTalk::with_endpoint("app".into(), Secret::new("synthetic").unwrap(), base).unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
        write(&mut socket, callback("first")).await;
        write(&mut socket, callback("second")).await;
        let incoming = timeout(Duration::from_secs(3), socket.next())
            .await
            .unwrap();
        assert!(!matches!(incoming, Some(Ok(Message::Text(_)))));
    });
    let (tx, _incoming) = mpsc::channel(1);
    assert!(matches!(
        timeout(
            Duration::from_secs(3),
            adapter.receive(tx, &CancellationToken::new())
        )
        .await
        .unwrap(),
        Err(Error::Backpressure)
    ));
    server.await.unwrap();
    http_task.abort();
}

#[tokio::test]
async fn memory_session_services_ping_while_host_admission_is_pending() {
    use tokio_tungstenite::tungstenite::protocol::Role;

    let (client, server) = tokio::io::duplex(8192);
    let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
    let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
    let adapter = DingTalk::new(
        "synthetic-app".into(),
        Secret::new("synthetic-secret").unwrap(),
    )
    .unwrap();
    let (tx, mut incoming) = mpsc::channel(4);
    let task = tokio::spawn(async move { adapter.session(client, &tx).await });
    write(&mut server, callback("envelope-1")).await;
    let delivery = timeout(Duration::from_secs(1), incoming.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivery.message.id, "stable-message");
    assert_eq!(delivery.message.conversation_id, "cid-direct");
    server
        .send(Message::Ping(vec![1, 2, 3].into()))
        .await
        .unwrap();
    assert_eq!(
        timeout(Duration::from_secs(1), server.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        Message::Pong(vec![1, 2, 3].into())
    );
    write(&mut server, json!({"type": "SYSTEM", "headers": {"topic": "ping", "messageId": "health"}, "data": "{\"opaque\":\"challenge\"}"})).await;
    let ping = read(&mut server).await;
    assert_eq!(ping["headers"]["messageId"], "health");
    assert_eq!(
        serde_json::from_str::<Value>(ping["data"].as_str().unwrap()).unwrap()["opaque"],
        "challenge"
    );
    delivery.ack.send(false).unwrap();
    let rejected = read(&mut server).await;
    assert_eq!(rejected["headers"]["messageId"], "envelope-1");
    assert_eq!(rejected["code"], 500);
    write(&mut server, callback("envelope-2")).await;
    let delivery = timeout(Duration::from_secs(1), incoming.recv())
        .await
        .unwrap()
        .unwrap();
    delivery.ack.send(true).unwrap();
    let admitted = read(&mut server).await;
    assert_eq!(admitted["headers"]["messageId"], "envelope-2");
    assert_eq!(admitted["code"], 200);
    write(
        &mut server,
        json!({"type": "SYSTEM", "headers": {"topic": "disconnect"}, "data": "{}"}),
    )
    .await;
    assert!(matches!(
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::GatewayClosed(1000))
    ));
}
