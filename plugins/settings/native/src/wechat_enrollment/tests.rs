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
use maka_event_log::root::{RootNamespaces, RootOwner};
use maka_plugin_core::composition::InstanceId;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{mpsc, oneshot},
};

fn session_fixture() -> Completion {
    Completion::Session {
        auth: Secret::new(json!({"token":"acquired-vault-only-token", "baseUrl":"https://ilinkai.weixin.qq.com/"}).to_string()).unwrap(),
        config: json!({"accountId":"fixture-bot"}),
    }
}

#[tokio::test]
async fn enterprise_cancel_and_expiry_never_persist_late_credentials() {
    for (provider, quick_provider) in [
        ("feishu", QuickProvider::Feishu),
        ("wecom", QuickProvider::Wecom),
        ("qq", QuickProvider::Qq),
        ("dingtalk", QuickProvider::Dingtalk),
    ] {
        for expires in [false, true] {
            let (_directory, store, deployment, channel) = store(provider, json!({})).await;
            let enrollment = Arc::new(Enrollment::default());
            let (sender, receiver) = oneshot::channel();
            let started = enrollment
                .start_quick_fixture(
                    store.clone(),
                    deployment,
                    channel.clone(),
                    if expires { Duration::ZERO } else { LIFETIME },
                    async move { receiver.await.map_err(|_| maka_channels::Error::Cancelled) },
                )
                .unwrap();
            let id = started["enrollmentId"].as_str().unwrap();
            if expires {
                wait_state(&enrollment, id, "expired").await;
            } else {
                enrollment.cancel(id).await.unwrap();
            }
            let late = QuickCredentials {
                provider: quick_provider,
                app_id: "late-id".into(),
                app_secret: Secret::new("late-secret").unwrap(),
                user_id: None,
            };
            assert!(sender.send(late).is_err());
            let current = store.channels(deployment).await.unwrap().remove(0);
            assert_eq!(current, channel);
            enrollment.close().await.unwrap();
            store.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn enterprise_rejects_enabled_targets_and_invalid_completion_before_commit() {
    let (_directory, store, deployment, channel) = store("feishu", json!({"domain":"lark"})).await;
    assert_eq!(quick_provider(&channel).unwrap(), Some(QuickProvider::Lark));
    let enrollment = Arc::new(Enrollment::default());
    let mut enabled = channel.clone();
    enabled.enabled = true;
    assert_eq!(
        enrollment
            .start_quick_fixture(
                store.clone(),
                deployment,
                enabled,
                LIFETIME,
                std::future::pending(),
            )
            .unwrap_err(),
        "channel_qr_disable_required"
    );
    for (config, auth) in [
        (json!({"appId":""}), json!({"appSecret":"synthetic-secret"})),
        (
            json!({"appId":"synthetic-id"}),
            json!({"wrongSecret":"synthetic-secret"}),
        ),
    ] {
        let started = enrollment
            .start_acquisition(
                store.clone(),
                deployment,
                channel.clone(),
                LIFETIME,
                move |_, _, _| async move {
                    Ok(Completion::Session {
                        config,
                        auth: Secret::new(auth.to_string())?,
                    })
                },
            )
            .unwrap();
        wait_state(
            &enrollment,
            started["enrollmentId"].as_str().unwrap(),
            "error",
        )
        .await;
        enrollment.close().await.unwrap();
        assert_eq!(store.channels(deployment).await.unwrap()[0], channel);
    }
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn personal_confirmation_is_disabled_revision_guarded_and_vault_only() {
    for stale in [false, true] {
        let (_directory, store, deployment, channel) = store("whatsapp_personal", json!({})).await;
        let enrollment = Arc::new(Enrollment::default());
        let (complete, result) = oneshot::channel();
        let started =
            enrollment
                .start_acquisition(
                    store.clone(),
                    deployment,
                    channel.clone(),
                    LIFETIME,
                    move |_, _, _| async move {
                        result.await.map_err(|_| maka_channels::Error::Cancelled)
                    },
                )
                .unwrap();
        if stale {
            store
                .save_channel(
                    deployment,
                    Save {
                        id: channel.id,
                        expected_revision: channel.revision,
                        installation_id: channel.installation_id.clone(),
                        provider: channel.provider.clone(),
                        enabled: false,
                        config: json!({}),
                        credential: CredentialAction::Keep,
                    },
                    None,
                )
                .await
                .unwrap();
        }
        assert!(
            complete
                .send(Completion::Session {
                    auth: Secret::new(
                        json!({"version":1,"creds":{"privateKey":"never-public"},"keys":{}})
                            .to_string()
                    )
                    .unwrap(),
                    config: json!({"accountId":"self@s.whatsapp.net"}),
                })
                .is_ok()
        );
        let id = started["enrollmentId"].as_str().unwrap();
        let status = wait_state(
            &enrollment,
            id,
            if stale { "conflict" } else { "confirmed" },
        )
        .await;
        assert_eq!(status["image"], Value::Null);
        let public = store.channels(deployment).await.unwrap();
        assert!(!public[0].enabled);
        assert_eq!(public[0].credential_configured, !stale);
        assert!(
            !serde_json::to_string(&public)
                .unwrap()
                .contains("never-public")
        );
        if !stale {
            assert_eq!(public[0].config["accountId"], "self@s.whatsapp.net");
        }
        enrollment.close().await.unwrap();
        store.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn personal_cancel_waits_for_cleanup_and_dependency_failure_is_actionable() {
    let (_directory, store, deployment, channel) = store("whatsapp_personal", json!({})).await;
    let enrollment = Arc::new(Enrollment::default());
    let cleaned = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let marker = cleaned.clone();
    let started = enrollment
        .start_acquisition(
            store.clone(),
            deployment,
            channel.clone(),
            LIFETIME,
            move |_, _, cancel| async move {
                cancel.cancelled().await;
                marker.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(Completion::Terminal(State::Cancelled))
            },
        )
        .unwrap();
    enrollment
        .cancel(started["enrollmentId"].as_str().unwrap())
        .await
        .unwrap();
    assert!(cleaned.load(std::sync::atomic::Ordering::SeqCst));
    let started = enrollment
        .start_acquisition(
            store.clone(),
            deployment,
            channel,
            LIFETIME,
            |_, _, _| async { Err(maka_channels::Error::CompanionUnavailable) },
        )
        .unwrap();
    wait_state(
        &enrollment,
        started["enrollmentId"].as_str().unwrap(),
        "companion_required",
    )
    .await;
    assert!(!store.channels(deployment).await.unwrap()[0].credential_configured);
    enrollment.close().await.unwrap();
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn in_memory_confirmation_and_conflict_are_vault_only() {
    for stale in [false, true] {
        let (_directory, store, deployment, channel) = store("wechat", json!({})).await;
        let enrollment = Arc::new(Enrollment::default());
        let (response, confirmed) = oneshot::channel();
        let start = enrollment
            .start_acquisition(
                store.clone(),
                deployment,
                channel.clone(),
                LIFETIME,
                move |_, view, _| async move {
                    update(
                        &view,
                        State::Waiting,
                        Some(render(Secret::new("synthetic-local-fixture").unwrap()).await?),
                    );
                    confirmed.await.map_err(|_| maka_channels::Error::Cancelled)
                },
            )
            .unwrap();
        let id = start["enrollmentId"].as_str().unwrap();
        let waiting = wait_state(&enrollment, id, "waiting").await;
        assert!(
            waiting["image"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        if stale {
            let input = Save {
                id: channel.id,
                expected_revision: channel.revision,
                installation_id: channel.installation_id.clone(),
                provider: channel.provider.clone(),
                enabled: true,
                config: json!({}),
                credential: CredentialAction::Keep,
            };
            store.save_channel(deployment, input, None).await.unwrap();
        }
        assert!(response.send(session_fixture()).is_ok());
        let completed = wait_state(
            &enrollment,
            id,
            if stale { "conflict" } else { "confirmed" },
        )
        .await;
        assert_eq!(completed["image"], Value::Null);
        let public = store.channels(deployment).await.unwrap();
        assert_eq!(public[0].credential_configured, !stale);
        assert!(public[0].pairings.is_empty());
        let worker = store
            .channel_workers(deployment, channel.installation_id)
            .await
            .unwrap()
            .remove(0);
        if stale {
            assert!(worker.secret.is_none());
        } else {
            let credentials = worker.secret.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&credentials).unwrap(),
                json!({"token":"acquired-vault-only-token", "baseUrl":"https://ilinkai.weixin.qq.com/"}),
            );
            assert!(worker.channel.enabled);
            assert!(
                maka_channels::Worker::open(
                    &worker.channel.provider,
                    worker.channel.config,
                    Secret::new(credentials).unwrap(),
                )
                .is_ok()
            );
        }
        let exposed = format!(
            "{start}{waiting}{completed}{}",
            serde_json::to_string(&public).unwrap()
        );
        assert!(!exposed.contains("acquired-vault-only-token"));
        assert!(!exposed.contains("fixture-owner"));
        enrollment.close().await.unwrap();
        store.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn in_memory_ilink_loopback_confirmation_preserves_stale_credentials() {
    let credential = json!({
        "token":"acquired-vault-only-token",
        "baseUrl":"http://127.0.0.1:32101/",
    });
    assert!(
        maka_channels::validate_credentials(
            "wechat",
            &Secret::new(credential.to_string()).unwrap(),
        )
        .is_err()
    );
    for stale in [false, true] {
        let (_directory, store, deployment, channel) = store("wechat", json!({})).await;
        let enrollment = Arc::new(Enrollment::default());
        let (sender, receiver) = oneshot::channel();
        let started = enrollment
            .start_acquisition(
                store.clone(),
                deployment,
                channel.clone(),
                LIFETIME,
                move |_, _, _| async move {
                    receiver.await.map_err(|_| maka_channels::Error::Cancelled)
                },
            )
            .unwrap();
        let newer_credential = json!({"token":"newer-vault-only-token"});
        if stale {
            assert_eq!(
                store
                    .save_channel(
                        deployment,
                        Save {
                            id: channel.id,
                            expected_revision: channel.revision,
                            installation_id: channel.installation_id.clone(),
                            provider: channel.provider.clone(),
                            enabled: true,
                            config: json!({"accountId":"newer-bot"}),
                            credential: CredentialAction::Replace,
                        },
                        Some(newer_credential.to_string()),
                    )
                    .await
                    .unwrap(),
                Updated::Applied { revision: 2 },
            );
        }
        assert!(
            sender
                .send(Completion::Session {
                    auth: Secret::new(credential.to_string()).unwrap(),
                    config: json!({"accountId":"fixture-bot"}),
                })
                .is_ok()
        );
        let status = wait_state(
            &enrollment,
            started["enrollmentId"].as_str().unwrap(),
            if stale { "conflict" } else { "confirmed" },
        )
        .await;
        assert_eq!(status["image"], Value::Null);
        let current = store.channels(deployment).await.unwrap().remove(0);
        assert_eq!(current.revision, 2);
        assert!(current.enabled);
        assert_eq!(
            current.config["accountId"],
            if stale { "newer-bot" } else { "fixture-bot" },
        );
        let workers = store
            .channel_workers(deployment, channel.installation_id)
            .await
            .unwrap();
        let saved: Value = serde_json::from_str(workers[0].secret.as_ref().unwrap()).unwrap();
        assert_eq!(
            saved,
            if stale {
                newer_credential
            } else {
                credential.clone()
            }
        );
        assert!(
            maka_channels::Worker::open_for_test(
                &workers[0].channel.provider,
                workers[0].channel.config.clone(),
                Secret::new(workers[0].secret.as_ref().unwrap()).unwrap(),
                "http://127.0.0.1:32101",
            )
            .is_ok()
        );
        enrollment.close().await.unwrap();
        store.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn in_memory_store_failure_never_claims_confirmed_or_cancelled() {
    let (_directory, store, deployment, channel) = store("wechat", json!({})).await;
    let enrollment = Arc::new(Enrollment::default());
    let (response, confirmed) = oneshot::channel();
    let started =
        enrollment
            .start_acquisition(
                store.clone(),
                deployment,
                channel,
                LIFETIME,
                move |_, _, _| async move {
                    confirmed.await.map_err(|_| maka_channels::Error::Cancelled)
                },
            )
            .unwrap();
    store.shutdown().await.unwrap();
    assert!(response.send(session_fixture()).is_ok());
    let id = started["enrollmentId"].as_str().unwrap();
    let result = wait_state(&enrollment, id, "unknown").await;
    assert_eq!(result["image"], Value::Null);
    assert!(!result.to_string().contains("acquired-vault-only-token"));
    assert_eq!(
        enrollment.cancel(id).await.unwrap_err(),
        "channel_qr_effect_unknown"
    );
    enrollment.close().await.unwrap();
}

#[tokio::test]
async fn in_memory_expiry_and_cancel_drop_pending_credential() {
    for expires in [false, true] {
        let (_directory, store, deployment, channel) = store("wechat", json!({})).await;
        let enrollment = Arc::new(Enrollment::default());
        let (response, confirmed) = oneshot::channel();
        let start = enrollment
            .start_acquisition(
                store.clone(),
                deployment,
                channel.clone(),
                if expires { Duration::ZERO } else { LIFETIME },
                move |_, _, _| async move {
                    confirmed.await.map_err(|_| maka_channels::Error::Cancelled)
                },
            )
            .unwrap();
        let id = start["enrollmentId"].as_str().unwrap();
        if expires {
            wait_state(&enrollment, id, "expired").await;
        } else {
            let duplicate = enrollment.start_acquisition(
                store.clone(),
                deployment,
                channel,
                LIFETIME,
                |_, _, _| async { Ok(session_fixture()) },
            );
            assert_eq!(duplicate.unwrap_err(), "channel_qr_already_active");
            assert_eq!(enrollment.cancel(id).await.unwrap()["kind"], "cancelled");
        }
        assert!(response.send(session_fixture()).is_err());
        assert!(!store.channels(deployment).await.unwrap()[0].credential_configured);
        enrollment.close().await.unwrap();
        store.shutdown().await.unwrap();
    }
}

struct Request {
    path: String,
    reply: oneshot::Sender<Value>,
}

async fn server() -> (
    maka_channels::Endpoint,
    mpsc::Receiver<Request>,
    JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = maka_channels::Endpoint::localhost(listener.local_addr().unwrap()).unwrap();
    let (sender, receiver) = mpsc::channel(8);
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                if socket.read_exact(&mut byte).await.is_err() {
                    return;
                }
                bytes.push(byte[0]);
                assert!(bytes.len() < 16384);
            }
            let path = String::from_utf8(bytes)
                .unwrap()
                .lines()
                .next()
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap()
                .to_owned();
            let (reply, result) = oneshot::channel();
            if sender.send(Request { path, reply }).await.is_err() {
                return;
            }
            let Ok(body) = result.await else {
                return;
            };
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            if socket.write_all(response.as_bytes()).await.is_err() {
                return;
            }
        }
    });
    (endpoint, receiver, task)
}

async fn store(
    provider: &str,
    config: Value,
) -> (tempfile::TempDir, Arc<ConfigurationStore>, Uuid, Channel) {
    let directory = tempfile::tempdir().unwrap();
    let root = Arc::new(
        RootOwner::create(
            &directory.path().join("root"),
            &RootNamespaces {
                ownership: directory.path().join("owners"),
                control: directory.path().join("control"),
            },
        )
        .unwrap(),
    );
    let store = ConfigurationStore::for_root(root).await.unwrap();
    let deployment = Uuid::new_v4();
    let input = Save {
        id: Uuid::new_v4(),
        expected_revision: 0,
        installation_id: InstanceId(vec![Uuid::new_v4()]),
        provider: provider.into(),
        enabled: matches!(provider, "wechat" | "wechat_bridge"),
        config,
        credential: CredentialAction::Keep,
    };
    assert_eq!(
        store.save_channel(deployment, input, None).await.unwrap(),
        Updated::Applied { revision: 1 }
    );
    let channel = store.channels(deployment).await.unwrap().remove(0);
    (directory, Arc::new(store), deployment, channel)
}

async fn wait_state(enrollment: &Enrollment, id: &str, expected: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let value = enrollment.status(id).await.unwrap();
            if value["state"] == expected {
                return value;
            }
            assert!(
                matches!(
                    value["state"].as_str(),
                    Some("loading" | "waiting" | "scanned")
                ),
                "expected {expected}, reached terminal state {}",
                value["state"],
            );
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("enrollment did not reach expected state")
}

fn qr() -> Value {
    json!({"qrcode":"private-poll-token", "qrcode_img_content":"https://synthetic.invalid/enrollment"})
}
fn confirmed() -> Value {
    json!({"status":"confirmed", "bot_token":"acquired-vault-only-token", "ilink_bot_id":"bot-fixture", "ilink_user_id":"user-fixture"})
}

#[tokio::test]
async fn scan_confirmation_stores_credential_only_in_vault() {
    let (endpoint, mut requests, server) = server().await;
    let (_directory, store, deployment, channel) = store("wechat", json!({})).await;
    let enrollment = Arc::new(Enrollment::default());
    let start = enrollment
        .start_with_login(
            store.clone(),
            deployment,
            channel.clone(),
            None,
            Login::with_endpoint(endpoint.clone()).unwrap(),
        )
        .await
        .unwrap();
    let id = start["enrollmentId"].as_str().unwrap();
    let request = requests.recv().await.unwrap();
    assert!(request.path.starts_with("/ilink/bot/get_bot_qrcode?"));
    request.reply.send(qr()).unwrap();
    let waiting = wait_state(&enrollment, id, "waiting").await;
    assert!(
        waiting["image"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    requests
        .recv()
        .await
        .unwrap()
        .reply
        .send(json!({"status":"scaned"}))
        .unwrap();
    wait_state(&enrollment, id, "scanned").await;
    requests
        .recv()
        .await
        .unwrap()
        .reply
        .send(confirmed())
        .unwrap();
    let completed = wait_state(&enrollment, id, "confirmed").await;
    assert_eq!(completed["image"], Value::Null);
    let public = store.channels(deployment).await.unwrap();
    assert_eq!(public[0].config, json!({"accountId":"bot-fixture"}));
    assert!(public[0].credential_configured);
    assert!(public[0].pairings.is_empty());
    let workers = store
        .channel_workers(deployment, channel.installation_id)
        .await
        .unwrap();
    let credential: Value = serde_json::from_str(workers[0].secret.as_ref().unwrap()).unwrap();
    assert_eq!(
        credential,
        json!({"token":"acquired-vault-only-token", "baseUrl":endpoint.as_str()})
    );
    assert!(
        maka_channels::Worker::open_for_test(
            &workers[0].channel.provider,
            workers[0].channel.config.clone(),
            Secret::new(workers[0].secret.as_ref().unwrap()).unwrap(),
            endpoint.as_str(),
        )
        .is_ok()
    );
    let exposed = format!(
        "{start}{waiting}{completed}{}",
        serde_json::to_string(&public).unwrap()
    );
    for private in [
        "acquired-vault-only-token",
        "private-poll-token",
        "user-fixture",
    ] {
        assert!(!exposed.contains(private));
    }
    enrollment.close().await.unwrap();
    store.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn cancelled_long_poll_cannot_store_later_confirmation() {
    let (endpoint, mut requests, server) = server().await;
    let (_directory, store, deployment, channel) = store("wechat", json!({})).await;
    let enrollment = Arc::new(Enrollment::default());
    let started = enrollment
        .start_with_login(
            store.clone(),
            deployment,
            channel,
            None,
            Login::with_endpoint(endpoint).unwrap(),
        )
        .await
        .unwrap();
    let id = started["enrollmentId"].as_str().unwrap();
    requests.recv().await.unwrap().reply.send(qr()).unwrap();
    wait_state(&enrollment, id, "waiting").await;
    let pending = requests.recv().await.unwrap();
    assert!(
        enrollment
            .status(&Uuid::new_v4().to_string())
            .await
            .is_err()
    );
    assert_eq!(
        enrollment.cancel(id).await.unwrap(),
        json!({"kind":"cancelled"})
    );
    let _ = pending.reply.send(confirmed());
    assert!(enrollment.status(id).await.is_err());
    assert!(!store.channels(deployment).await.unwrap()[0].credential_configured);
    enrollment.close().await.unwrap();
    store.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn server_expiry_and_stale_revision_never_replace_credentials() {
    for stale in [false, true] {
        let (endpoint, mut requests, server) = server().await;
        let (_directory, store, deployment, channel) = store("wechat", json!({})).await;
        let enrollment = Arc::new(Enrollment::default());
        let started = enrollment
            .start_with_login(
                store.clone(),
                deployment,
                channel.clone(),
                None,
                Login::with_endpoint(endpoint).unwrap(),
            )
            .await
            .unwrap();
        let id = started["enrollmentId"].as_str().unwrap();
        requests.recv().await.unwrap().reply.send(qr()).unwrap();
        wait_state(&enrollment, id, "waiting").await;
        let pending = requests.recv().await.unwrap();
        if stale {
            let input = Save {
                id: channel.id,
                expected_revision: channel.revision,
                installation_id: channel.installation_id,
                provider: channel.provider,
                enabled: false,
                config: json!({}),
                credential: CredentialAction::Keep,
            };
            store.save_channel(deployment, input, None).await.unwrap();
        }
        pending
            .reply
            .send(if stale {
                confirmed()
            } else {
                json!({"status":"expired"})
            })
            .unwrap();
        let result = wait_state(&enrollment, id, if stale { "conflict" } else { "expired" }).await;
        assert_eq!(result["image"], Value::Null);
        assert!(!store.channels(deployment).await.unwrap()[0].credential_configured);
        enrollment.close().await.unwrap();
        store.shutdown().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn bridge_uses_its_own_qr_endpoint_without_replacing_credentials() {
    let (endpoint, mut requests, server) = server().await;
    let (_directory, store, deployment, channel) =
        store("wechat_bridge", json!({"baseUrl":endpoint.as_str()})).await;
    let enrollment = Arc::new(Enrollment::default());
    let started = enrollment
        .start(store.clone(), deployment, channel, None)
        .await
        .unwrap();
    let id = started["enrollmentId"].as_str().unwrap();
    let request = requests.recv().await.unwrap();
    assert_eq!(request.path, "/api/weixin/qrcode");
    request
        .reply
        .send(json!({"qrcode":"synthetic-bridge-payload"}))
        .unwrap();
    wait_state(&enrollment, id, "waiting").await;
    requests
        .recv()
        .await
        .unwrap()
        .reply
        .send(json!({"loggedIn":true}))
        .unwrap();
    wait_state(&enrollment, id, "confirmed").await;
    let channels = store.channels(deployment).await.unwrap();
    assert!(!channels[0].credential_configured);
    assert_eq!(channels[0].revision, 1);
    enrollment.close().await.unwrap();
    store.shutdown().await.unwrap();
    server.abort();
}
