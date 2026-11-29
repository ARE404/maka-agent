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

use crate::support::root;
use maka_config::{ConfigurationStore, channels::*};
use maka_plugin_core::composition::InstanceId;
use serde_json::json;
use uuid::Uuid;

fn save(id: Uuid, installation: &InstanceId) -> Save {
    Save {
        id,
        expected_revision: 0,
        installation_id: installation.clone(),
        provider: "telegram".into(),
        enabled: true,
        config: json!({}),
        credential: CredentialAction::Replace,
    }
}

fn incoming(conversation: &str, sender: &str, message: &str) -> Incoming {
    Incoming {
        conversation: conversation.into(),
        sender: sender.into(),
        message: message.into(),
        text: "synthetic question".into(),
        reply: json!({"privateContext":"synthetic-reply-context"}),
    }
}

async fn approve(
    store: &ConfigurationStore,
    deployment: Uuid,
    worker: &WorkerConfig,
    conversation: &str,
    sender: &str,
) {
    assert_eq!(
        store
            .channel_admit(
                worker.channel.id,
                worker.generation,
                worker.channel.revision,
                incoming(conversation, sender, "pair-request")
            )
            .await
            .unwrap(),
        Admission::PairingRequired
    );
    assert!(
        store
            .channel_pending(worker.channel.id, worker.generation)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .pair_channel(
                deployment,
                Pair {
                    id: worker.channel.id,
                    expected_revision: worker.channel.revision,
                    conversation_id: conversation.into(),
                    sender_id: sender.into(),
                    approved: true
                }
            )
            .await
            .unwrap(),
        Updated::Applied {
            revision: worker.channel.revision + 1
        }
    );
}

#[tokio::test]
async fn pairing_dedup_and_delivery_survive_reopen_without_crossing_sources() {
    let directory = tempfile::tempdir().unwrap();
    let owner = root(directory.path());
    let store = ConfigurationStore::for_root(owner.clone()).await.unwrap();
    let deployment = Uuid::new_v4();
    let installation = InstanceId(vec![Uuid::new_v4()]);
    let id = Uuid::new_v4();
    assert_eq!(
        store
            .save_channel(
                deployment,
                save(id, &installation),
                Some("synthetic-secret".into())
            )
            .await
            .unwrap(),
        Updated::Applied { revision: 1 }
    );
    assert!(store.channels(Uuid::new_v4()).await.unwrap().is_empty());
    assert!(
        store
            .channel_workers(deployment, InstanceId(vec![Uuid::new_v4()]))
            .await
            .unwrap()
            .is_empty()
    );
    let worker = store
        .channel_workers(deployment, installation.clone())
        .await
        .unwrap()
        .remove(0);
    approve(&store, deployment, &worker, "chat-a", "sender-a").await;
    assert_eq!(
        store
            .channel_admit(
                id,
                worker.generation,
                1,
                incoming("chat-a", "sender-a", "stale")
            )
            .await
            .unwrap(),
        Admission::Revoked
    );
    let worker = store
        .channel_workers(deployment, installation.clone())
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        store
            .channel_admit(
                id,
                worker.generation,
                2,
                incoming("chat-a", "sender-a", "same-id")
            )
            .await
            .unwrap(),
        Admission::Accepted
    );
    assert_eq!(
        store
            .channel_admit(
                id,
                worker.generation,
                2,
                incoming("chat-b", "sender-a", "same-id")
            )
            .await
            .unwrap(),
        Admission::PairingRequired
    );
    let pending = store
        .channel_pending(id, worker.generation)
        .await
        .unwrap()
        .unwrap();
    store
        .channel_prepare(pending.sequence, "bot-session".into(), 12)
        .await
        .unwrap();
    store.shutdown().await.unwrap();
    let store = ConfigurationStore::for_root(owner.clone()).await.unwrap();
    let resumed = store
        .channel_pending(id, worker.generation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.operation, pending.operation);
    assert_eq!(resumed.session.as_deref(), Some("bot-session"));
    assert_eq!(resumed.cursor, 12);
    assert!(resumed.submitted.is_none());
    store
        .channel_submitted(
            resumed.sequence,
            "bot-session".into(),
            "durable-message".into(),
            resumed.cursor,
        )
        .await
        .unwrap();
    store
        .channel_delivered(resumed.sequence, 13, json!({"messageSequence":2}))
        .await
        .unwrap();
    store
        .channel_delivered(resumed.sequence, 13, json!({"messageSequence":999}))
        .await
        .unwrap();
    store.shutdown().await.unwrap();
    let store = ConfigurationStore::for_root(owner).await.unwrap();
    let delivered = store
        .channel_pending(id, worker.generation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivered.cursor, 13);
    assert_eq!(
        delivered.submitted,
        Some(("bot-session".into(), "durable-message".into()))
    );
    assert_eq!(delivered.reply, json!({"messageSequence":2}));
    store
        .channel_progress(resumed.sequence, 14, true)
        .await
        .unwrap();
    assert_eq!(
        store
            .channel_admit(
                id,
                worker.generation,
                2,
                incoming("chat-a", "sender-a", "same-id")
            )
            .await
            .unwrap(),
        Admission::Duplicate
    );
    assert!(
        store
            .channel_pending(id, worker.generation)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .pair_channel(
                deployment,
                Pair {
                    id,
                    expected_revision: 2,
                    conversation_id: "chat-b".into(),
                    sender_id: "sender-a".into(),
                    approved: true
                }
            )
            .await
            .unwrap(),
        Updated::Applied { revision: 3 }
    );
    assert_eq!(
        store
            .channel_admit(
                id,
                worker.generation,
                3,
                incoming("chat-b", "sender-a", "same-id")
            )
            .await
            .unwrap(),
        Admission::Accepted
    );
    let public = serde_json::to_string(&store.channels(deployment).await.unwrap()).unwrap();
    assert!(!public.contains("synthetic-secret") && !public.contains("privateContext"));
    assert_eq!(
        store
            .channel_workers(deployment, installation)
            .await
            .unwrap()[0]
            .secret
            .as_deref(),
        Some("synthetic-secret")
    );
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn vault_cas_replacement_revocation_and_removal_fence_old_workers() {
    let directory = tempfile::tempdir().unwrap();
    let owner = root(directory.path());
    let store = ConfigurationStore::for_root(owner).await.unwrap();
    let deployment = Uuid::new_v4();
    let installation = InstanceId(vec![Uuid::new_v4()]);
    let id = Uuid::new_v4();
    store
        .save_channel(deployment, save(id, &installation), Some("first".into()))
        .await
        .unwrap();
    let worker = store
        .channel_workers(deployment, installation.clone())
        .await
        .unwrap()
        .remove(0);
    approve(&store, deployment, &worker, "conversation", "sender").await;
    store
        .channel_admit(
            id,
            worker.generation,
            2,
            incoming("conversation", "sender", "message"),
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .save_channel(deployment, save(id, &installation), Some("stale".into()))
            .await
            .unwrap(),
        Updated::Conflict
    );
    assert_eq!(
        store
            .channel_workers(deployment, installation.clone())
            .await
            .unwrap()[0]
            .secret
            .as_deref(),
        Some("first")
    );
    assert_eq!(
        store
            .pair_channel(
                deployment,
                Pair {
                    id,
                    expected_revision: 2,
                    conversation_id: "conversation".into(),
                    sender_id: "sender".into(),
                    approved: false
                }
            )
            .await
            .unwrap(),
        Updated::Applied { revision: 3 }
    );
    assert!(
        !store
            .channel_authorized(
                id,
                worker.generation,
                3,
                "conversation".into(),
                "sender".into()
            )
            .await
            .unwrap()
    );
    assert!(
        store
            .channel_pending(id, worker.generation)
            .await
            .unwrap()
            .is_none()
    );
    let mut replacement = save(id, &installation);
    replacement.expected_revision = 3;
    assert_eq!(
        store
            .save_channel(deployment, replacement, Some("replacement".into()))
            .await
            .unwrap(),
        Updated::Applied { revision: 4 }
    );
    let replaced = store
        .channel_workers(deployment, installation.clone())
        .await
        .unwrap()
        .remove(0);
    assert_ne!(replaced.generation, worker.generation);
    assert!(
        store.channels(deployment).await.unwrap()[0]
            .pairings
            .is_empty()
    );
    assert_eq!(
        store
            .channel_admit(
                id,
                worker.generation,
                4,
                incoming("conversation", "sender", "new-message")
            )
            .await
            .unwrap(),
        Admission::Revoked
    );
    assert_eq!(
        store
            .remove_channel(
                Uuid::new_v4(),
                Remove {
                    id,
                    expected_revision: 4
                }
            )
            .await
            .unwrap(),
        Updated::Conflict
    );
    assert_eq!(
        store
            .remove_channel(
                deployment,
                Remove {
                    id,
                    expected_revision: 4
                }
            )
            .await
            .unwrap(),
        Updated::Applied { revision: 5 }
    );
    assert!(
        store
            .channel_workers(deployment, installation.clone())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .save_channel(
                deployment,
                save(id, &installation),
                Some("reused-id".into())
            )
            .await
            .unwrap(),
        Updated::Conflict
    );
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn backlog_is_bounded_without_rejecting_durable_duplicates_or_other_channels() {
    let directory = tempfile::tempdir().unwrap();
    let store = ConfigurationStore::for_root(root(directory.path()))
        .await
        .unwrap();
    let deployment = Uuid::new_v4();
    let installation = InstanceId(vec![Uuid::new_v4()]);
    let id = Uuid::new_v4();
    store
        .save_channel(
            deployment,
            save(id, &installation),
            Some("synthetic-secret".into()),
        )
        .await
        .unwrap();
    let worker = store
        .channel_workers(deployment, installation.clone())
        .await
        .unwrap()
        .remove(0);
    approve(&store, deployment, &worker, "chat", "sender").await;
    for message in 0..1024 {
        assert_eq!(
            store
                .channel_admit(
                    id,
                    worker.generation,
                    2,
                    incoming("chat", "sender", &message.to_string())
                )
                .await
                .unwrap(),
            Admission::Accepted
        );
    }
    assert_eq!(
        store
            .channel_admit(id, worker.generation, 2, incoming("chat", "sender", "1024"))
            .await
            .unwrap(),
        Admission::Backpressure
    );
    assert_eq!(
        store
            .channel_admit(id, worker.generation, 2, incoming("chat", "sender", "0"))
            .await
            .unwrap(),
        Admission::Duplicate
    );
    assert_eq!(
        store
            .channel_admit(id, worker.generation, 2, incoming("chat", "stranger", "0"))
            .await
            .unwrap(),
        Admission::PairingRequired
    );
    let other = Uuid::new_v4();
    store
        .save_channel(
            deployment,
            save(other, &installation),
            Some("synthetic-other-secret".into()),
        )
        .await
        .unwrap();
    let independent = store
        .channel_workers(deployment, installation)
        .await
        .unwrap()
        .into_iter()
        .find(|worker| worker.channel.id == other)
        .unwrap();
    approve(&store, deployment, &independent, "chat", "sender").await;
    assert_eq!(
        store
            .channel_admit(
                other,
                independent.generation,
                2,
                incoming("chat", "sender", "0")
            )
            .await
            .unwrap(),
        Admission::Accepted
    );
    let pending = store
        .channel_pending(id, worker.generation)
        .await
        .unwrap()
        .unwrap();
    store
        .channel_progress(pending.sequence, 0, true)
        .await
        .unwrap();
    assert_eq!(
        store
            .channel_admit(id, worker.generation, 2, incoming("chat", "sender", "1024"))
            .await
            .unwrap(),
        Admission::Accepted
    );
    store.shutdown().await.unwrap();
}
