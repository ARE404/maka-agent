use std::{sync::Arc, time::Duration};

use maka_channels::{
    Secret, Worker,
    quick_onboarding::{Credentials, Provider},
};
use maka_config::{
    ConfigurationStore,
    channels::{Channel, CredentialAction, Save, Updated},
};
use maka_event_log::root::{RootNamespaces, RootOwner};
use maka_plugin_core::composition::InstanceId;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::{channels::valid_save_config, wechat_enrollment::Enrollment};

const APP_SECRET: &str = "synthetic-vault-only-app-secret";
const USER_ID: &str = "synthetic-scanning-user-not-an-approved-sender";

struct Case {
    provider: &'static str,
    quick_provider: Provider,
    draft: Value,
    config: Value,
    secret: Value,
}

fn cases() -> [Case; 5] {
    [
        Case {
            provider: "feishu",
            quick_provider: Provider::Feishu,
            draft: json!({"domain":"feishu"}),
            config: json!({"appId":"synthetic-app-id", "domain":"feishu"}),
            secret: json!({"appSecret":APP_SECRET}),
        },
        Case {
            provider: "feishu",
            quick_provider: Provider::Lark,
            draft: json!({"domain":"lark"}),
            config: json!({"appId":"synthetic-app-id", "domain":"lark"}),
            secret: json!({"appSecret":APP_SECRET}),
        },
        Case {
            provider: "wecom",
            quick_provider: Provider::Wecom,
            draft: json!({}),
            config: json!({"botId":"synthetic-app-id"}),
            secret: json!({"secret":APP_SECRET}),
        },
        Case {
            provider: "qq",
            quick_provider: Provider::Qq,
            draft: json!({"connectionMode":"gateway"}),
            config: json!({"appId":"synthetic-app-id", "connectionMode":"gateway"}),
            secret: json!({"appSecret":APP_SECRET}),
        },
        Case {
            provider: "dingtalk",
            quick_provider: Provider::Dingtalk,
            draft: json!({}),
            config: json!({"appId":"synthetic-app-id"}),
            secret: json!({"appSecret":APP_SECRET}),
        },
    ]
}

impl Case {
    fn credentials(&self) -> Credentials {
        Credentials {
            provider: self.quick_provider,
            app_id: "synthetic-app-id".into(),
            app_secret: Secret::new(APP_SECRET).unwrap(),
            user_id: Some(USER_ID.into()),
        }
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    root: Arc<RootOwner>,
    store: Arc<ConfigurationStore>,
    deployment: Uuid,
    installation: InstanceId,
    id: Uuid,
}

impl Fixture {
    async fn new() -> Self {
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
        let store = Arc::new(ConfigurationStore::for_root(root.clone()).await.unwrap());
        Self {
            _directory: directory,
            root,
            store,
            deployment: Uuid::new_v4(),
            installation: InstanceId(vec![Uuid::new_v4()]),
            id: Uuid::new_v4(),
        }
    }

    fn draft(&self, case: &Case) -> Save {
        Save {
            id: self.id,
            expected_revision: 0,
            installation_id: self.installation.clone(),
            provider: case.provider.into(),
            enabled: false,
            config: case.draft.clone(),
            credential: CredentialAction::Keep,
        }
    }

    async fn save(&self, input: Save, secret: Option<String>) -> u64 {
        assert!(
            valid_save_config(&input),
            "native settings must admit this save"
        );
        let expected = input.expected_revision + 1;
        assert_eq!(
            self.store
                .save_channel(self.deployment, input, secret)
                .await
                .unwrap(),
            Updated::Applied { revision: expected },
        );
        expected
    }

    async fn channel(&self) -> Channel {
        let mut channels = self.store.channels(self.deployment).await.unwrap();
        assert_eq!(channels.len(), 1);
        channels.remove(0)
    }

    async fn reopen(&mut self) {
        self.store.shutdown().await.unwrap();
        self.store = Arc::new(
            ConfigurationStore::for_root(self.root.clone())
                .await
                .unwrap(),
        );
    }

    async fn start(
        &self,
        enrollment: &Arc<Enrollment>,
        revision: u64,
        result: oneshot::Receiver<Credentials>,
    ) -> Result<Value, String> {
        let (channel, _) = self
            .store
            .wechat_enrollment_target(self.deployment, self.id, revision)
            .await
            .unwrap()
            .ok_or("channel_qr_conflict")?;
        enrollment.start_quick_fixture(
            self.store.clone(),
            self.deployment,
            channel,
            Duration::from_secs(30),
            async move { result.await.map_err(|_| maka_channels::Error::Cancelled) },
        )
    }
}

fn edit(channel: &Channel) -> Save {
    Save {
        id: channel.id,
        expected_revision: channel.revision,
        installation_id: channel.installation_id.clone(),
        provider: channel.provider.clone(),
        enabled: channel.enabled,
        config: channel.config.clone(),
        credential: CredentialAction::Keep,
    }
}

async fn terminal(enrollment: &Enrollment, started: &Value, expected: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = enrollment
                .status(started["enrollmentId"].as_str().unwrap())
                .await
                .unwrap();
            match status["state"].as_str().unwrap() {
                "loading" | "waiting" | "scanned" => tokio::task::yield_now().await,
                state => {
                    assert_eq!(state, expected, "unexpected enrollment result: {status}");
                    return status;
                }
            }
        }
    })
    .await
    .expect("synthetic enrollment did not finish")
}

#[tokio::test]
async fn enterprise_quick_onboarding_requires_saved_draft_and_explicit_enable_after_restart() {
    for case in cases() {
        let mut fixture = Fixture::new().await;
        let enrollment = Arc::new(Enrollment::default());
        let (_, unsaved) = oneshot::channel();
        assert_eq!(
            fixture.start(&enrollment, 0, unsaved).await.unwrap_err(),
            "channel_qr_conflict"
        );
        assert!(
            fixture
                .store
                .channels(fixture.deployment)
                .await
                .unwrap()
                .is_empty()
        );

        let draft = fixture.draft(&case);
        let mut premature_enable = draft.clone();
        premature_enable.enabled = true;
        assert!(!valid_save_config(&premature_enable));
        let revision = fixture.save(draft, None).await;
        let (_, stale) = oneshot::channel();
        assert_eq!(
            fixture.start(&enrollment, 0, stale).await.unwrap_err(),
            "channel_qr_conflict"
        );
        let (confirm, result) = oneshot::channel();
        let started = fixture.start(&enrollment, revision, result).await.unwrap();
        let pending = fixture.channel().await;
        assert!(!pending.enabled);
        assert!(!pending.credential_configured);
        assert_eq!(pending.config, case.draft);
        assert!(
            fixture
                .store
                .channel_workers(fixture.deployment, fixture.installation.clone())
                .await
                .unwrap()
                .is_empty()
        );

        assert!(confirm.send(case.credentials()).is_ok());
        let completed = terminal(&enrollment, &started, "confirmed").await;
        assert_eq!(completed["image"], Value::Null);
        enrollment.close().await.unwrap();
        fixture.reopen().await;
        let configured = fixture.channel().await;
        assert_eq!(configured.id, fixture.id);
        assert_eq!(configured.installation_id, fixture.installation);
        assert_eq!(configured.provider, case.provider);
        assert_eq!(configured.revision, revision + 1);
        assert_eq!(configured.config, case.config);
        assert!(configured.credential_configured);
        assert!(!configured.enabled);
        assert!(configured.pairings.is_empty());
        let public = format!(
            "{started}{completed}{}",
            serde_json::to_string(&configured).unwrap()
        );
        for private in [APP_SECRET, USER_ID] {
            assert!(!public.contains(private));
        }
        assert!(
            fixture
                .store
                .channel_workers(fixture.deployment, fixture.installation.clone())
                .await
                .unwrap()
                .is_empty()
        );

        let mut enable = edit(&configured);
        enable.enabled = true;
        let enabled_revision = fixture.save(enable, None).await;
        fixture.reopen().await;
        let workers = fixture
            .store
            .channel_workers(fixture.deployment, fixture.installation.clone())
            .await
            .unwrap();
        assert_eq!(workers.len(), 1);
        let worker = &workers[0];
        assert_eq!(worker.channel.revision, enabled_revision);
        assert_eq!(worker.channel.config, case.config);
        assert_eq!(
            serde_json::from_str::<Value>(worker.secret.as_ref().unwrap()).unwrap(),
            case.secret
        );
        Worker::open(
            case.provider,
            worker.channel.config.clone(),
            Secret::new(worker.secret.as_ref().unwrap()).unwrap(),
        )
        .unwrap();
        let (_, enabled) = oneshot::channel();
        assert_eq!(
            fixture
                .start(&enrollment, enabled_revision, enabled)
                .await
                .unwrap_err(),
            "channel_qr_conflict"
        );
        fixture.store.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn enterprise_quick_onboarding_late_confirmation_preserves_newer_config_and_vault_secret() {
    for case in cases() {
        let mut fixture = Fixture::new().await;
        let enrollment = Arc::new(Enrollment::default());
        let revision = fixture.save(fixture.draft(&case), None).await;
        let (confirm, result) = oneshot::channel();
        let started = fixture.start(&enrollment, revision, result).await.unwrap();
        let mut replacement = edit(&fixture.channel().await);
        replacement.config = case.config.clone();
        replacement.config[if case.provider == "wecom" {
            "botId"
        } else {
            "appId"
        }] = json!("newer-manual-app-id");
        replacement.enabled = true;
        replacement.credential = CredentialAction::Replace;
        let secret = if case.provider == "wecom" {
            json!({"secret":"newer-manual-vault-secret"})
        } else {
            json!({"appSecret":"newer-manual-vault-secret"})
        };
        fixture.save(replacement, Some(secret.to_string())).await;
        let newer = fixture.channel().await;
        assert!(confirm.send(case.credentials()).is_ok());
        let completed = terminal(&enrollment, &started, "conflict").await;
        assert_eq!(completed["image"], Value::Null);
        enrollment.close().await.unwrap();
        fixture.reopen().await;
        assert_eq!(fixture.channel().await, newer);
        let workers = fixture
            .store
            .channel_workers(fixture.deployment, fixture.installation.clone())
            .await
            .unwrap();
        assert_eq!(workers.len(), 1);
        assert_eq!(
            serde_json::from_str::<Value>(workers[0].secret.as_ref().unwrap()).unwrap(),
            secret
        );
        fixture.store.shutdown().await.unwrap();
    }
}
