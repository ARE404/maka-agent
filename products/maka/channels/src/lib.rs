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

#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

pub mod dingtalk;
pub mod discord;
pub mod driver;
pub mod feishu;
mod http;
pub mod qq;
pub mod qq_gateway;
pub mod qr_image;
pub mod quick_onboarding;
pub mod slack;
pub mod telegram;
pub mod wechat;
pub mod wechat_bridge;
pub mod wecom;
pub mod whatsapp;
pub mod whatsapp_personal;

use std::{fmt, future::Future, time::Duration};

pub use driver::{Worker, probe, providers, validate_config, validate_credentials};
pub use http::Endpoint;
pub use tokio_util::sync::CancellationToken;

/// A credential which is deliberately redacted by Debug. No adapter reads credentials from disk.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.trim().is_empty() || value.chars().any(char::is_control) {
            return Err(Error::Invalid("empty credential or control character"));
        }
        Ok(Self(value))
    }

    /// Explicit access for the host's credential vault; never log this value.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret([REDACTED])")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Qq,
    Wechat,
    Telegram,
    Discord,
    Dingtalk,
    Wecom,
    Slack,
    Feishu,
    WechatBridge,
    #[serde(rename = "whatsapp")]
    WhatsApp,
    #[serde(rename = "whatsapp_personal")]
    WhatsAppPersonal,
}

impl Platform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Qq => "qq",
            Self::Wechat => "wechat",
            Self::Telegram => "telegram",
            Self::Discord => "discord",
            Self::Dingtalk => "dingtalk",
            Self::Wecom => "wecom",
            Self::Slack => "slack",
            Self::Feishu => "feishu",
            Self::WechatBridge => "wechat_bridge",
            Self::WhatsApp => "whatsapp",
            Self::WhatsAppPersonal => "whatsapp_personal",
        }
    }
}

/// Protocol-specific routing and reply context. Keep this with the incoming message.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "platform", rename_all = "snake_case")]
pub enum ReplyTarget {
    #[serde(rename = "whatsapp_personal")]
    WhatsAppPersonal {
        chat_id: String,
        message_id: String,
    },
    Qq {
        conversation: qq::Conversation,
        message_id: String,
        message_sequence: u32,
    },
    Wechat {
        user_id: String,
        #[serde(with = "private_secret")]
        context_token: Secret,
    },
    Telegram {
        chat_id: i64,
        message_id: i64,
        thread_id: Option<i64>,
    },
    Discord {
        channel_id: String,
        message_id: String,
    },
    Dingtalk {
        conversation: dingtalk::Conversation,
    },
    Wecom {
        chat_id: String,
    },
    Slack {
        channel_id: String,
        thread_ts: String,
    },
    Feishu {
        chat_id: String,
        message_id: String,
    },
    WechatBridge {
        chat_id: String,
    },
    #[serde(rename = "whatsapp")]
    WhatsApp {
        phone_number_id: String,
        user_id: String,
        message_id: String,
    },
}

impl ReplyTarget {
    pub fn platform(&self) -> Platform {
        match self {
            Self::WhatsAppPersonal { .. } => Platform::WhatsAppPersonal,
            Self::Qq { .. } => Platform::Qq,
            Self::Wechat { .. } => Platform::Wechat,
            Self::Telegram { .. } => Platform::Telegram,
            Self::Discord { .. } => Platform::Discord,
            Self::Dingtalk { .. } => Platform::Dingtalk,
            Self::Wecom { .. } => Platform::Wecom,
            Self::Slack { .. } => Platform::Slack,
            Self::Feishu { .. } => Platform::Feishu,
            Self::WechatBridge { .. } => Platform::WechatBridge,
            Self::WhatsApp { .. } => Platform::WhatsApp,
        }
    }

    pub fn conversation_id(&self) -> String {
        match self {
            Self::WhatsAppPersonal { chat_id, .. } => chat_id.clone(),
            Self::Qq { conversation, .. } => match conversation {
                qq::Conversation::Channel(id) => format!("channel:{id}"),
                qq::Conversation::Direct(id) => format!("direct:{id}"),
                qq::Conversation::Group(id) => format!("group:{id}"),
                qq::Conversation::User(id) => format!("user:{id}"),
            },
            Self::Wechat { user_id, .. } => user_id.clone(),
            Self::Telegram { chat_id, .. } => chat_id.to_string(),
            Self::Discord { channel_id, .. } | Self::Slack { channel_id, .. } => channel_id.clone(),
            Self::Dingtalk { conversation } => match conversation {
                dingtalk::Conversation::Group { conversation_id }
                | dingtalk::Conversation::Direct {
                    conversation_id, ..
                } => conversation_id.clone(),
            },
            Self::Wecom { chat_id }
            | Self::Feishu { chat_id, .. }
            | Self::WechatBridge { chat_id } => chat_id.clone(),
            Self::WhatsApp {
                phone_number_id,
                user_id,
                ..
            } => format!("{phone_number_id}:{user_id}"),
        }
    }
}

/// Normalized input. Non-text content is reported, not downloaded or silently treated as text.
#[derive(Clone, Debug)]
pub struct IncomingMessage {
    pub platform: Platform,
    pub conversation_id: String,
    pub id: String,
    pub sender_id: String,
    pub text: String,
    pub has_attachments: bool,
    pub reply_target: ReplyTarget,
}

#[derive(Debug)]
pub struct Delivery {
    pub message: IncomingMessage,
    pub ack: tokio::sync::oneshot::Sender<bool>,
}

mod private_secret {
    use super::Secret;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        value: &Secret,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(value.expose())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Secret, D::Error> {
        Secret::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// The next checkpoint is committed by the host only after accepting the whole batch.
#[derive(Debug)]
pub struct PollBatch<Cursor> {
    pub messages: Vec<IncomingMessage>,
    pub next_cursor: Cursor,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SentMessage {
    /// Platform message ID, or iLink's client ID when no server ID is returned.
    pub id: String,
}

/// Common host-worker send interface. Receive APIs deliberately reflect each transport.
/// Sends are never retried automatically: a lost HTTP response may already have delivered text.
pub trait TextSender {
    fn send_text(
        &mut self,
        target: &ReplyTarget,
        text: &str,
    ) -> impl Future<Output = Result<SentMessage>> + Send;
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(thiserror::Error)]
pub enum Error {
    #[error("channel connection is already in use")]
    ConnectionBusy,
    #[error(
        "WhatsApp companion unavailable; install the optional companion dependencies and Node.js"
    )]
    CompanionUnavailable,
    #[error("channel session persistence failed or session was revoked")]
    SessionPersistence,
    #[error("invalid input: {0}")]
    Invalid(&'static str),
    #[error("invalid protocol response: {0}")]
    Protocol(&'static str),
    #[error("HTTP transport failure")]
    Http(#[source] reqwest::Error),
    #[error("HTTP status {0}")]
    HttpStatus(u16),
    #[error("invalid JSON")]
    Json(#[from] serde_json::Error),
    #[error("platform API failure (code {code})")]
    Api { code: i64 },
    #[error("rate limited; retry after {retry_after:?}")]
    RateLimited { retry_after: Duration },
    #[error("credential expired; login is required")]
    AuthenticationExpired,
    #[error("invalid webhook authentication")]
    Signature,
    #[error("request cancelled")]
    Cancelled,
    #[error("response exceeds size limit")]
    ResponseTooLarge,
    #[error("WebSocket transport failure")]
    WebSocket(#[source] tokio_tungstenite::tungstenite::Error),
    #[error("gateway closed with code {0}")]
    GatewayClosed(u16),
    #[error("gateway heartbeat was not acknowledged")]
    HeartbeatTimeout,
    #[error("gateway did not complete its handshake")]
    HandshakeTimeout,
    #[error("host message queue is full or closed; restart receive after draining it")]
    Backpressure,
    #[error("I/O failure")]
    Io(#[from] std::io::Error),
}

impl fmt::Debug for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

impl From<tokio_tungstenite::tungstenite::Error> for Error {
    fn from(error: tokio_tungstenite::tungstenite::Error) -> Self {
        use tokio_tungstenite::tungstenite::Error as WebSocketError;
        match error {
            WebSocketError::Http(response) => Self::HttpStatus(response.status().as_u16()),
            WebSocketError::HttpFormat(_) | WebSocketError::Url(_) => {
                Self::Protocol("invalid WebSocket handshake")
            }
            WebSocketError::WriteBufferFull(_) => Self::Backpressure,
            error => Self::WebSocket(error),
        }
    }
}

pub(crate) fn text_limit(text: &str, utf16_limit: usize) -> Result<()> {
    if text.trim().is_empty() || text.encode_utf16().count() > utf16_limit {
        return Err(Error::Invalid(
            "text is empty or exceeds the platform limit",
        ));
    }
    Ok(())
}

pub(crate) fn required<'a>(value: &'a serde_json::Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(Error::Protocol("missing or empty string field"))
}

pub(crate) fn identifier(value: &serde_json::Value) -> Result<String> {
    match value {
        serde_json::Value::String(value) if !value.is_empty() => Ok(value.clone()),
        serde_json::Value::Number(value) if value.is_i64() || value.is_u64() => {
            Ok(value.to_string())
        }
        _ => Err(Error::Protocol("missing message or sender identifier")),
    }
}
