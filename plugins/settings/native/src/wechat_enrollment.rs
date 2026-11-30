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

use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use maka_channels::{
    CancellationToken, Secret,
    quick_onboarding::{
        Client as QuickClient, Credentials as QuickCredentials, PollResult,
        Provider as QuickProvider,
    },
    wechat::{Login, QrStatus},
    wechat_bridge::WechatBridge,
};
use maka_config::{
    ConfigurationStore,
    channels::{Channel, CredentialAction, Save, Updated},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{task::JoinHandle, time::Instant};
use uuid::Uuid;

const LIFETIME: Duration = Duration::from_secs(180);
const QUICK_LIFETIME: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum State {
    Loading,
    Waiting,
    Scanned,
    Confirmed,
    Expired,
    Cancelled,
    Error,
    Unknown,
    Conflict,
    CompanionRequired,
}

impl State {
    fn terminal(self) -> bool {
        !matches!(self, Self::Loading | Self::Waiting | Self::Scanned)
    }
}

struct View {
    state: State,
    image: Option<String>,
    expires_at: u64,
}

struct Active {
    id: Uuid,
    view: Arc<Mutex<View>>,
    cancel: CancellationToken,
    done: CancellationToken,
    task: JoinHandle<()>,
}

#[derive(Default)]
pub(crate) struct Enrollment {
    active: Mutex<Option<Active>>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Start {
    pub id: Uuid,
    pub expected_revision: u64,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Selection {
    pub enrollment_id: String,
}

impl Enrollment {
    pub(crate) async fn start(
        self: &Arc<Self>,
        store: Arc<ConfigurationStore>,
        deployment: Uuid,
        channel: Channel,
        credential: Option<String>,
    ) -> Result<Value, String> {
        if let Some(provider) = quick_provider(&channel)? {
            let client = QuickClient::new(provider, env!("CARGO_PKG_VERSION"))
                .map_err(|_| "channel_qr_unavailable")?;
            return self.start_acquisition(
                store,
                deployment,
                channel,
                QUICK_LIFETIME,
                move |_, view, cancel| async move { acquire_quick(client, &view, &cancel).await },
            );
        }
        if channel.provider == "whatsapp_personal" {
            return self.start_acquisition(
                store,
                deployment,
                channel,
                LIFETIME,
                move |_, view, cancel| async move { acquire_personal(&view, &cancel).await },
            );
        }
        #[cfg(feature = "channel-test-support")]
        let login = if let Some(address) = std::env::var_os("MAKA_TEST_ILINK_QR_SOCKET") {
            let address: std::net::SocketAddr = address
                .to_str()
                .and_then(|s| s.parse().ok())
                .filter(|a: &std::net::SocketAddr| a.ip().is_loopback())
                .ok_or("invalid_loopback_test_socket")?;
            maka_channels::Endpoint::localhost(address).and_then(Login::with_endpoint)
        } else {
            Login::new()
        };
        #[cfg(not(feature = "channel-test-support"))]
        let login = Login::new();
        self.start_with_login(
            store,
            deployment,
            channel,
            credential,
            login.map_err(|_| "channel_qr_unavailable")?,
        )
        .await
    }

    async fn start_with_login(
        self: &Arc<Self>,
        store: Arc<ConfigurationStore>,
        deployment: Uuid,
        channel: Channel,
        credential: Option<String>,
        login: Login,
    ) -> Result<Value, String> {
        self.start_acquisition(
            store,
            deployment,
            channel,
            LIFETIME,
            move |channel, view, cancel| async move {
                acquire(&channel, credential, login, &view, &cancel).await
            },
        )
    }

    fn start_acquisition<Acquire, Acquisition>(
        self: &Arc<Self>,
        store: Arc<ConfigurationStore>,
        deployment: Uuid,
        channel: Channel,
        lifetime: Duration,
        acquire: Acquire,
    ) -> Result<Value, String>
    where
        Acquire:
            FnOnce(Channel, Arc<Mutex<View>>, CancellationToken) -> Acquisition + Send + 'static,
        Acquisition: std::future::Future<Output = maka_channels::Result<Completion>> + Send,
    {
        if !matches!(
            channel.provider.as_str(),
            "wechat"
                | "wechat_bridge"
                | "whatsapp_personal"
                | "feishu"
                | "wecom"
                | "qq"
                | "dingtalk"
        ) {
            return Err("channel_qr_provider_invalid".into());
        }
        if !matches!(channel.provider.as_str(), "wechat" | "wechat_bridge") && channel.enabled {
            return Err("channel_qr_disable_required".into());
        }
        let mut slot = self.active.lock().map_err(|_| "channel_qr_unavailable")?;
        if slot
            .as_ref()
            .is_some_and(|active| !active.task.is_finished())
        {
            return Err("channel_qr_already_active".into());
        }
        let id = Uuid::new_v4();
        let cancel = CancellationToken::new();
        let view = Arc::new(Mutex::new(View {
            state: State::Loading,
            image: None,
            expires_at: (SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| "channel_qr_clock_invalid")?
                + lifetime)
                .as_millis() as u64,
        }));
        let deadline = Instant::now() + lifetime;
        let task_view = view.clone();
        let task_cancel = cancel.clone();
        let done = CancellationToken::new();
        let task_done = done.clone();
        let task = tokio::spawn(async move {
            let _completion = task_done.drop_guard();
            let personal = channel.provider == "whatsapp_personal";
            let acquisition = acquire(channel.clone(), task_view.clone(), task_cancel.clone());
            tokio::pin!(acquisition);
            let result = tokio::select! {
                biased;
                _ = task_cancel.cancelled() => {
                    if personal && (&mut acquisition).await.is_err() {
                        return update(&task_view, State::Unknown, None);
                    }
                    Ok(Completion::Terminal(State::Cancelled))
                },
                _ = tokio::time::sleep_until(deadline) => {
                    task_cancel.cancel();
                    if personal && (&mut acquisition).await.is_err() {
                        return update(&task_view, State::Unknown, None);
                    }
                    Ok(Completion::Terminal(State::Expired))
                },
                result = &mut acquisition => result,
            };
            let state = match result {
                Ok(Completion::Session { auth, config })
                    if !task_cancel.is_cancelled() && Instant::now() < deadline =>
                {
                    let valid_credential = channel.provider == "wechat"
                        || maka_channels::validate_credentials(&channel.provider, &auth).is_ok();
                    let credential = auth.expose().to_owned();
                    let input = Save {
                        id: channel.id,
                        expected_revision: channel.revision,
                        installation_id: channel.installation_id,
                        provider: channel.provider,
                        enabled: channel.enabled,
                        config,
                        credential: CredentialAction::Replace,
                    };
                    if !valid_credential
                        || maka_channels::validate_config(&input.provider, &input.config).is_err()
                    {
                        State::Error
                    } else {
                        match store
                            .save_channel(deployment, input, Some(credential))
                            .await
                        {
                            Ok(Updated::Applied { .. }) => State::Confirmed,
                            Ok(Updated::Conflict) => State::Conflict,
                            Ok(Updated::Rejected) => State::Error,
                            Err(_) => State::Unknown,
                        }
                    }
                }
                Ok(Completion::Session { .. }) => {
                    if task_cancel.is_cancelled() {
                        State::Cancelled
                    } else {
                        State::Expired
                    }
                }
                Ok(Completion::Terminal(state)) => state,
                Err(maka_channels::Error::CompanionUnavailable) => State::CompanionRequired,
                Err(_) => State::Error,
            };
            update(&task_view, state, None);
        });
        *slot = Some(Active {
            id,
            view,
            cancel,
            done,
            task,
        });
        Ok(json!({"kind":"started", "enrollmentId":id}))
    }

    pub(crate) async fn status(&self, id: &str) -> Result<Value, String> {
        let id = Uuid::parse_str(id).map_err(|_| "channel_qr_selection_invalid")?;
        let slot = self.active.lock().map_err(|_| "channel_qr_unavailable")?;
        let active = slot
            .as_ref()
            .filter(|active| active.id == id)
            .ok_or("channel_qr_not_found")?;
        let view = active.view.lock().map_err(|_| "channel_qr_unavailable")?;
        Ok(json!({"state":view.state, "image":view.image, "expiresAt":view.expires_at}))
    }

    pub(crate) async fn cancel(&self, id: &str) -> Result<Value, String> {
        let id = Uuid::parse_str(id).map_err(|_| "channel_qr_selection_invalid")?;
        let (done, view) = {
            let slot = self.active.lock().map_err(|_| "channel_qr_unavailable")?;
            let active = slot
                .as_ref()
                .filter(|active| active.id == id)
                .ok_or("channel_qr_not_found")?;
            active.cancel.cancel();
            (active.done.clone(), active.view.clone())
        };
        done.cancelled().await;
        let mut slot = self.active.lock().map_err(|_| "channel_qr_unavailable")?;
        let state = view.lock().map_err(|_| "channel_qr_unavailable")?.state;
        if !state.terminal() {
            return Err("channel_qr_cleanup_unconfirmed".into());
        }
        if state == State::Unknown {
            return Err("channel_qr_effect_unknown".into());
        }
        if slot.as_ref().is_some_and(|active| active.id == id) {
            *slot = None;
        }
        Ok(json!({"kind": if state == State::Confirmed { "confirmed" } else { "cancelled" }}))
    }

    pub(crate) async fn close(&self) -> Result<(), String> {
        let active = self
            .active
            .lock()
            .map_err(|_| "channel_qr_unavailable")?
            .take();
        if let Some(active) = active {
            active.cancel.cancel();
            active
                .task
                .await
                .map_err(|_| "channel_qr_cleanup_unconfirmed")?;
        }
        Ok(())
    }
}

impl Drop for Enrollment {
    fn drop(&mut self) {
        if let Ok(Some(active)) = self.active.get_mut().map(Option::as_mut) {
            active.cancel.cancel();
        }
    }
}

enum Completion {
    Session { auth: Secret, config: Value },
    Terminal(State),
}

fn quick_provider(channel: &Channel) -> Result<Option<QuickProvider>, String> {
    let provider = match channel.provider.as_str() {
        "feishu" if channel.config.get("domain").and_then(Value::as_str) == Some("lark") => {
            QuickProvider::Lark
        }
        "feishu" => QuickProvider::Feishu,
        "wecom" => QuickProvider::Wecom,
        "qq" => QuickProvider::Qq,
        "dingtalk" => QuickProvider::Dingtalk,
        _ => return Ok(None),
    };
    if !super::channels::pending_config(&channel.provider, &channel.config)
        && maka_channels::validate_config(&channel.provider, &channel.config).is_err()
    {
        return Err("channel_qr_config_invalid".into());
    }
    Ok(Some(provider))
}

fn quick_completion(credentials: QuickCredentials) -> maka_channels::Result<Completion> {
    let (config, secret) = match credentials.provider {
        QuickProvider::Wecom => (
            json!({"botId":credentials.app_id}),
            json!({"secret":credentials.app_secret.expose()}),
        ),
        provider => {
            let mut config = json!({"appId":credentials.app_id});
            match provider {
                QuickProvider::Feishu => config["domain"] = json!("feishu"),
                QuickProvider::Lark => config["domain"] = json!("lark"),
                QuickProvider::Qq => config["connectionMode"] = json!("gateway"),
                _ => {}
            }
            (config, json!({"appSecret":credentials.app_secret.expose()}))
        }
    };
    Ok(Completion::Session {
        config,
        auth: Secret::new(secret.to_string())?,
    })
}

async fn acquire_quick(
    client: QuickClient,
    view: &Mutex<View>,
    cancel: &CancellationToken,
) -> maka_channels::Result<Completion> {
    let session = client.start(cancel).await?;
    let deadline = Instant::now() + session.expires_in;
    let expires_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| maka_channels::Error::Protocol("invalid clock"))?
        + session.expires_in;
    {
        let mut view = view
            .lock()
            .map_err(|_| maka_channels::Error::Protocol("enrollment unavailable"))?;
        view.expires_at = view.expires_at.min(expires_at.as_millis() as u64);
    }
    update(
        view,
        State::Waiting,
        Some(render(session.verification_url.clone()).await?),
    );
    let mut interval = session.poll_interval;
    tokio::time::timeout_at(deadline, async {
        loop {
            tokio::time::sleep(interval).await;
            match client.poll(&session, cancel).await? {
                PollResult::Pending => {}
                PollResult::SlowDown => interval += Duration::from_secs(5),
                PollResult::Expired => return Ok(Completion::Terminal(State::Expired)),
                PollResult::Denied => return Ok(Completion::Terminal(State::Cancelled)),
                PollResult::Confirmed(credentials) => return quick_completion(credentials),
            }
        }
    })
    .await
    .unwrap_or(Ok(Completion::Terminal(State::Expired)))
}

#[cfg(test)]
impl Enrollment {
    pub(crate) fn start_quick_fixture(
        self: &Arc<Self>,
        store: Arc<ConfigurationStore>,
        deployment: Uuid,
        channel: Channel,
        lifetime: Duration,
        credentials: impl std::future::Future<Output = maka_channels::Result<QuickCredentials>>
        + Send
        + 'static,
    ) -> Result<Value, String> {
        quick_provider(&channel)?.ok_or("channel_qr_provider_invalid")?;
        self.start_acquisition(
            store,
            deployment,
            channel,
            lifetime,
            move |_, _, _| async move { quick_completion(credentials.await?) },
        )
    }
}

async fn acquire_personal(
    view: &Mutex<View>,
    cancel: &CancellationToken,
) -> maka_channels::Result<Completion> {
    use maka_channels::whatsapp_personal::{Companion, Event, valid_id, validate_auth};
    let mut companion = Companion::launch(None).await?;
    let result = async {
        let mut auth = None;
        loop {
            let event = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(Completion::Terminal(State::Cancelled)),
                event = companion.next() => event?,
            };
            match event {
                Event::Qr { value } => update(
                    view,
                    State::Waiting,
                    Some(render(Secret::new(value)?).await?),
                ),
                Event::Auth { auth: value, id } => {
                    validate_auth(&value)?;
                    auth = Some(Secret::new(value.to_string())?);
                    companion.saved(id).await?;
                }
                Event::Open { account_id } => {
                    if !valid_id(&account_id) {
                        return Err(maka_channels::Error::Protocol("invalid linked account"));
                    }
                    return Ok(Completion::Session {
                        auth: auth
                            .ok_or(maka_channels::Error::Protocol("missing linked-device auth"))?,
                        config: json!({"accountId":account_id}),
                    });
                }
                Event::Closed { reason } if reason == "dependency_missing" => {
                    return Err(maka_channels::Error::CompanionUnavailable);
                }
                Event::Closed { .. } => return Err(maka_channels::Error::AuthenticationExpired),
                _ => {
                    return Err(maka_channels::Error::Protocol(
                        "unexpected enrollment event",
                    ));
                }
            }
        }
    }
    .await;
    companion.close().await?;
    result
}

fn update(view: &Mutex<View>, state: State, image: Option<String>) {
    let mut view = view
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    view.state = state;
    if state.terminal() || image.is_some() {
        view.image = image;
    }
}

async fn render(content: Secret) -> maka_channels::Result<String> {
    tokio::task::spawn_blocking(move || maka_channels::qr_image::png_data_uri(&content))
        .await
        .map_err(|_| maka_channels::Error::Protocol("QR rendering failed"))?
}

async fn acquire(
    channel: &Channel,
    credential: Option<String>,
    login: Login,
    view: &Mutex<View>,
    cancel: &CancellationToken,
) -> maka_channels::Result<Completion> {
    if channel.provider == "wechat" {
        let qr = login.qr_code(cancel).await?;
        update(
            view,
            State::Waiting,
            Some(render(qr.image_content.clone()).await?),
        );
        loop {
            match login.poll_qr(&qr, cancel).await? {
                QrStatus::Waiting => update(view, State::Waiting, None),
                QrStatus::Scanned => update(view, State::Scanned, None),
                QrStatus::Expired => return Ok(Completion::Terminal(State::Expired)),
                QrStatus::Confirmed(session) => return Ok(Completion::Session {
                    auth: Secret::new(json!({"token":session.token.expose(), "baseUrl":session.endpoint.as_str()}).to_string())?,
                    config: json!({"accountId":session.bot_id}),
                }),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    let secret: Value = credential
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| maka_channels::Error::Invalid("invalid bridge credential"))?
        .unwrap_or(Value::Null);
    let bearer = secret
        .get("bearer")
        .and_then(Value::as_str)
        .map(Secret::new)
        .transpose()?;
    let bridge = WechatBridge::new(
        channel.config["baseUrl"]
            .as_str()
            .ok_or(maka_channels::Error::Invalid("bridge URL required"))?,
        bearer,
    )?;
    let mut previous = None;
    loop {
        let qr = bridge.qr_code().await?;
        if qr.expired {
            return Ok(Completion::Terminal(State::Expired));
        }
        if qr.logged_in {
            return Ok(Completion::Terminal(State::Confirmed));
        }
        if let Some(content) = qr.qrcode {
            if previous
                .as_ref()
                .is_none_or(|old: &Secret| old.expose() != content.expose())
            {
                let image = render(content.clone()).await?;
                update(view, State::Waiting, Some(image));
                previous = Some(content);
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
#[path = "wechat_enrollment/tests.rs"]
mod tests;
