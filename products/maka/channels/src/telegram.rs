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

use serde_json::{Value, json};

use crate::{
    CancellationToken, Endpoint, Error, IncomingMessage, Platform, PollBatch, ReplyTarget, Result,
    Secret, SentMessage, TextSender,
    http::{Http, retry_duration},
    identifier, text_limit,
};

/// Telegram Bot API long polling. One host worker owns the update checkpoint.
#[derive(Clone)]
pub struct Telegram {
    http: Http,
    token: Secret,
}

impl Telegram {
    pub fn new(token: Secret) -> Result<Self> {
        Self::with_endpoint(token, Endpoint::new("https://api.telegram.org/")?)
    }

    pub fn with_endpoint(token: Secret, endpoint: Endpoint) -> Result<Self> {
        if token.expose().contains(['/', '?', '#']) {
            return Err(Error::Invalid("invalid Telegram bot token"));
        }
        Ok(Self {
            http: Http::new(endpoint)?,
            token,
        })
    }

    async fn call(&self, method: &str, body: Value) -> Result<Value> {
        let response = Http::json(
            self.http
                .post(&[&format!("bot{}", self.token.expose()), method], &body)?,
        )
        .await?;
        if response["ok"] != true {
            let code = response["error_code"]
                .as_i64()
                .ok_or(Error::Protocol("Telegram response has no ok/error_code"))?;
            if code == 429 {
                return Err(Error::RateLimited {
                    retry_after: retry_duration(
                        response["parameters"]["retry_after"]
                            .as_f64()
                            .unwrap_or(1.0),
                    )?,
                });
            }
            return Err(Error::Api { code });
        }
        response
            .get("result")
            .cloned()
            .ok_or(Error::Protocol("Telegram result missing"))
    }

    pub async fn identity(&self) -> Result<Value> {
        self.call("getMe", json!({})).await
    }

    /// Explicitly switch to polling without discarding pending updates.
    pub async fn prepare_polling(&self) -> Result<()> {
        if self
            .call("deleteWebhook", json!({"drop_pending_updates": false}))
            .await?
            != true
        {
            return Err(Error::Protocol("deleteWebhook did not succeed"));
        }
        Ok(())
    }

    /// Passing the previous batch's next_cursor acknowledges that batch to Telegram.
    /// Cancellation drops the in-flight HTTP request without changing any checkpoint.
    pub async fn poll(
        &self,
        offset: Option<i64>,
        cancel: &CancellationToken,
    ) -> Result<PollBatch<Option<i64>>> {
        if offset.is_some_and(|offset| offset < 0) {
            return Err(Error::Invalid(
                "negative Telegram offset discards pending updates",
            ));
        }
        let body = json!({"offset":offset,"timeout":30,"limit":100,"allowed_updates":["message"]});
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            response = self.call("getUpdates", body) => response?,
        };
        let updates = response
            .as_array()
            .ok_or(Error::Protocol("Telegram updates must be an array"))?;
        let mut next_cursor = offset;
        let mut messages = Vec::new();
        for update in updates {
            let update_id = update["update_id"]
                .as_i64()
                .filter(|id| *id >= 0)
                .ok_or(Error::Protocol("invalid Telegram update ID"))?;
            if offset.is_some_and(|offset| update_id < offset) {
                continue;
            }
            let next = update_id
                .checked_add(1)
                .ok_or(Error::Protocol("Telegram update ID overflow"))?;
            next_cursor = Some(next_cursor.map_or(next, |cursor| cursor.max(next)));
            let Some(message) = update.get("message") else {
                continue;
            };
            if message["from"]["is_bot"] == true {
                continue;
            }
            let text = message["text"]
                .as_str()
                .or(message["caption"].as_str())
                .unwrap_or("");
            let has_attachments = [
                "photo",
                "video",
                "audio",
                "voice",
                "document",
                "sticker",
                "animation",
                "video_note",
            ]
            .iter()
            .any(|key| message.get(key).is_some());
            if text.is_empty() && !has_attachments {
                continue;
            }
            let message_id = message["message_id"]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or(Error::Protocol("invalid Telegram message ID"))?;
            let chat_id = message["chat"]["id"]
                .as_i64()
                .ok_or(Error::Protocol("Telegram chat ID missing"))?;
            let sender = message
                .get("sender_chat")
                .or(message.get("from"))
                .ok_or(Error::Protocol("Telegram sender missing"))?;
            let thread_id = message["message_thread_id"].as_i64();
            messages.push(IncomingMessage {
                platform: Platform::Telegram,
                conversation_id: chat_id.to_string(),
                id: message_id.to_string(),
                sender_id: identifier(&sender["id"])?,
                text: text.into(),
                has_attachments,
                reply_target: ReplyTarget::Telegram {
                    chat_id,
                    message_id,
                    thread_id,
                },
            });
        }
        Ok(PollBatch {
            messages,
            next_cursor,
        })
    }

    pub async fn typing(&self, target: &ReplyTarget) -> Result<()> {
        let ReplyTarget::Telegram {
            chat_id, thread_id, ..
        } = target
        else {
            return Err(Error::Invalid("not a Telegram target"));
        };
        self.call(
            "sendChatAction",
            json!({"chat_id":chat_id,"message_thread_id":thread_id,"action":"typing"}),
        )
        .await?;
        Ok(())
    }
}

impl TextSender for Telegram {
    async fn send_text(&mut self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        text_limit(text, 4096)?;
        let ReplyTarget::Telegram {
            chat_id,
            message_id,
            thread_id,
        } = target
        else {
            return Err(Error::Invalid("not a Telegram target"));
        };
        let response = self
            .call(
                "sendMessage",
                json!({
                    "chat_id":chat_id,"text":text,"message_thread_id":thread_id,
                    "reply_parameters":{"message_id":message_id,"allow_sending_without_reply":true}
                }),
            )
            .await?;
        Ok(SentMessage {
            id: identifier(&response["message_id"])?,
        })
    }
}
