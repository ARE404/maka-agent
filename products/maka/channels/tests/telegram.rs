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

use maka_channels::{CancellationToken, Error, ReplyTarget, TextSender, telegram::Telegram};
use serde_json::json;
use support::{Reply, Server, secret};

#[tokio::test]
async fn polling_checkpoint_reply_and_typing_use_real_http() {
    let mut server = Server::start(vec![
        Reply::Json(json!({"ok":true,"result":{"id":42,"is_bot":true}})),
        Reply::Json(json!({"ok":true,"result":true})),
        Reply::Json(json!({"ok":true,"result":[
            {"update_id":7,"message":{"message_id":12,"chat":{"id":-10023},"from":{"id":9,"is_bot":false},"text":"你好 🌍","message_thread_id":3}},
            {"update_id":8,"message":{"message_id":13,"from":{"id":42,"is_bot":true},"text":"own"}},
            {"update_id":9,"edited_message":{"text":"not subscribed"}}
        ]})),
        Reply::Json(json!({"ok":true,"result":{"message_id":14}})),
        Reply::Json(json!({"ok":true,"result":true})),
        Reply::Json(json!({"ok":true,"result":[]})),
    ]).await;
    let mut adapter =
        Telegram::with_endpoint(secret("42:synthetic"), server.endpoint.clone()).unwrap();
    assert_eq!(adapter.identity().await.unwrap()["id"], 42);
    assert_eq!(server.request().await.uri.path(), "/bot42:synthetic/getMe");
    adapter.prepare_polling().await.unwrap();
    let request = server.request().await;
    assert_eq!(request.uri.path(), "/bot42:synthetic/deleteWebhook");
    assert_eq!(request.body["drop_pending_updates"], false);
    let batch = adapter.poll(None, &CancellationToken::new()).await.unwrap();
    assert_eq!(batch.next_cursor, Some(10));
    assert_eq!(batch.messages.len(), 1);
    assert_eq!(batch.messages[0].text, "你好 🌍");
    let request = server.request().await;
    assert_eq!(request.method, "POST");
    assert_eq!(request.uri.path(), "/bot42:synthetic/getUpdates");
    assert_eq!(request.body["timeout"], 30);
    assert_eq!(request.body["allowed_updates"], json!(["message"]));
    assert!(request.body["offset"].is_null());
    let target = &batch.messages[0].reply_target;
    assert_eq!(
        adapter.send_text(target, "plain *text*").await.unwrap().id,
        "14"
    );
    let request = server.request().await;
    assert_eq!(request.uri.path(), "/bot42:synthetic/sendMessage");
    assert_eq!(request.body["chat_id"], -10023);
    assert_eq!(request.body["reply_parameters"]["message_id"], 12);
    assert_eq!(request.body["message_thread_id"], 3);
    assert!(request.body.get("parse_mode").is_none());
    adapter.typing(target).await.unwrap();
    assert_eq!(server.request().await.body["action"], "typing");
    adapter
        .poll(batch.next_cursor, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(server.request().await.body["offset"], 10);
    server.done();
}

#[tokio::test]
async fn telegram_errors_are_not_retried_or_misreported() {
    let mut server = Server::start(vec![
        Reply::Status(429, json!({"ok":false,"parameters":{"retry_after":2}})),
        Reply::Json(json!({"ok":false,"error_code":429,"parameters":{"retry_after":3}})),
        Reply::Json(
            json!({"ok":false,"error_code":403,"description":"do not log response bodies"}),
        ),
        Reply::Raw(500, "upstream unavailable"),
        Reply::Raw(200, "not json"),
        Reply::Json(json!({"ok":true})),
    ])
    .await;
    let mut adapter =
        Telegram::with_endpoint(secret("42:synthetic"), server.endpoint.clone()).unwrap();
    let target = ReplyTarget::Telegram {
        chat_id: 1,
        message_id: 1,
        thread_id: None,
    };
    for seconds in [2, 3] {
        assert!(
            matches!(adapter.send_text(&target, "hello").await, Err(Error::RateLimited {retry_after}) if retry_after.as_secs() == seconds)
        );
        server.request().await;
    }
    assert!(matches!(
        adapter.send_text(&target, "hello").await,
        Err(Error::Api { code: 403 })
    ));
    server.request().await;
    assert!(matches!(
        adapter.send_text(&target, "hello").await,
        Err(Error::HttpStatus(500))
    ));
    server.request().await;
    assert!(matches!(adapter.identity().await, Err(Error::Json(_))));
    server.request().await;
    assert!(matches!(adapter.identity().await, Err(Error::Protocol(_))));
    server.request().await;
    server.done();
}

#[tokio::test]
async fn cancellation_aborts_a_pending_poll() {
    let mut server = Server::start(vec![Reply::Hang]).await;
    let adapter = Telegram::with_endpoint(secret("42:synthetic"), server.endpoint.clone()).unwrap();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let worker = tokio::spawn(async move { adapter.poll(Some(7), &stop).await });
    server.request().await;
    cancel.cancel();
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::Cancelled)
    ));
    server.done();
}

#[tokio::test]
async fn utf16_limits_and_negative_offsets_are_checked_without_io() {
    let mut adapter = Telegram::with_endpoint(
        secret("42:synthetic"),
        maka_channels::Endpoint::new("http://127.0.0.1:1/").unwrap(),
    )
    .unwrap();
    let target = ReplyTarget::Telegram {
        chat_id: 1,
        message_id: 1,
        thread_id: None,
    };
    assert!(matches!(
        adapter.send_text(&target, &"🌍".repeat(2049)).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        adapter.poll(Some(-1), &CancellationToken::new()).await,
        Err(Error::Invalid(_))
    ));
}

#[tokio::test]
async fn media_and_sender_chat_survive_normalization_and_old_updates_are_ignored() {
    let mut server = Server::start(vec![Reply::Json(json!({"ok":true,"result":[
        {"update_id":9,"message":{}},
        {"update_id":11,"message":{"message_id":3,"chat":{"id":-100},"sender_chat":{"id":-200},"photo":[{"file_id":"synthetic"}],"caption":"photo"}}
    ]}))]).await;
    let adapter = Telegram::with_endpoint(secret("42:synthetic"), server.endpoint.clone()).unwrap();
    let batch = adapter
        .poll(Some(10), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(batch.next_cursor, Some(12));
    assert_eq!(batch.messages.len(), 1);
    assert_eq!(batch.messages[0].sender_id, "-200");
    assert!(batch.messages[0].has_attachments);
    server.request().await;
    server.done();
}
