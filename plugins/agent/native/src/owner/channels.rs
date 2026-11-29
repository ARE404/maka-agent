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

use super::{BotOutboxRead, Owner};
use maka_capabilities::call::{Attachments, Identity};
use maka_channels::{Delivery, ReplyTarget, Secret, Worker};
use maka_config::channels::{Admission, Incoming, Pending, WorkerConfig};
use maka_plugin_core::{
    contract::ServiceTarget,
    operation::{OperationCleanup, OperationOutcome, OperationResult, Receipt},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Running {
    revision: u64,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

struct PersonalSession {
    store: Arc<maka_config::ConfigurationStore>,
    id: Uuid,
    generation: Uuid,
    revision: u64,
}

impl maka_channels::whatsapp_personal::SessionStore for PersonalSession {
    fn load(&self) -> futures_util::future::BoxFuture<'_, maka_channels::Result<Secret>> {
        Box::pin(async move {
            let auth = self
                .store
                .personal_channel_auth(self.id, self.generation, self.revision)
                .await
                .map_err(|_| maka_channels::Error::SessionPersistence)?
                .ok_or(maka_channels::Error::AuthenticationExpired)?;
            Secret::new(auth)
        })
    }

    fn save(&self, auth: Secret) -> futures_util::future::BoxFuture<'_, maka_channels::Result<()>> {
        Box::pin(async move { self.persist(Some(auth.expose().to_owned())).await })
    }

    fn clear(&self) -> futures_util::future::BoxFuture<'_, maka_channels::Result<()>> {
        Box::pin(async move { self.persist(None).await })
    }

    fn connected(&self) -> futures_util::future::BoxFuture<'_, maka_channels::Result<()>> {
        Box::pin(async move {
            self.store
                .channel_status(self.id, self.generation, "running")
                .await
                .map_err(|_| maka_channels::Error::SessionPersistence)
        })
    }
}

impl PersonalSession {
    async fn persist(&self, auth: Option<String>) -> maka_channels::Result<()> {
        if !self
            .store
            .update_personal_channel_auth(self.id, self.generation, self.revision, auth)
            .await
            .map_err(|_| maka_channels::Error::SessionPersistence)?
        {
            return Err(maka_channels::Error::SessionPersistence);
        }
        Ok(())
    }
}

fn adapter(
    config: &WorkerConfig,
    store: Arc<maka_config::ConfigurationStore>,
) -> Result<Worker, ()> {
    if config.channel.provider == "whatsapp_personal" {
        return Worker::open_personal(
            &config.channel.config,
            Arc::new(PersonalSession {
                store,
                id: config.channel.id,
                generation: config.generation,
                revision: config.channel.revision,
            }),
        )
        .map_err(|_| ());
    }
    let secret =
        Secret::new(config.secret.as_deref().unwrap_or("{}").to_owned()).map_err(|_| ())?;
    #[cfg(feature = "channel-test-support")]
    if let Some(endpoints) = std::env::var_os("MAKA_CHANNEL_TEST_ENDPOINTS") {
        let endpoints: BTreeMap<String, String> =
            serde_json::from_str(endpoints.to_str().ok_or(())?).map_err(|_| ())?;
        let endpoint = endpoints.get(&config.channel.provider).ok_or(())?;
        return Worker::open_for_test(
            &config.channel.provider,
            config.channel.config.clone(),
            secret,
            endpoint,
        )
        .map_err(|_| ());
    }
    Worker::open(
        &config.channel.provider,
        config.channel.config.clone(),
        secret,
    )
    .map_err(|_| ())
}

impl Owner {
    pub(super) fn start_channels(self: &Arc<Self>) {
        if !self.settings.bot {
            return;
        }
        let owner = self.clone();
        self.producers
            .spawn(async move { owner.channel_supervisor().await });
    }

    async fn channel_supervisor(self: Arc<Self>) {
        let Ok(mut changes) = self.store.subscribe_control_changes() else {
            tracing::error!("Channel configuration subscription unavailable");
            return;
        };
        let mut running: BTreeMap<Uuid, Running> = BTreeMap::new();
        loop {
            changes.borrow_and_update();
            if self.stop.is_cancelled() {
                break;
            }
            match self
                .configuration
                .channel_workers(
                    self.data_source.deployment,
                    self.data_source.namespace.clone(),
                )
                .await
            {
                Ok(configs) => {
                    let obsolete: Vec<_> = running
                        .iter()
                        .filter(|(id, worker)| {
                            worker.task.is_finished()
                                || !configs.iter().any(|config| {
                                    config.channel.id == **id
                                        && config.channel.revision == worker.revision
                                })
                        })
                        .map(|(id, _)| *id)
                        .collect();
                    for id in obsolete {
                        if let Some(worker) = running.remove(&id) {
                            worker.stop.cancel();
                            if worker.task.await.is_err() {
                                tracing::error!("Channel worker cleanup failed");
                            }
                        }
                    }
                    for config in configs {
                        let std::collections::btree_map::Entry::Vacant(entry) =
                            running.entry(config.channel.id)
                        else {
                            continue;
                        };
                        let stop = self.stop.child_token();
                        let owner = self.clone();
                        let worker_stop = stop.clone();
                        entry.insert(Running {
                            revision: config.channel.revision,
                            stop,
                            task: tokio::spawn(async move {
                                owner.run_channel(config, worker_stop).await
                            }),
                        });
                    }
                }
                Err(_) => {
                    for (_, worker) in std::mem::take(&mut running) {
                        worker.stop.cancel();
                        if worker.task.await.is_err() {
                            tracing::error!("Channel worker cleanup failed");
                        }
                    }
                    tracing::error!("Channel configuration unavailable; workers stopped");
                }
            }
            tokio::select! {
                _ = self.stop.cancelled() => break,
                result = changes.changed() => if result.is_err() { break; },
                _ = tokio::time::sleep(Duration::from_secs(5)) => {},
            }
        }
        for (_, worker) in running {
            worker.stop.cancel();
            if worker.task.await.is_err() {
                tracing::error!("Channel worker cleanup failed");
            }
        }
    }

    async fn channel_status(&self, config: &WorkerConfig, status: &'static str) {
        if self
            .configuration
            .channel_status(config.channel.id, config.generation, status)
            .await
            .is_err()
        {
            tracing::error!("Channel status persistence failed");
        }
    }

    async fn run_channel(self: Arc<Self>, config: WorkerConfig, stop: CancellationToken) {
        let Ok(adapter) = adapter(&config, self.configuration.clone()) else {
            self.channel_status(&config, "credentials_required").await;
            stop.cancelled().await;
            return;
        };
        let dispatch_stop = stop.child_token();
        let receive = async {
            let mut delay = Duration::from_secs(1);
            loop {
                if stop.is_cancelled() {
                    break;
                }
                self.channel_status(
                    &config,
                    if config.channel.provider == "whatsapp_personal" {
                        "connecting"
                    } else {
                        "running"
                    },
                )
                .await;
                let (sender, mut receiver) = mpsc::channel::<Delivery>(32);
                let receive_stop = stop.child_token();
                let receiving = adapter.run(sender, receive_stop.clone());
                tokio::pin!(receiving);
                let mut failure = None;
                let completed = loop {
                    tokio::select! {
                        _ = stop.cancelled() => break false,
                        result = &mut receiving => { failure = result.err(); break true; },
                        Some(delivery) = receiver.recv() => {
                            let message = delivery.message;
                            let accepted = match serde_json::to_value(&message.reply_target) {
                                Ok(reply) if !message.text.trim().is_empty() => self.configuration.channel_admit(
                                    config.channel.id, config.generation, config.channel.revision,
                                    Incoming { conversation: message.conversation_id, sender: message.sender_id, message: message.id, text: message.text, reply },
                                ).await,
                                Ok(_) => { let _ = delivery.ack.send(true); continue; }
                                Err(_) => {
                                    let _ = delivery.ack.send(false);
                                    self.channel_status(&config, "storage_unavailable").await;
                                    continue;
                                }
                            };
                            let acknowledge = matches!(accepted, Ok(Admission::Accepted | Admission::Duplicate | Admission::PairingRequired));
                            let _ = delivery.ack.send(acknowledge);
                            if matches!(accepted, Ok(Admission::PairingRequired)) {
                                self.channel_status(&config, "pairing_required").await;
                            } else if matches!(accepted, Ok(Admission::Backpressure)) {
                                self.channel_status(&config, "backpressure").await;
                            } else if accepted.is_err() {
                                self.channel_status(&config, "storage_unavailable").await;
                            }
                        }
                    }
                };
                receive_stop.cancel();
                if !completed {
                    let _ = receiving.await;
                }
                if stop.is_cancelled() {
                    break;
                }
                if config.channel.provider == "whatsapp_personal" {
                    let terminal = match failure {
                        Some(
                            maka_channels::Error::AuthenticationExpired
                            | maka_channels::Error::Invalid(_)
                            | maka_channels::Error::Json(_),
                        ) => Some("credentials_required"),
                        Some(maka_channels::Error::CompanionUnavailable) => {
                            Some("companion_required")
                        }
                        Some(maka_channels::Error::SessionPersistence) => {
                            Some("storage_unavailable")
                        }
                        _ => None,
                    };
                    if let Some(status) = terminal {
                        dispatch_stop.cancel();
                        self.channel_status(&config, status).await;
                        stop.cancelled().await;
                        break;
                    }
                }
                self.channel_status(&config, "reconnecting").await;
                tokio::select! { _ = stop.cancelled() => break, _ = tokio::time::sleep(delay) => {} }
                delay = (delay * 2).min(Duration::from_secs(60));
            }
        };
        let dispatch = async {
            while !dispatch_stop.is_cancelled() {
                let result = self
                    .channel_dispatch(&config, &adapter, &dispatch_stop)
                    .await;
                if result.is_err() && !dispatch_stop.is_cancelled() {
                    self.channel_status(&config, "delivery_blocked").await;
                }
                let delay = if result.is_err() {
                    Duration::from_secs(5)
                } else {
                    Duration::from_millis(250)
                };
                tokio::select! { _ = dispatch_stop.cancelled() => break, _ = tokio::time::sleep(delay) => {} }
            }
        };
        tokio::join!(receive, dispatch);
        self.channel_status(&config, "stopped").await;
    }

    async fn channel_allowed(
        &self,
        config: &WorkerConfig,
        pending: &Pending,
    ) -> Result<bool, String> {
        self.configuration
            .channel_authorized(
                config.channel.id,
                config.generation,
                config.channel.revision,
                pending.conversation.clone(),
                pending.sender.clone(),
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn channel_mutation(
        &self,
        method: &str,
        input: Value,
        operation: Uuid,
        stop: &CancellationToken,
    ) -> Result<Value, String> {
        let target = ServiceTarget::Export {
            name: maka_agent_api::EXPORT.into(),
        };
        let services = self.services.select_method(&target, method)?;
        let request = services.request(Identity::Native, stop.child_token())?;
        let result = async {
            if let Some(intent) = request.lookup_intent(operation)?.await? {
                let observed = request
                    .recover(intent.reference)?
                    .await?
                    .ok_or("channel_agent_operation_unsettled")?;
                return match (observed.outcome, observed.cleanup) {
                    (
                        OperationOutcome::Returned {
                            result: OperationResult::Success { value },
                        },
                        OperationCleanup::Confirmed,
                    ) => Ok(value),
                    _ => Err("channel_agent_operation_unsettled".into()),
                };
            }
            let completed = request
                .begin_mutation_target(
                    &target,
                    method.into(),
                    input,
                    operation,
                    json!({"channel":true}),
                    Attachments::new(),
                )?
                .await?
                .completion()
                .await;
            completed.cleanup?;
            match completed.reply.receipt {
                Receipt::Recorded {
                    outcome:
                        OperationOutcome::Returned {
                            result: OperationResult::Success { value },
                        },
                    cleanup: OperationCleanup::Confirmed,
                } => Ok(value),
                _ => Err("channel_agent_operation_unsettled".into()),
            }
        }
        .await;
        let cleanup = request.finish().await;
        cleanup?;
        result
    }

    async fn channel_dispatch(
        &self,
        config: &WorkerConfig,
        adapter: &Worker,
        stop: &CancellationToken,
    ) -> Result<(), String> {
        let Some(mut pending) = self
            .configuration
            .channel_pending(config.channel.id, config.generation)
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok(());
        };
        if !self.channel_allowed(config, &pending).await? {
            return Ok(());
        }
        if pending.session.is_none() {
            let mut operation = *pending.operation.as_bytes();
            operation[0] ^= 0x80;
            let opened = self
                .channel_mutation("openBot", json!({}), Uuid::from_bytes(operation), stop)
                .await?;
            let session = opened
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or("channel_bot_unavailable")?
                .to_owned();
            let head = self
                .bot_outbox(&BotOutboxRead {
                    session_id: Some(session.clone()),
                    after: 0,
                    limit: 0,
                })
                .await?;
            self.configuration
                .channel_prepare(pending.sequence, session.clone(), head.through)
                .await
                .map_err(|error| error.to_string())?;
            pending.session = Some(session);
            pending.cursor = head.through;
        }
        if pending.submitted.is_none() {
            if !self.channel_allowed(config, &pending).await? {
                return Ok(());
            }
            let session = pending.session.as_ref().ok_or("channel_session_missing")?;
            let sent = self
                .channel_mutation(
                    "send",
                    json!({"sessionId":session,"message":pending.text,"delivery":"queue"}),
                    pending.operation,
                    stop,
                )
                .await?;
            let message = sent
                .get("messageId")
                .and_then(Value::as_str)
                .ok_or("channel_message_not_admitted")?
                .to_owned();
            self.configuration
                .channel_submitted(
                    pending.sequence,
                    session.clone(),
                    message.clone(),
                    pending.cursor,
                )
                .await
                .map_err(|error| error.to_string())?;
            pending.submitted = Some((session.clone(), message));
        }
        let (session, message) = pending
            .submitted
            .as_ref()
            .ok_or("channel_submission_missing")?;
        let resolution = self
            .durable
            .queue()
            .resolve_message(session.clone(), message.clone())
            .await
            .map_err(|error| error.to_string())?;
        use maka_agent_state::queue::MessageResolution;
        let (turn, terminal) = match resolution {
            MessageResolution::Delivered { run, shared: false } => {
                let view = self
                    .durable
                    .find_run(run)
                    .await
                    .map_err(|error| error.to_string())?
                    .ok_or("channel_run_missing")?;
                (view.spec.turn_id, view.terminal.is_some())
            }
            MessageResolution::Pending | MessageResolution::Missing => return Ok(()),
            MessageResolution::Cancelled | MessageResolution::Delivered { shared: true, .. } => {
                self.configuration
                    .channel_progress(pending.sequence, pending.cursor, true)
                    .await
                    .map_err(|error| error.to_string())?;
                return Ok(());
            }
        };
        let outbox = self
            .bot_outbox(&BotOutboxRead {
                session_id: Some(session.clone()),
                after: pending.cursor,
                limit: 100,
            })
            .await?;
        let mut target: ReplyTarget =
            serde_json::from_value(pending.reply.clone()).map_err(|_| "channel_reply_invalid")?;
        for message in &outbox.messages {
            if message.turn_id.as_deref() == Some(turn.as_str()) {
                if !self.channel_allowed(config, &pending).await? {
                    return Ok(());
                }
                let mut next_target = target.clone();
                if let ReplyTarget::Qq {
                    message_sequence, ..
                } = &mut next_target
                {
                    *message_sequence = message_sequence
                        .checked_add(1)
                        .ok_or("channel_reply_sequence_exhausted")?;
                }
                tokio::select! {
                    _ = stop.cancelled() => return Ok(()),
                    sent = adapter.send_text(&target, &message.text) => { sent.map_err(|_| "channel_send_failed")?; }
                }
                self.configuration
                    .channel_delivered(
                        pending.sequence,
                        message.sequence,
                        serde_json::to_value(&next_target).map_err(|_| "channel_reply_invalid")?,
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                target = next_target;
            } else {
                self.configuration
                    .channel_progress(pending.sequence, message.sequence, false)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            pending.cursor = message.sequence;
        }
        if terminal && outbox.next_after.is_none() {
            self.configuration
                .channel_progress(pending.sequence, pending.cursor, true)
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}
