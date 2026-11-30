use std::future::Future;

use maka_channels::probe::Outcome;
use maka_config::{ConfigurationStore, channels::ProbeTarget};
use maka_event_log::RootStore;
use maka_host_runtime::application::Context;
use maka_plugin_core::deployment::DeploymentRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "SettingsChannelTestConnection")]
pub struct TestConnection {
    pub id: Uuid,
    pub expected_revision: u64,
}

#[derive(Debug, PartialEq, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[schemars(rename = "SettingsChannelConnectionTested")]
pub enum Tested {
    Tested {
        id: Uuid,
        revision: u64,
        outcome: Outcome,
    },
    Conflict,
    Rejected,
}

pub(crate) async fn test_connection(
    store: &ConfigurationStore,
    log: &RootStore,
    source: &DeploymentRef,
    input: Value,
    context: Context,
) -> Result<Value, String> {
    context.operation().ok_or("settings_mutation_required")?;
    let input: TestConnection =
        serde_json::from_value(input).map_err(|_| "settings_input_invalid")?;
    let installations = super::channels::installations(log, source).await?;
    let result = test_saved(
        store,
        source.deployment,
        input,
        &installations,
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
    .await?;
    super::connections::encode(result)
}

async fn test_saved<Probe, Probing>(
    store: &ConfigurationStore,
    deployment: Uuid,
    input: TestConnection,
    installations: &[super::channels::Installation],
    probe: Probe,
) -> Result<Tested, String>
where
    Probe: FnOnce(ProbeTarget) -> Probing,
    Probing: Future<Output = Outcome>,
{
    let Some(target) = store
        .channel_probe_target(deployment, input.id, input.expected_revision)
        .await
        .map_err(|_| "settings_store_unavailable")?
    else {
        return Ok(Tested::Conflict);
    };
    if !installations
        .iter()
        .any(|installation| installation.id == target.installation_id)
    {
        return Ok(Tested::Rejected);
    }
    let outcome = probe(target).await;
    if !store
        .channel_probe_is_current(deployment, input.id, input.expected_revision)
        .await
        .map_err(|_| "settings_store_unavailable")?
    {
        return Ok(Tested::Conflict);
    }
    Ok(Tested::Tested {
        id: input.id,
        revision: input.expected_revision,
        outcome,
    })
}

#[cfg(test)]
mod tests;
