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
        || maka_channels::validate_config(&input.provider, &input.config).is_err()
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
