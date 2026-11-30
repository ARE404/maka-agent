use std::sync::Arc;

use maka_channels::probe::{Failure, Proof};
use maka_config::channels::{CredentialAction, Remove, Save, Updated};
use maka_event_log::root::{RootNamespaces, RootOwner};
use maka_plugin_core::composition::InstanceId;
use serde_json::json;

use super::*;

async fn fixture() -> (tempfile::TempDir, ConfigurationStore, Uuid, Save) {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(
        RootOwner::create(
            &directory.path().join("root"),
            &RootNamespaces {
                ownership: directory.path().join("owners"),
                control: directory.path().join("control"),
            },
        )
        .unwrap(),
    );
    let store = ConfigurationStore::for_root(owner).await.unwrap();
    let deployment = Uuid::new_v4();
    let input = Save {
        id: Uuid::new_v4(),
        expected_revision: 0,
        installation_id: InstanceId(vec![Uuid::new_v4()]),
        provider: "telegram".into(),
        enabled: false,
        config: json!({}),
        credential: CredentialAction::Replace,
    };
    assert_eq!(
        store
            .save_channel(
                deployment,
                input.clone(),
                Some("fixture-vault-secret".into())
            )
            .await
            .unwrap(),
        Updated::Applied { revision: 1 }
    );
    (directory, store, deployment, input)
}

fn selected(input: &Save) -> TestConnection {
    TestConnection {
        id: input.id,
        expected_revision: 1,
    }
}

fn installations(input: &Save) -> Vec<crate::channels::Installation> {
    vec![crate::channels::Installation {
        id: input.installation_id.clone(),
        name: "fixture bot".into(),
    }]
}

#[tokio::test]
async fn saved_probe_is_deployment_account_revision_scoped_and_secret_free() {
    let (_directory, store, deployment, input) = fixture().await;
    let allowed = installations(&input);
    let mut other = input.clone();
    other.id = Uuid::new_v4();
    store
        .save_channel(deployment, other, Some("other-account-secret".into()))
        .await
        .unwrap();
    for (deployment, selection) in [
        (Uuid::new_v4(), selected(&input)),
        (
            deployment,
            TestConnection {
                id: Uuid::new_v4(),
                expected_revision: 1,
            },
        ),
        (
            deployment,
            TestConnection {
                id: input.id,
                expected_revision: 0,
            },
        ),
        (
            deployment,
            TestConnection {
                id: input.id,
                expected_revision: u64::MAX,
            },
        ),
    ] {
        assert_eq!(
            test_saved(&store, deployment, selection, &allowed, |_| async {
                panic!("must not probe a stale or foreign account")
            })
            .await
            .unwrap(),
            Tested::Conflict
        );
    }
    assert_eq!(
        test_saved(&store, deployment, selected(&input), &[], |_| async {
            panic!("must not probe an unbound bot")
        })
        .await
        .unwrap(),
        Tested::Rejected
    );
    let before = serde_json::to_value(store.channels(deployment).await.unwrap()).unwrap();
    let tested = test_saved(
        &store,
        deployment,
        selected(&input),
        &allowed,
        |target| async move {
            assert_eq!(target.secret.as_deref(), Some("fixture-vault-secret"));
            assert_eq!(target.provider, "telegram");
            assert!(!target.enabled);
            Outcome::Verified {
                proof: Proof::TelegramBotIdentity,
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(&tested).unwrap(),
        json!({"kind":"tested","id":input.id,"revision":1,"outcome":{"kind":"verified","proof":"telegram_bot_identity"}})
    );
    assert!(!format!("{tested:?}").contains("fixture-vault-secret"));
    assert_eq!(
        serde_json::to_value(store.channels(deployment).await.unwrap()).unwrap(),
        before
    );
}

#[tokio::test]
async fn credential_rotation_or_removal_during_probe_discards_every_result() {
    for remove in [false, true] {
        let (_directory, store, deployment, mut input) = fixture().await;
        let result = test_saved(
            &store,
            deployment,
            selected(&input),
            &installations(&input),
            |_| async {
                if remove {
                    assert_eq!(
                        store
                            .remove_channel(
                                deployment,
                                Remove {
                                    id: input.id,
                                    expected_revision: 1
                                }
                            )
                            .await
                            .unwrap(),
                        Updated::Applied { revision: 2 }
                    );
                } else {
                    input.expected_revision = 1;
                    assert_eq!(
                        store
                            .save_channel(
                                deployment,
                                input.clone(),
                                Some("rotated-vault-secret".into())
                            )
                            .await
                            .unwrap(),
                        Updated::Applied { revision: 2 }
                    );
                }
                Outcome::Verified {
                    proof: Proof::TelegramBotIdentity,
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(result, Tested::Conflict);
    }
}

#[tokio::test]
async fn missing_credentials_are_explicit_and_request_cannot_override_saved_fields() {
    let (_directory, store, deployment, mut input) = fixture().await;
    input.expected_revision = 1;
    input.credential = CredentialAction::Delete;
    store
        .save_channel(deployment, input.clone(), None)
        .await
        .unwrap();
    let tested = test_saved(
        &store,
        deployment,
        TestConnection {
            id: input.id,
            expected_revision: 2,
        },
        &installations(&input),
        |target| async move {
            maka_channels::probe::test_connection(
                &target.provider,
                &target.config,
                target.secret.as_deref(),
                target.enabled,
            )
            .await
        },
    )
    .await
    .unwrap();
    assert_eq!(
        tested,
        Tested::Tested {
            id: input.id,
            revision: 2,
            outcome: Outcome::failed(Failure::CredentialsMissing)
        }
    );
    for extra in ["secret", "config", "provider", "deployment", "enabled"] {
        let mut request = json!({"id":input.id,"expectedRevision":2});
        request[extra] = json!("not-accepted");
        assert!(serde_json::from_value::<TestConnection>(request).is_err());
    }
}

#[test]
fn connection_test_contract_is_a_mutation_without_secret_resources() {
    let maka_plugin_core::contract::Interface::Service { methods } =
        crate::contract::contract().interface
    else {
        panic!("expected service");
    };
    let method = &methods["channelTestConnection"];
    assert_eq!(
        method.mode,
        maka_plugin_core::contract::MethodMode::Mutation
    );
    assert!(method.resources.is_empty());
}
