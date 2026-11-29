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
        self.start_with_login(
            store,
            deployment,
            channel,
            credential,
            Login::new().map_err(|_| "channel_qr_unavailable")?,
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
        if !matches!(channel.provider.as_str(), "wechat" | "wechat_bridge") {
            return Err("channel_qr_provider_invalid".into());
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
            let result = tokio::select! {
                biased;
                _ = task_cancel.cancelled() => Ok(Completion::Terminal(State::Cancelled)),
                _ = tokio::time::sleep_until(deadline) => Ok(Completion::Terminal(State::Expired)),
                result = acquire(channel.clone(), task_view.clone(), task_cancel.clone()) => result,
            };
            let state = match result {
                Ok(Completion::Official(session))
                    if !task_cancel.is_cancelled() && Instant::now() < deadline =>
                {
                    let credential = json!({"token": session.token.expose(), "baseUrl": session.endpoint.as_str()}).to_string();
                    let input = Save {
                        id: channel.id,
                        expected_revision: channel.revision,
                        installation_id: channel.installation_id,
                        provider: channel.provider,
                        enabled: channel.enabled,
                        config: json!({"accountId":session.bot_id}),
                        credential: CredentialAction::Replace,
                    };
                    if maka_channels::validate_config(&input.provider, &input.config).is_err() {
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
                Ok(Completion::Official(_)) => {
                    if task_cancel.is_cancelled() {
                        State::Cancelled
                    } else {
                        State::Expired
                    }
                }
                Ok(Completion::Terminal(state)) => state,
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
    Official(maka_channels::wechat::Session),
    Terminal(State),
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
                QrStatus::Confirmed(session) => return Ok(Completion::Official(session)),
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
