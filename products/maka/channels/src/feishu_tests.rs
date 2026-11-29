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
    requests: mpsc::UnboundedReceiver<(String, Option<String>, Value)>,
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
    let app = Router::new().fallback(post(move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| {
        let requests = requests.clone();
        let socket_url = socket_url.clone();
        async move {
            requests.send((uri.path().into(), headers.get("authorization").map(|header| header.to_str().unwrap().into()), body)).unwrap();
            Json(match uri.path() {
                "/callback/ws/endpoint" => json!({"code":0,"data":{"URL":socket_url,"ClientConfig":{"PingInterval":1}}}),
                "/open-apis/auth/v3/tenant_access_token/internal" => json!({"code":0,"tenant_access_token":"synthetic-tenant-token","expire":7200}),
                "/open-apis/im/v1/messages/source-message/reply" => json!({"code":0,"data":{"message_id":"reply-id"}}),
                _ => json!({"code":99991663}),
            })
        }
    }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    HttpFixture {
        endpoint,
        requests: receiver,
        task,
    }
}

fn event() -> Value {
    json!({"schema":"2.0","header":{"event_id":"event-id","event_type":"im.message.receive_v1"},"event":{
        "sender":{"sender_id":{"open_id":"USER"},"sender_type":"user"},
        "message":{"message_id":"source-message","chat_id":"CHAT","chat_type":"group","message_type":"text",
            "content":json!({"text":"hello @_user_1"}).to_string(),
            "mentions":[{"key":"@_user_1","name":"Maka"}]}
    }})
}

fn event_frame(payload: Vec<u8>, count: usize, index: usize) -> Frame {
    Frame {
        seq_id: 71,
        log_id: 91,
        service: 7,
        method: 1,
        headers: vec![
            Header {
                key: "type".into(),
                value: "event".into(),
            },
            Header {
                key: "message_id".into(),
                value: "wire-message-id".into(),
            },
            Header {
                key: "trace_id".into(),
                value: "trace-1".into(),
            },
            Header {
                key: "sum".into(),
                value: count.to_string(),
            },
            Header {
                key: "seq".into(),
                value: index.to_string(),
            },
        ],
        payload: Some(payload),
        ..Frame::default()
    }
}

#[tokio::test]
async fn protobuf_connection_fragments_durable_ack_and_authenticated_reply() {
    timeout(Duration::from_secs(8), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut fixture = http_fixture(format!(
            "ws://{}/socket?service_id=7&device_id=synthetic",
            listener.local_addr().unwrap()
        ))
        .await;
        let mut adapter = Feishu::with_endpoint(
            "APP".into(),
            Secret::new("synthetic-app-secret").unwrap(),
            fixture.endpoint.clone(),
        )
        .unwrap();
        let (sender, mut receiver) = mpsc::channel(4);
        let cancellation = CancellationToken::new();
        let receiving = adapter.clone();
        let receive_cancel = cancellation.clone();
        let receive = tokio::spawn(async move { receiving.receive(sender, &receive_cancel).await });
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let first = socket.next().await.unwrap().unwrap().into_data();
        let mut ping = Frame::decode(first).unwrap();
        assert_eq!(ping.service, 7);
        assert_eq!(ping.header("type"), Some("ping"));
        ping.headers[0].value = "pong".into();
        ping.payload = Some(json!({"PingInterval":2}).to_string().into_bytes());
        socket
            .send(Message::Binary(ping.encode_to_vec().into()))
            .await
            .unwrap();
        let payload = event().to_string().into_bytes();
        let middle = payload.len() / 2;
        socket
            .send(Message::Binary(
                event_frame(payload[middle..].to_vec(), 2, 1)
                    .encode_to_vec()
                    .into(),
            ))
            .await
            .unwrap();
        socket
            .send(Message::Binary(
                event_frame(payload[..middle].to_vec(), 2, 0)
                    .encode_to_vec()
                    .into(),
            ))
            .await
            .unwrap();
        let delivery = receiver.recv().await.unwrap();
        assert_eq!(delivery.message.id, "source-message");
        assert_eq!(delivery.message.conversation_id, "CHAT");
        assert_eq!(delivery.message.sender_id, "USER");
        assert_eq!(delivery.message.text, "hello @Maka");
        socket
            .send(Message::Ping(b"pending-admission".to_vec().into()))
            .await
            .unwrap();
        assert!(matches!(
            socket.next().await.unwrap().unwrap(),
            Message::Pong(_)
        ));
        delivery.ack.send(true).unwrap();
        let ack = Frame::decode(socket.next().await.unwrap().unwrap().into_data()).unwrap();
        assert_eq!(ack.seq_id, 71);
        assert_eq!(ack.log_id, 91);
        assert_eq!(ack.header("message_id"), Some("wire-message-id"));
        assert_eq!(ack.header("trace_id"), Some("trace-1"));
        assert!(ack.header("biz_rt").unwrap().parse::<u64>().is_ok());
        assert_eq!(
            serde_json::from_slice::<Value>(ack.payload.as_ref().unwrap()).unwrap()["code"],
            200
        );
        for _ in 0..2 {
            assert_eq!(
                adapter
                    .send_text(&delivery.message.reply_target, "reply")
                    .await
                    .unwrap()
                    .id,
                "reply-id"
            );
        }
        let bootstrap = fixture.requests.recv().await.unwrap();
        assert_eq!(bootstrap.0, "/callback/ws/endpoint");
        assert_eq!(
            bootstrap.2,
            json!({"AppID":"APP","AppSecret":"synthetic-app-secret"})
        );
        let token = fixture.requests.recv().await.unwrap();
        assert_eq!(token.0, "/open-apis/auth/v3/tenant_access_token/internal");
        assert_eq!(
            token.2,
            json!({"app_id":"APP","app_secret":"synthetic-app-secret"})
        );
        for _ in 0..2 {
            let sent = fixture.requests.recv().await.unwrap();
            assert_eq!(sent.0, "/open-apis/im/v1/messages/source-message/reply");
            assert_eq!(sent.1.as_deref(), Some("Bearer synthetic-tenant-token"));
            assert_eq!(
                sent.2,
                json!({"msg_type":"text","content":json!({"text":"reply"}).to_string()})
            );
        }
        cancellation.cancel();
        assert!(matches!(receive.await.unwrap(), Err(Error::Cancelled)));
        assert!(!matches!(socket.next().await, Some(Ok(Message::Binary(_)))));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rejected_admission_returns_retryable_wire_status() {
    timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fixture = http_fixture(format!(
            "ws://{}/socket?service_id=7",
            listener.local_addr().unwrap()
        ))
        .await;
        let adapter = Feishu::with_endpoint(
            "APP".into(),
            Secret::new("synthetic-app-secret").unwrap(),
            fixture.endpoint.clone(),
        )
        .unwrap();
        let (sender, mut receiver) = mpsc::channel(1);
        let cancellation = CancellationToken::new();
        let receive_cancel = cancellation.clone();
        let receive = tokio::spawn(async move { adapter.receive(sender, &receive_cancel).await });
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let ping = Frame::decode(socket.next().await.unwrap().unwrap().into_data()).unwrap();
        assert_eq!(ping.header("type"), Some("ping"));
        socket
            .send(Message::Binary(
                event_frame(event().to_string().into_bytes(), 1, 0)
                    .encode_to_vec()
                    .into(),
            ))
            .await
            .unwrap();
        receiver.recv().await.unwrap().ack.send(false).unwrap();
        let response = Frame::decode(socket.next().await.unwrap().unwrap().into_data()).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(response.payload.as_ref().unwrap()).unwrap()["code"],
            500
        );
        cancellation.cancel();
        assert!(matches!(receive.await.unwrap(), Err(Error::Cancelled)));
    })
    .await
    .unwrap();
}

#[test]
fn fixed_wire_fixture_matches_official_frame_field_numbers() {
    let bytes = [
        8, 1, 16, 2, 24, 7, 32, 1, 42, 13, 10, 4, b't', b'y', b'p', b'e', 18, 5, b'e', b'v', b'e',
        b'n', b't', 66, 2, b'{', b'}',
    ];
    let frame = Frame::decode(bytes.as_slice()).unwrap();
    assert_eq!(
        (frame.seq_id, frame.log_id, frame.service, frame.method),
        (1, 2, 7, 1)
    );
    assert_eq!(frame.header("type"), Some("event"));
    assert_eq!(frame.payload.as_deref(), Some(b"{}".as_slice()));
    assert_eq!(frame.encode_to_vec(), bytes);
    assert!(Frame::decode([0xff].as_slice()).is_err());
}

#[tokio::test(start_paused = true)]
async fn fragment_reassembly_is_bounded_expires_and_rejects_conflicts() {
    let mut fragments = Fragments::default();
    assert!(
        !fragments
            .assemble(&mut event_frame(b"part-1".to_vec(), 2, 0))
            .unwrap()
    );
    assert!(
        !fragments
            .assemble(&mut event_frame(b"part-1".to_vec(), 2, 0))
            .unwrap()
    );
    assert!(
        fragments
            .assemble(&mut event_frame(b"conflict".to_vec(), 2, 0))
            .is_err()
    );
    assert!(
        fragments
            .assemble(&mut event_frame(vec![], 257, 0))
            .is_err()
    );
    assert!(fragments.assemble(&mut event_frame(vec![], 2, 2)).is_err());
    tokio::time::advance(FRAGMENT_TTL).await;
    fragments.expire();
    assert!(fragments.messages.is_empty());
    assert_eq!(fragments.size, 0);
    let mut last = event_frame(b"new-2".to_vec(), 2, 1);
    assert!(!fragments.assemble(&mut last).unwrap());
    let mut first = event_frame(b"new-1".to_vec(), 2, 0);
    assert!(fragments.assemble(&mut first).unwrap());
    assert_eq!(first.payload.as_deref(), Some(b"new-1new-2".as_slice()));
    assert!(fragments.messages.is_empty());
}

#[test]
fn rich_text_and_media_are_normalized_without_bot_loops() {
    let mut value = event();
    value["event"]["message"]["message_type"] = json!("post");
    value["event"]["message"]["content"] = json!(json!({"title":"Title","content":[[{"tag":"text","text":"paragraph"}],[{"tag":"img","image_key":"private"}]]}).to_string());
    let message = incoming(&value).unwrap().unwrap();
    assert_eq!(message.text, "Title\nparagraph\n");
    assert!(message.has_attachments);
    value["event"]["sender"]["sender_type"] = json!("app");
    assert!(incoming(&value).unwrap().is_none());
}

#[test]
fn lark_and_feishu_domains_and_discovered_sockets_are_explicit() {
    let secret = Secret::new("synthetic").unwrap();
    let feishu = Feishu::new("APP".into(), secret.clone(), Domain::Feishu).unwrap();
    let lark = Feishu::new("APP".into(), secret, Domain::Lark).unwrap();
    assert_eq!(feishu.http.endpoint.as_str(), "https://open.feishu.cn/");
    assert_eq!(lark.http.endpoint.as_str(), "https://open.larksuite.com/");
    assert_eq!(
        validate_socket(
            "wss://msg-frontier.larksuite.com/ws?service_id=7",
            &lark.http.endpoint
        )
        .unwrap(),
        7
    );
    for endpoint in [
        "ws://127.0.0.1/ws?service_id=7",
        "wss://feishu.cn.attacker.invalid/ws?service_id=7",
        "wss://msg-frontier.feishu.cn/ws?service_id=0",
    ] {
        assert!(validate_socket(endpoint, &feishu.http.endpoint).is_err());
    }
}

#[tokio::test]
async fn expired_token_invalidates_cache_without_automatic_send_retry() {
    let mut fixture = http_fixture("ws://127.0.0.1/unused?service_id=7".into()).await;
    let mut adapter = Feishu::with_endpoint(
        "APP".into(),
        Secret::new("synthetic-app-secret").unwrap(),
        fixture.endpoint.clone(),
    )
    .unwrap();
    let target = ReplyTarget::Feishu {
        chat_id: "CHAT".into(),
        message_id: "expired-target".into(),
    };
    assert!(matches!(
        adapter.send_text(&target, "hello").await,
        Err(Error::AuthenticationExpired)
    ));
    assert!(adapter.token.is_none());
    assert_eq!(
        fixture.requests.recv().await.unwrap().0,
        "/open-apis/auth/v3/tenant_access_token/internal"
    );
    assert_eq!(
        fixture.requests.recv().await.unwrap().0,
        "/open-apis/im/v1/messages/expired-target/reply"
    );
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn duplex_protobuf_heartbeat_fragments_and_durable_admission() {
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
    let receive = tokio::spawn(Feishu::receive_socket(
        client,
        sender,
        7,
        Duration::from_secs(1),
    ));
    let mut ping = Frame::decode(server.next().await.unwrap().unwrap().into_data()).unwrap();
    assert_eq!(ping.service, 7);
    assert_eq!(ping.header("type"), Some("ping"));
    ping.headers[0].value = "pong".into();
    server
        .send(Message::Binary(ping.encode_to_vec().into()))
        .await
        .unwrap();
    let bytes = event().to_string().into_bytes();
    let split = bytes.len() / 2;
    for frame in [
        event_frame(bytes[split..].to_vec(), 2, 1),
        event_frame(bytes[..split].to_vec(), 2, 0),
    ] {
        server
            .send(Message::Binary(frame.encode_to_vec().into()))
            .await
            .unwrap();
    }
    let delivery = receiver.recv().await.unwrap();
    assert_eq!(delivery.message.text, "hello @Maka");
    tokio::time::advance(Duration::from_secs(1)).await;
    let heartbeat = Frame::decode(server.next().await.unwrap().unwrap().into_data()).unwrap();
    assert_eq!(heartbeat.header("type"), Some("ping"));
    assert_eq!(heartbeat.method, 0);
    delivery.ack.send(true).unwrap();
    let ack = Frame::decode(server.next().await.unwrap().unwrap().into_data()).unwrap();
    assert_eq!(ack.header("message_id"), Some("wire-message-id"));
    assert_eq!(
        serde_json::from_slice::<Value>(ack.payload.as_ref().unwrap()).unwrap()["code"],
        200
    );
    server
        .send(Message::Binary(
            event_frame(event().to_string().into_bytes(), 1, 0)
                .encode_to_vec()
                .into(),
        ))
        .await
        .unwrap();
    receiver.recv().await.unwrap().ack.send(false).unwrap();
    let rejected = Frame::decode(server.next().await.unwrap().unwrap().into_data()).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(rejected.payload.as_ref().unwrap()).unwrap()["code"],
        500
    );
    server.send(Message::Close(None)).await.unwrap();
    assert!(matches!(
        receive.await.unwrap(),
        Err(Error::GatewayClosed(1000))
    ));
}

#[tokio::test(start_paused = true)]
async fn duplex_protobuf_detects_missing_application_pong() {
    let (client, _server) = tokio::io::duplex(16 * 1024);
    let client = tokio_tungstenite::WebSocketStream::from_raw_socket(
        client,
        tokio_tungstenite::tungstenite::protocol::Role::Client,
        None,
    )
    .await;
    let (sender, _receiver) = mpsc::channel(1);
    assert!(matches!(
        Feishu::receive_socket(client, sender, 7, Duration::from_secs(1)).await,
        Err(Error::HeartbeatTimeout)
    ));
}

#[tokio::test]
async fn cancellation_prevents_bootstrap_request() {
    let adapter = Feishu::with_endpoint(
        "APP".into(),
        Secret::new("synthetic-app-secret").unwrap(),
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
