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

use axum::{
    Json,
    body::Body,
    http::{HeaderMap, Uri},
    routing::post,
};
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};

use super::*;

fn config() -> Config {
    Config {
        phone_number_id: "10001".into(),
        business_account_id: "20002".into(),
        api_version: "v25.0".into(),
    }
}

fn credentials() -> Credentials {
    Credentials {
        access_token: Secret::new("synthetic-access-token").unwrap(),
        app_secret: Secret::new("synthetic-app-secret").unwrap(),
        verify_token: Secret::new("synthetic-verify-token").unwrap(),
    }
}

fn adapter() -> WhatsApp {
    WhatsApp::new(config(), credentials()).unwrap()
}

fn event() -> Value {
    json!({
        "object": "whatsapp_business_account",
        "entry": [{"id": "20002", "changes": [{"field": "messages", "value": {
            "messaging_product": "whatsapp",
            "metadata": {"phone_number_id": "10001"},
            "messages": [{"id": "wamid.synthetic.1", "from": "15550000001", "type": "text",
                "text": {"body": "hello native 世界"}}]
        }}]}]
    })
}

fn signature(body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(b"synthetic-app-secret").unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

struct Webhook {
    url: String,
    receiver: mpsc::Receiver<Delivery>,
    cancel: CancellationToken,
    task: JoinHandle<Result<()>>,
}

impl Webhook {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/webhook", listener.local_addr().unwrap());
        let (sender, receiver) = mpsc::channel(4);
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let task =
            tokio::spawn(async move { adapter().run_webhook(listener, sender, task_cancel).await });
        Self {
            url,
            receiver,
            cancel,
            task,
        }
    }

    fn post(&self, body: Vec<u8>) -> JoinHandle<reqwest::Response> {
        let url = self.url.clone();
        tokio::spawn(async move {
            client()
                .post(url)
                .header("x-hub-signature-256", signature(&body))
                .body(body)
                .send()
                .await
                .unwrap()
        })
    }

    async fn receive(&mut self) -> Delivery {
        timeout(Duration::from_secs(3), self.receiver.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn stop(self) {
        self.cancel.cancel();
        timeout(Duration::from_secs(3), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
}

#[tokio::test]
async fn localhost_verification_echoes_only_valid_challenge() {
    let server = Webhook::start().await;
    let response = client()
        .get(&server.url)
        .query(&[
            ("hub.mode", "subscribe"),
            ("hub.verify_token", "synthetic-verify-token"),
            ("hub.challenge", "0001234567"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    assert_eq!(response.text().await.unwrap(), "0001234567");
    for (mode, token) in [
        ("subscribe", "wrong"),
        ("unsubscribe", "synthetic-verify-token"),
    ] {
        let response = client()
            .get(&server.url)
            .query(&[
                ("hub.mode", mode),
                ("hub.verify_token", token),
                ("hub.challenge", "42"),
            ])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response.text().await.unwrap().is_empty());
    }
    assert_eq!(
        client().get(&server.url).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    server.stop().await;
}

#[tokio::test]
async fn localhost_webhook_authenticates_before_json_and_admission() {
    let mut server = Webhook::start().await;
    let body = serde_json::to_vec(&event()).unwrap();
    let mut changed = body.clone();
    changed.push(b' ');
    for signed in [
        None,
        Some("sha256=00".to_owned()),
        Some(signature(&changed)),
    ] {
        let request = client().post(&server.url).body(body.clone());
        let request = match signed {
            Some(signed) => request.header("x-hub-signature-256", signed),
            None => request,
        };
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    let malformed = b"not JSON".to_vec();
    assert_eq!(
        server.post(malformed).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert!(server.receiver.try_recv().is_err());
    let request = server.post(body);
    let delivery = server.receive().await;
    assert_eq!(delivery.message.platform, Platform::WhatsApp);
    assert_eq!(delivery.message.id, "wamid.synthetic.1");
    assert_eq!(delivery.message.conversation_id, "10001:15550000001");
    assert_eq!(delivery.message.sender_id, "15550000001");
    assert_eq!(delivery.message.text, "hello native 世界");
    assert!(!request.is_finished());
    delivery.ack.send(true).unwrap();
    assert_eq!(request.await.unwrap().status(), StatusCode::OK);
    server.stop().await;
}

#[tokio::test]
async fn localhost_batches_wait_for_each_durable_admission_and_can_replay() {
    let mut server = Webhook::start().await;
    let mut payload = event();
    let messages = payload["entry"][0]["changes"][0]["value"]["messages"]
        .as_array_mut()
        .unwrap();
    let mut second = messages[0].clone();
    second["id"] = json!("wamid.synthetic.2");
    messages.push(second);
    let body = serde_json::to_vec(&payload).unwrap();
    let request = server.post(body.clone());
    server.receive().await.ack.send(true).unwrap();
    let second = server.receive().await;
    assert_eq!(second.message.id, "wamid.synthetic.2");
    assert!(!request.is_finished());
    second.ack.send(false).unwrap();
    assert_eq!(
        request.await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let retry = server.post(body);
    let first = server.receive().await;
    assert_eq!(first.message.id, "wamid.synthetic.1");
    first.ack.send(true).unwrap();
    server.receive().await.ack.send(true).unwrap();
    assert_eq!(retry.await.unwrap().status(), StatusCode::OK);
    server.stop().await;
}

#[tokio::test]
async fn localhost_cancellation_releases_unacknowledged_webhook() {
    let mut server = Webhook::start().await;
    let request = server.post(serde_json::to_vec(&event()).unwrap());
    let _pending = server.receive().await;
    server.cancel.cancel();
    assert_eq!(
        request.await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    server.stop().await;
}

#[tokio::test]
async fn localhost_closed_admission_queue_is_retryable() {
    let mut server = Webhook::start().await;
    server.receiver.close();
    let request = server.post(serde_json::to_vec(&event()).unwrap());
    assert_eq!(
        request.await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    server.stop().await;
}

#[tokio::test]
async fn localhost_account_filter_status_and_payload_limit() {
    let mut server = Webhook::start().await;
    let mut foreign_account = event();
    foreign_account["entry"][0]["id"] = json!("99999");
    let mut foreign_phone = event();
    foreign_phone["entry"][0]["changes"][0]["value"]["metadata"]["phone_number_id"] =
        json!("99999");
    let mut status = event();
    let value = status["entry"][0]["changes"][0]["value"]
        .as_object_mut()
        .unwrap();
    value.remove("messages");
    value.insert(
        "statuses".into(),
        json!([{"id": "wamid.synthetic.1", "status": "delivered"}]),
    );
    for payload in [foreign_account, foreign_phone, status] {
        assert_eq!(
            server
                .post(serde_json::to_vec(&payload).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    assert!(server.receiver.try_recv().is_err());
    let oversized = vec![b' '; MAX_BODY + 1];
    assert_eq!(
        server.post(oversized).await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    server.stop().await;
}

#[test]
fn verifies_independent_rfc4231_hmac_vector_and_raw_bytes() {
    let mut secrets = credentials();
    secrets.app_secret = Secret::new("Jefe").unwrap();
    let adapter = WhatsApp::new(config(), secrets).unwrap();
    let signature = "sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843";
    assert!(matches!(
        adapter.webhook_messages(signature, b"what do ya want for nothing?"),
        Err(Error::Json(_))
    ));
    assert!(matches!(
        adapter.webhook_messages(signature, b"what do ya want for nothing? "),
        Err(Error::Signature)
    ));
    assert!(matches!(
        adapter.webhook_messages("sha1=00", b"{}"),
        Err(Error::Signature)
    ));
}

#[test]
fn media_is_reported_without_download_and_interactions_keep_identity() {
    let adapter = adapter();
    let mut payload = event();
    payload["entry"][0]["changes"][0]["value"]["messages"] = json!([
        {"id":"media1", "from":"15550000001", "type":"image", "image":{"caption":"image caption", "id":"asset1"}},
        {"id":"audio1", "from":"15550000001", "type":"audio", "audio":{"id":"asset2"}},
        {"id":"action1", "from":"15550000001", "type":"interactive", "interactive":{
            "type":"button_reply", "button_reply":{"id":"choice1", "title":"Choose this"}}},
        {"id":"ignored", "from":"15550000001", "type":"reaction", "reaction":{"emoji":"👍"}}
    ]);
    let body = serde_json::to_vec(&payload).unwrap();
    let messages = adapter.webhook_messages(&signature(&body), &body).unwrap();
    assert_eq!(messages.len(), 3);
    assert!(messages[0].has_attachments);
    assert_eq!(messages[0].text, "image caption");
    assert!(messages[1].has_attachments);
    assert!(messages[1].text.is_empty());
    assert_eq!(messages[2].id, "action1");
    assert_eq!(messages[2].text, "Choose this");
}

#[test]
fn group_messages_cannot_be_misrouted_as_direct_messages() {
    let mut payload = event();
    payload["entry"][0]["changes"][0]["value"]["messages"][0]["group_id"] =
        json!("synthetic-group");
    let body = serde_json::to_vec(&payload).unwrap();
    assert!(matches!(
        adapter().webhook_messages(&signature(&body), &body),
        Err(Error::Protocol(_))
    ));
}

struct GraphRequest {
    headers: HeaderMap,
    uri: Uri,
    body: Value,
}

async fn graph_server(
    status: StatusCode,
    response: Value,
) -> (WhatsApp, mpsc::Receiver<GraphRequest>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::localhost(listener.local_addr().unwrap()).unwrap();
    let (sender, receiver) = mpsc::channel(4);
    let router = Router::new().route(
        "/v25.0/10001/messages",
        post(
            move |headers: HeaderMap, uri: Uri, Json(body): Json<Value>| {
                let sender = sender.clone();
                let response = response.clone();
                async move {
                    sender
                        .send(GraphRequest { headers, uri, body })
                        .await
                        .unwrap();
                    (
                        status,
                        [("retry-after", "7"), ("location", "/must-not-follow")],
                        Json(response),
                    )
                }
            },
        ),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (
        WhatsApp::with_endpoint(config(), credentials(), endpoint).unwrap(),
        receiver,
        task,
    )
}

fn target() -> ReplyTarget {
    ReplyTarget::WhatsApp {
        phone_number_id: "10001".into(),
        user_id: "15550000001".into(),
        message_id: "wamid.synthetic.1".into(),
    }
}

#[tokio::test]
async fn localhost_graph_send_is_authenticated_and_retains_reply_context() {
    let (adapter, mut requests, server) = graph_server(
        StatusCode::OK,
        json!({
            "messaging_product":"whatsapp", "messages":[{"id":"wamid.outbound.1"}]
        }),
    )
    .await;
    let sent = adapter
        .send_text(&target(), "native reply 世界")
        .await
        .unwrap();
    assert_eq!(sent.id, "wamid.outbound.1");
    let request = requests.recv().await.unwrap();
    assert_eq!(
        request.headers["authorization"],
        "Bearer synthetic-access-token"
    );
    assert_eq!(request.uri.path(), "/v25.0/10001/messages");
    assert!(request.uri.query().is_none());
    assert_eq!(
        request.body,
        json!({
            "messaging_product":"whatsapp", "recipient_type":"individual", "to":"15550000001",
            "type":"text", "text":{"body":"native reply 世界", "preview_url":false},
            "context":{"message_id":"wamid.synthetic.1"}
        })
    );
    server.abort();
}

#[tokio::test]
async fn localhost_graph_errors_never_return_success_or_retry_automatically() {
    for status in [
        StatusCode::UNAUTHORIZED,
        StatusCode::BAD_REQUEST,
        StatusCode::TEMPORARY_REDIRECT,
    ] {
        let (adapter, mut requests, server) = graph_server(
            status,
            json!({"error":{"code":190, "message":"synthetic-access-token"}}),
        )
        .await;
        let error = adapter.send_text(&target(), "reply").await.unwrap_err();
        assert!(matches!(error, Error::HttpStatus(code) if code == status.as_u16()));
        assert!(!format!("{error:?}").contains("synthetic-access-token"));
        requests.recv().await.unwrap();
        assert!(requests.try_recv().is_err());
        server.abort();
    }
    let (adapter, _requests, server) = graph_server(
        StatusCode::TOO_MANY_REQUESTS,
        json!({"error":{"code":130429}}),
    )
    .await;
    assert!(
        matches!(adapter.send_text(&target(), "reply").await, Err(Error::RateLimited { retry_after }) if retry_after == Duration::from_secs(7))
    );
    server.abort();
}

#[tokio::test]
async fn localhost_send_requires_graph_message_receipt() {
    for response in [
        json!({"messaging_product":"whatsapp", "messages":[]}),
        json!({"success":true}),
    ] {
        let (adapter, _requests, server) = graph_server(StatusCode::OK, response).await;
        assert!(matches!(
            adapter.send_text(&target(), "reply").await,
            Err(Error::Protocol(_))
        ));
        server.abort();
    }
}

#[tokio::test]
async fn rejects_cross_account_targets_and_oversized_text_before_sending() {
    let (adapter, mut requests, server) = graph_server(StatusCode::OK, json!({})).await;
    let mut cross_account = target();
    if let ReplyTarget::WhatsApp {
        phone_number_id, ..
    } = &mut cross_account
    {
        *phone_number_id = "20002".into();
    }
    assert!(matches!(
        adapter.send_text(&cross_account, "reply").await,
        Err(Error::Invalid(_))
    ));
    for text in [" ".to_owned(), "x".repeat(4097)] {
        assert!(matches!(
            adapter.send_text(&target(), &text).await,
            Err(Error::Invalid(_))
        ));
    }
    assert!(requests.try_recv().is_err());
    server.abort();
}

#[test]
fn config_and_secrets_do_not_allow_companion_sessions_or_token_redirects() {
    let mut invalid = config();
    invalid.api_version = "../messages".into();
    assert!(WhatsApp::new(invalid, credentials()).is_err());
    assert!(
        WhatsApp::with_endpoint(
            config(),
            credentials(),
            Endpoint::new("https://example.com/").unwrap()
        )
        .is_err()
    );
    assert!(serde_json::from_value::<Config>(json!({
        "phoneNumberId":"10001", "businessAccountId":"20002", "apiVersion":"v25.0", "authDir":"/tmp/session"
    })).is_err());
    let debug = format!("{:?}", credentials());
    for value in [
        "synthetic-access-token",
        "synthetic-app-secret",
        "synthetic-verify-token",
    ] {
        assert!(!debug.contains(value));
    }
}

#[tokio::test]
async fn dropped_acknowledgement_is_not_success() {
    let mut server = Webhook::start().await;
    let request = server.post(serde_json::to_vec(&event()).unwrap());
    let Delivery { ack, .. } = server.receive().await;
    drop(ack);
    assert_eq!(
        request.await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    server.stop().await;
}

#[tokio::test]
async fn admission_deadline_is_retryable_without_a_sleep() {
    let (sender, mut receiver) = mpsc::channel(1);
    let state = Arc::new(WebhookState {
        adapter: adapter(),
        deliveries: sender,
        cancellation: CancellationToken::new(),
        admissions: tokio::sync::Semaphore::new(1),
    });
    let body = serde_json::to_vec(&event()).unwrap();
    let request = Request::builder()
        .header("x-hub-signature-256", signature(&body))
        .body(Body::from(body))
        .unwrap();
    let (started, ready) = oneshot::channel();
    tokio::time::pause();
    let handler = tokio::spawn(async move {
        started.send(()).unwrap();
        webhook_handler(State(state), request).await
    });
    ready.await.unwrap();
    let _pending = receiver.recv().await.unwrap();
    tokio::time::advance(ADMISSION_TIMEOUT).await;
    assert_eq!(handler.await.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn cancellation_interrupts_a_stalled_request_body() {
    let (sender, _receiver) = mpsc::channel(1);
    let cancellation = CancellationToken::new();
    let state = Arc::new(WebhookState {
        adapter: adapter(),
        deliveries: sender,
        cancellation: cancellation.clone(),
        admissions: tokio::sync::Semaphore::new(1),
    });
    let (started, ready) = oneshot::channel();
    let stream = futures_util::stream::once(async move {
        started.send(()).unwrap();
        std::future::pending::<std::result::Result<Bytes, std::io::Error>>().await
    });
    let request = Request::builder()
        .header("x-hub-signature-256", signature(b"{}"))
        .body(Body::from_stream(stream))
        .unwrap();
    let handler = tokio::spawn(async move { webhook_handler(State(state), request).await });
    ready.await.unwrap();
    cancellation.cancel();
    assert_eq!(
        timeout(Duration::from_secs(1), handler)
            .await
            .unwrap()
            .unwrap(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}
