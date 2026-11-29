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

use std::{net::SocketAddr, time::Duration};

use reqwest::{Client, RequestBuilder, Url};
use serde_json::Value;

use crate::{Error, Result};

pub(crate) const MAX_BODY: usize = 2 * 1024 * 1024;

/// An HTTPS production endpoint or a literal loopback HTTP endpoint for protocol tests.
/// Redirects are disabled. Credentials, fragments and queries are forbidden in base URLs.
#[derive(Clone, Debug)]
pub struct Endpoint(Url);

impl Endpoint {
    pub fn new(base: &str) -> Result<Self> {
        let mut url = Url::parse(base).map_err(|_| Error::Invalid("invalid endpoint URL"))?;
        let loopback = url
            .host_str()
            .and_then(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .ok()
            })
            .is_some_and(|address| address.is_loopback());
        if !matches!(url.scheme(), "https" | "http")
            || (url.scheme() == "http" && !loopback)
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::Invalid(
                "endpoint must be HTTPS or literal loopback HTTP",
            ));
        }
        if !url.path().ends_with('/') {
            url.set_path(&format!("{}/", url.path()));
        }
        Ok(Self(url))
    }

    pub fn localhost(address: SocketAddr) -> Result<Self> {
        Self::new(&format!("http://{address}/"))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub(crate) fn url(&self, segments: &[&str]) -> Result<Url> {
        if segments
            .iter()
            .any(|segment| segment.is_empty() || matches!(*segment, "." | ".."))
        {
            return Err(Error::Invalid("empty or relative path component"));
        }
        let mut url = self.0.clone();
        url.path_segments_mut()
            .map_err(|_| Error::Invalid("endpoint cannot be a base URL"))?
            .pop_if_empty()
            .extend(segments);
        Ok(url)
    }

    pub(crate) fn accepts_discovered(&self, candidate: &Self, domain: &str) -> bool {
        if self.0.scheme() == "http" {
            candidate.0.origin() == self.0.origin()
        } else {
            candidate.0.scheme() == "https"
                && candidate.0.port_or_known_default() == Some(443)
                && candidate
                    .0
                    .host_str()
                    .is_some_and(|host| host == domain || host.ends_with(&format!(".{domain}")))
        }
    }
}

#[derive(Clone)]
pub(crate) struct Http {
    pub client: Client,
    pub endpoint: Endpoint,
}

impl Http {
    pub fn new(endpoint: Endpoint) -> Result<Self> {
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(45))
            .user_agent("maka-channels/0.3.0");
        if endpoint.0.scheme() == "http" {
            builder = builder.no_proxy();
        }
        Ok(Self {
            client: builder.build()?,
            endpoint,
        })
    }

    pub fn post(&self, segments: &[&str], body: &Value) -> Result<RequestBuilder> {
        Ok(self.client.post(self.endpoint.url(segments)?).json(body))
    }

    pub async fn json(request: RequestBuilder) -> Result<Value> {
        let mut response = request.send().await?;
        let status = response.status();
        let retry_header = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<f64>().ok());
        if response
            .content_length()
            .is_some_and(|size| size > MAX_BODY as u64)
        {
            return Err(Error::ResponseTooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(Error::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        if status.as_u16() == 429 {
            let json = serde_json::from_slice::<Value>(&body).ok();
            let seconds = json
                .as_ref()
                .and_then(|json| {
                    json["parameters"]["retry_after"]
                        .as_f64()
                        .or(json["retry_after"].as_f64())
                })
                .or(retry_header)
                .unwrap_or(1.0);
            return Err(Error::RateLimited {
                retry_after: retry_duration(seconds)?,
            });
        }
        if !status.is_success() {
            return Err(Error::HttpStatus(status.as_u16()));
        }
        if body.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_slice(&body)?)
    }
}

pub(crate) fn retry_duration(seconds: f64) -> Result<Duration> {
    Duration::try_from_secs_f64(seconds).map_err(|_| Error::Protocol("invalid retry duration"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_segments_cannot_escape_the_base_path() {
        let endpoint = Endpoint::new("https://example.invalid/api/v10").unwrap();
        assert_eq!(
            endpoint
                .url(&["channels", "name/with?#", "messages"])
                .unwrap()
                .as_str(),
            "https://example.invalid/api/v10/channels/name%2Fwith%3F%23/messages"
        );
        for segment in ["", ".", ".."] {
            assert!(endpoint.url(&[segment]).is_err());
        }
    }

    #[test]
    fn discovered_credentials_stay_on_the_authorized_domain() {
        let production = Endpoint::new("https://ilinkai.weixin.qq.com/").unwrap();
        for candidate in [
            "https://attacker.invalid/",
            "https://weixin.qq.com.attacker.invalid/",
            "https://evilweixin.qq.com/",
            "https://ilinkai.weixin.qq.com:444/",
            "http://127.0.0.1/",
        ] {
            assert!(
                !production.accepts_discovered(&Endpoint::new(candidate).unwrap(), "weixin.qq.com")
            );
        }
        assert!(production.accepts_discovered(
            &Endpoint::new("https://region.weixin.qq.com/").unwrap(),
            "weixin.qq.com"
        ));
        let local = Endpoint::new("http://127.0.0.1:1234/").unwrap();
        assert!(local.accepts_discovered(
            &Endpoint::new("http://127.0.0.1:1234/region/").unwrap(),
            "weixin.qq.com"
        ));
        assert!(!local.accepts_discovered(
            &Endpoint::new("http://127.0.0.1:1235/").unwrap(),
            "weixin.qq.com"
        ));
    }

    #[test]
    fn invalid_retry_durations_do_not_panic_or_spin() {
        for value in [-1.0, f64::NAN, f64::INFINITY, f64::MAX] {
            assert!(retry_duration(value).is_err());
        }
        assert_eq!(retry_duration(0.25).unwrap(), Duration::from_millis(250));
    }
}
