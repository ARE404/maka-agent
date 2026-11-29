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

use base64::{Engine, engine::general_purpose::STANDARD};
use maka_channels::{
    CancellationToken, Error, TextSender,
    wechat::{Login, QrStatus, Wechat},
};
use serde_json::json;
use support::{Reply, Server, secret};

#[tokio::test]
async fn qr_login_poll_and_context_bound_reply_are_end_to_end() {
    let mut server = Server::start(vec![
        Reply::Json(json!({"qrcode":"synthetic +/&","qrcode_img_content":"https://example.invalid/synthetic-qr"})),
        Reply::Json(json!({"status":"wait"})),
        Reply::Json(json!({"status":"scaned"})),
        Reply::Json(json!({"status":"confirmed","bot_token":"synthetic-session","ilink_bot_id":"bot","ilink_user_id":"owner"})),
        Reply::Json(json!({"ret":0,"get_updates_buf":"opaque+/cursor","msgs":[
            {"message_type":2,"message_id":12,"item_list":[]},
            {"message_type":1,"message_id":9007199254740993u64,"from_user_id":"user","context_token":"private-context","item_list":[
                {"type":1,"text_item":{"text":"你好"}}, {"type":3,"voice_item":{"text":"voice transcript"}}
            ]}
        ]})),
        Reply::Json(json!({"ret":0})),
        Reply::Json(json!({"ret":0,"msgs":[]})),
    ]).await;
    let cancel = CancellationToken::new();
    let login = Login::with_endpoint(server.endpoint.clone()).unwrap();
    let qr = login.qr_code(&cancel).await.unwrap();
    assert_eq!(
        qr.image_content.expose(),
        "https://example.invalid/synthetic-qr"
    );
    assert!(!format!("{qr:?}").contains("synthetic"));
    let request = server.request().await;
    assert_eq!(request.method, "GET");
    assert_eq!(
        request.uri.to_string(),
        "/ilink/bot/get_bot_qrcode?bot_type=3"
    );
    assert!(!request.headers.contains_key("authorization"));
    assert!(matches!(
        login.poll_qr(&qr, &cancel).await.unwrap(),
        QrStatus::Waiting
    ));
    let request = server.request().await;
    assert_eq!(
        request.uri.to_string(),
        "/ilink/bot/get_qrcode_status?qrcode=synthetic+%2B%2F%26"
    );
    assert_eq!(request.headers["ilink-app-clientversion"], "1");
    assert!(matches!(
        login.poll_qr(&qr, &cancel).await.unwrap(),
        QrStatus::Scanned
    ));
    server.request().await;
    let QrStatus::Confirmed(session) = login.poll_qr(&qr, &cancel).await.unwrap() else {
        panic!("expected confirmed")
    };
    server.request().await;
    assert_eq!(session.bot_id, "bot");
    let mut adapter = Wechat::from_session(session).unwrap();
    let batch = adapter.poll("", &cancel).await.unwrap();
    let request = server.request().await;
    assert_eq!(request.uri.path(), "/ilink/bot/getupdates");
    assert_eq!(request.headers["authorization"], "Bearer synthetic-session");
    assert_eq!(request.headers["authorizationtype"], "ilink_bot_token");
    let uin = STANDARD
        .decode(request.headers["x-wechat-uin"].as_bytes())
        .unwrap();
    assert!(std::str::from_utf8(&uin).unwrap().parse::<u32>().is_ok());
    assert_eq!(request.body["base_info"]["channel_version"], "0.1.0");
    assert_eq!(request.body["get_updates_buf"], "");
    assert_eq!(batch.messages.len(), 1);
    assert_eq!(batch.messages[0].id, "9007199254740993");
    assert_eq!(batch.messages[0].text, "你好\nvoice transcript");
    assert!(batch.messages[0].has_attachments);
    assert!(!format!("{:?}", batch.messages[0]).contains("private-context"));
    let sent = adapter
        .send_text(&batch.messages[0].reply_target, "reply")
        .await
        .unwrap();
    let request = server.request().await;
    assert_eq!(request.uri.path(), "/ilink/bot/sendmessage");
    assert_eq!(request.body["msg"]["context_token"], "private-context");
    assert_eq!(request.body["msg"]["client_id"], sent.id);
    assert_eq!(request.body["msg"]["to_user_id"], "user");
    assert_eq!(request.body["msg"]["message_type"], 2);
    assert_eq!(request.body["msg"]["message_state"], 2);
    assert_eq!(
        request.body["msg"]["item_list"][0]["text_item"]["text"],
        "reply"
    );
    let next = adapter.poll(&batch.next_cursor, &cancel).await.unwrap();
    assert_eq!(next.next_cursor, batch.next_cursor);
    assert_eq!(
        server.request().await.body["get_updates_buf"],
        "opaque+/cursor"
    );
    server.done();
}

#[tokio::test]
async fn ilink_rejects_either_error_field_and_expired_credentials() {
    let mut server = Server::start(vec![
        Reply::Json(json!({"ret":0,"errcode":-14})),
        Reply::Json(json!({"ret":5,"errcode":0})),
        Reply::Json(json!({"ret":0,"errcode":7})),
        Reply::Json(json!({"ret":"invalid"})),
    ])
    .await;
    let adapter = Wechat::with_endpoint(secret("synthetic"), server.endpoint.clone()).unwrap();
    let cancel = CancellationToken::new();
    assert!(matches!(
        adapter.poll("keep", &cancel).await,
        Err(Error::AuthenticationExpired)
    ));
    server.request().await;
    for expected in [5, 7] {
        assert!(
            matches!(adapter.poll("keep", &cancel).await, Err(Error::Api {code}) if code == expected)
        );
        assert_eq!(server.request().await.body["get_updates_buf"], "keep");
    }
    assert!(matches!(
        adapter.poll("keep", &cancel).await,
        Err(Error::Protocol(_))
    ));
    server.request().await;
    server.done();
}

#[tokio::test]
async fn qr_expiration_and_untrusted_base_urls_are_explicit() {
    let mut server = Server::start(vec![
        Reply::Json(json!({"qrcode":"synthetic","qrcode_img_content":"synthetic"})),
        Reply::Json(json!({"status":"expired"})),
        Reply::Json(json!({"status":"confirmed","baseurl":"https://attacker.invalid/","bot_token":"secret","ilink_bot_id":"bot","ilink_user_id":"user"})),
        Reply::Json(json!({"status":"confirmed"})),
        Reply::Json(json!({"status":"unknown"})),
    ]).await;
    let login = Login::with_endpoint(server.endpoint.clone()).unwrap();
    let cancel = CancellationToken::new();
    let qr = login.qr_code(&cancel).await.unwrap();
    server.request().await;
    assert!(matches!(
        login.poll_qr(&qr, &cancel).await.unwrap(),
        QrStatus::Expired
    ));
    server.request().await;
    for _ in 0..3 {
        assert!(matches!(
            login.poll_qr(&qr, &cancel).await,
            Err(Error::Protocol(_))
        ));
        server.request().await;
    }
    server.done();
}

#[tokio::test]
async fn ilink_poll_cancels_without_advancing_cursor() {
    let mut server = Server::start(vec![Reply::Hang]).await;
    let adapter = Wechat::with_endpoint(secret("synthetic"), server.endpoint.clone()).unwrap();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let worker = tokio::spawn(async move { adapter.poll("checkpoint", &stop).await });
    assert_eq!(server.request().await.body["get_updates_buf"], "checkpoint");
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
async fn confirmed_login_uses_the_returned_base_path() {
    let mut server = Server::start(vec![]).await;
    server.push(Reply::Json(
        json!({"qrcode":"synthetic","qrcode_img_content":"synthetic"}),
    ));
    server.push(Reply::Json(json!({"status":"confirmed","bot_token":"synthetic","ilink_bot_id":"bot","ilink_user_id":"user","baseurl":format!("{}region/", server.endpoint.as_str())})));
    server.push(Reply::Json(
        json!({"ret":0,"msgs":[],"get_updates_buf":"next"}),
    ));
    let login = Login::with_endpoint(server.endpoint.clone()).unwrap();
    let cancel = CancellationToken::new();
    let qr = login.qr_code(&cancel).await.unwrap();
    server.request().await;
    let QrStatus::Confirmed(session) = login.poll_qr(&qr, &cancel).await.unwrap() else {
        panic!("not confirmed")
    };
    server.request().await;
    let adapter = Wechat::from_session(session).unwrap();
    assert_eq!(adapter.poll("", &cancel).await.unwrap().next_cursor, "next");
    assert_eq!(
        server.request().await.uri.path(),
        "/region/ilink/bot/getupdates"
    );
    server.done();
}

#[tokio::test]
async fn qr_status_long_poll_can_be_cancelled() {
    let mut server = Server::start(vec![
        Reply::Json(json!({"qrcode":"synthetic","qrcode_img_content":"synthetic"})),
        Reply::Hang,
    ])
    .await;
    let login = Login::with_endpoint(server.endpoint.clone()).unwrap();
    let cancel = CancellationToken::new();
    let qr = login.qr_code(&cancel).await.unwrap();
    server.request().await;
    let stop = cancel.clone();
    let worker = tokio::spawn(async move { login.poll_qr(&qr, &stop).await });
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
