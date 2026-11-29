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

use std::future::pending;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
    task::JoinHandle,
};

use super::*;

struct Server {
    url: String,
    requests: mpsc::UnboundedReceiver<String>,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(responses: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (sender, requests) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let count = socket.read(&mut buffer).await.unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                    if let Some(index) = bytes.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..index]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= index + 4 + length {
                            break;
                        }
                    }
                }
                sender.send(String::from_utf8(bytes).unwrap()).unwrap();
                if response.is_empty() {
                    pending::<()>().await;
                } else {
                    socket.write_all(response.as_bytes()).await.unwrap();
                }
            }
        });
        Self {
            url,
            requests,
            task,
        }
    }

    async fn request(&mut self) -> String {
        tokio::time::timeout(Duration::from_secs(2), self.requests.recv())
            .await
            .unwrap()
            .unwrap()
    }
}

fn response(status: u16, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn json_response(status: u16, body: Value) -> String {
    response(status, "application/json", &body.to_string())
}

fn message(id: &str, timestamp: u64) -> Value {
    json!({"chatId": "synthetic-chat", "senderId": "synthetic-user", "messageId": id, "body": "你好", "timestamp": timestamp})
}

#[test]
fn requires_explicit_http_loopback_without_url_secrets() {
    for invalid in [
        "",
        "https://127.0.0.1:18400",
        "http://example.com",
        "http://192.168.1.1",
        "http://127.0.0.1.example.com",
        "http://localhost@remote.example",
        "http://user@localhost",
        "http://localhost?token=synthetic",
        "http://localhost#fragment",
        "http://[::ffff:192.168.1.1]",
    ] {
        assert!(
            WechatBridge::new(invalid, None).is_err(),
            "accepted {invalid}"
        );
    }
    for valid in [
        "http://127.0.0.1:18400",
        "http://[::1]:18400",
        "http://localhost:18400/bridge/",
    ] {
        assert!(WechatBridge::new(valid, None).is_ok());
    }
    let bridge = WechatBridge::new("http://localhost:18400/base/", None).unwrap();
    assert_eq!(
        bridge.url("/health").as_str(),
        "http://127.0.0.1:18400/base/health"
    );
}

#[tokio::test]
async fn health_send_and_qr_login_use_only_supplied_local_bridge() {
    let mut server = Server::start(vec![
        json_response(200, json!({"self":{"wxid":"synthetic-bot", "alias":"fixture", "nickname":"test"}, "send_status":"blocked"})),
        json_response(200, json!({"messageId": 1234})),
        json_response(404, json!({})),
        json_response(200, json!({"qrUrl":"synthetic-qr-only", "logged_in":false, "status":"expired"})),
        json_response(200, json!({"loggedIn":true})),
    ]).await;
    let mut bridge = WechatBridge::new(
        &server.url,
        Some(Secret::new("synthetic-bearer-only").unwrap()),
    )
    .unwrap();
    let health = bridge.health().await.unwrap();
    assert_eq!(health.wxid.as_deref(), Some("synthetic-bot"));
    assert!(!health.can_send);
    let sent = bridge
        .send_text(
            &ReplyTarget::WechatBridge {
                chat_id: "synthetic-chat".into(),
            },
            "回复",
        )
        .await
        .unwrap();
    assert_eq!(sent.id, "1234");
    let qr = bridge.qr_code().await.unwrap();
    assert_eq!(qr.qrcode.as_ref().unwrap().expose(), "synthetic-qr-only");
    assert!(qr.expired && !qr.logged_in);
    assert!(!format!("{qr:?}").contains("synthetic-qr-only"));
    let logged_in = bridge.qr_code().await.unwrap();
    assert!(logged_in.logged_in && logged_in.qrcode.is_none());
    for (index, route) in [
        "/health",
        "/send",
        "/api/weixin/qrcode",
        "/qrcode",
        "/api/weixin/qrcode",
    ]
    .iter()
    .enumerate()
    {
        let request = server.request().await;
        assert!(request.lines().next().unwrap().contains(route));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer synthetic-bearer-only")
        );
        if index == 1 {
            let payload: Value =
                serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(payload, json!({"wxid":"synthetic-chat", "text":"回复"}));
        }
    }
}

#[tokio::test]
async fn authentication_failure_never_falls_back_to_legacy_qr_route() {
    let mut server = Server::start(vec![json_response(
        401,
        json!({"message":"synthetic-private-value"}),
    )])
    .await;
    let bridge = WechatBridge::new(&server.url, None).unwrap();
    let error = bridge.qr_code().await.unwrap_err();
    assert!(matches!(error, Error::HttpStatus(401)));
    assert!(!error.to_string().contains("synthetic-private-value"));
    let request = server.request().await;
    assert!(request.starts_with("GET /api/weixin/qrcode "));
    assert!(!request.to_ascii_lowercase().contains("authorization:"));
    assert!(server.requests.recv().await.is_none());
}

#[tokio::test]
async fn refuses_redirects_without_following_them() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Server::start(vec![format!("HTTP/1.1 302 Found\r\nLocation: http://{}/stolen\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", listener.local_addr().unwrap())]).await;
    let bridge =
        WechatBridge::new(&server.url, Some(Secret::new("synthetic-bearer").unwrap())).unwrap();
    assert!(matches!(bridge.health().await, Err(Error::HttpStatus(302))));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[test]
fn maps_historical_aliases_and_rejects_self_unmentioned_or_unidentifiable_messages() {
    let raw = json!({"roomId":"room@chatroom", "fromWxid":"sender", "svrId":"stable-id", "content":"hello", "isAt":true});
    let mapped = incoming(&raw).unwrap();
    assert_eq!(mapped.platform, Platform::WechatBridge);
    assert_eq!(mapped.sender_id, "sender");
    assert_eq!(mapped.id, "stable-id");
    assert!(
        matches!(mapped.reply_target, ReplyTarget::WechatBridge { chat_id } if chat_id == "room@chatroom")
    );
    for change in [
        json!({"isAt":false}),
        json!({"fromSelf":true}),
        json!({"isSelf":true}),
        json!({"svrId":null}),
        json!({"fromWxid":null}),
    ] {
        let mut invalid = raw.clone();
        invalid
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert!(incoming(&invalid).is_none());
    }
    let attachment =
        incoming(&json!({"talker":"sender", "id":"image-id", "type":"image"})).unwrap();
    assert!(attachment.has_attachments && attachment.text.is_empty());
    assert!(incoming(&json!({"talker":"sender", "id":"empty"})).is_none());
}

#[test]
fn sse_handles_fragmented_utf8_multiline_crlf_bom_and_bounded_frames() {
    let mut decoder = SseDecoder::default();
    let mut events = Vec::new();
    let bytes =
        "\u{feff}: heartbeat\r\n\r\nid: replay-1\r\ndata: {\r\ndata: \"body\":\"你好\"}\r\n\r\n"
            .as_bytes();
    for byte in bytes {
        if let Some(event) = decoder.push(*byte).unwrap() {
            events.push(event);
        }
    }
    assert!(events[0].data.is_none());
    assert_eq!(events[1].id.as_deref(), Some("replay-1"));
    assert_eq!(
        serde_json::from_str::<Value>(events[1].data.as_ref().unwrap()).unwrap(),
        json!({"body":"你好"})
    );
    let mut oversized = SseDecoder::default();
    for _ in 0..MAX_EVENT_BYTES {
        oversized.push(b'x').unwrap();
    }
    assert!(matches!(oversized.push(b'x'), Err(Error::ResponseTooLarge)));
    let mut invalid = SseDecoder::default();
    invalid.push(0xff).unwrap();
    assert!(matches!(invalid.push(b'\n'), Err(Error::Protocol(_))));
}

#[tokio::test]
async fn stream_checkpoint_commits_only_after_admission_and_replays_on_reconnect() {
    let body = format!(
        ": heartbeat\n\nid: event-1\ndata: {}\n\nid: event-2\ndata: {}\n\n",
        json!([
            message("one", 1_800_000_001_000),
            message("two", 1_800_000_002)
        ]),
        message("three", 1_800_000_003)
    );
    let mut server = Server::start(vec![
        response(200, "text/event-stream", &body),
        response(200, "text/event-stream", ""),
    ])
    .await;
    let bridge = WechatBridge::new(&server.url, None).unwrap();
    let mut cursor = BridgeCursor::new(1_800_000_000);
    let (sender, mut receiver) = mpsc::channel::<Delivery>(1);
    let cancel = CancellationToken::new();
    let receive = bridge.receive(&mut cursor, sender, &cancel);
    let admission = async {
        let mut accepted = Vec::new();
        while let Some(delivery) = receiver.recv().await {
            let accept = delivery.message.id != "three";
            if accept {
                accepted.push(delivery.message.id);
            }
            delivery.ack.send(accept).unwrap();
        }
        accepted
    };
    let (result, accepted) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(receive, admission)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(Error::Backpressure)));
    assert_eq!(accepted, vec!["one", "two"]);
    assert_eq!(cursor.since_epoch_seconds(), 1_800_000_002);
    let (sender, _receiver) = mpsc::channel(1);
    bridge.receive(&mut cursor, sender, &cancel).await.unwrap();
    assert!(
        server
            .request()
            .await
            .starts_with("GET /messages/stream?since=1800000000 ")
    );
    let reconnect = server.request().await;
    assert!(reconnect.starts_with("GET /messages/stream?since=1800000002 "));
    assert!(
        reconnect
            .to_ascii_lowercase()
            .contains("last-event-id: event-1")
    );
}

#[tokio::test]
async fn cancellation_interrupts_pending_admission_without_advancing_checkpoint() {
    let body = format!("data: {}\n\n", message("pending", 1_800_000_010));
    let server = Server::start(vec![response(200, "text/event-stream", &body)]).await;
    let bridge = WechatBridge::new(&server.url, None).unwrap();
    let cancel = CancellationToken::new();
    let mut cursor = BridgeCursor::new(100);
    let (sender, mut receiver) = mpsc::channel::<Delivery>(1);
    let receive = bridge.receive(&mut cursor, sender, &cancel);
    let admission = async {
        let delivery = receiver.recv().await.unwrap();
        cancel.cancel();
        while !delivery.ack.is_closed() {
            tokio::task::yield_now().await;
        }
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(receive, admission)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(cursor.since_epoch_seconds(), 100);
}

#[tokio::test]
async fn cancellation_interrupts_waiting_for_response_headers() {
    let mut server = Server::start(vec![String::new()]).await;
    let bridge = WechatBridge::new(&server.url, None).unwrap();
    let cancel = CancellationToken::new();
    let mut cursor = BridgeCursor::new(100);
    let (sender, _receiver) = mpsc::channel(1);
    let receive = bridge.receive(&mut cursor, sender, &cancel);
    let trigger = async {
        server.request().await;
        cancel.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(receive, trigger)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(cursor.since_epoch_seconds(), 100);
}

#[tokio::test]
async fn rejects_failed_send_and_malformed_stream_without_advancing() {
    let server = Server::start(vec![
        json_response(
            200,
            json!({"status":"failed", "diagnostic":"synthetic-secret"}),
        ),
        response(200, "text/event-stream", "data: not-json\n\n"),
    ])
    .await;
    let mut bridge = WechatBridge::new(&server.url, None).unwrap();
    let error = bridge
        .send_text(
            &ReplyTarget::WechatBridge {
                chat_id: "synthetic-chat".into(),
            },
            "reply",
        )
        .await
        .unwrap_err();
    assert!(!error.to_string().contains("synthetic-secret"));
    let mut cursor = BridgeCursor::new(5);
    let (sender, mut receiver) = mpsc::channel(1);
    assert!(matches!(
        bridge
            .receive(&mut cursor, sender, &CancellationToken::new())
            .await,
        Err(Error::Protocol(_))
    ));
    assert!(receiver.recv().await.is_none());
    assert_eq!(cursor.since_epoch_seconds(), 5);
}

#[tokio::test]
async fn public_delivery_requires_true_ack_and_preserves_conversation() {
    for acknowledgement in [Some(true), Some(false), None] {
        let body = format!(
            "data: {}\n\n",
            json!([message("first-in-batch", 122), message("durable", 123)])
        );
        let server = Server::start(vec![response(200, "text/event-stream", &body)]).await;
        let bridge = WechatBridge::new(&server.url, None).unwrap();
        let mut cursor = BridgeCursor::new(100);
        let (sender, mut receiver) = mpsc::channel::<Delivery>(1);
        let cancel = CancellationToken::new();
        let receive = bridge.receive(&mut cursor, sender, &cancel);
        let admission = async {
            let first = receiver.recv().await.unwrap();
            assert_eq!(first.message.id, "first-in-batch");
            first.ack.send(true).unwrap();
            let delivery = receiver.recv().await.unwrap();
            assert_eq!(delivery.message.conversation_id, "synthetic-chat");
            assert_eq!(delivery.message.id, "durable");
            if let Some(acknowledgement) = acknowledgement {
                delivery.ack.send(acknowledgement).unwrap();
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(receive, admission)
        })
        .await
        .unwrap();
        if acknowledgement == Some(true) {
            result.unwrap();
            assert_eq!(cursor.since_epoch_seconds(), 123);
        } else {
            assert!(matches!(result, Err(Error::Backpressure)));
            assert_eq!(cursor.since_epoch_seconds(), 100);
        }
    }
}

#[tokio::test]
async fn public_delivery_cancels_while_queue_is_full() {
    let body = format!("data: {}\n\n", message("blocked", 123));
    let mut server = Server::start(vec![response(200, "text/event-stream", &body)]).await;
    let bridge = WechatBridge::new(&server.url, None).unwrap();
    let mut cursor = BridgeCursor::new(100);
    let (sender, _receiver) = mpsc::channel(1);
    let (ack, _accepted) = oneshot::channel();
    sender
        .send(Delivery {
            message: incoming(&message("queued", 100)).unwrap(),
            ack,
        })
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let receive = bridge.receive(&mut cursor, sender, &cancel);
    let trigger = async {
        server.request().await;
        cancel.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(receive, trigger)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(cursor.since_epoch_seconds(), 100);
}

#[tokio::test]
async fn cancels_stalled_sse_body_without_a_global_stream_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge =
        WechatBridge::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
    let cancel = CancellationToken::new();
    let mut cursor = BridgeCursor::new(100);
    let (sender, _receiver) = mpsc::channel(1);
    let receive = bridge.receive(&mut cursor, sender, &cancel);
    let serve = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = [0; 4096];
        socket.read(&mut buffer).await.unwrap();
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
        tokio::task::yield_now().await;
        cancel.cancel();
        let read = socket.read(&mut buffer).await;
        assert!(
            matches!(read, Ok(0))
                || read.is_err_and(|error| error.kind() == std::io::ErrorKind::ConnectionReset)
        );
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(receive, serve)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
}
