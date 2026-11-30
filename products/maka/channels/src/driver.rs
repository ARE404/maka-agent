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

use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::{
    CancellationToken, Delivery, Error, IncomingMessage, ReplyTarget, Result, Secret, SentMessage,
    TextSender,
};

pub mod probe;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Field {
    key: &'static str,
    label: &'static str,
    required: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Provider {
    id: &'static str,
    label: &'static str,
    config_fields: &'static [Field],
    secret_fields: &'static [Field],
}

const fn field(key: &'static str, label: &'static str, required: bool) -> Field {
    Field {
        key,
        label,
        required,
    }
}

const PROVIDERS: &[Provider] = &[
    Provider {
        id: "whatsapp_personal",
        label: "WhatsApp (personal linked device)",
        config_fields: &[field("accountId", "Linked account ID", false)],
        secret_fields: &[],
    },
    Provider {
        id: "telegram",
        label: "Telegram",
        config_fields: &[],
        secret_fields: &[field("token", "Bot token", true)],
    },
    Provider {
        id: "discord",
        label: "Discord",
        config_fields: &[],
        secret_fields: &[field("token", "Bot token", true)],
    },
    Provider {
        id: "qq",
        label: "QQ",
        config_fields: &[
            field("appId", "App ID", true),
            field(
                "webhookBind",
                "Loopback address (required for webhook)",
                false,
            ),
            field(
                "connectionMode",
                "Connection mode (webhook or gateway)",
                false,
            ),
            field("intents", "Gateway intents (decimal integer)", false),
        ],
        secret_fields: &[field("appSecret", "App secret", true)],
    },
    Provider {
        id: "wechat",
        label: "WeChat (official iLink)",
        config_fields: &[field("accountId", "iLink bot account ID", false)],
        secret_fields: &[
            field("token", "Bot token", true),
            field("baseUrl", "Official iLink session base URL", false),
        ],
    },
    Provider {
        id: "wechat_bridge",
        label: "WeChat (optional loopback bridge)",
        config_fields: &[field("baseUrl", "Loopback bridge URL", true)],
        secret_fields: &[field("bearer", "Bridge bearer token", false)],
    },
    Provider {
        id: "dingtalk",
        label: "DingTalk",
        config_fields: &[field("appId", "App ID", true)],
        secret_fields: &[field("appSecret", "App secret", true)],
    },
    Provider {
        id: "wecom",
        label: "WeCom",
        config_fields: &[field("botId", "Bot ID", true)],
        secret_fields: &[field("secret", "Bot secret", true)],
    },
    Provider {
        id: "slack",
        label: "Slack",
        config_fields: &[],
        secret_fields: &[
            field("botToken", "Bot token", true),
            field("appToken", "Socket Mode app token", true),
        ],
    },
    Provider {
        id: "feishu",
        label: "Feishu / Lark",
        config_fields: &[
            field("appId", "App ID", true),
            field("domain", "Domain (feishu or lark)", false),
        ],
        secret_fields: &[field("appSecret", "App secret", true)],
    },
    Provider {
        id: "whatsapp",
        label: "WhatsApp Business Cloud",
        config_fields: &[
            field("phoneNumberId", "Phone number ID", true),
            field("businessAccountId", "Business account ID", true),
            field("apiVersion", "Graph API version", true),
            field("webhookBind", "Loopback webhook address", true),
        ],
        secret_fields: &[
            field("accessToken", "Access token", true),
            field("appSecret", "App secret", true),
            field("verifyToken", "Webhook verification token", true),
        ],
    },
];

pub fn providers() -> Value {
    serde_json::to_value(PROVIDERS).expect("static provider registry is serializable")
}

fn provider(id: &str) -> Result<&'static Provider> {
    PROVIDERS
        .iter()
        .find(|provider| provider.id == id)
        .ok_or(Error::Invalid("unknown channel provider"))
}

fn validate_fields<'a>(value: &'a Value, fields: &[Field]) -> Result<&'a Map<String, Value>> {
    let object = value
        .as_object()
        .ok_or(Error::Invalid("channel fields must be an object"))?;
    for (key, value) in object {
        if !fields.iter().any(|field| field.key == key) {
            return Err(Error::Invalid("unknown channel field"));
        }
        let value = value
            .as_str()
            .ok_or(Error::Invalid("channel fields must be strings"))?;
        if value.trim().is_empty() || value.len() > 8192 || value.chars().any(char::is_control) {
            return Err(Error::Invalid("invalid channel field value"));
        }
    }
    if fields
        .iter()
        .any(|field| field.required && !object.contains_key(field.key))
    {
        return Err(Error::Invalid("required channel field missing"));
    }
    Ok(object)
}

fn string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or(Error::Invalid("required channel field missing"))
}

fn secret(object: &Map<String, Value>, key: &str) -> Result<Secret> {
    Secret::new(string(object, key)?)
}

fn webhook_address(object: &Map<String, Value>) -> Result<SocketAddr> {
    let address: SocketAddr = string(object, "webhookBind")?
        .parse()
        .map_err(|_| Error::Invalid("invalid webhook bind address"))?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(Error::Invalid(
            "webhook bind must use a loopback IP and nonzero port",
        ));
    }
    Ok(address)
}

enum QqConnection {
    Webhook(SocketAddr),
    Gateway(u64),
}

fn qq_connection(config: &Map<String, Value>) -> Result<QqConnection> {
    match config.get("connectionMode").and_then(Value::as_str) {
        None | Some("webhook") => {
            if config.contains_key("intents") {
                return Err(Error::Invalid("QQ intents require gateway mode"));
            }
            Ok(QqConnection::Webhook(webhook_address(config)?))
        }
        Some("gateway") => {
            if config.contains_key("webhookBind") {
                return Err(Error::Invalid("QQ gateway does not bind a webhook"));
            }
            let intents = config
                .get("intents")
                .map(|value| {
                    value
                        .as_str()
                        .and_then(|value| value.parse::<u64>().ok())
                        .filter(|intents| *intents > 0)
                        .ok_or(Error::Invalid(
                            "QQ intents must be a positive decimal integer",
                        ))
                })
                .transpose()?
                .unwrap_or(crate::qq_gateway::MESSAGE_INTENTS);
            Ok(QqConnection::Gateway(intents))
        }
        Some(_) => Err(Error::Invalid(
            "QQ connection mode must be webhook or gateway",
        )),
    }
}

pub fn validate_config(id: &str, config: &Value) -> Result<()> {
    let object = validate_fields(config, provider(id)?.config_fields)?;
    match id {
        "qq" => {
            qq_connection(object)?;
        }
        "whatsapp" => {
            webhook_address(object)?;
        }
        "wechat_bridge" => {
            crate::wechat_bridge::WechatBridge::new(string(object, "baseUrl")?, None)?;
        }
        "feishu"
            if object
                .get("domain")
                .is_some_and(|value| value != "feishu" && value != "lark") =>
        {
            return Err(Error::Invalid("domain must be feishu or lark"));
        }
        _ => {}
    }
    if id == "whatsapp" {
        let version = string(object, "apiVersion")?;
        let major = version
            .strip_prefix('v')
            .and_then(|version| version.strip_suffix(".0"));
        if major.is_none_or(|major| {
            major.is_empty() || !major.bytes().all(|byte| byte.is_ascii_digit())
        }) {
            return Err(Error::Invalid("Graph API version must have the form vNN.0"));
        }
        for key in ["phoneNumberId", "businessAccountId"] {
            if !string(object, key)?
                .bytes()
                .all(|byte| byte.is_ascii_digit())
            {
                return Err(Error::Invalid("WhatsApp account IDs must be numeric"));
            }
        }
    }
    Ok(())
}

fn credential_fields(id: &str, credentials: &Secret) -> Result<Map<String, Value>> {
    let value: Value = serde_json::from_str(credentials.expose())
        .map_err(|_| Error::Invalid("credentials must be a JSON object"))?;
    validate_fields(&value, provider(id)?.secret_fields)?;
    let Value::Object(object) = value else {
        unreachable!()
    };
    Ok(object)
}

fn credential_object(id: &str, credentials: &Secret) -> Result<Map<String, Value>> {
    let object = credential_fields(id, credentials)?;
    if id == "wechat"
        && let Some(base) = object.get("baseUrl").and_then(Value::as_str)
    {
        official_ilink_endpoint(base)?;
    }
    Ok(object)
}

fn official_ilink_endpoint(base: &str) -> Result<crate::Endpoint> {
    let endpoint = crate::Endpoint::new(base)?;
    let url =
        url::Url::parse(endpoint.as_str()).map_err(|_| Error::Invalid("invalid iLink URL"))?;
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url
            .host_str()
            .is_some_and(|host| host == "weixin.qq.com" || host.ends_with(".weixin.qq.com"))
    {
        return Err(Error::Invalid(
            "iLink session requires an official HTTPS base URL",
        ));
    }
    Ok(endpoint)
}

pub fn validate_credentials(id: &str, credentials: &Secret) -> Result<()> {
    if id == "whatsapp_personal" {
        return crate::whatsapp_personal::validate_auth(&serde_json::from_str(
            credentials.expose(),
        )?);
    }
    credential_object(id, credentials).map(|_| ())
}

#[derive(Clone)]
pub struct Worker {
    inner: Arc<Backend>,
    receiving: Arc<AtomicBool>,
}

enum Backend {
    WhatsAppPersonal(crate::whatsapp_personal::WhatsAppPersonal),
    Telegram(crate::telegram::Telegram),
    Wechat(crate::wechat::Wechat),
    WechatBridge(crate::wechat_bridge::WechatBridge),
    Qq {
        sender: Mutex<crate::qq::Qq>,
        webhook: crate::qq::Webhook,
        bind: SocketAddr,
    },
    QqGateway {
        receiver: Mutex<crate::qq_gateway::QqGateway>,
        sender: Arc<Mutex<crate::qq::Qq>>,
    },
    Discord {
        receiver: Mutex<crate::discord::Discord>,
        sender: crate::discord::DiscordSender,
    },
    Dingtalk {
        receiver: crate::dingtalk::DingTalk,
        sender: Mutex<crate::dingtalk::DingTalk>,
    },
    Wecom(crate::wecom::WeCom),
    Slack(crate::slack::Slack),
    Feishu {
        receiver: crate::feishu::Feishu,
        sender: Mutex<crate::feishu::Feishu>,
    },
    WhatsApp {
        adapter: crate::whatsapp::WhatsApp,
        bind: SocketAddr,
    },
}

impl Worker {
    pub fn open_personal(
        config: &Value,
        store: Arc<dyn crate::whatsapp_personal::SessionStore>,
    ) -> Result<Self> {
        validate_config("whatsapp_personal", config)?;
        let account_id = config
            .get("accountId")
            .and_then(Value::as_str)
            .filter(|value| crate::whatsapp_personal::valid_id(value))
            .ok_or(Error::AuthenticationExpired)?
            .to_owned();
        Ok(Self {
            inner: Arc::new(Backend::WhatsAppPersonal(
                crate::whatsapp_personal::WhatsAppPersonal::new(account_id, store),
            )),
            receiving: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn open(id: &str, config: Value, credentials: Secret) -> Result<Self> {
        validate_config(id, &config)?;
        let credentials = credential_object(id, &credentials)?;
        let config = config
            .as_object()
            .ok_or(Error::Invalid("config must be an object"))?;
        let inner = match id {
            "telegram" => Backend::Telegram(crate::telegram::Telegram::new(secret(
                &credentials,
                "token",
            )?)?),
            "wechat" => Backend::Wechat(match credentials.get("baseUrl").and_then(Value::as_str) {
                Some(base) => crate::wechat::Wechat::with_endpoint(
                    secret(&credentials, "token")?,
                    official_ilink_endpoint(base)?,
                )?,
                None => crate::wechat::Wechat::new(secret(&credentials, "token")?)?,
            }),
            "wechat_bridge" => Backend::WechatBridge(crate::wechat_bridge::WechatBridge::new(
                string(config, "baseUrl")?,
                credentials
                    .get("bearer")
                    .and_then(Value::as_str)
                    .map(Secret::new)
                    .transpose()?,
            )?),
            "qq" => match qq_connection(config)? {
                QqConnection::Webhook(bind) => Backend::Qq {
                    sender: Mutex::new(crate::qq::Qq::new(
                        string(config, "appId")?,
                        secret(&credentials, "appSecret")?,
                    )?),
                    webhook: crate::qq::Webhook::new(
                        string(config, "appId")?,
                        &secret(&credentials, "appSecret")?,
                    )?,
                    bind,
                },
                QqConnection::Gateway(intents) => {
                    let receiver = crate::qq_gateway::QqGateway::new(
                        string(config, "appId")?,
                        secret(&credentials, "appSecret")?,
                        intents,
                    )?;
                    Backend::QqGateway {
                        sender: receiver.sender(),
                        receiver: Mutex::new(receiver),
                    }
                }
            },
            "discord" => {
                let receiver = crate::discord::Discord::new(
                    secret(&credentials, "token")?,
                    (1 << 0) | (1 << 9) | (1 << 12) | (1 << 15),
                )?;
                Backend::Discord {
                    sender: receiver.sender(),
                    receiver: Mutex::new(receiver),
                }
            }
            "dingtalk" => {
                let receiver = crate::dingtalk::DingTalk::new(
                    string(config, "appId")?.into(),
                    secret(&credentials, "appSecret")?,
                )?;
                Backend::Dingtalk {
                    sender: Mutex::new(receiver.clone()),
                    receiver,
                }
            }
            "wecom" => Backend::Wecom(crate::wecom::WeCom::new(
                string(config, "botId")?.into(),
                secret(&credentials, "secret")?,
            )?),
            "slack" => Backend::Slack(crate::slack::Slack::new(
                secret(&credentials, "botToken")?,
                secret(&credentials, "appToken")?,
            )?),
            "feishu" => {
                let receiver = crate::feishu::Feishu::new(
                    string(config, "appId")?.into(),
                    secret(&credentials, "appSecret")?,
                    match config.get("domain").and_then(Value::as_str) {
                        Some("lark") => crate::feishu::Domain::Lark,
                        _ => crate::feishu::Domain::Feishu,
                    },
                )?;
                Backend::Feishu {
                    sender: Mutex::new(receiver.clone()),
                    receiver,
                }
            }
            "whatsapp" => Backend::WhatsApp {
                adapter: crate::whatsapp::WhatsApp::new(
                    crate::whatsapp::Config {
                        phone_number_id: string(config, "phoneNumberId")?.into(),
                        business_account_id: string(config, "businessAccountId")?.into(),
                        api_version: string(config, "apiVersion")?.into(),
                    },
                    crate::whatsapp::Credentials {
                        access_token: secret(&credentials, "accessToken")?,
                        app_secret: secret(&credentials, "appSecret")?,
                        verify_token: secret(&credentials, "verifyToken")?,
                    },
                )?,
                bind: webhook_address(config)?,
            },
            _ => return Err(Error::Invalid("unknown channel provider")),
        };
        Ok(Self {
            inner: Arc::new(inner),
            receiving: Arc::new(AtomicBool::new(false)),
        })
    }

    pub async fn send_text(&self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        match self.inner.as_ref() {
            Backend::WhatsAppPersonal(adapter) => adapter.send_text(target, text).await,
            Backend::Telegram(adapter) => adapter.clone().send_text(target, text).await,
            Backend::Wechat(adapter) => adapter.clone().send_text(target, text).await,
            Backend::WechatBridge(adapter) => adapter.clone().send_text(target, text).await,
            Backend::Qq { sender, .. } => sender.lock().await.send_text(target, text).await,
            Backend::QqGateway { sender, .. } => sender.lock().await.send_text(target, text).await,
            Backend::Discord { sender, .. } => sender.clone().send_text(target, text).await,
            Backend::Dingtalk { sender, .. } => sender.lock().await.send_text(target, text).await,
            Backend::Wecom(adapter) => adapter.clone().send_text(target, text).await,
            Backend::Slack(adapter) => adapter.clone().send_text(target, text).await,
            Backend::Feishu { sender, .. } => sender.lock().await.send_text(target, text).await,
            Backend::WhatsApp { adapter, .. } => adapter.send_text(target, text).await,
        }
    }

    pub async fn run(
        &self,
        sender: mpsc::Sender<Delivery>,
        cancellation: CancellationToken,
    ) -> Result<()> {
        if self
            .receiving
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(Error::Invalid("channel worker is already receiving"));
        }
        let _lease = ReceiveLease(&self.receiving);
        if let Backend::WhatsAppPersonal(adapter) = self.inner.as_ref() {
            return adapter.run(sender, &cancellation).await;
        }
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Ok(()),
            result = self.receive_loop(sender, &cancellation) => result,
        }
    }

    async fn receive_loop(
        &self,
        sender: mpsc::Sender<Delivery>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut telegram_offset = None;
        let mut telegram_ready = false;
        let mut wechat_cursor = String::new();
        let mut bridge_cursor = crate::wechat_bridge::BridgeCursor::new(0);
        let mut retry = Duration::from_secs(1);
        loop {
            if sender.is_closed() {
                return Err(Error::Backpressure);
            }
            let started = tokio::time::Instant::now();
            let result = match self.inner.as_ref() {
                Backend::WhatsAppPersonal(_) => {
                    unreachable!("personal driver owns its child lifecycle")
                }
                Backend::Telegram(adapter) => {
                    async {
                        if !telegram_ready {
                            adapter.prepare_polling().await?;
                            telegram_ready = true;
                        }
                        let batch = adapter.poll(telegram_offset, cancel).await?;
                        admit_batch(&sender, batch.messages, cancel).await?;
                        telegram_offset = batch.next_cursor;
                        Ok(())
                    }
                    .await
                }
                Backend::Wechat(adapter) => {
                    async {
                        let batch = adapter.poll(&wechat_cursor, cancel).await?;
                        admit_batch(&sender, batch.messages, cancel).await?;
                        wechat_cursor = batch.next_cursor;
                        Ok(())
                    }
                    .await
                }
                Backend::WechatBridge(adapter) => {
                    adapter
                        .receive(&mut bridge_cursor, sender.clone(), cancel)
                        .await
                }
                Backend::Qq { webhook, bind, .. } => {
                    async {
                        let listener = tokio::net::TcpListener::bind(bind).await?;
                        webhook
                            .clone()
                            .serve(listener, sender.clone(), cancel.clone())
                            .await
                    }
                    .await
                }
                Backend::Discord { receiver, .. } => {
                    receiver.lock().await.run(sender.clone(), cancel).await
                }
                Backend::QqGateway { receiver, .. } => {
                    receiver.lock().await.run(sender.clone(), cancel).await
                }
                Backend::Dingtalk { receiver, .. } => {
                    receiver.receive(sender.clone(), cancel).await
                }
                Backend::Wecom(adapter) => adapter.receive(sender.clone(), cancel).await,
                Backend::Slack(adapter) => adapter.receive(sender.clone(), cancel).await,
                Backend::Feishu { receiver, .. } => receiver.receive(sender.clone(), cancel).await,
                Backend::WhatsApp { adapter, bind } => {
                    async {
                        let listener = tokio::net::TcpListener::bind(bind).await?;
                        adapter
                            .run_webhook(listener, sender.clone(), cancel.clone())
                            .await
                    }
                    .await
                }
            };
            if matches!(result, Ok(()))
                && matches!(
                    self.inner.as_ref(),
                    Backend::Telegram(_) | Backend::Wechat(_)
                )
            {
                retry = Duration::from_secs(1);
                continue;
            }
            if cancel.is_cancelled() {
                return Ok(());
            }
            let delay = match result {
                Err(error) if terminal(&error) => return Err(error),
                Err(Error::RateLimited { retry_after }) => retry_after.max(Duration::from_secs(1)),
                _ => retry,
            };
            tokio::time::sleep(delay).await;
            retry = if started.elapsed() >= Duration::from_secs(60) {
                Duration::from_secs(1)
            } else {
                (retry * 2).min(Duration::from_secs(30))
            };
        }
    }
}

struct ReceiveLease<'a>(&'a AtomicBool);

impl Drop for ReceiveLease<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn terminal(error: &Error) -> bool {
    matches!(
        error,
        Error::Invalid(_)
            | Error::AuthenticationExpired
            | Error::Signature
            | Error::Cancelled
            | Error::HttpStatus(401 | 403)
            | Error::GatewayClosed(4004 | 4010 | 4011 | 4012 | 4013 | 4014)
    )
}

async fn admit_batch(
    sender: &mpsc::Sender<Delivery>,
    messages: Vec<IncomingMessage>,
    cancel: &CancellationToken,
) -> Result<()> {
    for message in messages {
        let (ack, admitted) = oneshot::channel();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            result = sender.send(Delivery { message, ack }) => result.map_err(|_| Error::Backpressure)?,
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            result = admitted => if !matches!(result, Ok(true)) { return Err(Error::Backpressure); },
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(feature = "test-support")]
mod test_support;
