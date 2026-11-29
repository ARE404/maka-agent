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

use std::{
    num::NonZeroU32,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::http::HeaderMap;
use ed25519_dalek::{Signer, SigningKey};
use maka_channels::{
    CancellationToken, Error, ReplyTarget, TextSender,
    qq::{Conversation, Qq, Webhook},
};
use serde_json::{Value, json};
use support::{Reply, Server, secret};
use tokio::{net::TcpListener, sync::mpsc};

fn signed_headers(body: &[u8], seconds: u64) -> HeaderMap {
    let key = SigningKey::from_bytes(b"0123456789abcdef0123456789abcdef");
    let mut signed = seconds.to_string().into_bytes();
    signed.extend_from_slice(body);
    let mut headers = HeaderMap::new();
    headers.insert("x-bot-appid", "test-app".parse().unwrap());
    headers.insert(
        "x-signature-timestamp",
        seconds.to_string().parse().unwrap(),
    );
    headers.insert(
        "x-signature-ed25519",
        hex::encode(key.sign(&signed).to_bytes()).parse().unwrap(),
    );
    headers
}

#[test]
fn independent_dispatch_and_official_challenge_vectors_match() {
    let webhook = Webhook::new("test-app", &secret("naOC0ocQE3shWLAfffVLB1rhYPG7")).unwrap();
    let body = br#"{ "op": 0,"d": {}, "t": "GATEWAY_EVENT_NAME"}"#;
    let mut headers = HeaderMap::new();
    headers.insert("x-bot-appid", "test-app".parse().unwrap());
    headers.insert("x-signature-timestamp", "1725442341".parse().unwrap());
    headers.insert("x-signature-ed25519", "2eb9983ebb8bb209e78fd095942f58e442656656e7975d01e64f9023a84b7c964290fdd40e5500c33867ccfe9563b7e0b6bac0e1d42c13e787b304fd51f71102".parse().unwrap());
    let result = webhook
        .handle(&headers, body, UNIX_EPOCH + Duration::from_secs(1725442341))
        .unwrap();
    assert!(result.message.is_none());
    assert_eq!(result.response, json!({"op":12,"d":0}));

    let webhook = Webhook::new("test-app", &secret("DG5g3B4j9X2KOErG")).unwrap();
    headers.remove("x-signature-timestamp");
    headers.remove("x-signature-ed25519");
    let body = br#"{"d":{"plain_token":"Arq0D5A61EgUu4OxUvOp","event_ts":"1725442341"},"op":13}"#;
    let result = webhook.handle(&headers, body, SystemTime::now()).unwrap();
    assert_eq!(
        result.response["signature"],
        "87befc99c42c651b3aac0278e71ada338433ae26fcb24307bdc5ad38c1adc2d01bcfcadc0842edac85e85205028a1132afe09280305f13aa6909ffc2d652c706"
    );
}

#[test]
fn webhook_signatures_bind_body_timestamp_and_application() {
    let webhook = Webhook::new("test-app", &secret("0123456789abcdef")).unwrap();
    let body = br#"{"op":0,"t":"UNHANDLED","d":{}}"#;
    let now = UNIX_EPOCH + Duration::from_secs(1000);
    let headers = signed_headers(body, 1000);
    assert!(webhook.handle(&headers, body, now).is_ok());
    assert!(matches!(
        webhook.handle(&headers, br#"{"op":0,"t":"CHANGED","d":{}}"#, now),
        Err(Error::Signature)
    ));
    assert!(matches!(
        webhook.handle(&signed_headers(body, 699), body, now),
        Err(Error::Signature)
    ));
    assert!(matches!(
        webhook.handle(&signed_headers(body, 1301), body, now),
        Err(Error::Signature)
    ));
    let mut other_app = headers.clone();
    other_app.insert("x-bot-appid", "wrong-app".parse().unwrap());
    assert!(matches!(
        webhook.handle(&other_app, body, now),
        Err(Error::Signature)
    ));
    let mut missing = headers.clone();
    missing.remove("x-signature-ed25519");
    assert!(matches!(
        webhook.handle(&missing, body, now),
        Err(Error::Signature)
    ));
    let mut bad = headers;
    bad.insert("x-signature-ed25519", "not-hex".parse().unwrap());
    assert!(matches!(
        webhook.handle(&bad, body, now),
        Err(Error::Signature)
    ));
    assert!(matches!(
        webhook.handle(&HeaderMap::new(), &vec![0; 2 * 1024 * 1024 + 1], now),
        Err(Error::ResponseTooLarge)
    ));
}

#[tokio::test]
async fn webhook_http_challenge_authentication_and_all_destinations() {
    let webhook = Webhook::new("test-app", &secret("0123456789abcdef")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let cancel = CancellationToken::new();
    let (sender, mut deliveries) = mpsc::channel::<maka_channels::Delivery>(4);
    let (normalized, mut receiver) = mpsc::channel(4);
    let host = tokio::spawn(async move {
        while let Some(delivery) = deliveries.recv().await {
            normalized.send(delivery.message).await.unwrap();
            delivery.ack.send(true).unwrap();
        }
    });
    let task = tokio::spawn(webhook.serve(listener, sender, cancel.clone()));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let response = client
        .post(&url)
        .header("x-bot-appid", "test-app")
        .json(&json!({"op":13,"d":{"plain_token":"synthetic-challenge","event_ts":"1"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let challenge: Value = response.json().await.unwrap();
    assert_eq!(challenge["plain_token"], "synthetic-challenge");
    assert_eq!(challenge["signature"].as_str().unwrap().len(), 128);
    assert!(receiver.try_recv().is_err());

    let fixtures = [
        (
            "AT_MESSAGE_CREATE",
            json!({"channel_id":"channel","author":{"id":"user"}}),
            Conversation::Channel("channel".into()),
        ),
        (
            "DIRECT_MESSAGE_CREATE",
            json!({"guild_id":"dm-guild","channel_id":"not-routing-id","author":{"id":"user"}}),
            Conversation::Direct("dm-guild".into()),
        ),
        (
            "GROUP_AT_MESSAGE_CREATE",
            json!({"group_openid":"group","author":{"member_openid":"member"}}),
            Conversation::Group("group".into()),
        ),
        (
            "C2C_MESSAGE_CREATE",
            json!({"author":{"user_openid":"friend"}}),
            Conversation::User("friend".into()),
        ),
    ];
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for (event, mut data, expected) in fixtures {
        data["id"] = json!("source-id");
        data["content"] = json!("你好");
        let body = json!({"op":0,"t":event,"d":data}).to_string();
        let response = client
            .post(&url)
            .headers(signed_headers(body.as_bytes(), seconds))
            .body(body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"op":12,"d":0})
        );
        let message = receiver.recv().await.unwrap();
        assert_eq!(message.text, "你好");
        assert!(
            matches!(message.reply_target, ReplyTarget::Qq {conversation, ..} if conversation == expected)
        );
        let response = client
            .post(&url)
            .headers(signed_headers(body.as_bytes(), seconds))
            .body(format!("{body} "))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401, "signature binds exact bytes");
        assert!(receiver.try_recv().is_err());
    }
    let body = json!({"op":0,"t":"UNKNOWN","d":{}}).to_string();
    for headers in [
        HeaderMap::new(),
        signed_headers(body.as_bytes(), seconds - 301),
    ] {
        assert_eq!(
            client
                .post(&url)
                .headers(headers)
                .body(body.clone())
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    host.await.unwrap();
}

#[tokio::test]
async fn rejected_webhook_admission_returns_retry_not_success() {
    let webhook = Webhook::new("test-app", &secret("0123456789abcdef")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let cancel = CancellationToken::new();
    let (sender, mut receiver) = mpsc::channel::<maka_channels::Delivery>(1);
    let task = tokio::spawn(webhook.serve(listener, sender, cancel.clone()));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let body = json!({"op":0,"t":"C2C_MESSAGE_CREATE","d":{"id":"source","author":{"user_openid":"user"},"content":"message"}}).to_string();
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for (accepted, expected) in [(false, 503), (true, 200)] {
        let request = client
            .post(&url)
            .headers(signed_headers(body.as_bytes(), seconds))
            .body(body.clone());
        let pending = tokio::spawn(async move { request.send().await.unwrap() });
        let delivery = receiver.recv().await.unwrap();
        assert_eq!(delivery.message.id, "source");
        assert!(
            !pending.is_finished(),
            "HTTP must wait for durable admission"
        );
        delivery.ack.send(accepted).unwrap();
        let response = pending.await.unwrap();
        assert_eq!(response.status(), expected);
    }
    cancel.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn rest_authentication_token_cache_and_four_routes() {
    let mut server = Server::start(vec![
        Reply::Json(json!({"access_token":"synthetic-access","expires_in":"7200"})),
        Reply::Json(json!({"id":"1"})),
        Reply::Json(json!({"id":"2"})),
        Reply::Json(json!({"id":"3"})),
        Reply::Json(json!({"id":"4"})),
    ])
    .await;
    let mut adapter = Qq::with_endpoints(
        "test-app",
        secret("synthetic-secret"),
        server.endpoint.clone(),
        server.endpoint.clone(),
    )
    .unwrap();
    let fixtures = [
        (
            Conversation::Channel("channel".into()),
            "/channels/channel/messages",
            false,
        ),
        (Conversation::Direct("dm".into()), "/dms/dm/messages", false),
        (
            Conversation::Group("group".into()),
            "/v2/groups/group/messages",
            true,
        ),
        (
            Conversation::User("user".into()),
            "/v2/users/user/messages",
            true,
        ),
    ];
    for (index, (conversation, path, sequenced)) in fixtures.into_iter().enumerate() {
        let target = ReplyTarget::Qq {
            conversation,
            message_id: "source".into(),
            message_sequence: 1,
        };
        let sent = adapter
            .send_reply(&target, "reply", NonZeroU32::new(2).unwrap())
            .await
            .unwrap();
        assert_eq!(sent.id, (index + 1).to_string());
        if index == 0 {
            let request = server.request().await;
            assert_eq!(request.uri.path(), "/getAppAccessToken");
            assert_eq!(
                request.body,
                json!({"appId":"test-app","clientSecret":"synthetic-secret"})
            );
        }
        let request = server.request().await;
        assert_eq!(request.uri.path(), path);
        assert_eq!(request.headers["authorization"], "QQBot synthetic-access");
        assert_eq!(request.headers["x-union-appid"], "test-app");
        assert_eq!(request.body["msg_id"], "source");
        if sequenced {
            assert_eq!(request.body["msg_seq"], 2);
            assert_eq!(request.body["msg_type"], 0);
        } else {
            assert!(request.body.get("msg_seq").is_none());
        }
    }
    server.done();
}

#[tokio::test]
async fn expired_token_refresh_and_unauthorized_send_are_not_replayed() {
    let mut server = Server::start(vec![
        Reply::Json(json!({"access_token":"first","expires_in":1})),
        Reply::Json(json!({"id":"1"})),
        Reply::Json(json!({"access_token":"second","expires_in":7200})),
        Reply::Status(401, json!({"code":123})),
        Reply::Json(json!({"access_token":"third","expires_in":7200})),
        Reply::Json(json!({"id":"3"})),
    ])
    .await;
    let mut adapter = Qq::with_endpoints(
        "test-app",
        secret("synthetic"),
        server.endpoint.clone(),
        server.endpoint.clone(),
    )
    .unwrap();
    let target = ReplyTarget::Qq {
        conversation: Conversation::User("user".into()),
        message_id: "source".into(),
        message_sequence: 1,
    };
    adapter.send_text(&target, "first").await.unwrap();
    server.request().await;
    server.request().await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    assert!(matches!(
        adapter.send_text(&target, "second").await,
        Err(Error::HttpStatus(401))
    ));
    assert_eq!(server.request().await.uri.path(), "/getAppAccessToken");
    assert_eq!(
        server.request().await.headers["authorization"],
        "QQBot second"
    );
    adapter.send_text(&target, "third").await.unwrap();
    assert_eq!(server.request().await.uri.path(), "/getAppAccessToken");
    assert_eq!(
        server.request().await.headers["authorization"],
        "QQBot third"
    );
    server.done();
}
