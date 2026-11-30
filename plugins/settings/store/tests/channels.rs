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

#[tokio::test]
async fn enterprise_enrollment_is_scoped_and_deleted_targets_cannot_be_recreated() {
    let directory = tempfile::tempdir().unwrap();
    let store = ConfigurationStore::for_root(root(directory.path()))
        .await
        .unwrap();
    let deployment = Uuid::new_v4();
    let installation = InstanceId(vec![Uuid::new_v4()]);
    for provider in ["feishu", "wecom", "qq", "dingtalk"] {
        let id = Uuid::new_v4();
        let mut input = save(id, &installation);
        input.provider = provider.into();
        input.enabled = false;
        input.credential = CredentialAction::Keep;
        assert_eq!(
            store
                .save_channel(deployment, input.clone(), None)
                .await
                .unwrap(),
            Updated::Applied { revision: 1 }
        );
        let (channel, credential) = store
            .wechat_enrollment_target(deployment, id, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(channel.config, json!({}));
        assert!(credential.is_none());
        assert!(
            store
                .wechat_enrollment_target(Uuid::new_v4(), id, 1)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .wechat_enrollment_target(deployment, id, 0)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .remove_channel(
                    deployment,
                    Remove {
                        id,
                        expected_revision: 1
                    }
                )
                .await
                .unwrap(),
            Updated::Applied { revision: 2 }
        );
        assert!(
            store
                .wechat_enrollment_target(deployment, id, 2)
                .await
                .unwrap()
                .is_none()
        );
        input.expected_revision = 1;
        input.credential = CredentialAction::Replace;
        assert_eq!(
            store
                .save_channel(deployment, input.clone(), Some("late-credential".into()))
                .await
                .unwrap(),
            Updated::Conflict
        );
        input.expected_revision = 0;
        assert_eq!(
            store
                .save_channel(deployment, input, Some("late-credential".into()))
                .await
                .unwrap(),
            Updated::Conflict
        );
    }
    assert!(store.channels(deployment).await.unwrap().is_empty());
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn personal_auth_rotates_in_vault_without_reset_and_stale_writers_cannot_resurrect_it() {
    let directory = tempfile::tempdir().unwrap();
    let owner = root(directory.path());
    let store = ConfigurationStore::for_root(owner.clone()).await.unwrap();
    let deployment = Uuid::new_v4();
    let installation = InstanceId(vec![Uuid::new_v4()]);
    let id = Uuid::new_v4();
    let mut input = save(id, &installation);
    input.provider = "whatsapp_personal".into();
    input.config = json!({"accountId":"self@s.whatsapp.net"});
    let auth = json!({"version":1,"creds":{"identity":"synthetic"},"keys":{"signal":{"peer":"x".repeat(70000)}}}).to_string();
    assert_eq!(
        store
            .save_channel(deployment, input.clone(), Some(auth.clone()))
            .await
            .unwrap(),
        Updated::Applied { revision: 1 }
    );
    let worker = store
        .channel_workers(deployment, installation.clone())
        .await
        .unwrap()
        .remove(0);
    assert!(worker.secret.is_none());
    assert!(worker.channel.credential_configured);
    let rotated = json!({"version":1,"creds":{"identity":"rotated"},"keys":{}}).to_string();
    assert!(
        store
            .update_personal_channel_auth(id, worker.generation, 1, Some(rotated.clone()))
            .await
            .unwrap()
    );
    let current = store
        .channel_workers(deployment, installation.clone())
        .await
        .unwrap()
        .remove(0);
    assert_eq!(current.generation, worker.generation);
    assert_eq!(current.channel.revision, 1);
    assert!(
        !serde_json::to_string(&current.channel)
            .unwrap()
            .contains("rotated")
    );
    store.shutdown().await.unwrap();
    let store = ConfigurationStore::for_root(owner).await.unwrap();
    assert_eq!(
        store
            .personal_channel_auth(id, worker.generation, 1)
            .await
            .unwrap(),
        Some(rotated)
    );
    input.expected_revision = 1;
    input.enabled = false;
    input.credential = CredentialAction::Keep;
    assert_eq!(
        store
            .save_channel(deployment, input.clone(), None)
            .await
            .unwrap(),
        Updated::Applied { revision: 2 }
    );
    assert!(
        !store
            .update_personal_channel_auth(id, worker.generation, 1, Some(auth.clone()))
            .await
            .unwrap()
    );
    assert!(
        store
            .wechat_enrollment_target(deployment, id, 2)
            .await
            .unwrap()
            .is_some()
    );
    input.expected_revision = 2;
    input.enabled = true;
    assert_eq!(
        store.save_channel(deployment, input, None).await.unwrap(),
        Updated::Applied { revision: 3 }
    );
    assert!(
        store
            .wechat_enrollment_target(deployment, id, 3)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .update_personal_channel_auth(id, worker.generation, 3, None)
            .await
            .unwrap()
    );
    assert!(
        !store
            .update_personal_channel_auth(id, worker.generation, 3, Some(auth.clone()))
            .await
            .unwrap()
    );
    assert!(!store.channels(deployment).await.unwrap()[0].credential_configured);
    assert_eq!(
        store
            .remove_channel(
                deployment,
                Remove {
                    id,
                    expected_revision: 3
                }
            )
            .await
            .unwrap(),
        Updated::Applied { revision: 4 }
    );
    assert!(
        !store
            .update_personal_channel_auth(id, worker.generation, 3, Some(auth))
            .await
            .unwrap()
    );
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn personal_auth_reenrollment_fences_old_generation() {
    let directory = tempfile::tempdir().unwrap();
    let store = ConfigurationStore::for_root(root(directory.path()))
        .await
        .unwrap();
    let deployment = Uuid::new_v4();
    let installation = InstanceId(vec![Uuid::new_v4()]);
    let id = Uuid::new_v4();
    let mut input = save(id, &installation);
    input.provider = "whatsapp_personal".into();
    let auth = json!({"version":1,"creds":{},"keys":{}}).to_string();
    store
        .save_channel(deployment, input.clone(), Some(auth.clone()))
        .await
        .unwrap();
    let old = store
        .channel_workers(deployment, installation.clone())
        .await
        .unwrap()
        .remove(0);
    input.expected_revision = 1;
    store
        .save_channel(deployment, input, Some(auth.clone()))
        .await
        .unwrap();
    let current = store
        .channel_workers(deployment, installation)
        .await
        .unwrap()
        .remove(0);
    assert_ne!(old.generation, current.generation);
    assert!(
        !store
            .update_personal_channel_auth(id, old.generation, 2, Some(auth.clone()))
            .await
            .unwrap()
    );
    assert!(
        store
            .update_personal_channel_auth(id, current.generation, 2, Some(auth))
            .await
            .unwrap()
    );
    assert!(
        store
            .update_personal_channel_auth(id, current.generation, 2, Some("{}".into()))
            .await
            .is_err()
    );
    store.shutdown().await.unwrap();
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
async fn unapproved_message_replay_stays_consumed_after_approval_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let owner = root(directory.path());
    let store = ConfigurationStore::for_root(owner.clone()).await.unwrap();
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
    for message in ["pair-r3", "pending-followup", "pair-r3"] {
        assert_eq!(
            store
                .channel_admit(
                    id,
                    worker.generation,
                    1,
                    incoming("chat", "sender", message)
                )
                .await
                .unwrap(),
            Admission::PairingRequired
        );
    }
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
                    expected_revision: 1,
                    conversation_id: "chat".into(),
                    sender_id: "sender".into(),
                    approved: true,
                }
            )
            .await
            .unwrap(),
        Updated::Applied { revision: 2 }
    );
    assert!(
        store
            .channel_pending(id, worker.generation)
            .await
            .unwrap()
            .is_none()
    );
    for message in ["pair-r3", "pending-followup"] {
        assert_eq!(
            store
                .channel_admit(
                    id,
                    worker.generation,
                    2,
                    incoming("chat", "sender", message)
                )
                .await
                .unwrap(),
            Admission::Duplicate
        );
    }
    store.shutdown().await.unwrap();
    let store = ConfigurationStore::for_root(owner).await.unwrap();
    assert_eq!(
        store
            .channel_admit(
                id,
                worker.generation,
                2,
                incoming("chat", "sender", "pair-r3")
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
            .channel_admit(
                id,
                worker.generation,
                2,
                incoming("chat", "sender", "fresh-after-approval")
            )
            .await
            .unwrap(),
        Admission::Accepted
    );
    assert_eq!(
        store
            .channel_pending(id, worker.generation)
            .await
            .unwrap()
            .unwrap()
            .text,
        "synthetic question"
    );
    store.shutdown().await.unwrap();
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
    assert!(
        store.channels(deployment).await.unwrap()[0]
            .pairings
            .iter()
            .all(|pairing| !pairing.reply_delivered)
    );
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
    let pairings = store.channels(deployment).await.unwrap().remove(0).pairings;
    assert!(pairings[0].reply_delivered);
    assert!(!pairings[1].reply_delivered);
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
        Admission::Duplicate
    );
    for conversation in ["chat-a", "chat-b"] {
        assert_eq!(
            store
                .channel_admit(
                    id,
                    worker.generation,
                    3,
                    incoming(conversation, "sender-a", "fresh-id")
                )
                .await
                .unwrap(),
            Admission::Accepted
        );
    }
    let public = serde_json::to_string(&store.channels(deployment).await.unwrap()).unwrap();
    assert!(public.contains("\"replyDelivered\":true"));
    assert!(
        !public.contains("synthetic-secret")
            && !public.contains("privateContext")
            && !public.contains("synthetic question")
    );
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
async fn delivery_proof_is_scoped_to_pairing_and_cleared_on_revocation_and_reenrollment() {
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
    for (conversation, sender) in [
        ("chat-a", "sender-a"),
        ("chat-b", "sender-a"),
        ("chat-a", "sender-b"),
    ] {
        let worker = store
            .channel_workers(deployment, installation.clone())
            .await
            .unwrap()
            .remove(0);
        approve(&store, deployment, &worker, conversation, sender).await;
    }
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
                4,
                incoming("chat-a", "sender-a", "first")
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
        .channel_progress(pending.sequence, 10, false)
        .await
        .unwrap();
    assert!(
        store.channels(deployment).await.unwrap()[0]
            .pairings
            .iter()
            .all(|pairing| !pairing.reply_delivered)
    );
    store
        .channel_delivered(pending.sequence, 11, json!({}))
        .await
        .unwrap();
    let pairings = store.channels(deployment).await.unwrap().remove(0).pairings;
    assert_eq!(
        pairings
            .iter()
            .map(|pairing| pairing.reply_delivered)
            .collect::<Vec<_>>(),
        vec![true, false, false]
    );
    for (revision, approved) in [(4, true), (5, false), (6, true)] {
        assert_eq!(
            store
                .pair_channel(
                    deployment,
                    Pair {
                        id,
                        expected_revision: revision,
                        conversation_id: "chat-a".into(),
                        sender_id: "sender-a".into(),
                        approved,
                    }
                )
                .await
                .unwrap(),
            Updated::Applied {
                revision: revision + 1
            }
        );
        assert_eq!(
            store.channels(deployment).await.unwrap()[0].pairings[0].reply_delivered,
            revision == 4
        );
    }
    store
        .channel_delivered(pending.sequence, 12, json!({}))
        .await
        .unwrap();
    assert!(!store.channels(deployment).await.unwrap()[0].pairings[0].reply_delivered);
    assert_eq!(
        store
            .channel_admit(
                id,
                worker.generation,
                7,
                incoming("chat-a", "sender-a", "second")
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
        .channel_delivered(pending.sequence, 20, json!({}))
        .await
        .unwrap();
    assert!(store.channels(deployment).await.unwrap()[0].pairings[0].reply_delivered);
    let mut replacement = save(id, &installation);
    replacement.expected_revision = 7;
    assert_eq!(
        store
            .save_channel(deployment, replacement, Some("replacement-secret".into()))
            .await
            .unwrap(),
        Updated::Applied { revision: 8 }
    );
    let worker = store
        .channel_workers(deployment, installation)
        .await
        .unwrap()
        .remove(0);
    approve(&store, deployment, &worker, "chat-a", "sender-a").await;
    store
        .channel_delivered(pending.sequence, 21, json!({}))
        .await
        .unwrap();
    assert!(!store.channels(deployment).await.unwrap()[0].pairings[0].reply_delivered);
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn legacy_pairing_upgrade_does_not_infer_delivery_from_finished_cursor() {
    let directory = tempfile::tempdir().unwrap();
    let owner = root(directory.path());
    let store = ConfigurationStore::for_root(owner.clone()).await.unwrap();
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
        .channel_workers(deployment, installation)
        .await
        .unwrap()
        .remove(0);
    approve(&store, deployment, &worker, "chat", "sender").await;
    assert_eq!(
        store
            .channel_admit(
                id,
                worker.generation,
                2,
                incoming("chat", "sender", "legacy")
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
        .channel_progress(pending.sequence, 100, true)
        .await
        .unwrap();
    store.shutdown().await.unwrap();
    let database_path = owner.canonical_path().join("configuration-rust.sqlite");
    tokio::task::spawn_blocking(move || {
        let connection = rusqlite::Connection::open(database_path).unwrap();
        connection.execute_batch("ALTER TABLE bot_channel_pairings DROP COLUMN denied; ALTER TABLE bot_channel_pairings DROP COLUMN reply_delivered; DELETE FROM _sqlx_migrations WHERE version>=8;").unwrap();
    }).await.unwrap();
    let store = ConfigurationStore::for_root(owner).await.unwrap();
    let pairing = store
        .channels(deployment)
        .await
        .unwrap()
        .remove(0)
        .pairings
        .remove(0);
    assert!(pairing.approved);
    assert_eq!(pairing.decision, PairingDecision::Approved);
    assert!(!pairing.reply_delivered);
    assert_eq!(
        store
            .channel_admit(id, worker.generation, 2, incoming("chat", "sender", "new"))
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
        .channel_delivered(pending.sequence, 101, json!({}))
        .await
        .unwrap();
    assert!(store.channels(deployment).await.unwrap()[0].pairings[0].reply_delivered);
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn pairing_decisions_survive_reopen_and_manual_revocation() {
    let directory = tempfile::tempdir().unwrap();
    let owner = root(directory.path());
    let store = ConfigurationStore::for_root(owner.clone()).await.unwrap();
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
        .channel_workers(deployment, installation)
        .await
        .unwrap()
        .remove(0);
    for sender in ["denied", "pending"] {
        assert_eq!(
            store
                .channel_admit(id, worker.generation, 1, incoming("chat", sender, "first"))
                .await
                .unwrap(),
            Admission::PairingRequired
        );
    }
    assert!(
        store.channels(deployment).await.unwrap()[0]
            .pairings
            .iter()
            .all(|pairing| pairing.decision == PairingDecision::Pending)
    );
    assert_eq!(
        store
            .pair_channel(
                deployment,
                Pair {
                    id,
                    expected_revision: 1,
                    conversation_id: "chat".into(),
                    sender_id: "denied".into(),
                    approved: false,
                }
            )
            .await
            .unwrap(),
        Updated::Applied { revision: 2 }
    );
    assert_eq!(
        store
            .pair_channel(
                deployment,
                Pair {
                    id,
                    expected_revision: 1,
                    conversation_id: "chat".into(),
                    sender_id: "pending".into(),
                    approved: false,
                }
            )
            .await
            .unwrap(),
        Updated::Conflict
    );
    store.shutdown().await.unwrap();
    let store = ConfigurationStore::for_root(owner.clone()).await.unwrap();
    assert_eq!(
        store
            .channel_admit(
                id,
                worker.generation,
                2,
                incoming("chat", "denied", "retry")
            )
            .await
            .unwrap(),
        Admission::PairingRequired
    );
    assert!(
        store
            .channel_pending(id, worker.generation)
            .await
            .unwrap()
            .is_none()
    );
    let channel = store.channels(deployment).await.unwrap().remove(0);
    assert_eq!(
        channel
            .pairings
            .iter()
            .map(|pairing| pairing.decision)
            .collect::<Vec<_>>(),
        vec![PairingDecision::Denied, PairingDecision::Pending]
    );
    let public = serde_json::to_value(&channel).unwrap();
    assert_eq!(public["pairings"][0]["decision"], "denied");
    assert_eq!(public["pairings"][1]["decision"], "pending");
    for (revision, approved) in [(2, true), (3, false)] {
        assert_eq!(
            store
                .pair_channel(
                    deployment,
                    Pair {
                        id,
                        expected_revision: revision,
                        conversation_id: "chat".into(),
                        sender_id: "denied".into(),
                        approved,
                    }
                )
                .await
                .unwrap(),
            Updated::Applied {
                revision: revision + 1
            }
        );
        if approved {
            assert_eq!(
                store
                    .channel_admit(
                        id,
                        worker.generation,
                        revision + 1,
                        incoming("chat", "denied", "approved")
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
                .channel_delivered(pending.sequence, 1, json!({}))
                .await
                .unwrap();
        }
        let pairing = store
            .channels(deployment)
            .await
            .unwrap()
            .remove(0)
            .pairings
            .remove(0);
        assert_eq!(
            pairing.decision,
            if approved {
                PairingDecision::Approved
            } else {
                PairingDecision::Denied
            }
        );
        assert_eq!(pairing.reply_delivered, approved);
    }
    assert!(
        store
            .channel_pending(id, worker.generation)
            .await
            .unwrap()
            .is_none()
    );
    store.shutdown().await.unwrap();
    let store = ConfigurationStore::for_root(owner).await.unwrap();
    assert_eq!(
        store.channels(deployment).await.unwrap()[0].pairings[0].decision,
        PairingDecision::Denied
    );
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn legacy_pairing_upgrade_preserves_approval_without_inventing_denials() {
    let directory = tempfile::tempdir().unwrap();
    let owner = root(directory.path());
    let store = ConfigurationStore::for_root(owner.clone()).await.unwrap();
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
        .channel_workers(deployment, installation)
        .await
        .unwrap()
        .remove(0);
    for sender in ["approved", "unapproved"] {
        store
            .channel_admit(id, worker.generation, 1, incoming("chat", sender, "first"))
            .await
            .unwrap();
    }
    store
        .pair_channel(
            deployment,
            Pair {
                id,
                expected_revision: 1,
                conversation_id: "chat".into(),
                sender_id: "approved".into(),
                approved: true,
            },
        )
        .await
        .unwrap();
    store.shutdown().await.unwrap();
    let database_path = owner.canonical_path().join("configuration-rust.sqlite");
    tokio::task::spawn_blocking(move || {
        let connection = rusqlite::Connection::open(database_path).unwrap();
        connection.execute_batch("ALTER TABLE bot_channel_pairings DROP COLUMN denied; DELETE FROM _sqlx_migrations WHERE version=9;").unwrap();
    }).await.unwrap();
    let store = ConfigurationStore::for_root(owner).await.unwrap();
    let channel = store.channels(deployment).await.unwrap().remove(0);
    assert_eq!(channel.revision, 2);
    assert_eq!(
        channel
            .pairings
            .iter()
            .map(|pairing| pairing.decision)
            .collect::<Vec<_>>(),
        vec![PairingDecision::Approved, PairingDecision::Pending]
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
