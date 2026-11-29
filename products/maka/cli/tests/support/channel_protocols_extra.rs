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

use super::channel_servers::{HttpPeer, Result, WireReply, WireRequest};
use aws_lc_rs::hmac;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpListener, time::timeout};

#[path = "channel_protocols_extra/bridge.rs"]
mod bridge;
#[path = "channel_protocols_extra/socket.rs"]
mod socket;

use bridge::BridgePeer;
use socket::SocketPeer;

const SECRET: &str = "channel-e2e-synthetic-secret";
const ACCESS: &str = "channel-e2e-synthetic-access";
const APP: &str = "channel-e2e-synthetic-app";
const WAIT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Whatsapp,
    Wecom,
    Dingtalk,
    Feishu,
    Slack,
    WechatBridge,
}

impl Provider {
    pub const ALL: [Self; 6] = [
        Self::Whatsapp,
        Self::Wecom,
        Self::Dingtalk,
        Self::Feishu,
        Self::Slack,
        Self::WechatBridge,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Whatsapp => "whatsapp",
            Self::Wecom => "wecom",
            Self::Dingtalk => "dingtalk",
            Self::Feishu => "feishu",
            Self::Slack => "slack",
            Self::WechatBridge => "wechat_bridge",
        }
    }

    pub fn conversation(self) -> &'static str {
        match self {
            Self::Whatsapp => "10001:15550000001",
            Self::Wecom => "wecom-room",
            Self::Dingtalk => "dingtalk-room",
            Self::Feishu => "feishu-chat",
            Self::Slack => "slack-channel",
            Self::WechatBridge => "bridge-chat",
        }
    }

    pub fn sender(self) -> &'static str {
        match self {
            Self::Whatsapp => "15550000001",
            Self::Wecom => "wecom-user",
            Self::Dingtalk => "dingtalk-user",
            Self::Feishu => "feishu-user",
            Self::Slack => "slack-user",
            Self::WechatBridge => "bridge-user",
        }
    }

    pub fn stranger(self) -> &'static str {
        if self == Self::Whatsapp {
            "15550000002"
        } else {
            "stranger"
        }
    }

    pub fn conversation_for(self, sender: &str) -> String {
        if self == Self::Whatsapp {
            format!("10001:{sender}")
        } else {
            self.conversation().to_owned()
        }
    }
}

enum Transport {
    Webhook { http: HttpPeer, url: String },
    Socket { http: HttpPeer, socket: SocketPeer },
    Bridge(BridgePeer),
}

pub struct ProtocolPeer {
    pub provider: Provider,
    pub config: Value,
    pub credentials: Value,
    transport: Transport,
    sequence: u64,
}

impl ProtocolPeer {
    pub async fn open(provider: Provider) -> Result<Self> {
        let (transport, config, credentials) = if provider == Provider::WechatBridge {
            let bridge = BridgePeer::open().await?;
            let config = json!({"baseUrl":bridge.base});
            (Transport::Bridge(bridge), config, json!({"bearer":ACCESS}))
        } else {
            let socket = match provider {
                Provider::Whatsapp => None,
                _ => Some(SocketPeer::open(provider).await?),
            };
            let socket_url = socket.as_ref().map(|socket| socket.url.clone());
            let http = HttpPeer::open(Arc::new(move |request| {
                let socket_url = socket_url.clone();
                Box::pin(async move { response(provider, request, socket_url.as_deref()) })
            }))
            .await?;
            match provider {
                Provider::Whatsapp => {
                    let reservation = TcpListener::bind("127.0.0.1:0")
                        .await
                        .map_err(|error| error.to_string())?;
                    let address = reservation
                        .local_addr()
                        .map_err(|error| error.to_string())?;
                    (
                        Transport::Webhook {
                            http,
                            url: format!("http://{address}/webhook"),
                        },
                        json!({"phoneNumberId":"10001","businessAccountId":"20002","apiVersion":"v25.0","webhookBind":address.to_string()}),
                        json!({"accessToken":ACCESS,"appSecret":SECRET,"verifyToken":SECRET}),
                    )
                }
                _ => {
                    let (config, credentials) = match provider {
                        Provider::Wecom => (json!({"botId":APP}), json!({"secret":SECRET})),
                        Provider::Dingtalk | Provider::Feishu => {
                            (json!({"appId":APP}), json!({"appSecret":SECRET}))
                        }
                        Provider::Slack => {
                            (json!({}), json!({"botToken":ACCESS,"appToken":SECRET}))
                        }
                        _ => unreachable!(),
                    };
                    (
                        Transport::Socket {
                            http,
                            socket: socket.expect("socket provider"),
                        },
                        config,
                        credentials,
                    )
                }
            }
        };
        Ok(Self {
            provider,
            config,
            credentials,
            transport,
            sequence: 0,
        })
    }

    pub fn endpoint(&self) -> &str {
        match &self.transport {
            Transport::Webhook { http, .. } => &http.base,
            Transport::Socket { socket, .. } if self.provider == Provider::Wecom => &socket.url,
            Transport::Socket { http, .. } => &http.base,
            Transport::Bridge(bridge) => &bridge.base,
        }
    }

    pub async fn ready(&mut self) -> Result<()> {
        timeout(WAIT, async {
            match &mut self.transport {
                Transport::Socket { socket, .. } => socket.ready().await,
                Transport::Bridge(bridge) => bridge.ready().await,
                Transport::Webhook { url, .. } => {
                    let client = client()?;
                    let mut retry = tokio::time::interval(Duration::from_millis(25));
                    loop {
                        retry.tick().await;
                        let result = client
                            .get(url.as_str())
                            .query(&[
                                ("hub.mode", "subscribe"),
                                ("hub.verify_token", SECRET),
                                ("hub.challenge", "synthetic-challenge"),
                            ])
                            .send()
                            .await;
                        match result {
                            Ok(response) => {
                                assert_eq!(response.status(), 200);
                                assert_eq!(
                                    response.text().await.map_err(|error| error.to_string())?,
                                    "synthetic-challenge"
                                );
                                return Ok(());
                            }
                            Err(error) if error.is_connect() => {}
                            Err(error) => return Err(error.to_string()),
                        }
                    }
                }
            }
        })
        .await
        .map_err(|_| format!("{} did not connect to fixture", self.provider.name()))?
    }

    pub async fn emit(&mut self, message: u64, sender: &str, text: &str) -> Result<()> {
        self.sequence += 1;
        timeout(WAIT, async {
            match &mut self.transport {
                Transport::Socket { socket, .. } => socket.emit(message, self.sequence, sender, text).await,
                Transport::Bridge(bridge) => bridge.emit(message, self.sequence, sender, text).await,
                Transport::Webhook { url, .. } => {
                    let event = json!({"object":"whatsapp_business_account","entry":[{"id":"20002","changes":[{"field":"messages","value":{
                        "messaging_product":"whatsapp","metadata":{"phone_number_id":"10001"},
                        "messages":[{"id":message.to_string(),"from":sender,"type":"text","text":{"body":text}}]
                    }}]}]});
                    let body = serde_json::to_vec(&event).map_err(|error| error.to_string())?;
                    let signature = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, SECRET.as_bytes()), &body);
                    let response = client()?.post(url.as_str())
                        .header("x-hub-signature-256", format!("sha256={}", hex::encode(signature.as_ref())))
                        .header("content-type", "application/json")
                        .body(body).send().await.map_err(|error| error.to_string())?;
                    assert_eq!(response.status(), 200, "WABA durable admission failed");
                    Ok(())
                }
            }
        }).await.map_err(|_| format!("{} fixture emit timed out", self.provider.name()))?
    }

    pub async fn next_reply(&mut self, message: u64, expected: &str) -> Result<()> {
        timeout(WAIT, async {
            if let Transport::Socket { socket, .. } = &mut self.transport {
                if self.provider == Provider::Wecom {
                    let reply = socket.next_reply().await?;
                    assert_eq!(reply["body"]["chatid"], self.provider.conversation());
                    assert_eq!(reply["body"]["msgtype"], "markdown");
                    assert_eq!(reply["body"]["markdown"]["content"], expected);
                    return Ok(());
                }
            }
            loop {
                let request = match &mut self.transport {
                    Transport::Webhook { http, .. } | Transport::Socket { http, .. } => {
                        http.requests.recv().await
                    }
                    Transport::Bridge(bridge) => bridge.requests.recv().await,
                }
                .ok_or("protocol server closed before reply")?;
                if !is_reply(self.provider, &request) {
                    continue;
                }
                assert_eq!(request.method, "POST");
                match self.provider {
                    Provider::Whatsapp => {
                        assert_eq!(request.headers["authorization"], format!("Bearer {ACCESS}"));
                        assert_eq!(request.body["messaging_product"], "whatsapp");
                        assert_eq!(request.body["to"], self.provider.sender());
                        assert_eq!(request.body["context"]["message_id"], message.to_string());
                        assert_eq!(request.body["text"]["body"], expected);
                    }
                    Provider::Dingtalk => {
                        assert_eq!(request.headers["x-acs-dingtalk-access-token"], ACCESS);
                        assert_eq!(
                            request.body["openConversationId"],
                            self.provider.conversation()
                        );
                        assert_eq!(request.body["robotCode"], APP);
                        assert_eq!(request.body["msgKey"], "sampleText");
                        let content: Value = serde_json::from_str(
                            request.body["msgParam"]
                                .as_str()
                                .expect("DingTalk msgParam"),
                        )
                        .map_err(|error| error.to_string())?;
                        assert_eq!(content["content"], expected);
                    }
                    Provider::Feishu => {
                        assert_eq!(request.headers["authorization"], format!("Bearer {ACCESS}"));
                        assert_eq!(
                            request.path,
                            format!("/open-apis/im/v1/messages/{message}/reply")
                        );
                        assert_eq!(request.body["msg_type"], "text");
                        let content: Value = serde_json::from_str(
                            request.body["content"].as_str().expect("Feishu content"),
                        )
                        .map_err(|error| error.to_string())?;
                        assert_eq!(content["text"], expected);
                    }
                    Provider::Slack => {
                        assert_eq!(request.headers["authorization"], format!("Bearer {ACCESS}"));
                        assert_eq!(request.body["channel"], self.provider.conversation());
                        assert_eq!(request.body["thread_ts"], format!("{message}.001"));
                        assert_eq!(request.body["text"], expected);
                    }
                    Provider::WechatBridge => {
                        assert_eq!(request.headers["authorization"], format!("Bearer {ACCESS}"));
                        assert_eq!(request.body["wxid"], self.provider.conversation());
                        assert_eq!(request.body["text"], expected);
                    }
                    Provider::Wecom => unreachable!(),
                }
                return Ok(());
            }
        })
        .await
        .map_err(|_| format!("{} did not send expected reply", self.provider.name()))?
    }

    pub fn assert_no_extra_replies(&mut self) {
        let requests = match &mut self.transport {
            Transport::Webhook { http, .. } => &mut http.requests,
            Transport::Socket { http, socket } => {
                socket.assert_no_extra_replies();
                &mut http.requests
            }
            Transport::Bridge(bridge) => &mut bridge.requests,
        };
        while let Ok(request) = requests.try_recv() {
            assert!(
                !is_reply(self.provider, &request),
                "unexpected provider reply: {request:?}"
            );
        }
    }

    pub async fn shutdown(self) -> Result<()> {
        match self.transport {
            Transport::Webhook { http, .. } => http.shutdown().await,
            Transport::Socket { http, socket } => {
                let http = http.shutdown().await;
                let socket = socket.shutdown().await;
                http?;
                socket
            }
            Transport::Bridge(bridge) => bridge.shutdown().await,
        }
    }
}

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(WAIT)
        .build()
        .map_err(|error| error.to_string())
}

fn is_reply(provider: Provider, request: &WireRequest) -> bool {
    match provider {
        Provider::Whatsapp => request.path == "/v25.0/10001/messages",
        Provider::Wecom => false,
        Provider::Dingtalk => request.path.ends_with("/send"),
        Provider::Feishu => request.path.ends_with("/reply"),
        Provider::Slack => request.path == "/chat.postMessage",
        Provider::WechatBridge => request.path == "/send",
    }
}

fn response(provider: Provider, request: WireRequest, socket: Option<&str>) -> WireReply {
    assert_eq!(request.method, "POST");
    match (provider, request.path.as_str()) {
        (Provider::Whatsapp, "/v25.0/10001/messages") => WireReply::ok(
            json!({"messaging_product":"whatsapp","messages":[{"id":"synthetic-sent"}]}),
        ),
        (Provider::Dingtalk, "/v1.0/gateway/connections/open") => {
            assert_eq!(request.body["clientId"], APP);
            assert_eq!(request.body["clientSecret"], SECRET);
            assert_eq!(
                request.body["subscriptions"],
                json!([{"type":"CALLBACK","topic":"/v1.0/im/bot/messages/get"}])
            );
            WireReply::ok(json!({"endpoint":socket,"ticket":"synthetic-ticket"}))
        }
        (Provider::Dingtalk, "/v1.0/oauth2/accessToken") => {
            assert_eq!(request.body, json!({"appKey":APP,"appSecret":SECRET}));
            WireReply::ok(json!({"accessToken":ACCESS,"expireIn":7200}))
        }
        (Provider::Dingtalk, "/v1.0/robot/groupMessages/send") => {
            WireReply::ok(json!({"processQueryKey":"synthetic-sent"}))
        }
        (Provider::Feishu, "/callback/ws/endpoint") => {
            assert_eq!(request.body, json!({"AppID":APP,"AppSecret":SECRET}));
            WireReply::ok(
                json!({"code":0,"data":{"URL":socket,"ClientConfig":{"PingInterval":30}}}),
            )
        }
        (Provider::Feishu, "/open-apis/auth/v3/tenant_access_token/internal") => {
            assert_eq!(request.body, json!({"app_id":APP,"app_secret":SECRET}));
            WireReply::ok(json!({"code":0,"tenant_access_token":ACCESS,"expire":7200}))
        }
        (Provider::Feishu, path)
            if path.starts_with("/open-apis/im/v1/messages/") && path.ends_with("/reply") =>
        {
            WireReply::ok(json!({"code":0,"data":{"message_id":"synthetic-sent"}}))
        }
        (Provider::Slack, "/apps.connections.open") => {
            assert_eq!(request.headers["authorization"], format!("Bearer {SECRET}"));
            WireReply::ok(json!({"ok":true,"url":socket}))
        }
        (Provider::Slack, "/auth.test") => {
            assert_eq!(request.headers["authorization"], format!("Bearer {ACCESS}"));
            WireReply::ok(json!({"ok":true,"user_id":"synthetic-bot"}))
        }
        (Provider::Slack, "/chat.postMessage") => WireReply::ok(json!({"ok":true,"ts":"9001.001"})),
        _ => WireReply::missing(),
    }
}
