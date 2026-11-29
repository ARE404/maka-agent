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

use super::channel_servers::{Gateway, HttpPeer, PollInbox, Result, WireReply, WireRequest};
use aws_lc_rs::signature::Ed25519KeyPair;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::net::TcpListener;

const TOKEN: &str = "123456:channel-e2e-synthetic-token";
const QQ_SECRET: &str = "channel-e2e-synthetic-qq-secret";
const QQ_ACCESS: &str = "channel-e2e-synthetic-qq-access";

#[derive(Clone, Copy, Debug)]
pub enum Provider {
    Telegram,
    Wechat,
    Discord,
    Qq,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Telegram => "telegram",
            Self::Wechat => "wechat",
            Self::Discord => "discord",
            Self::Qq => "qq",
        }
    }

    pub fn conversation(self) -> &'static str {
        match self {
            Self::Telegram => "-10042",
            Self::Wechat => "owner-wechat",
            Self::Discord => "420000000000000001",
            Self::Qq => "group:group-qq",
        }
    }

    pub fn sender(self) -> &'static str {
        match self {
            Self::Telegram => "4242",
            Self::Wechat => "owner-wechat",
            Self::Discord => "420000000000000002",
            Self::Qq => "owner-qq",
        }
    }
}

pub struct ProtocolPeer {
    pub provider: Provider,
    pub http: HttpPeer,
    pub config: Value,
    pub credentials: Value,
    inbox: PollInbox,
    gateway: Option<Gateway>,
    webhook: Option<String>,
    sequence: u64,
}

impl ProtocolPeer {
    pub async fn open(provider: Provider) -> Result<Self> {
        let inbox = PollInbox::new();
        let gateway = if matches!(provider, Provider::Discord) {
            Some(Gateway::open(
                json!({"op":10,"d":{"heartbeat_interval":1000}}),
                json!({"op":0,"s":1,"t":"READY","d":{"v":10,"session_id":"synthetic-session","resume_gateway_url":"ws://127.0.0.1:9","user":{"id":"420000000000000009","bot":true}}}),
            ).await?)
        } else {
            None
        };
        let gateway_url = gateway.as_ref().map(|gateway| gateway.url.clone());
        let receive = inbox.receiver();
        let http = HttpPeer::open(Arc::new(move |request| {
            let receive = receive.clone();
            let gateway_url = gateway_url.clone();
            Box::pin(async move {
                match provider {
                    Provider::Telegram => {
                        let prefix = format!("/bot{TOKEN}/");
                        match request.path.strip_prefix(&prefix) {
                            Some("getMe") => WireReply::ok(json!({"ok":true,"result":{"id":123456,"is_bot":true,"first_name":"Synthetic","username":"synthetic_bot"}})),
                            Some("deleteWebhook" | "sendChatAction") => WireReply::ok(json!({"ok":true,"result":true})),
                            Some("getUpdates") => WireReply::ok(receive.lock().await.recv().await.expect("owned poll inbox")),
                            Some("sendMessage") => WireReply::ok(json!({"ok":true,"result":{"message_id":9001}})),
                            _ => WireReply::missing(),
                        }
                    },
                    Provider::Wechat => match request.path.as_str() {
                        "/ilink/bot/getupdates" => WireReply::ok(receive.lock().await.recv().await.expect("owned poll inbox")),
                        "/ilink/bot/sendmessage" => WireReply::ok(json!({"ret":0,"errcode":0})),
                        _ => WireReply::missing(),
                    },
                    Provider::Discord => match request.path.as_str() {
                        "/gateway/bot" => WireReply::ok(json!({"url":gateway_url,"shards":1,"session_start_limit":{"total":1000,"remaining":1000,"reset_after":100000,"max_concurrency":1}})),
                        "/users/@me" => WireReply::ok(json!({"id":"420000000000000009","bot":true})),
                        "/channels/420000000000000001/messages" => WireReply::ok(json!({"id":"420000000000009001"})),
                        _ => WireReply::missing(),
                    },
                    Provider::Qq => match request.path.as_str() {
                        "/getAppAccessToken" => WireReply::ok(json!({"access_token":QQ_ACCESS,"expires_in":7200})),
                        "/v2/groups/group-qq/messages" => WireReply::ok(json!({"id":"qq-sent-9001"})),
                        _ => WireReply::missing(),
                    },
                }
            })
        })).await?;
        let webhook = if matches!(provider, Provider::Qq) {
            let reservation = TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|error| error.to_string())?;
            Some(format!(
                "http://{}/",
                reservation
                    .local_addr()
                    .map_err(|error| error.to_string())?
            ))
        } else {
            None
        };
        let mut config = json!({});
        let credentials = match provider {
            Provider::Telegram | Provider::Discord => json!({"token":TOKEN}),
            Provider::Wechat => {
                config["accountId"] = json!("synthetic-bot");
                json!({"token":TOKEN})
            }
            Provider::Qq => {
                config["appId"] = json!("e2e-qq-app");
                config["webhookBind"] = json!(
                    webhook
                        .as_ref()
                        .unwrap()
                        .strip_prefix("http://")
                        .unwrap()
                        .trim_end_matches('/')
                );
                json!({"appSecret":QQ_SECRET})
            }
        };
        Ok(Self {
            provider,
            http,
            config,
            credentials,
            inbox,
            gateway,
            webhook,
            sequence: 1,
        })
    }

    pub async fn ready(&mut self) -> Result<()> {
        if matches!(self.provider, Provider::Telegram | Provider::Wechat) {
            loop {
                let request = self
                    .http
                    .requests
                    .recv()
                    .await
                    .ok_or("provider closed before initial poll")?;
                assert!(
                    !self.is_reply(&request),
                    "provider sent before pairing/restart: {request:?}"
                );
                let initial = match self.provider {
                    Provider::Telegram => {
                        request.path.ends_with("/getUpdates") && request.body["offset"].is_null()
                    }
                    Provider::Wechat => {
                        request.path.ends_with("/getupdates")
                            && request.body["get_updates_buf"] == ""
                    }
                    _ => unreachable!(),
                };
                if initial {
                    break;
                }
            }
        }
        if let Some(gateway) = &mut self.gateway {
            loop {
                let identify = gateway
                    .received
                    .recv()
                    .await
                    .ok_or("gateway closed before IDENTIFY")?;
                if identify["op"] == 2 {
                    assert_eq!(identify["d"]["token"], TOKEN);
                    break;
                }
            }
        }
        if let Some(webhook) = &self.webhook {
            let client = reqwest::Client::builder()
                .no_proxy()
                .build()
                .map_err(|error| error.to_string())?;
            let mut retry = tokio::time::interval(Duration::from_millis(25));
            loop {
                retry.tick().await;
                let response = client.post(webhook).header("x-bot-appid", "e2e-qq-app")
                    .json(&json!({"op":13,"d":{"plain_token":"synthetic-challenge","event_ts":"1000"}}))
                    .send().await;
                match response {
                    Ok(response) => {
                        if !response.status().is_success() {
                            return Err(format!("QQ challenge status {}", response.status()));
                        }
                        let body: Value =
                            response.json().await.map_err(|error| error.to_string())?;
                        assert_eq!(body["plain_token"], "synthetic-challenge");
                        break;
                    }
                    Err(error) if error.is_connect() => {}
                    Err(error) => return Err(error.to_string()),
                }
            }
        }
        Ok(())
    }

    pub async fn emit(&mut self, message: u64, sender: &str, text: &str) -> Result<()> {
        self.sequence += 1;
        let sequence = self.sequence;
        match self.provider {
            Provider::Telegram => self.inbox.push(json!({"ok":true,"result":[{"update_id":sequence,"message":{
                "message_id":message,"from":{"id":sender.parse::<i64>().map_err(|error| error.to_string())?,"is_bot":false},
                "chat":{"id":-10042,"type":"supergroup"},"message_thread_id":17,"text":text
            }}]})).await,
            Provider::Wechat => self.inbox.push(json!({"ret":0,"get_updates_buf":format!("cursor-{sequence}"),"msgs":[{
                "message_id":message,"from_user_id":sender,"to_user_id":"synthetic-bot","message_type":1,
                "context_token":format!("context-{message}"),"item_list":[{"type":1,"text_item":{"text":text}}]
            }]})).await,
            Provider::Discord => self.gateway.as_ref().unwrap().push(json!({"op":0,"s":sequence,"t":"MESSAGE_CREATE","d":{
                "id":message.to_string(),"channel_id":self.provider.conversation(),"author":{"id":sender,"bot":false},
                "content":text,"attachments":[],"mentions":[{"id":"420000000000000009"}]
            }})).await,
            Provider::Qq => {
                let body = json!({"op":0,"s":sequence,"t":"GROUP_AT_MESSAGE_CREATE","d":{
                    "id":message.to_string(),"group_openid":"group-qq",
                    "author":{"member_openid":sender},"content":text
                }}).to_string();
                let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|error| error.to_string())?.as_secs().to_string();
                let mut seed = [0u8; 32];
                for (index, byte) in seed.iter_mut().enumerate() { *byte = QQ_SECRET.as_bytes()[index % QQ_SECRET.len()]; }
                let key = Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|error| error.to_string())?;
                let signature = key.sign(format!("{timestamp}{body}").as_bytes());
                let response = reqwest::Client::builder().no_proxy().build().map_err(|error| error.to_string())?
                    .post(self.webhook.as_ref().unwrap()).header("content-type", "application/json")
                    .header("x-bot-appid", "e2e-qq-app").header("x-signature-timestamp", timestamp)
                    .header("x-signature-ed25519", hex::encode(signature.as_ref())).body(body).send().await.map_err(|error| error.to_string())?;
                if !response.status().is_success() { return Err(format!("QQ webhook status {}", response.status())); }
                let ack: Value = response.json().await.map_err(|error| error.to_string())?;
                assert_eq!(ack, json!({"op":12,"d":0}));
                Ok(())
            },
        }
    }

    pub async fn next_reply(&mut self, message: u64, expected: &str) -> Result<()> {
        loop {
            let request = self
                .http
                .requests
                .recv()
                .await
                .ok_or("protocol server closed before reply")?;
            if self.is_reply(&request) {
                assert_eq!(request.method, "POST");
                match self.provider {
                    Provider::Telegram => {
                        assert_eq!(request.body["chat_id"], -10042);
                        assert_eq!(request.body["message_thread_id"], 17);
                        assert_eq!(request.body["reply_parameters"]["message_id"], message);
                        assert_eq!(request.body["text"], expected);
                    }
                    Provider::Wechat => {
                        assert_eq!(request.headers["authorization"], format!("Bearer {TOKEN}"));
                        assert_eq!(request.body["msg"]["to_user_id"], self.provider.sender());
                        assert_eq!(
                            request.body["msg"]["context_token"],
                            format!("context-{message}")
                        );
                        assert_eq!(
                            request.body["msg"]["item_list"][0]["text_item"]["text"],
                            expected
                        );
                    }
                    Provider::Discord => {
                        assert_eq!(request.headers["authorization"], format!("Bot {TOKEN}"));
                        assert_eq!(
                            request.body["message_reference"]["message_id"],
                            message.to_string()
                        );
                        assert_eq!(request.body["content"], expected);
                    }
                    Provider::Qq => {
                        assert_eq!(
                            request.headers["authorization"],
                            format!("QQBot {QQ_ACCESS}")
                        );
                        assert_eq!(request.headers["x-union-appid"], "e2e-qq-app");
                        assert_eq!(request.body["msg_id"], message.to_string());
                        assert_eq!(request.body["content"], expected);
                    }
                }
                return Ok(());
            }
        }
    }

    fn is_reply(&self, request: &WireRequest) -> bool {
        match self.provider {
            Provider::Telegram => request.path.ends_with("/sendMessage"),
            Provider::Wechat => request.path.ends_with("/sendmessage"),
            Provider::Discord | Provider::Qq => request.path.ends_with("/messages"),
        }
    }

    pub fn assert_no_extra_replies(&mut self) {
        while let Ok(request) = self.http.requests.try_recv() {
            assert!(
                !self.is_reply(&request),
                "unexpected extra provider reply: {request:?}"
            );
        }
    }

    pub async fn shutdown(self) -> Result<()> {
        let http = self.http.shutdown().await;
        let gateway = match self.gateway {
            Some(gateway) => gateway.shutdown().await,
            None => Ok(()),
        };
        http?;
        gateway
    }
}
