use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tokio_tungstenite::{accept_async, tungstenite::Message};

use super::*;
use crate::{CancellationToken, Endpoint};

#[derive(Clone)]
struct Response {
    status: StatusCode,
    body: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

struct Request {
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Value,
}

struct Fixture {
    endpoint: Endpoint,
    response: Response,
    server: JoinHandle<()>,
}

impl Fixture {
    async fn new(status: StatusCode, body: Value) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Endpoint::localhost(listener.local_addr().unwrap()).unwrap();
        let response = Response {
            status,
            body: body.to_string(),
            requests: Arc::default(),
        };
        let app = Router::new()
            .fallback(
                |State(state): State<Response>,
                 method: Method,
                 uri: Uri,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    state.requests.lock().unwrap().push(Request {
                        method,
                        path: uri.path().to_owned(),
                        headers,
                        body: if body.is_empty() {
                            Value::Null
                        } else {
                            serde_json::from_slice(&body).unwrap()
                        },
                    });
                    (state.status, state.body).into_response()
                },
            )
            .with_state(response.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            endpoint,
            response,
            server,
        }
    }

    fn assert_request(&self, path: &str, method: Method, authorization: Option<&str>, body: Value) {
        let requests = self.response.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            1,
            "probe must not send messages or start polling"
        );
        assert_eq!(requests[0].path, path);
        assert_eq!(requests[0].method, method);
        assert_eq!(
            requests[0]
                .headers
                .get("authorization")
                .map(|header| header.to_str().unwrap()),
            authorization
        );
        assert_eq!(requests[0].body, body);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn credential() -> Secret {
    Secret::new("fixture-secret-never-returned").unwrap()
}

fn assert_proof(result: Result<Proof>, proof: Proof) {
    let outcome = Outcome::from_result(result);
    assert_eq!(outcome, Outcome::Verified { proof });
    let encoded = serde_json::to_string(&outcome).unwrap();
    assert!(!encoded.contains("fixture-secret"));
    assert!(!encoded.contains("fixture-access-token"));
}

#[tokio::test]
async fn identity_probes_only_call_authenticated_identity_endpoints() {
    let fixture = Fixture::new(
        StatusCode::OK,
        json!({"ok":true,"result":{"id":42,"is_bot":true,"token":"fixture-secret-never-returned"}}),
    )
    .await;
    let adapter =
        crate::telegram::Telegram::with_endpoint(credential(), fixture.endpoint.clone()).unwrap();
    assert_proof(telegram(&adapter).await, Proof::TelegramBotIdentity);
    fixture.assert_request(
        "/botfixture-secret-never-returned/getMe",
        Method::POST,
        None,
        json!({}),
    );

    let fixture = Fixture::new(
        StatusCode::OK,
        json!({"ok":true,"bot_id":"B42","team_id":"T42","secret":"fixture-secret-never-returned"}),
    )
    .await;
    let adapter = crate::slack::Slack::with_endpoint(
        credential(),
        Secret::new("fixture-app-token").unwrap(),
        fixture.endpoint.clone(),
    )
    .unwrap();
    assert_proof(slack(&adapter).await, Proof::SlackBotIdentity);
    fixture.assert_request(
        "/auth.test",
        Method::POST,
        Some("Bearer fixture-secret-never-returned"),
        json!({}),
    );

    let fixture = Fixture::new(
        StatusCode::OK,
        json!({"id":"42","bot":true,"secret":"fixture-secret-never-returned"}),
    )
    .await;
    let adapter = crate::discord::Discord::with_endpoint(
        credential(),
        crate::discord::MESSAGE_INTENTS,
        fixture.endpoint.clone(),
    )
    .unwrap();
    assert_proof(discord(&adapter.sender()).await, Proof::DiscordBotIdentity);
    fixture.assert_request(
        "/users/@me",
        Method::GET,
        Some("Bot fixture-secret-never-returned"),
        Value::Null,
    );
}

#[tokio::test]
async fn enterprise_probes_only_exchange_credentials_and_discard_tokens() {
    let fixture = Fixture::new(
        StatusCode::OK,
        json!({"accessToken":"fixture-access-token","expireIn":7200}),
    )
    .await;
    let mut adapter = crate::dingtalk::DingTalk::with_endpoint(
        "fixture-app".into(),
        credential(),
        fixture.endpoint.clone(),
    )
    .unwrap();
    assert_proof(dingtalk(&mut adapter).await, Proof::DingtalkAccessToken);
    fixture.assert_request(
        "/v1.0/oauth2/accessToken",
        Method::POST,
        None,
        json!({"appKey":"fixture-app","appSecret":"fixture-secret-never-returned"}),
    );

    let fixture = Fixture::new(
        StatusCode::OK,
        json!({"code":0,"tenant_access_token":"fixture-access-token","expire":7200}),
    )
    .await;
    let mut adapter = crate::feishu::Feishu::with_endpoint(
        "fixture-app".into(),
        credential(),
        fixture.endpoint.clone(),
    )
    .unwrap();
    assert_proof(feishu(&mut adapter).await, Proof::FeishuTenantToken);
    fixture.assert_request(
        "/open-apis/auth/v3/tenant_access_token/internal",
        Method::POST,
        None,
        json!({"app_id":"fixture-app","app_secret":"fixture-secret-never-returned"}),
    );

    let fixture = Fixture::new(
        StatusCode::OK,
        json!({"access_token":"fixture-access-token","expires_in":"7200"}),
    )
    .await;
    let mut adapter = crate::qq::Qq::with_endpoints(
        "fixture-app",
        credential(),
        fixture.endpoint.clone(),
        fixture.endpoint.clone(),
    )
    .unwrap();
    assert_proof(qq(&mut adapter).await, Proof::QqAccessToken);
    fixture.assert_request(
        "/getAppAccessToken",
        Method::POST,
        None,
        json!({"appId":"fixture-app","clientSecret":"fixture-secret-never-returned"}),
    );
}

#[tokio::test]
async fn malformed_success_and_provider_errors_are_not_connection_proof() {
    for (body, expected) in [
        (json!({"ok":true,"result":{}}), Failure::InvalidResponse),
        (
            json!({"ok":true,"result":{"id":42,"is_bot":false}}),
            Failure::InvalidResponse,
        ),
        (
            json!({"ok":false,"error_code":401,"description":"fixture-secret-never-returned"}),
            Failure::ProviderRejected,
        ),
        (
            json!({"ok":false,"error_code":429,"parameters":{"retry_after":1}}),
            Failure::RateLimited,
        ),
    ] {
        let fixture = Fixture::new(StatusCode::OK, body).await;
        let adapter =
            crate::telegram::Telegram::with_endpoint(credential(), fixture.endpoint.clone())
                .unwrap();
        let outcome = Outcome::from_result(telegram(&adapter).await);
        assert_eq!(outcome, Outcome::failed(expected));
        assert!(
            !serde_json::to_string(&outcome)
                .unwrap()
                .contains("fixture-secret")
        );
    }
    for (status, reason) in [
        (StatusCode::UNAUTHORIZED, Failure::AuthenticationRejected),
        (StatusCode::TOO_MANY_REQUESTS, Failure::RateLimited),
        (StatusCode::FOUND, Failure::ProviderRejected),
    ] {
        let fixture = Fixture::new(status, json!({"secret":"fixture-secret-never-returned"})).await;
        let adapter = crate::slack::Slack::with_endpoint(
            credential(),
            credential(),
            fixture.endpoint.clone(),
        )
        .unwrap();
        assert_eq!(
            Outcome::from_result(slack(&adapter).await),
            Outcome::failed(reason)
        );
    }
    let fixture = Fixture::new(StatusCode::OK, json!({"code":0})).await;
    let mut adapter = crate::feishu::Feishu::with_endpoint(
        "fixture-app".into(),
        credential(),
        fixture.endpoint.clone(),
    )
    .unwrap();
    assert_eq!(
        Outcome::from_result(feishu(&mut adapter).await),
        Outcome::failed(Failure::InvalidResponse)
    );
}

#[tokio::test(start_paused = true)]
async fn probes_have_a_total_deadline() {
    assert_eq!(
        bounded(std::future::pending()).await,
        Outcome::failed(Failure::Timeout)
    );
}

#[tokio::test]
async fn unsupported_missing_and_invalid_inputs_do_not_connect() {
    for provider in ["wechat", "wechat_bridge", "whatsapp", "whatsapp_personal"] {
        assert_eq!(
            test_connection(provider, &json!({}), None, true).await,
            Outcome::Unsupported {
                reason: Unsupported::NoSafeProbe
            }
        );
    }
    assert_eq!(
        test_connection("wecom", &json!({}), None, true).await,
        Outcome::Unsupported {
            reason: Unsupported::ReceiverActive
        }
    );
    assert_eq!(
        test_connection("telegram", &json!({}), None, false).await,
        Outcome::failed(Failure::CredentialsMissing)
    );
    assert_eq!(
        test_connection(
            "telegram",
            &json!({"endpoint":"https://example.invalid"}),
            Some("{}"),
            false
        )
        .await,
        Outcome::failed(Failure::InvalidConfiguration)
    );
}

#[tokio::test]
async fn wecom_requires_matching_authenticated_ack_and_sends_no_message() {
    for (code, matching, expected) in [
        (
            Some(0),
            true,
            Outcome::Verified {
                proof: Proof::WecomAuthenticatedSocket,
            },
        ),
        (Some(0), false, Outcome::failed(Failure::InvalidResponse)),
        (
            Some(40001),
            true,
            Outcome::failed(Failure::ProviderRejected),
        ),
        (None, true, Outcome::failed(Failure::InvalidResponse)),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (transport, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(transport).await.unwrap();
            let auth: Value =
                serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            assert_eq!(auth["cmd"], "aibot_subscribe");
            assert_eq!(
                auth["body"],
                json!({"bot_id":"fixture-bot","secret":"fixture-secret-never-returned"})
            );
            socket.send(Message::Text(json!({
                "headers":{"req_id": if matching { auth["headers"]["req_id"].clone() } else { json!("wrong-request") }},
                "errcode":code,"errmsg":"fixture-secret-never-returned",
            }).to_string().into())).await.unwrap();
            if let Some(Ok(frame)) = socket.next().await {
                assert!(
                    matches!(frame, Message::Close(_)),
                    "probe sent a non-close frame after auth: {frame:?}"
                );
            }
        });
        let adapter =
            crate::wecom::WeCom::with_url("fixture-bot".into(), credential(), &endpoint).unwrap();
        let outcome = Outcome::from_result(wecom(&adapter).await);
        assert_eq!(outcome, expected);
        assert!(
            !serde_json::to_string(&outcome)
                .unwrap()
                .contains("fixture-secret")
        );
        server.await.unwrap();
    }
}

#[tokio::test]
async fn wecom_probe_cannot_displace_an_existing_receiver() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let (seen, authenticated) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (transport, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(transport).await.unwrap();
        let auth: Value =
            serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        socket
            .send(Message::Text(
                json!({"headers":auth["headers"],"errcode":0})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        seen.send(()).unwrap();
        let _ = socket.next().await;
    });
    let receiver =
        crate::wecom::WeCom::with_url("fixture-bot".into(), credential(), &endpoint).unwrap();
    let probe =
        crate::wecom::WeCom::with_url("fixture-bot".into(), credential(), &endpoint).unwrap();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let (send, _incoming) = mpsc::channel(1);
    let receiving = tokio::spawn(async move { receiver.receive(send, &stop).await });
    authenticated.await.unwrap();
    assert_eq!(
        Outcome::from_result(wecom(&probe).await),
        Outcome::Unsupported {
            reason: Unsupported::ReceiverActive
        }
    );
    cancel.cancel();
    assert!(matches!(receiving.await.unwrap(), Err(Error::Cancelled)));
    server.await.unwrap();
}
