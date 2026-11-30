use super::*;

pub struct ProbeTarget {
    pub installation_id: InstanceId,
    pub provider: String,
    pub enabled: bool,
    pub config: Value,
    pub secret: Option<String>,
}

impl ConfigurationStore {
    pub async fn channel_probe_target(
        &self,
        deployment: Uuid,
        id: Uuid,
        expected_revision: u64,
    ) -> Result<Option<ProbeTarget>> {
        self.transaction(TransactionMode::Deferred, move |tx| {
            if revision(tx, deployment, id)? != Some(expected_revision) {
                return Ok(None);
            }
            let (installation, provider, enabled, config): (String, String, bool, String) = tx.query_row(
                "SELECT installation, provider, enabled, config FROM bot_channels WHERE id=? AND deployment=? AND deleted=0",
                params![id.to_string(), deployment.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            Ok(Some(ProbeTarget {
                installation_id: serde_json::from_str(&installation)?,
                provider,
                enabled,
                config: serde_json::from_str(&config)?,
                secret: secret(tx, id)?,
            }))
        }).await
    }

    pub async fn channel_probe_is_current(
        &self,
        deployment: Uuid,
        id: Uuid,
        expected_revision: u64,
    ) -> Result<bool> {
        self.transaction(TransactionMode::Deferred, move |tx| {
            Ok(revision(tx, deployment, id)? == Some(expected_revision))
        })
        .await
    }
}
