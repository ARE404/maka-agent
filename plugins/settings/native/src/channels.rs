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

use maka_config::{
    ConfigurationStore,
    channels::{Channel, CredentialAction, Save, Updated},
};
use maka_event_log::RootStore;
use maka_host_runtime::application::Context;
use maka_plugin_core::{
    composition::InstanceId, deployment::DeploymentRef, package::Implementation,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "SettingsChannelsRead")]
pub struct Read {}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "SettingsChannelInstallation")]
pub struct Installation {
    pub id: InstanceId,
    pub name: String,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "SettingsChannelsSnapshot")]
pub struct Snapshot {
    pub channels: Vec<Channel>,
    pub installations: Vec<Installation>,
    pub providers: Value,
}

pub(crate) async fn installations(
    log: &RootStore,
    source: &DeploymentRef,
) -> Result<Vec<Installation>, String> {
    let loaded = log
        .load_application(source.deployment)
        .await
        .map_err(|_| "settings_deployment_unavailable")?
        .ok_or("settings_deployment_unavailable")?;
    Ok(loaded.plan().instances().values().filter(|node| {
        !node.disabled && node.configuration.get("bot").and_then(Value::as_bool) == Some(true)
            && node.host_entry().is_some_and(|entry| matches!(&entry.implementation, Implementation::Native { implementation } if implementation == maka_agent_api::IMPLEMENTATION))
    }).map(|node| Installation { id: node.identity.clone(), name: node.path.join(" / ") }).collect())
}

pub(crate) async fn read(
    store: &ConfigurationStore,
    log: &RootStore,
    source: &DeploymentRef,
    input: Value,
) -> Result<Value, String> {
    let _: Read = serde_json::from_value(input).map_err(|_| "settings_input_invalid")?;
    super::connections::encode(Snapshot {
        channels: store
            .channels(source.deployment)
            .await
            .map_err(|_| "settings_store_unavailable")?,
        installations: installations(log, source).await?,
        providers: maka_channels::providers(),
    })
}

pub(crate) async fn save(
    store: &ConfigurationStore,
    log: &RootStore,
    source: &DeploymentRef,
    input: Value,
    context: Context,
) -> Result<Value, String> {
    context.operation().ok_or("settings_mutation_required")?;
    let input: Save = serde_json::from_value(input).map_err(|_| "settings_input_invalid")?;
    if input.provider == "whatsapp_personal"
        && matches!(input.credential, CredentialAction::Replace)
    {
        return super::connections::encode(Updated::Rejected);
    }
    if !installations(log, source)
        .await?
        .iter()
        .any(|installation| installation.id == input.installation_id)
        || !valid_save_config(&input)
    {
        return super::connections::encode(Updated::Rejected);
    }
    let credential = match (input.credential, context.attachments().get("secret")) {
        (CredentialAction::Keep | CredentialAction::Delete, None) => None,
        (CredentialAction::Replace, Some(resource))
            if resource.bytes() > 0 && resource.bytes() <= 65536 =>
        {
            let value = resource
                .read(0..resource.bytes())
                .and_then(|bytes| String::from_utf8(bytes).map_err(|_| "invalid_secret".into()))?;
            let Ok(secret) = maka_channels::Secret::new(value.clone()) else {
                return super::connections::encode(Updated::Rejected);
            };
            if maka_channels::validate_credentials(&input.provider, &secret).is_err() {
                return super::connections::encode(Updated::Rejected);
            }
            Some(value)
        }
        _ => return super::connections::encode(Updated::Rejected),
    };
    super::connections::encode(
        store
            .save_channel(source.deployment, input, credential)
            .await
            .map_err(|_| "settings_effect_unknown")?,
    )
}

pub(crate) fn valid_save_config(input: &Save) -> bool {
    maka_channels::validate_config(&input.provider, &input.config).is_ok()
        || (!input.enabled
            && !matches!(input.credential, CredentialAction::Replace)
            && pending_config(&input.provider, &input.config))
}

pub(crate) fn pending_config(provider: &str, config: &Value) -> bool {
    let Some(config) = config.as_object() else {
        return false;
    };
    match provider {
        "dingtalk" | "wecom" => config.is_empty(),
        "feishu" => {
            config.is_empty()
                || (config.len() == 1
                    && config
                        .get("domain")
                        .is_some_and(|domain| domain == "feishu" || domain == "lark"))
        }
        "qq" => {
            config.is_empty()
                || (config.len() == 1
                    && config
                        .get("connectionMode")
                        .is_some_and(|mode| mode == "gateway"))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn snapshot_projects_persisted_pairing_decisions() {
        use maka_config::channels::{Pairing, PairingDecision};
        let snapshot = Snapshot {
            channels: vec![Channel {
                id: Uuid::nil(),
                revision: 1,
                installation_id: InstanceId(vec![Uuid::nil()]),
                provider: "wechat".into(),
                enabled: true,
                config: json!({}),
                credential_configured: true,
                status: "running".into(),
                pairings: [
                    PairingDecision::Pending,
                    PairingDecision::Denied,
                    PairingDecision::Approved,
                ]
                .into_iter()
                .map(|decision| Pairing {
                    conversation_id: "chat".into(),
                    sender_id: format!("{decision:?}"),
                    approved: decision == PairingDecision::Approved,
                    reply_delivered: false,
                    decision,
                })
                .collect(),
            }],
            installations: Vec::new(),
            providers: json!([]),
        };
        let value = super::super::connections::encode(snapshot).unwrap();
        let pairings = value["channels"][0]["pairings"].as_array().unwrap();
        assert_eq!(
            pairings
                .iter()
                .map(|pairing| pairing["decision"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["pending", "denied", "approved"]
        );
        assert_eq!(
            pairings
                .iter()
                .map(|pairing| pairing["approved"].as_bool().unwrap())
                .collect::<Vec<_>>(),
            vec![false, false, true]
        );
    }
    #[test]
    fn pending_registration_requires_disabled_supported_config_without_new_secret() {
        for (provider, config) in [
            ("dingtalk", json!({})),
            ("wecom", json!({})),
            ("qq", json!({})),
            ("qq", json!({"connectionMode":"gateway"})),
            ("feishu", json!({})),
            ("feishu", json!({"domain":"feishu"})),
            ("feishu", json!({"domain":"lark"})),
        ] {
            let mut input = Save {
                id: Uuid::new_v4(),
                expected_revision: 0,
                installation_id: InstanceId(vec![Uuid::new_v4()]),
                provider: provider.into(),
                enabled: false,
                config,
                credential: CredentialAction::Keep,
            };
            assert!(valid_save_config(&input));
            input.enabled = true;
            assert!(!valid_save_config(&input));
            input.enabled = false;
            input.credential = CredentialAction::Replace;
            assert!(!valid_save_config(&input));
        }
        for (provider, config) in [
            ("unknown", json!({})),
            ("wecom", json!({"secret":"leak"})),
            ("feishu", json!({"domain":"other"})),
            ("qq", json!({"connectionMode":"webhook"})),
            (
                "qq",
                json!({"connectionMode":"gateway", "appSecret":"leak"}),
            ),
        ] {
            assert!(!pending_config(provider, &config));
        }
    }
}
