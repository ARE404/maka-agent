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

use super::{channel_protocols as core, channel_protocols_extra as extra, channel_servers::Result};
use serde_json::Value;

#[derive(Clone, Copy)]
pub enum Provider {
    Telegram,
    Wechat,
    Discord,
    Qq,
    Whatsapp,
    Wecom,
    Dingtalk,
    Feishu,
    Slack,
    WechatBridge,
}

enum Protocol {
    Core(core::Provider),
    Extra(extra::Provider),
}

impl Provider {
    pub const ALL: [Self; 4 + extra::Provider::ALL.len()] = [
        Self::Telegram,
        Self::Wechat,
        Self::Discord,
        Self::Qq,
        Self::Whatsapp,
        Self::Wecom,
        Self::Dingtalk,
        Self::Feishu,
        Self::Slack,
        Self::WechatBridge,
    ];

    fn protocol(self) -> Protocol {
        match self {
            Self::Telegram => Protocol::Core(core::Provider::Telegram),
            Self::Wechat => Protocol::Core(core::Provider::Wechat),
            Self::Discord => Protocol::Core(core::Provider::Discord),
            Self::Qq => Protocol::Core(core::Provider::Qq),
            Self::Whatsapp => Protocol::Extra(extra::Provider::Whatsapp),
            Self::Wecom => Protocol::Extra(extra::Provider::Wecom),
            Self::Dingtalk => Protocol::Extra(extra::Provider::Dingtalk),
            Self::Feishu => Protocol::Extra(extra::Provider::Feishu),
            Self::Slack => Protocol::Extra(extra::Provider::Slack),
            Self::WechatBridge => Protocol::Extra(extra::Provider::WechatBridge),
        }
    }

    pub fn name(self) -> &'static str {
        match self.protocol() {
            Protocol::Core(provider) => provider.name(),
            Protocol::Extra(provider) => provider.name(),
        }
    }

    pub fn conversation(self) -> &'static str {
        match self.protocol() {
            Protocol::Core(provider) => provider.conversation(),
            Protocol::Extra(provider) => provider.conversation(),
        }
    }

    pub fn sender(self) -> &'static str {
        match self.protocol() {
            Protocol::Core(provider) => provider.sender(),
            Protocol::Extra(provider) => provider.sender(),
        }
    }

    pub fn stranger(self) -> &'static str {
        match self.protocol() {
            Protocol::Core(core::Provider::Telegram) => "4343",
            Protocol::Core(_) => "stranger",
            Protocol::Extra(provider) => provider.stranger(),
        }
    }

    pub fn conversation_for(self, sender: &str) -> String {
        match self.protocol() {
            Protocol::Core(core::Provider::Wechat) => sender.to_owned(),
            Protocol::Core(provider) => provider.conversation().to_owned(),
            Protocol::Extra(provider) => provider.conversation_for(sender),
        }
    }
}

enum Peer {
    Core(core::ProtocolPeer),
    Extra(extra::ProtocolPeer),
}

pub struct ProtocolPeer {
    provider: Provider,
    peer: Peer,
}

impl ProtocolPeer {
    pub async fn open(provider: Provider) -> Result<Self> {
        let peer = match provider.protocol() {
            Protocol::Core(provider) => Peer::Core(core::ProtocolPeer::open(provider).await?),
            Protocol::Extra(provider) => Peer::Extra(extra::ProtocolPeer::open(provider).await?),
        };
        Ok(Self { provider, peer })
    }

    pub fn provider(&self) -> Provider {
        self.provider
    }

    pub fn endpoint(&self) -> &str {
        match &self.peer {
            Peer::Core(peer) => &peer.http.base,
            Peer::Extra(peer) => peer.endpoint(),
        }
    }

    pub fn config(&self) -> &Value {
        match &self.peer {
            Peer::Core(peer) => &peer.config,
            Peer::Extra(peer) => &peer.config,
        }
    }

    pub fn credentials(&self) -> &Value {
        match &self.peer {
            Peer::Core(peer) => &peer.credentials,
            Peer::Extra(peer) => &peer.credentials,
        }
    }

    pub async fn ready(&mut self) -> Result<()> {
        match &mut self.peer {
            Peer::Core(peer) => peer.ready().await,
            Peer::Extra(peer) => peer.ready().await,
        }
    }

    pub async fn emit(&mut self, message: u64, sender: &str, text: &str) -> Result<()> {
        match &mut self.peer {
            Peer::Core(peer) => peer.emit(message, sender, text).await,
            Peer::Extra(peer) => peer.emit(message, sender, text).await,
        }
    }

    pub async fn next_reply(&mut self, message: u64, expected: &str) -> Result<()> {
        match &mut self.peer {
            Peer::Core(peer) => peer.next_reply(message, expected).await,
            Peer::Extra(peer) => peer.next_reply(message, expected).await,
        }
    }

    pub fn assert_no_extra_replies(&mut self) {
        match &mut self.peer {
            Peer::Core(peer) => peer.assert_no_extra_replies(),
            Peer::Extra(peer) => peer.assert_no_extra_replies(),
        }
    }

    pub async fn shutdown(self) -> Result<()> {
        match self.peer {
            Peer::Core(peer) => peer.shutdown().await,
            Peer::Extra(peer) => peer.shutdown().await,
        }
    }
}
