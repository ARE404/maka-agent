use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{credential_object, secret, string, validate_config};
use crate::{Error, Result, Secret};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "SettingsChannelConnectionProof")]
pub enum Proof {
    TelegramBotIdentity,
    SlackBotIdentity,
    DiscordBotIdentity,
    DingtalkAccessToken,
    FeishuTenantToken,
    QqAccessToken,
    WecomAuthenticatedSocket,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "SettingsChannelProbeUnsupported")]
pub enum Unsupported {
    ReceiverActive,
    NoSafeProbe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "SettingsChannelProbeFailure")]
pub enum Failure {
    CredentialsMissing,
    InvalidConfiguration,
    AuthenticationRejected,
    ProviderRejected,
    RateLimited,
    Transport,
    Timeout,
    InvalidResponse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[schemars(rename = "SettingsChannelProbeOutcome")]
pub enum Outcome {
    Verified { proof: Proof },
    Unsupported { reason: Unsupported },
    Failed { reason: Failure },
}

impl Outcome {
    pub fn failed(reason: Failure) -> Self {
        Self::Failed { reason }
    }

    fn from_result(result: Result<Proof>) -> Self {
        let reason = match result {
            Ok(proof) => return Self::Verified { proof },
            Err(Error::ConnectionBusy) => {
                return Self::Unsupported {
                    reason: Unsupported::ReceiverActive,
                };
            }
            Err(Error::Invalid(_)) => Failure::InvalidConfiguration,
            Err(Error::AuthenticationExpired | Error::HttpStatus(401 | 403)) => {
                Failure::AuthenticationRejected
            }
            Err(Error::RateLimited { .. } | Error::HttpStatus(429)) => Failure::RateLimited,
            Err(Error::Api { .. } | Error::HttpStatus(_)) => Failure::ProviderRejected,
            Err(Error::HandshakeTimeout | Error::HeartbeatTimeout) => Failure::Timeout,
            Err(Error::Http(error)) if error.is_timeout() => Failure::Timeout,
            Err(
                Error::Http(_)
                | Error::WebSocket(_)
                | Error::Io(_)
                | Error::GatewayClosed(_)
                | Error::Cancelled,
            ) => Failure::Transport,
            Err(_) => Failure::InvalidResponse,
        };
        Self::failed(reason)
    }
}

pub async fn test_connection(
    provider: &str,
    config: &Value,
    credentials: Option<&str>,
    enabled: bool,
) -> Outcome {
    if matches!(
        provider,
        "wechat" | "wechat_bridge" | "whatsapp" | "whatsapp_personal"
    ) {
        return Outcome::Unsupported {
            reason: Unsupported::NoSafeProbe,
        };
    }
    if provider == "wecom" && enabled {
        return Outcome::Unsupported {
            reason: Unsupported::ReceiverActive,
        };
    }
    let Some(credentials) = credentials else {
        return Outcome::failed(Failure::CredentialsMissing);
    };
    bounded(run(provider, config, credentials)).await
}

async fn bounded(probe: impl std::future::Future<Output = Result<Proof>>) -> Outcome {
    match tokio::time::timeout(Duration::from_secs(20), probe).await {
        Ok(result) => Outcome::from_result(result),
        Err(_) => Outcome::failed(Failure::Timeout),
    }
}

async fn run(provider: &str, config: &Value, credentials: &str) -> Result<Proof> {
    validate_config(provider, config)?;
    let credentials = credential_object(provider, &Secret::new(credentials)?)?;
    let config = config
        .as_object()
        .ok_or(Error::Invalid("channel config must be an object"))?;
    match provider {
        "telegram" => {
            telegram(&crate::telegram::Telegram::new(secret(
                &credentials,
                "token",
            )?)?)
            .await
        }
        "slack" => {
            slack(&crate::slack::Slack::new(
                secret(&credentials, "botToken")?,
                secret(&credentials, "appToken")?,
            )?)
            .await
        }
        "discord" => {
            discord(
                &crate::discord::Discord::new(
                    secret(&credentials, "token")?,
                    crate::discord::MESSAGE_INTENTS,
                )?
                .sender(),
            )
            .await
        }
        "dingtalk" => {
            dingtalk(&mut crate::dingtalk::DingTalk::new(
                string(config, "appId")?.into(),
                secret(&credentials, "appSecret")?,
            )?)
            .await
        }
        "feishu" => {
            feishu(&mut crate::feishu::Feishu::new(
                string(config, "appId")?.into(),
                secret(&credentials, "appSecret")?,
                if config.get("domain").and_then(Value::as_str) == Some("lark") {
                    crate::feishu::Domain::Lark
                } else {
                    crate::feishu::Domain::Feishu
                },
            )?)
            .await
        }
        "qq" => {
            qq(&mut crate::qq::Qq::new(
                string(config, "appId")?,
                secret(&credentials, "appSecret")?,
            )?)
            .await
        }
        "wecom" => {
            wecom(&crate::wecom::WeCom::new(
                string(config, "botId")?.into(),
                secret(&credentials, "secret")?,
            )?)
            .await
        }
        _ => Err(Error::Invalid("unknown channel provider")),
    }
}

async fn telegram(adapter: &crate::telegram::Telegram) -> Result<Proof> {
    let identity = adapter.identity().await?;
    if identity["id"].as_u64().is_none_or(|id| id == 0) || identity["is_bot"] != true {
        return Err(Error::Protocol("invalid Telegram bot identity"));
    }
    Ok(Proof::TelegramBotIdentity)
}

async fn slack(adapter: &crate::slack::Slack) -> Result<Proof> {
    let identity = adapter.identity().await?;
    crate::required(&identity, "bot_id")?;
    crate::required(&identity, "team_id")?;
    Ok(Proof::SlackBotIdentity)
}

async fn discord(adapter: &crate::discord::DiscordSender) -> Result<Proof> {
    let identity = adapter.identity().await?;
    crate::required(&identity, "id")?;
    if identity["bot"] != true {
        return Err(Error::Protocol("invalid Discord bot identity"));
    }
    Ok(Proof::DiscordBotIdentity)
}

async fn dingtalk(adapter: &mut crate::dingtalk::DingTalk) -> Result<Proof> {
    adapter.verify_credentials().await?;
    Ok(Proof::DingtalkAccessToken)
}

async fn feishu(adapter: &mut crate::feishu::Feishu) -> Result<Proof> {
    adapter.verify_credentials().await?;
    Ok(Proof::FeishuTenantToken)
}

async fn qq(adapter: &mut crate::qq::Qq) -> Result<Proof> {
    adapter.verify_credentials().await?;
    Ok(Proof::QqAccessToken)
}

async fn wecom(adapter: &crate::wecom::WeCom) -> Result<Proof> {
    adapter.verify_credentials().await?;
    Ok(Proof::WecomAuthenticatedSocket)
}

#[cfg(test)]
mod tests;
