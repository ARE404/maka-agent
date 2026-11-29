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

use maka_channels::{Endpoint, Error, telegram::Telegram};
use serde_json::json;
use support::{Reply, Server, secret};

#[test]
fn insecure_and_ambiguous_endpoints_are_rejected() {
    for endpoint in [
        "http://example.com/",
        "http://localhost/",
        "file:///tmp/",
        "https://user:pass@example.com/",
        "https://example.com/?token=secret",
        "https://example.com/#fragment",
    ] {
        assert!(Endpoint::new(endpoint).is_err(), "{endpoint}");
    }
    assert!(Endpoint::new("http://127.0.0.1:1234/api/").is_ok());
    assert!(Endpoint::new("http://[::1]:1234/").is_ok());
    assert!(Endpoint::new("https://api.telegram.org/").is_ok());
}

#[tokio::test]
async fn redirects_and_large_responses_are_not_followed_or_buffered_unboundedly() {
    let mut server = Server::start(vec![
        Reply::Redirect,
        Reply::Json(json!({"ok":true,"result":"x".repeat(2 * 1024 * 1024)})),
    ])
    .await;
    let adapter = Telegram::with_endpoint(secret("42:synthetic"), server.endpoint.clone()).unwrap();
    assert!(matches!(
        adapter.identity().await,
        Err(Error::HttpStatus(302))
    ));
    assert_eq!(server.request().await.uri.path(), "/bot42:synthetic/getMe");
    assert!(matches!(
        adapter.identity().await,
        Err(Error::ResponseTooLarge)
    ));
    assert_eq!(server.request().await.uri.path(), "/bot42:synthetic/getMe");
    server.done();
}

#[tokio::test]
async fn transport_errors_do_not_expose_telegram_tokens() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::localhost(listener.local_addr().unwrap()).unwrap();
    drop(listener);
    let adapter = Telegram::with_endpoint(secret("42:synthetic-secret-token"), endpoint).unwrap();
    let error = adapter.identity().await.unwrap_err();
    assert!(!format!("{error:?}").contains("synthetic-secret-token"));
    let Error::Http(source) = error else {
        panic!("expected transport error")
    };
    assert!(source.url().is_none());
}
