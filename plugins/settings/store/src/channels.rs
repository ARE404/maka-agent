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

use crate::{ConfigError, ConfigurationStore, Result, TransactionMode};
use maka_plugin_core::composition::InstanceId;
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

const VAULT_PACKAGE: &str = "maka.host.channels";
const PERSONAL_AUTH_LIMIT: usize = 8 * 1024 * 1024;

mod probe;
pub use probe::ProbeTarget;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "SettingsChannel")]
pub struct Channel {
    pub id: Uuid,
    pub revision: u64,
    pub installation_id: InstanceId,
    pub provider: String,
    pub enabled: bool,
    pub config: Value,
    pub credential_configured: bool,
    pub status: String,
    pub pairings: Vec<Pairing>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "SettingsChannelPairing")]
pub struct Pairing {
    pub conversation_id: String,
    pub sender_id: String,
    pub approved: bool,
    pub reply_delivered: bool,
    pub decision: PairingDecision,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "SettingsChannelPairingDecision")]
pub enum PairingDecision {
    Pending,
    Approved,
    Denied,
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "SettingsChannelSave")]
pub struct Save {
    pub id: Uuid,
    pub expected_revision: u64,
    pub installation_id: InstanceId,
    pub provider: String,
    pub enabled: bool,
    pub config: Value,
    pub credential: CredentialAction,
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "SettingsChannelCredentialAction")]
pub enum CredentialAction {
    Keep,
    Replace,
    Delete,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "SettingsChannelRemove")]
pub struct Remove {
    pub id: Uuid,
    pub expected_revision: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "SettingsChannelPair")]
pub struct Pair {
    pub id: Uuid,
    pub expected_revision: u64,
    pub conversation_id: String,
    pub sender_id: String,
    pub approved: bool,
}

#[derive(Debug, PartialEq, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[schemars(rename = "SettingsChannelUpdated")]
pub enum Updated {
    Applied { revision: u64 },
    Conflict,
    Rejected,
}

#[derive(Clone)]
pub struct WorkerConfig {
    pub channel: Channel,
    pub generation: Uuid,
    pub secret: Option<String>,
}

pub struct Incoming {
    pub conversation: String,
    pub sender: String,
    pub message: String,
    pub text: String,
    pub reply: Value,
}

#[derive(Debug, PartialEq)]
pub enum Admission {
    Accepted,
    Duplicate,
    PairingRequired,
    Backpressure,
    Revoked,
}

pub struct Pending {
    pub sequence: i64,
    pub conversation: String,
    pub sender: String,
    pub text: String,
    pub reply: Value,
    pub operation: Uuid,
    pub session: Option<String>,
    pub submitted: Option<(String, String)>,
    pub cursor: u64,
}

fn invalid() -> ConfigError {
    ConfigError::Invalid("invalid channel configuration".into())
}

fn identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

fn revision(tx: &Connection, deployment: Uuid, id: Uuid) -> Result<Option<u64>> {
    tx.query_row(
        "SELECT revision FROM bot_channels WHERE id = ? AND deployment = ? AND deleted = 0",
        params![id.to_string(), deployment.to_string()],
        |row| row.get::<_, i64>(0),
    )
    .optional()?
    .map(crate::database::unsigned)
    .transpose()
}

fn secret(tx: &Connection, id: Uuid) -> Result<Option<String>> {
    Ok(tx.query_row(
        "SELECT secret FROM plugin_credentials WHERE package_id = ? AND scope_id = ? AND key = 'credentials'",
        params![VAULT_PACKAGE, id.to_string()], |row| row.get::<_, Option<String>>(0),
    ).optional()?.flatten())
}

fn has_secret(tx: &Connection, id: Uuid) -> Result<bool> {
    Ok(tx.query_row("SELECT EXISTS(SELECT 1 FROM plugin_credentials WHERE package_id=? AND scope_id=? AND key='credentials' AND secret IS NOT NULL)", params![VAULT_PACKAGE, id.to_string()], |row| row.get(0))?)
}

fn read(tx: &Connection, deployment: Uuid) -> Result<Vec<Channel>> {
    let mut statement = tx.prepare_cached(
        "SELECT id, revision, installation, provider, enabled, config, status FROM bot_channels WHERE deployment = ? AND deleted = 0 ORDER BY id",
    )?;
    let rows = statement.query_map([deployment.to_string()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, bool>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
        ))
    })?;
    rows.map(|row| {
        let (id, revision, installation, provider, enabled, config, status) = row?;
        let id = Uuid::parse_str(&id).map_err(|_| invalid())?;
        let pairings = tx.prepare_cached(
            "SELECT conversation, sender, approved, reply_delivered, denied FROM bot_channel_pairings p JOIN bot_channels c ON c.id = p.channel AND c.generation = p.generation WHERE c.id = ? ORDER BY conversation, sender",
        )?.query_map([id.to_string()], |row| Ok(Pairing {
            conversation_id: row.get(0)?, sender_id: row.get(1)?, approved: row.get(2)?,
            reply_delivered: row.get(3)?,
            decision: if row.get::<_, bool>(2)? { PairingDecision::Approved }
                else if row.get::<_, bool>(4)? { PairingDecision::Denied }
                else { PairingDecision::Pending },
        }))?.collect::<std::result::Result<Vec<_>, _>>()?;
        let credential_configured: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM plugin_credentials WHERE package_id = ? AND scope_id = ? AND key = 'credentials' AND secret IS NOT NULL)",
            params![VAULT_PACKAGE, id.to_string()], |row| row.get(0),
        )?;
        Ok(Channel { id, revision: crate::database::unsigned(revision)?, installation_id: serde_json::from_str(&installation)?, provider, enabled,
            config: serde_json::from_str(&config)?, credential_configured, status, pairings })
    }).collect()
}

impl ConfigurationStore {
    pub async fn wechat_enrollment_target(
        &self,
        deployment: Uuid,
        id: Uuid,
        expected_revision: u64,
    ) -> Result<Option<(Channel, Option<String>)>> {
        self.transaction(TransactionMode::Deferred, move |tx| {
            let Some(channel) = read(tx, deployment)?.into_iter().find(|channel| {
                channel.id == id
                    && channel.revision == expected_revision
                    && matches!(
                        channel.provider.as_str(),
                        "wechat"
                            | "wechat_bridge"
                            | "whatsapp_personal"
                            | "feishu"
                            | "wecom"
                            | "qq"
                            | "dingtalk"
                    )
                    && (matches!(channel.provider.as_str(), "wechat" | "wechat_bridge")
                        || !channel.enabled)
            }) else {
                return Ok(None);
            };
            let bearer = if channel.provider == "wechat_bridge" {
                secret(tx, id)?
            } else {
                None
            };
            Ok(Some((channel, bearer)))
        })
        .await
    }

    pub async fn channels(&self, deployment: Uuid) -> Result<Vec<Channel>> {
        self.transaction(TransactionMode::Deferred, move |tx| read(tx, deployment))
            .await
    }

    pub async fn personal_channel_auth(
        &self,
        id: Uuid,
        generation: Uuid,
        expected_revision: u64,
    ) -> Result<Option<String>> {
        self.transaction(TransactionMode::Deferred, move |tx| {
            let live: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM bot_channels WHERE id=? AND generation=? AND revision=? AND provider='whatsapp_personal' AND enabled=1 AND deleted=0)", params![id.to_string(), generation.to_string(), expected_revision as i64], |row| row.get(0))?;
            if live { secret(tx, id) } else { Ok(None) }
        }).await
    }

    pub async fn update_personal_channel_auth(
        &self,
        id: Uuid,
        generation: Uuid,
        expected_revision: u64,
        auth: Option<String>,
    ) -> Result<bool> {
        if let Some(auth) = &auth {
            if auth.len() > PERSONAL_AUTH_LIMIT {
                return Err(invalid());
            }
            let value: Value = serde_json::from_str(auth)?;
            if value.get("version").and_then(Value::as_u64) != Some(1)
                || !value.get("creds").is_some_and(Value::is_object)
                || !value.get("keys").is_some_and(Value::is_object)
            {
                return Err(invalid());
            }
        }
        self.transaction(TransactionMode::Immediate, move |tx| {
            let live: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM bot_channels WHERE id=? AND generation=? AND revision=? AND provider='whatsapp_personal' AND enabled=1 AND deleted=0)", params![id.to_string(), generation.to_string(), expected_revision as i64], |row| row.get(0))?;
            if !live || !has_secret(tx, id)? { return Ok(false); }
            tx.execute("UPDATE plugin_credentials SET secret=?, revision=revision+1 WHERE package_id=? AND scope_id=? AND key='credentials'", params![auth, VAULT_PACKAGE, id.to_string()])?;
            crate::vault::advance(tx)?;
            Ok(true)
        }).await
    }

    pub async fn save_channel(
        &self,
        deployment: Uuid,
        input: Save,
        credential: Option<String>,
    ) -> Result<Updated> {
        if input.id.is_nil()
            || input.installation_id.validate().is_err()
            || !identifier(&input.provider)
            || !input.config.is_object()
            || serde_json::to_vec(&input.config)?.len() > 16384
            || !matches!(
                (input.credential, &credential),
                (CredentialAction::Keep | CredentialAction::Delete, None)
                    | (CredentialAction::Replace, Some(_))
            )
            || credential.as_ref().is_some_and(|value| {
                value.is_empty()
                    || value.len()
                        > if input.provider == "whatsapp_personal" {
                            PERSONAL_AUTH_LIMIT
                        } else {
                            65536
                        }
            })
        {
            return Ok(Updated::Rejected);
        }
        if input.provider == "whatsapp_personal"
            && let Some(credential) = &credential
        {
            let Ok(auth) = serde_json::from_str::<Value>(credential) else {
                return Ok(Updated::Rejected);
            };
            if auth.get("version").and_then(Value::as_u64) != Some(1)
                || !auth.get("creds").is_some_and(Value::is_object)
                || !auth.get("keys").is_some_and(Value::is_object)
            {
                return Ok(Updated::Rejected);
            }
        }
        self.transaction(TransactionMode::Immediate, move |tx| {
            let current = revision(tx, deployment, input.id)?;
            if current.unwrap_or(0) != input.expected_revision { return Ok(Updated::Conflict); }
            if current.is_none() && tx.query_row("SELECT EXISTS(SELECT 1 FROM bot_channels WHERE id = ?)", [input.id.to_string()], |row| row.get::<_, bool>(0))? {
                return Ok(Updated::Conflict);
            }
            let next = crate::catalog::next_revision(input.expected_revision)?;
            let installation = serde_json::to_string(&input.installation_id)?;
            let config = serde_json::to_string(&input.config)?;
            let previous: Option<(String, String, String)> = tx.query_row(
                "SELECT installation, provider, config FROM bot_channels WHERE id = ?", [input.id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).optional()?;
            let reset = previous.as_ref().is_none_or(|old| old != &(installation.clone(), input.provider.clone(), config.clone()))
                || !matches!(input.credential, CredentialAction::Keep);
            let generation = if reset { Uuid::new_v4().to_string() } else {
                tx.query_row("SELECT generation FROM bot_channels WHERE id = ?", [input.id.to_string()], |row| row.get(0))?
            };
            tx.execute("INSERT INTO bot_channels(id, deployment, installation, revision, generation, provider, enabled, config) VALUES(?,?,?,?,?,?,?,?)
                ON CONFLICT(id) DO UPDATE SET installation=excluded.installation, revision=excluded.revision, generation=excluded.generation, provider=excluded.provider, enabled=excluded.enabled, config=excluded.config, status='stopped'",
                params![input.id.to_string(), deployment.to_string(), installation, next as i64, generation, input.provider, input.enabled, config])?;
            if reset {
                tx.execute("DELETE FROM bot_channel_pairings WHERE channel=?", [input.id.to_string()])?;
                tx.execute("UPDATE bot_channel_inbox SET text='', reply='{}', finished=1 WHERE channel=? AND finished=0", [input.id.to_string()])?;
            }
            if !matches!(input.credential, CredentialAction::Keep) {
                tx.execute("INSERT INTO plugin_credentials(package_id, scope_id, key, revision, secret) VALUES(?,?,'credentials',1,?)
                    ON CONFLICT(package_id,scope_id,key) DO UPDATE SET revision=revision+1, secret=excluded.secret",
                    params![VAULT_PACKAGE, input.id.to_string(), credential])?;
                crate::vault::advance(tx)?;
            }
            Ok(Updated::Applied { revision: next })
        }).await
    }

    pub async fn remove_channel(&self, deployment: Uuid, input: Remove) -> Result<Updated> {
        self.transaction(TransactionMode::Immediate, move |tx| {
            if revision(tx, deployment, input.id)? != Some(input.expected_revision) { return Ok(Updated::Conflict); }
            let next = crate::catalog::next_revision(input.expected_revision)?;
            tx.execute("UPDATE bot_channels SET deleted=1, enabled=0, revision=?, status='stopped' WHERE id=?", params![next as i64, input.id.to_string()])?;
            tx.execute("DELETE FROM plugin_credentials WHERE package_id=? AND scope_id=? AND key='credentials'", params![VAULT_PACKAGE, input.id.to_string()])?;
            tx.execute("DELETE FROM bot_channel_pairings WHERE channel=?", [input.id.to_string()])?;
            tx.execute("UPDATE bot_channel_inbox SET text='', reply='{}', finished=1 WHERE channel=? AND finished=0", [input.id.to_string()])?;
            crate::vault::advance(tx)?;
            Ok(Updated::Applied { revision: next })
        }).await
    }

    pub async fn pair_channel(&self, deployment: Uuid, input: Pair) -> Result<Updated> {
        if !identifier(&input.conversation_id) || !identifier(&input.sender_id) {
            return Ok(Updated::Rejected);
        }
        self.transaction(TransactionMode::Immediate, move |tx| {
            if revision(tx, deployment, input.id)? != Some(input.expected_revision) { return Ok(Updated::Conflict); }
            let changed = tx.execute("UPDATE bot_channel_pairings SET reply_delivered=CASE WHEN approved=? THEN reply_delivered ELSE 0 END, approved=?, denied=? WHERE channel=? AND generation=(SELECT generation FROM bot_channels WHERE id=?) AND conversation=? AND sender=?",
                params![input.approved, input.approved, !input.approved, input.id.to_string(), input.id.to_string(), input.conversation_id, input.sender_id])?;
            if changed != 1 { return Ok(Updated::Rejected); }
            if !input.approved {
                tx.execute("UPDATE bot_channel_inbox SET finished=1, text='', reply='{}' WHERE channel=? AND conversation=? AND sender=? AND finished=0",
                    params![input.id.to_string(), input.conversation_id, input.sender_id])?;
            }
            let next = crate::catalog::next_revision(input.expected_revision)?;
            tx.execute("UPDATE bot_channels SET revision=? WHERE id=?", params![next as i64, input.id.to_string()])?;
            Ok(Updated::Applied { revision: next })
        }).await
    }

    pub async fn channel_workers(
        &self,
        deployment: Uuid,
        installation: InstanceId,
    ) -> Result<Vec<WorkerConfig>> {
        self.transaction(TransactionMode::Deferred, move |tx| {
            let mut statement = tx.prepare_cached("SELECT id, revision, generation, provider, config, status FROM bot_channels WHERE deployment=? AND installation=? AND enabled=1 AND deleted=0 ORDER BY id")?;
            let rows = statement.query_map(params![deployment.to_string(), serde_json::to_string(&installation)?], |row| Ok((
                row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?, row.get::<_, String>(4)?, row.get::<_, String>(5)?,
            )))?;
            rows.map(|row| {
                let (id, revision, generation, provider, config, status) = row?;
                let id = Uuid::parse_str(&id).map_err(|_| invalid())?;
                let credential_configured = has_secret(tx, id)?;
                let secret = if provider == "whatsapp_personal" { None } else { secret(tx, id)? };
                Ok(WorkerConfig {
                    channel: Channel { id, revision: crate::database::unsigned(revision)?, installation_id: installation.clone(), provider, enabled: true, config: serde_json::from_str(&config)?, credential_configured, status, pairings: Vec::new() },
                    secret, generation: Uuid::parse_str(&generation).map_err(|_| invalid())?,
                })
            }).collect()
        }).await
    }

    pub async fn channel_admit(
        &self,
        id: Uuid,
        generation: Uuid,
        expected_revision: u64,
        input: Incoming,
    ) -> Result<Admission> {
        if !identifier(&input.conversation)
            || !identifier(&input.sender)
            || !identifier(&input.message)
            || input.text.len() > 65536
            || input.text.trim().is_empty()
            || serde_json::to_vec(&input.reply)?.len() > 65536
        {
            return Err(invalid());
        }
        self.transaction(TransactionMode::Immediate, move |tx| {
            let live: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM bot_channels WHERE id=? AND generation=? AND revision=? AND enabled=1 AND deleted=0)", params![id.to_string(), generation.to_string(), expected_revision as i64], |row| row.get(0))?;
            if !live { return Ok(Admission::Revoked); }
            let approved: Option<bool> = tx.query_row("SELECT approved FROM bot_channel_pairings WHERE channel=? AND generation=? AND conversation=? AND sender=?",
                params![id.to_string(), generation.to_string(), input.conversation, input.sender], |row| row.get(0)).optional()?;
            if approved != Some(true) {
                tx.execute("INSERT OR IGNORE INTO bot_channel_pairings(channel,generation,conversation,sender,approved) SELECT ?,?,?,?,0 WHERE (SELECT COUNT(*) FROM bot_channel_pairings WHERE channel=?) < 1000",
                    params![id.to_string(), generation.to_string(), input.conversation, input.sender, id.to_string()])?;
                tx.execute("INSERT OR IGNORE INTO bot_channel_inbox(channel,generation,conversation,sender,provider_message,text,reply,operation,finished) VALUES(?,?,?,?,?,'','{}',?,1)",
                    params![id.to_string(), generation.to_string(), input.conversation, input.sender, input.message, Uuid::new_v4().to_string()])?;
                return Ok(Admission::PairingRequired);
            }
            let duplicate: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM bot_channel_inbox WHERE channel=? AND generation=? AND conversation=? AND sender=? AND provider_message=?)",
                params![id.to_string(), generation.to_string(), input.conversation, input.sender, input.message], |row| row.get(0))?;
            if duplicate { return Ok(Admission::Duplicate); }
            let pending: i64 = tx.query_row("SELECT COUNT(*) FROM (SELECT 1 FROM bot_channel_inbox WHERE channel=? AND generation=? AND finished=0 LIMIT 1024)",
                params![id.to_string(), generation.to_string()], |row| row.get(0))?;
            if pending == 1024 { return Ok(Admission::Backpressure); }
            tx.execute("INSERT INTO bot_channel_inbox(channel,generation,conversation,sender,provider_message,text,reply,operation) VALUES(?,?,?,?,?,?,?,?)",
                params![id.to_string(), generation.to_string(), input.conversation, input.sender, input.message, input.text, serde_json::to_string(&input.reply)?, Uuid::new_v4().to_string()])?;
            Ok(Admission::Accepted)
        }).await
    }

    pub async fn channel_pending(&self, id: Uuid, generation: Uuid) -> Result<Option<Pending>> {
        self.transaction(TransactionMode::Deferred, move |tx| {
            let row = tx.query_row("SELECT sequence, conversation, sender, text, reply, operation, session, message, cursor FROM bot_channel_inbox WHERE channel=? AND generation=? AND finished=0 ORDER BY sequence LIMIT 1",
                params![id.to_string(), generation.to_string()], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?, row.get::<_, String>(4)?, row.get::<_, String>(5)?, row.get::<_, Option<String>>(6)?, row.get::<_, Option<String>>(7)?, row.get::<_, i64>(8)?))).optional()?;
            row.map(|(sequence,conversation,sender,text,reply,operation,session,message,cursor)| Ok(Pending {
                sequence,conversation,sender,text,reply: serde_json::from_str(&reply)?, operation: Uuid::parse_str(&operation).map_err(|_| invalid())?, session: session.clone(), submitted: session.zip(message),cursor: crate::database::unsigned(cursor)?,
            })).transpose()
        }).await
    }

    pub async fn channel_authorized(
        &self,
        id: Uuid,
        generation: Uuid,
        expected_revision: u64,
        conversation: String,
        sender: String,
    ) -> Result<bool> {
        self.transaction(TransactionMode::Deferred, move |tx| Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_channels c JOIN bot_channel_pairings p ON p.channel=c.id AND p.generation=c.generation WHERE c.id=? AND c.generation=? AND c.revision=? AND c.enabled=1 AND c.deleted=0 AND p.conversation=? AND p.sender=? AND p.approved=1)",
            params![id.to_string(), generation.to_string(), expected_revision as i64, conversation, sender], |row| row.get(0),
        )?)).await
    }

    pub async fn channel_prepare(&self, sequence: i64, session: String, cursor: u64) -> Result<()> {
        let cursor = i64::try_from(cursor).map_err(|_| invalid())?;
        self.transaction(TransactionMode::Immediate, move |tx| {
            tx.execute("UPDATE bot_channel_inbox SET session=?,cursor=? WHERE sequence=? AND session IS NULL AND finished=0", params![session,cursor,sequence])?;
            Ok(())
        }).await
    }

    pub async fn channel_submitted(
        &self,
        sequence: i64,
        session: String,
        message: String,
        cursor: u64,
    ) -> Result<()> {
        let cursor = i64::try_from(cursor).map_err(|_| invalid())?;
        self.transaction(TransactionMode::Immediate, move |tx| {
            tx.execute("UPDATE bot_channel_inbox SET session=?,message=?,cursor=? WHERE sequence=? AND message IS NULL AND finished=0", params![session,message,cursor,sequence])?;
            Ok(())
        }).await
    }

    pub async fn channel_delivered(&self, sequence: i64, cursor: u64, reply: Value) -> Result<()> {
        let cursor = i64::try_from(cursor).map_err(|_| invalid())?;
        self.transaction(TransactionMode::Immediate, move |tx| {
            let changed = tx.execute("UPDATE bot_channel_inbox SET cursor=?,reply=? WHERE sequence=? AND cursor<? AND finished=0", params![cursor,reply.to_string(),sequence,cursor])?;
            if changed == 1 {
                tx.execute("UPDATE bot_channel_pairings SET reply_delivered=1 WHERE approved=1 AND (channel,generation,conversation,sender) IN (
                    SELECT inbox.channel,inbox.generation,inbox.conversation,inbox.sender FROM bot_channel_inbox inbox
                    JOIN bot_channels channel ON channel.id=inbox.channel AND channel.generation=inbox.generation
                    WHERE inbox.sequence=? AND channel.deleted=0 AND channel.enabled=1)", [sequence])?;
            }
            Ok(())
        }).await
    }

    pub async fn channel_progress(&self, sequence: i64, cursor: u64, finished: bool) -> Result<()> {
        let cursor = i64::try_from(cursor).map_err(|_| invalid())?;
        self.transaction(TransactionMode::Immediate, move |tx| {
            tx.execute("UPDATE bot_channel_inbox SET cursor=MAX(cursor,?),finished=MAX(finished,?),text=CASE WHEN ? THEN '' ELSE text END,reply=CASE WHEN ? THEN '{}' ELSE reply END WHERE sequence=?", params![cursor,finished,finished,finished,sequence])?;
            Ok(())
        }).await
    }

    pub async fn channel_status(
        &self,
        id: Uuid,
        generation: Uuid,
        status: &'static str,
    ) -> Result<()> {
        self.transaction(TransactionMode::Immediate, move |tx| {
            tx.execute(
                "UPDATE bot_channels SET status=? WHERE id=? AND generation=? AND status<>?",
                params![status, id.to_string(), generation.to_string(), status],
            )?;
            Ok(())
        })
        .await
    }
}
