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

use super::*;

impl Worker {
    pub fn open_for_test(
        id: &str,
        config: Value,
        credentials: Secret,
        endpoint: &str,
    ) -> Result<Self> {
        let url = url::Url::parse(endpoint).map_err(|_| Error::Invalid("invalid test endpoint"))?;
        let address = url.host_str().and_then(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .ok()
        });
        let scheme = if id == "wecom" { "ws" } else { "http" };
        if url.scheme() != scheme
            || !address.is_some_and(|address| address.is_loopback())
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::Invalid(
                "test endpoint must be literal loopback without credentials or query",
            ));
        }
        validate_config(id, &config)?;
        let credentials = credential_fields(id, &credentials)?;
        if id == "wechat"
            && let Some(base) = credentials.get("baseUrl").and_then(Value::as_str)
            && official_ilink_endpoint(base).is_err()
            && crate::Endpoint::new(base)?.as_str() != crate::Endpoint::new(endpoint)?.as_str()
        {
            return Err(Error::Invalid(
                "iLink test session must match the selected test endpoint",
            ));
        }
        let config = config
            .as_object()
            .ok_or(Error::Invalid("config must be an object"))?;
        if id == "wecom" {
            return Ok(Self {
                inner: Arc::new(Backend::Wecom(crate::wecom::WeCom::with_url(
                    string(config, "botId")?.into(),
                    secret(&credentials, "secret")?,
                    endpoint,
                )?)),
                receiving: Arc::new(AtomicBool::new(false)),
            });
        }
        let endpoint = crate::Endpoint::new(endpoint)?;
        let inner = match id {
            "telegram" => Backend::Telegram(crate::telegram::Telegram::with_endpoint(
                secret(&credentials, "token")?,
                endpoint,
            )?),
            "wechat" => Backend::Wechat(crate::wechat::Wechat::with_endpoint(
                secret(&credentials, "token")?,
                endpoint,
            )?),
            "wechat_bridge" => Backend::WechatBridge(crate::wechat_bridge::WechatBridge::new(
                endpoint.as_str(),
                credentials
                    .get("bearer")
                    .and_then(Value::as_str)
                    .map(Secret::new)
                    .transpose()?,
            )?),
            "qq" => match qq_connection(config)? {
                QqConnection::Webhook(bind) => Backend::Qq {
                    sender: Mutex::new(crate::qq::Qq::with_endpoints(
                        string(config, "appId")?,
                        secret(&credentials, "appSecret")?,
                        endpoint.clone(),
                        endpoint,
                    )?),
                    webhook: crate::qq::Webhook::new(
                        string(config, "appId")?,
                        &secret(&credentials, "appSecret")?,
                    )?,
                    bind,
                },
                QqConnection::Gateway(intents) => {
                    let receiver = crate::qq_gateway::QqGateway::with_endpoints(
                        string(config, "appId")?,
                        secret(&credentials, "appSecret")?,
                        intents,
                        endpoint.clone(),
                        endpoint,
                    )?;
                    Backend::QqGateway {
                        sender: receiver.sender(),
                        receiver: Mutex::new(receiver),
                    }
                }
            },
            "discord" => {
                let receiver = crate::discord::Discord::with_endpoint(
                    secret(&credentials, "token")?,
                    (1 << 0) | (1 << 9) | (1 << 12) | (1 << 15),
                    endpoint,
                )?;
                Backend::Discord {
                    sender: receiver.sender(),
                    receiver: Mutex::new(receiver),
                }
            }
            "dingtalk" => {
                let receiver = crate::dingtalk::DingTalk::with_endpoint(
                    string(config, "appId")?.into(),
                    secret(&credentials, "appSecret")?,
                    endpoint,
                )?;
                Backend::Dingtalk {
                    sender: Mutex::new(receiver.clone()),
                    receiver,
                }
            }
            "slack" => Backend::Slack(crate::slack::Slack::with_endpoint(
                secret(&credentials, "botToken")?,
                secret(&credentials, "appToken")?,
                endpoint,
            )?),
            "feishu" => {
                let receiver = crate::feishu::Feishu::with_endpoint(
                    string(config, "appId")?.into(),
                    secret(&credentials, "appSecret")?,
                    endpoint,
                )?;
                Backend::Feishu {
                    sender: Mutex::new(receiver.clone()),
                    receiver,
                }
            }
            "whatsapp" => Backend::WhatsApp {
                adapter: crate::whatsapp::WhatsApp::with_endpoint(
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
                    endpoint,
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
}
