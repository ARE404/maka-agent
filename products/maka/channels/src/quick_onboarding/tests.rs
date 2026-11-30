use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use axum::http::{HeaderMap, Method, StatusCode, Uri};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::aead;
use tokio::sync::mpsc;

use super::*;

struct RecordedRequest {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Vec<u8>,
}

enum Reply {
    Json(StatusCode, Value),
    QqConfirmed,
    Stall,
}

impl From<Value> for Reply {
    fn from(value: Value) -> Self {
        Self::Json(StatusCode::OK, value)
    }
}

struct Fixture {
    requests: mpsc::UnboundedReceiver<RecordedRequest>,
    transport: Transport,
}

#[derive(Clone)]
pub(super) struct Transport {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    key: Arc<Mutex<Option<Vec<u8>>>>,
    sender: mpsc::UnboundedSender<RecordedRequest>,
}

async fn fixture(replies: Vec<Reply>) -> Fixture {
    let (sender, requests) = mpsc::unbounded_channel();
    Fixture {
        requests,
        transport: Transport {
            replies: Arc::new(Mutex::new(replies.into())),
            key: Arc::new(Mutex::new(None)),
            sender,
        },
    }
}

impl Transport {
    pub(super) async fn send(&self, request: reqwest::Request) -> reqwest::Response {
        let uri: Uri = request.url().as_str().parse().unwrap();
        let body = request
            .body()
            .map(|body| body.as_bytes().unwrap().to_vec())
            .unwrap_or_default();
        let expected_timeout = if request.url().host_str() == Some("q.qq.com") {
            10
        } else {
            15
        };
        assert_eq!(
            request.timeout(),
            Some(&Duration::from_secs(expected_timeout))
        );
        if uri.path() == "/lite/create_bind_task" {
            let json: Value = serde_json::from_slice(&body).unwrap();
            *self.key.lock().unwrap() =
                Some(STANDARD.decode(json["key"].as_str().unwrap()).unwrap());
        }
        self.sender
            .send(RecordedRequest {
                method: request.method().clone(),
                uri,
                headers: request.headers().clone(),
                body,
            })
            .unwrap();
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected protocol request");
        let (status, body) = match reply {
            Reply::Json(status, body) => (status, body),
            Reply::QqConfirmed => {
                let key = self.key.lock().unwrap().clone().unwrap();
                assert_eq!(key.len(), 32);
                let nonce = [9; 12];
                let mut secret = b"fixture-qq-secret".to_vec();
                aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &key).unwrap())
                    .seal_in_place_append_tag(
                        aead::Nonce::assume_unique_for_key(nonce),
                        aead::Aad::empty(),
                        &mut secret,
                    )
                    .unwrap();
                let payload = STANDARD.encode([nonce.as_slice(), &secret].concat());
                (
                    StatusCode::OK,
                    json!({"retcode":0,"data":{"status":2,"bot_appid":123456,"bot_encrypt_secret":payload}}),
                )
            }
            Reply::Stall => std::future::pending().await,
        };
        axum::http::Response::builder()
            .status(status)
            .body(serde_json::to_vec(&body).unwrap())
            .unwrap()
            .into()
    }
}

fn client(provider: Provider, fixture: &Fixture) -> Client {
    let mut client = Client::new(provider, "0.2.2").unwrap();
    client.transport = Some(fixture.transport.clone());
    client
}

async fn request(fixture: &mut Fixture, method: Method, path: &str) -> RecordedRequest {
    let request = tokio::time::timeout(Duration::from_secs(2), fixture.requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.method, method);
    assert_eq!(request.uri.path(), path);
    request
}

fn assert_json(request: RecordedRequest, expected: Value) {
    assert_eq!(request.headers["content-type"], "application/json");
    assert_eq!(
        serde_json::from_slice::<Value>(&request.body).unwrap(),
        expected
    );
}

fn assert_form(request: RecordedRequest, expected: &[(&str, &str)]) {
    assert_eq!(
        request.headers["content-type"],
        "application/x-www-form-urlencoded"
    );
    let actual: Vec<_> = url::form_urlencoded::parse(&request.body)
        .into_owned()
        .collect();
    let expected: Vec<_> = expected
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    assert_eq!(actual, expected);
}

fn confirmed(result: PollResult, provider: Provider, id: &str, secret: &str) -> Credentials {
    let PollResult::Confirmed(credentials) = result else {
        panic!("expected confirmed credentials")
    };
    assert_eq!(credentials.provider, provider);
    assert_eq!(credentials.app_id, id);
    assert_eq!(credentials.app_secret.expose(), secret);
    assert!(!format!("{credentials:?}").contains(secret));
    credentials
}

#[tokio::test]
async fn feishu_and_lark_use_form_registration_and_preserve_open_id() {
    for provider in [Provider::Feishu, Provider::Lark] {
        let mut fixture = fixture(vec![
            json!({"supported_auth_methods":["client_secret"]}).into(),
            json!({"device_code":"device &+code","verification_uri_complete":"https://fixture.invalid/register?from=old&lpv=old&ticket=one","interval":"99","expire_in":123,"expires_in":456}).into(),
            Reply::Json(StatusCode::BAD_REQUEST, json!({"error":"authorization_pending"})),
            Reply::Json(StatusCode::BAD_REQUEST, json!({"error":"slow_down"})),
            Reply::Json(StatusCode::BAD_REQUEST, json!({"error":"expired_token"})),
            Reply::Json(StatusCode::FORBIDDEN, json!({"error":"access_denied"})),
            json!({"client_id":"app-id","client_secret":"fixture-app-secret","user_info":{"open_id":"user-id"}}).into(),
        ]).await;
        let client = client(provider, &fixture);
        let cancel = CancellationToken::new();
        let session = client.start(&cancel).await.unwrap();
        assert_eq!(session.poll_interval, Duration::from_secs(30));
        assert_eq!(session.expires_in, Duration::from_secs(123));
        assert_eq!(
            session.verification_url.expose(),
            "https://fixture.invalid/register?ticket=one&from=maka&lpv=0.2.2"
        );
        assert!(!format!("{session:?}").contains("device &+code"));
        assert_form(
            request(&mut fixture, Method::POST, "/oauth/v1/app/registration").await,
            &[("action", "init")],
        );
        assert_form(
            request(&mut fixture, Method::POST, "/oauth/v1/app/registration").await,
            &[
                ("action", "begin"),
                ("archetype", "PersonalAgent"),
                ("auth_method", "client_secret"),
                ("request_user_info", "open_id"),
            ],
        );
        assert!(matches!(
            client.poll(&session, &cancel).await.unwrap(),
            PollResult::Pending
        ));
        assert!(matches!(
            client.poll(&session, &cancel).await.unwrap(),
            PollResult::SlowDown
        ));
        assert!(matches!(
            client.poll(&session, &cancel).await.unwrap(),
            PollResult::Expired
        ));
        assert!(matches!(
            client.poll(&session, &cancel).await.unwrap(),
            PollResult::Denied
        ));
        let credentials = confirmed(
            client.poll(&session, &cancel).await.unwrap(),
            provider,
            "app-id",
            "fixture-app-secret",
        );
        assert_eq!(credentials.user_id.as_deref(), Some("user-id"));
        for _ in 0..5 {
            assert_form(
                request(&mut fixture, Method::POST, "/oauth/v1/app/registration").await,
                &[("action", "poll"), ("device_code", "device &+code")],
            );
        }
        assert!(fixture.requests.try_recv().is_err());
    }
    assert_eq!(Provider::Feishu.endpoint(), "https://accounts.feishu.cn/");
    assert_eq!(Provider::Lark.endpoint(), "https://accounts.larksuite.com/");
    assert_eq!(Provider::Feishu.domain(), Some("feishu.cn"));
    assert_eq!(Provider::Lark.domain(), Some("larksuite.com"));
}

#[tokio::test]
async fn dingtalk_performs_nonce_exchange_and_maps_all_statuses() {
    let mut fixture = fixture(vec![
        json!({"errcode":0,"nonce":"nonce-token"}).into(),
        json!({"device_code":"device-token","pc_verification_uri_complete":"https://fixture.invalid/pc","verification_uri_complete":"https://fixture.invalid/mobile"}).into(),
        json!({"status":"WAITING"}).into(), json!({"status":"EXPIRED"}).into(),
        json!({"status":"FAIL"}).into(), json!({"status":"OTHER"}).into(),
        json!({"status":"SUCCESS","client_id":"ding-id","client_secret":"fixture-ding-secret"}).into(),
        json!({"status":"SUCCESS","client_id":"ding-id"}).into(),
    ]).await;
    let client = client(Provider::Dingtalk, &fixture);
    let cancel = CancellationToken::new();
    let session = client.start(&cancel).await.unwrap();
    assert_eq!(session.expires_in, Duration::from_secs(7200));
    assert_eq!(session.poll_interval, Duration::from_secs(5));
    assert_eq!(
        session.verification_url.expose(),
        "https://fixture.invalid/pc"
    );
    assert_json(
        request(&mut fixture, Method::POST, "/app/registration/init").await,
        json!({"source":"MAKA"}),
    );
    assert_json(
        request(&mut fixture, Method::POST, "/app/registration/begin").await,
        json!({"nonce":"nonce-token"}),
    );
    assert!(matches!(
        client.poll(&session, &cancel).await.unwrap(),
        PollResult::Pending
    ));
    assert!(matches!(
        client.poll(&session, &cancel).await.unwrap(),
        PollResult::Expired
    ));
    assert!(matches!(
        client.poll(&session, &cancel).await.unwrap(),
        PollResult::Denied
    ));
    assert!(matches!(
        client.poll(&session, &cancel).await,
        Err(Error::Protocol(_))
    ));
    confirmed(
        client.poll(&session, &cancel).await.unwrap(),
        Provider::Dingtalk,
        "ding-id",
        "fixture-ding-secret",
    );
    assert!(matches!(
        client.poll(&session, &cancel).await,
        Err(Error::Protocol(_))
    ));
    for _ in 0..6 {
        assert_json(
            request(&mut fixture, Method::POST, "/app/registration/poll").await,
            json!({"device_code":"device-token"}),
        );
    }
}

#[tokio::test]
async fn wecom_uses_actual_platform_and_encoded_scode() {
    let mut replies = vec![
        json!({"data":{"scode":"scope &+?","auth_url":"https://fixture.invalid/auth"}}).into(),
    ];
    for status in [
        "waiting",
        "scanned",
        "cancelled",
        "REJECT",
        "refused",
        "expired",
        "TIMEOUT",
        "invalid",
        "failed",
    ] {
        replies.push(json!({"data":{"status":status}}).into());
    }
    replies.push(json!({"data":{"status":7}}).into());
    replies.push(json!({"data":{"status":"success","bot_info":{"botid":"bot-id","secret":"fixture-wecom-secret"}}}).into());
    let mut fixture = fixture(replies).await;
    let client = client(Provider::Wecom, &fixture);
    let cancel = CancellationToken::new();
    let session = client.start(&cancel).await.unwrap();
    assert_eq!(session.expires_in, Duration::from_secs(600));
    let generated = request(&mut fixture, Method::GET, "/ai/qc/generate").await;
    assert_eq!(
        generated.uri.query().unwrap(),
        format!("source=maka&plat={}", platform_code())
    );
    assert!(generated.body.is_empty());
    for expected in [
        "pending", "pending", "denied", "denied", "denied", "expired", "expired", "expired",
        "expired", "pending",
    ] {
        let actual = client.poll(&session, &cancel).await.unwrap();
        assert!(matches!(
            (actual, expected),
            (PollResult::Pending, "pending")
                | (PollResult::Denied, "denied")
                | (PollResult::Expired, "expired")
        ));
    }
    confirmed(
        client.poll(&session, &cancel).await.unwrap(),
        Provider::Wecom,
        "bot-id",
        "fixture-wecom-secret",
    );
    for _ in 0..11 {
        let polled = request(&mut fixture, Method::GET, "/ai/qc/query_result").await;
        let query: Vec<_> = url::form_urlencoded::parse(polled.uri.query().unwrap().as_bytes())
            .into_owned()
            .collect();
        assert_eq!(query, [("scode".to_owned(), "scope &+?".to_owned())]);
        assert!(polled.body.is_empty());
    }
}

#[tokio::test]
async fn dingtalk_mobile_fallback_and_feishu_expiry_alias_match_release() {
    let cases = [
        (
            Provider::Dingtalk,
            json!({"errcode":0,"nonce":"fixture-nonce"}),
            json!({"device_code":"fixture-device","pc_verification_uri_complete":null,"verification_uri_complete":"https://fixture.invalid/mobile","interval":0.5,"expires_in":60}),
            60,
        ),
        (
            Provider::Feishu,
            json!({"supported_auth_methods":["client_secret"]}),
            json!({"device_code":"fixture-device","verification_uri_complete":"https://fixture.invalid/register","interval":0.5,"expire_in":null,"expires_in":90}),
            90,
        ),
        (
            Provider::Lark,
            json!({"supported_auth_methods":["client_secret"]}),
            json!({"device_code":"fixture-device","verification_uri_complete":"https://fixture.invalid/register","interval":0.5}),
            600,
        ),
    ];
    for (provider, init, begin, expiry) in cases {
        let fixture = fixture(vec![init.into(), begin.into()]).await;
        let session = client(provider, &fixture)
            .start(&CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(session.poll_interval, Duration::from_secs(1));
        assert_eq!(session.expires_in, Duration::from_secs(expiry));
    }
}

#[tokio::test]
async fn qq_posts_secure_key_then_decrypts_confirmed_credentials() {
    let mut fixture = fixture(vec![
        json!({"retcode":0,"data":{"task_id":"task&+?"}}).into(),
        json!({"retcode":0,"data":{"status":1}}).into(),
        json!({"retcode":0,"data":{"status":3}}).into(),
        Reply::QqConfirmed,
        json!({"retcode":8,"msg":"private-provider-secret"}).into(),
    ])
    .await;
    let client = client(Provider::Qq, &fixture);
    let cancel = CancellationToken::new();
    let session = client.start(&cancel).await.unwrap();
    assert_eq!(
        session.verification_url.expose(),
        "https://q.qq.com/qqbot/openclaw/connect.html?task_id=task%26%2B%3F&source=maka&_wv=2"
    );
    assert_eq!(session.poll_interval, Duration::from_secs(2));
    let created = request(&mut fixture, Method::POST, "/lite/create_bind_task").await;
    assert_eq!(created.headers["accept"], "application/json");
    let body: Value = serde_json::from_slice(&created.body).unwrap();
    assert_eq!(body.as_object().unwrap().len(), 1);
    assert_eq!(
        STANDARD
            .decode(body["key"].as_str().unwrap())
            .unwrap()
            .len(),
        32
    );
    assert!(!format!("{session:?}").contains(body["key"].as_str().unwrap()));
    assert!(matches!(
        client.poll(&session, &cancel).await.unwrap(),
        PollResult::Pending
    ));
    assert!(matches!(
        client.poll(&session, &cancel).await.unwrap(),
        PollResult::Expired
    ));
    confirmed(
        client.poll(&session, &cancel).await.unwrap(),
        Provider::Qq,
        "123456",
        "fixture-qq-secret",
    );
    let error = client.poll(&session, &cancel).await.unwrap_err();
    assert!(matches!(error, Error::Api { code: 8 }));
    assert!(!format!("{error:?}").contains("private-provider-secret"));
    for _ in 0..4 {
        assert_json(
            request(&mut fixture, Method::POST, "/lite/poll_bind_result").await,
            json!({"task_id":"task&+?"}),
        );
    }
}

#[test]
fn qq_decrypts_node_crypto_fixture_and_rejects_tampering() {
    let key = Secret::new("BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=").unwrap();
    let payload = "CQkJCQkJCQkJCQkJQez84MuCpEzRE+ZLg4nRuqAuFgGns76GD3AFHDNEJdTc";
    let response = |payload: &str| json!({"retcode":0,"data":{"status":2,"bot_appid":"fixture-app","bot_encrypt_secret":payload}});
    confirmed(
        qq::poll(&response(payload), &key).unwrap(),
        Provider::Qq,
        "fixture-app",
        "fixture-qq-secret",
    );
    let mut tampered = STANDARD.decode(payload).unwrap();
    tampered[12] ^= 1;
    let bad_payloads = [
        "%%%".to_owned(),
        STANDARD.encode([0; 28]),
        STANDARD.encode(tampered),
    ];
    for bad in bad_payloads {
        assert!(matches!(
            qq::poll(&response(&bad), &key),
            Err(Error::Protocol(_))
        ));
    }
    for bad_key in [
        STANDARD.encode([0; 31]),
        STANDARD.encode([8; 32]),
        "%%%".into(),
    ] {
        assert!(matches!(
            qq::poll(&response(payload), &Secret::new(bad_key).unwrap()),
            Err(Error::Protocol(_))
        ));
    }
    assert!(
        qq::poll(
            &json!({"retcode":0,"data":{"status":2,"bot_appid":"fixture-app"}}),
            &key
        )
        .is_err()
    );
    assert_ne!(
        qq::generate_key().unwrap().expose(),
        qq::generate_key().unwrap().expose()
    );
}

#[tokio::test]
async fn cancellation_stops_inflight_and_prevents_new_requests() {
    let mut fixture = fixture(vec![Reply::Stall]).await;
    let client = client(Provider::Wecom, &fixture);
    let cancel = CancellationToken::new();
    let starting = client.start(&cancel);
    tokio::pin!(starting);
    tokio::select! {
        result = &mut starting => panic!("unexpected completion: {result:?}"),
        _ = request(&mut fixture, Method::GET, "/ai/qc/generate") => {},
    }
    cancel.cancel();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), starting)
            .await
            .unwrap(),
        Err(Error::Cancelled)
    ));
    assert!(matches!(client.start(&cancel).await, Err(Error::Cancelled)));
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test]
async fn cancelled_or_wrong_brand_poll_never_sends_credentials() {
    let mut fixture = fixture(vec![]).await;
    let client = client(Provider::Lark, &fixture);
    let mut session = Session {
        verification_url: Secret::new("https://fixture.invalid/auth").unwrap(),
        poll_interval: Duration::from_secs(5),
        expires_in: Duration::from_secs(600),
        provider: Provider::Feishu,
        token: Token::Device(Secret::new("private-token").unwrap()),
    };
    assert!(matches!(
        client.poll(&session, &CancellationToken::new()).await,
        Err(Error::Invalid(_))
    ));
    session.provider = Provider::Lark;
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        client.poll(&session, &cancel).await,
        Err(Error::Cancelled)
    ));
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test]
async fn malformed_begin_or_unsupported_auth_is_not_a_session() {
    let cases = [
        (
            Provider::Feishu,
            vec![json!({"supported_auth_methods":["private_key"]}).into()],
        ),
        (
            Provider::Feishu,
            vec![
                json!({"supported_auth_methods":["client_secret"]}).into(),
                json!({"verification_uri_complete":"https://fixture.invalid"}).into(),
            ],
        ),
        (
            Provider::Dingtalk,
            vec![json!({"errcode":7,"nonce":"bad"}).into()],
        ),
        (
            Provider::Wecom,
            vec![json!({"data":{"scode":"token","auth_url":"javascript:alert(1)"}}).into()],
        ),
        (Provider::Qq, vec![json!({"retcode":0,"data":{}}).into()]),
    ];
    for (provider, replies) in cases {
        let fixture = fixture(replies).await;
        assert!(
            client(provider, &fixture)
                .start(&CancellationToken::new())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn transport_errors_and_oversized_oauth_are_bounded() {
    for reply in [
        Reply::Json(StatusCode::BAD_GATEWAY, json!({"detail":"private-detail"})),
        Reply::Json(StatusCode::FOUND, json!({"client_id":"id","client_secret":"secret"})),
        json!({"supported_auth_methods":["client_secret"],"large":"x".repeat(crate::http::MAX_BODY)}).into(),
    ] {
        let fixture = fixture(vec![reply]).await;
        let error = client(Provider::Feishu, &fixture).start(&CancellationToken::new()).await.unwrap_err();
        assert!(matches!(error, Error::HttpStatus(502 | 302) | Error::ResponseTooLarge));
        assert!(!format!("{error:?}").contains("private-detail"));
    }
}

#[test]
fn durations_reject_invalid_values_and_urls_reject_unsafe_schemes() {
    for value in [
        json!(-1),
        json!(0),
        json!("NaN"),
        json!("inf"),
        json!("1e999"),
        json!(1e19),
        json!({}),
    ] {
        assert!(seconds(Some(&value), 5).is_err());
    }
    assert_eq!(seconds(None, 600).unwrap(), Duration::from_secs(600));
    assert_eq!(
        seconds(Some(&json!("0.5")), 5).unwrap(),
        Duration::from_millis(500)
    );
    for url in [
        "file:///tmp/key",
        "http://fixture.invalid",
        "https://user:secret@fixture.invalid",
    ] {
        assert!(verification_url(url).is_err());
    }
}
