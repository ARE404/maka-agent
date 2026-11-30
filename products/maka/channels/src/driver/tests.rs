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
use crate::Platform;
use serde_json::json;

fn fixtures() -> Vec<(&'static str, Value, Value)> {
    vec![
        ("telegram", json!({}), json!({"token":"123:synthetic"})),
        ("discord", json!({}), json!({"token":"synthetic"})),
        (
            "qq",
            json!({"appId":"123","webhookBind":"127.0.0.1:32100"}),
            json!({"appSecret":"synthetic"}),
        ),
        (
            "wechat",
            json!({"accountId":"synthetic-account"}),
            json!({"token":"synthetic"}),
        ),
        (
            "wechat_bridge",
            json!({"baseUrl":"http://127.0.0.1:32101"}),
            json!({}),
        ),
        (
            "dingtalk",
            json!({"appId":"synthetic-app"}),
            json!({"appSecret":"synthetic"}),
        ),
        (
            "wecom",
            json!({"botId":"synthetic-bot"}),
            json!({"secret":"synthetic"}),
        ),
        (
            "slack",
            json!({}),
            json!({"botToken":"synthetic-bot","appToken":"synthetic-app"}),
        ),
        (
            "feishu",
            json!({"appId":"synthetic-app","domain":"lark"}),
            json!({"appSecret":"synthetic"}),
        ),
        (
            "whatsapp",
            json!({"phoneNumberId":"123","businessAccountId":"456","apiVersion":"v25.0","webhookBind":"127.0.0.1:32102"}),
            json!({"accessToken":"synthetic-access","appSecret":"synthetic-secret","verifyToken":"synthetic-verify"}),
        ),
    ]
}

#[test]
fn credential_only_registry_entries_have_production_constructors_and_strict_fields() {
    let fixtures = fixtures();
    let registry = providers();
    let ids: Vec<_> = registry
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["id"] != "whatsapp_personal")
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        fixtures.iter().map(|fixture| fixture.0).collect::<Vec<_>>()
    );
    for (id, mut config, credentials) in fixtures {
        let credentials = Secret::new(credentials.to_string()).unwrap();
        assert!(
            Worker::open(id, config.clone(), credentials.clone()).is_ok(),
            "{id}"
        );
        config["endpoint"] = json!("http://127.0.0.1:32103");
        assert!(validate_config(id, &config).is_err(), "{id}");
        config.as_object_mut().unwrap().remove("endpoint");
        config["accessToken"] = json!("must-not-enter-public-config");
        assert!(validate_config(id, &config).is_err(), "{id}");
    }
}

#[test]
fn rejects_untrusted_origins_and_malformed_credentials() {
    for address in [
        "0.0.0.0:3000",
        "example.com:3000",
        "[::]:3000",
        "127.0.0.1:0",
    ] {
        assert!(validate_config("qq", &json!({"appId":"123","webhookBind":address})).is_err());
    }
    for address in [
        "http://example.com",
        "http://127.0.0.1@evil.example",
        "https://127.0.0.1",
        "http://127.0.0.1?token=private",
    ] {
        assert!(validate_config("wechat_bridge", &json!({"baseUrl":address})).is_err());
    }
    for base in [
        "http://ilinkai.weixin.qq.com",
        "https://weixin.qq.com.evil.example",
        "https://evil.example",
        "https://ilinkai.weixin.qq.com:8443",
        "https://ilinkai.weixin.qq.com?token=secret",
    ] {
        let credentials =
            Secret::new(json!({"token":"synthetic","baseUrl":base}).to_string()).unwrap();
        assert!(validate_credentials("wechat", &credentials).is_err());
    }
    assert!(
        validate_credentials(
            "wechat",
            &Secret::new(
                json!({"token":"synthetic","baseUrl":"https://ilinkai.weixin.qq.com/"}).to_string()
            )
            .unwrap()
        )
        .is_ok()
    );
    let credential = Secret::new(
        json!({"token":"synthetic","baseUrl":"https://ilinkai.weixin.qq.com/session-api/"})
            .to_string(),
    )
    .unwrap();
    assert!(Worker::open("wechat", json!({}), credential).is_ok());
    for credentials in [
        "[]",
        "null",
        "{\"token\":false}",
        "{\"token\":\"synthetic\",\"extra\":\"secret\"}",
        "{}",
        "malformed-private-value",
    ] {
        let error =
            validate_credentials("telegram", &Secret::new(credentials).unwrap()).unwrap_err();
        assert!(!format!("{error:?}").contains("private-value"));
    }
}

#[test]
fn qq_connection_modes_are_explicit_and_use_real_adapters() {
    let credentials = Secret::new(r#"{"appSecret":"synthetic"}"#).unwrap();
    let gateway = json!({"appId":"123","connectionMode":"gateway"});
    let worker = Worker::open("qq", gateway.clone(), credentials.clone()).unwrap();
    assert!(matches!(worker.inner.as_ref(), Backend::QqGateway { .. }));
    #[cfg(feature = "test-support")]
    assert!(matches!(
        Worker::open_for_test("qq", gateway, credentials.clone(), "http://127.0.0.1:32104")
            .unwrap()
            .inner
            .as_ref(),
        Backend::QqGateway { .. }
    ));
    let webhook = json!({"appId":"123","webhookBind":"127.0.0.1:32104"});
    assert!(matches!(
        Worker::open("qq", webhook, credentials)
            .unwrap()
            .inner
            .as_ref(),
        Backend::Qq { .. }
    ));
    for config in [
        json!({"appId":"123"}),
        json!({"appId":"123","connectionMode":"unknown"}),
        json!({"appId":"123","connectionMode":"gateway","webhookBind":"127.0.0.1:32104"}),
        json!({"appId":"123","webhookBind":"127.0.0.1:32104","intents":"4096"}),
        json!({"appId":"123","connectionMode":"gateway","intents":"0"}),
        json!({"appId":"123","connectionMode":"gateway","intents":"18446744073709551616"}),
    ] {
        assert!(validate_config("qq", &config).is_err());
    }
}

#[tokio::test]
async fn cancelled_worker_does_not_contact_any_provider() {
    for (id, config, credentials) in fixtures() {
        let worker =
            Worker::open(id, config, Secret::new(credentials.to_string()).unwrap()).unwrap();
        let (sender, _receiver) = mpsc::channel(1);
        let cancel = CancellationToken::new();
        cancel.cancel();
        worker.run(sender, cancel).await.unwrap();
    }
}

fn message() -> IncomingMessage {
    IncomingMessage {
        platform: Platform::Telegram,
        conversation_id: "12".into(),
        id: "34".into(),
        sender_id: "56".into(),
        text: "synthetic".into(),
        has_attachments: false,
        reply_target: ReplyTarget::Telegram {
            chat_id: 12,
            message_id: 34,
            thread_id: Some(78),
        },
    }
}

#[tokio::test]
async fn admission_requires_true_not_queue_insertion_or_sender_drop() {
    for approval in [Some(true), Some(false), None] {
        let (sender, mut receiver) = mpsc::channel(1);
        let cancel = CancellationToken::new();
        let mut admission = Box::pin(admit_batch(&sender, vec![message()], &cancel));
        let delivery = tokio::select! {
            result = &mut admission => panic!("admission completed without Host ack: {result:?}"),
            delivery = receiver.recv() => delivery.unwrap(),
        };
        match approval {
            Some(approved) => delivery.ack.send(approved).unwrap(),
            None => drop(delivery),
        }
        assert_eq!(admission.await.is_ok(), approval == Some(true));
    }
}

#[tokio::test]
async fn cancellation_interrupts_pending_durable_admission() {
    let (sender, mut receiver) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let mut admission = Box::pin(admit_batch(&sender, vec![message()], &cancel));
    let _delivery = tokio::select! {
        result = &mut admission => panic!("premature admission: {result:?}"),
        delivery = receiver.recv() => delivery.unwrap(),
    };
    cancel.cancel();
    assert!(matches!(admission.await, Err(Error::Cancelled)));
}

#[test]
fn persisted_reply_context_roundtrips_every_provider_without_losing_scope() {
    let targets = [
        ReplyTarget::Telegram {
            chat_id: -12,
            message_id: 34,
            thread_id: Some(56),
        },
        ReplyTarget::Discord {
            channel_id: "thread-channel".into(),
            message_id: "message".into(),
        },
        ReplyTarget::Qq {
            conversation: crate::qq::Conversation::Group("group".into()),
            message_id: "message".into(),
            message_sequence: 7,
        },
        ReplyTarget::Wechat {
            user_id: "sender".into(),
            context_token: Secret::new("synthetic-private-context").unwrap(),
        },
        ReplyTarget::WechatBridge {
            chat_id: "chat".into(),
        },
        ReplyTarget::Dingtalk {
            conversation: crate::dingtalk::Conversation::Direct {
                conversation_id: "conversation".into(),
                staff_id: "staff".into(),
            },
        },
        ReplyTarget::Wecom {
            chat_id: "chat".into(),
        },
        ReplyTarget::Slack {
            channel_id: "channel".into(),
            thread_ts: "123.456".into(),
        },
        ReplyTarget::Feishu {
            chat_id: "chat".into(),
            message_id: "message".into(),
        },
        ReplyTarget::WhatsApp {
            phone_number_id: "123".into(),
            user_id: "456".into(),
            message_id: "message".into(),
        },
    ];
    for target in targets {
        let value = serde_json::to_value(&target).unwrap();
        assert_eq!(value["platform"], target.platform().as_str());
        let restored: ReplyTarget = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&restored).unwrap(), value);
        assert_eq!(restored.platform(), target.platform());
        assert_eq!(restored.conversation_id(), target.conversation_id());
        assert!(!format!("{restored:?}").contains("synthetic-private-context"));
    }
}

#[test]
fn websocket_failures_do_not_retain_credentials_in_diagnostics() {
    use tokio_tungstenite::tungstenite::{Error as WebSocketError, Message, http::Response};
    let response = Response::builder()
        .status(401)
        .header(
            "location",
            "wss://example.invalid/?token=synthetic-private-token",
        )
        .body(Some(b"synthetic-private-token".to_vec()))
        .unwrap();
    for error in [
        WebSocketError::Http(Box::new(response)),
        WebSocketError::WriteBufferFull(Box::new(Message::Text("synthetic-private-token".into()))),
    ] {
        let error = Error::from(error);
        assert!(!format!("{error:?}").contains("synthetic-private-token"));
        assert!(std::error::Error::source(&error).is_none());
    }
}

#[cfg(feature = "test-support")]
#[test]
fn ilink_enrollment_credentials_open_only_on_the_selected_test_endpoint() {
    for endpoint in ["http://127.0.0.1:32103", "http://[::1]:32103/session-api"] {
        let enrolled = crate::Endpoint::new(endpoint).unwrap();
        for credentials in [
            json!({"token":"synthetic-private-token"}),
            json!({"token":"synthetic-private-token", "baseUrl":enrolled.as_str()}),
            json!({"token":"synthetic-private-token", "baseUrl":"https://ilinkai.weixin.qq.com/session-api/"}),
        ] {
            assert!(
                Worker::open_for_test(
                    "wechat",
                    json!({"accountId":"enrolled-bot"}),
                    Secret::new(credentials.to_string()).unwrap(),
                    endpoint,
                )
                .is_ok()
            );
        }
        let credentials = Secret::new(
            json!({"token":"synthetic-private-token", "baseUrl":enrolled.as_str()}).to_string(),
        )
        .unwrap();
        assert!(validate_credentials("wechat", &credentials).is_err());
        assert!(Worker::open("wechat", json!({}), credentials).is_err());
    }
    for base in [
        "http://127.0.0.1:32104/",
        "http://127.0.0.2:32103/",
        "http://127.0.0.1:32103/other/",
        "https://127.0.0.1:32103/",
        "http://localhost:32103/",
        "http://user:password@127.0.0.1:32103/",
        "http://127.0.0.1:32103/?token=private",
        "http://127.0.0.1:32103/#fragment",
        "https://weixin.qq.com.evil.example/",
        "https://ilinkai.weixin.qq.com:8443/",
    ] {
        let credentials =
            Secret::new(json!({"token":"synthetic-private-token", "baseUrl":base}).to_string())
                .unwrap();
        let error =
            Worker::open_for_test("wechat", json!({}), credentials, "http://127.0.0.1:32103")
                .err()
                .expect("untrusted enrollment endpoint");
        assert!(!format!("{error:?}").contains("synthetic-private-token"));
    }
    for credentials in [
        json!({"baseUrl":"http://127.0.0.1:32103/"}),
        json!({"token":false}),
        json!({"token":"synthetic", "baseUrl":false}),
        json!({"token":"synthetic", "baseUrl":"http://127.0.0.1:32103/", "extra":"secret"}),
    ] {
        assert!(
            Worker::open_for_test(
                "wechat",
                json!({}),
                Secret::new(credentials.to_string()).unwrap(),
                "http://127.0.0.1:32103",
            )
            .is_err()
        );
    }
}

#[cfg(feature = "test-support")]
#[test]
fn explicit_test_seam_cannot_forward_credentials_to_remote_hosts() {
    for (id, config, credentials) in fixtures() {
        let credentials = Secret::new(credentials.to_string()).unwrap();
        let endpoint = if id == "wecom" {
            "ws://127.0.0.1:32103"
        } else {
            "http://127.0.0.1:32103"
        };
        assert!(
            Worker::open_for_test(id, config.clone(), credentials.clone(), endpoint).is_ok(),
            "{id}"
        );
        for endpoint in [
            "http://evil.example",
            "https://127.0.0.1",
            "http://localhost",
            "http://127.0.0.1@evil.example",
            "http://127.0.0.1?secret=private",
            "ws://evil.example",
        ] {
            assert!(
                Worker::open_for_test(id, config.clone(), credentials.clone(), endpoint).is_err(),
                "{id} {endpoint}"
            );
        }
    }
}

#[tokio::test]
async fn telegram_worker_checkpoints_only_after_host_ack_and_releases_receive_lease() {
    use axum::{Json, Router, extract::State, routing::post};
    type Request = (Value, oneshot::Sender<Value>);
    async fn updates(
        State(sender): State<mpsc::Sender<Request>>,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let (reply, response) = oneshot::channel();
        sender.send((body, reply)).await.unwrap();
        Json(
            response
                .await
                .unwrap_or_else(|_| json!({"ok":true,"result":[]})),
        )
    }
    let (requests, mut observed) = mpsc::channel::<Request>(4);
    let app = Router::new()
        .route("/bot123:synthetic/getUpdates", post(updates))
        .route(
            "/bot123:synthetic/deleteWebhook",
            post(|| async { Json(json!({"ok":true,"result":true})) }),
        )
        .with_state(requests);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = crate::Endpoint::localhost(listener.local_addr().unwrap()).unwrap();
    let server = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
    let worker = Worker {
        inner: Arc::new(Backend::Telegram(
            crate::telegram::Telegram::with_endpoint(
                Secret::new("123:synthetic").unwrap(),
                endpoint,
            )
            .unwrap(),
        )),
        receiving: Arc::new(AtomicBool::new(false)),
    };
    let (sender, mut messages) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let running = worker.clone();
    let stop = cancel.clone();
    let outgoing = sender.clone();
    let task = tokio::spawn(async move { running.run(outgoing, stop).await });
    let (request, reply) = tokio::time::timeout(Duration::from_secs(3), observed.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(request["offset"].is_null());
    reply.send(json!({"ok":true,"result":[{"update_id":41,"message":{"message_id":34,"chat":{"id":12},"from":{"id":56},"text":"synthetic","message_thread_id":78}}]})).unwrap();
    let delivery = tokio::time::timeout(Duration::from_secs(3), messages.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        worker.run(sender.clone(), cancel.clone()).await,
        Err(Error::Invalid(_))
    ));
    assert!(observed.try_recv().is_err());
    delivery.ack.send(true).unwrap();
    let (request, _reply) = tokio::time::timeout(Duration::from_secs(3), observed.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request["offset"], 42);
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!worker.receiving.load(Ordering::Acquire));
    server.abort();
    let _ = server.await;
}
