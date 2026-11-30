use std::time::Duration;

use reqwest::{RequestBuilder, Url};
use serde_json::{Value, json};

use crate::{CancellationToken, Endpoint, Error, Result, Secret, http::Http, required};

mod qq;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Qq,
    Wecom,
    Feishu,
    Lark,
    Dingtalk,
}

impl Provider {
    pub fn domain(self) -> Option<&'static str> {
        match self {
            Self::Feishu => Some("feishu.cn"),
            Self::Lark => Some("larksuite.com"),
            _ => None,
        }
    }

    fn endpoint(self) -> &'static str {
        match self {
            Self::Qq => "https://q.qq.com/",
            Self::Wecom => "https://work.weixin.qq.com/",
            Self::Feishu => "https://accounts.feishu.cn/",
            Self::Lark => "https://accounts.larksuite.com/",
            Self::Dingtalk => "https://oapi.dingtalk.com/",
        }
    }
}

#[derive(Debug)]
enum Token {
    Device(Secret),
    Wecom(Secret),
    Qq { task_id: Secret, key: Secret },
}

#[derive(Debug)]
pub struct Session {
    pub verification_url: Secret,
    pub poll_interval: Duration,
    pub expires_in: Duration,
    provider: Provider,
    token: Token,
}

#[derive(Debug)]
pub struct Credentials {
    pub provider: Provider,
    pub app_id: String,
    pub app_secret: Secret,
    pub user_id: Option<String>,
}

#[derive(Debug)]
pub enum PollResult {
    Pending,
    SlowDown,
    Expired,
    Denied,
    Confirmed(Credentials),
}

pub struct Client {
    provider: Provider,
    product_version: String,
    http: Http,
    #[cfg(test)]
    transport: Option<tests::Transport>,
}

impl Client {
    pub fn new(provider: Provider, product_version: &str) -> Result<Self> {
        Ok(Self {
            provider,
            product_version: product_version.to_owned(),
            http: Http::new(Endpoint::new(provider.endpoint())?)?,
            #[cfg(test)]
            transport: None,
        })
    }

    pub async fn start(&self, cancel: &CancellationToken) -> Result<Session> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = self.start_inner() => result,
        }
    }

    async fn start_inner(&self) -> Result<Session> {
        match self.provider {
            Provider::Qq => {
                let key = qq::generate_key()?;
                let response = self
                    .json_post(&["lite", "create_bind_task"], &json!({"key": key.expose()}))
                    .await?;
                let data = qq::data(&response)?;
                let task_id = Secret::new(required(data, "task_id")?)?;
                let mut url = Url::parse("https://q.qq.com/qqbot/openclaw/connect.html")
                    .map_err(|_| Error::Invalid("invalid QQ verification URL"))?;
                url.query_pairs_mut()
                    .append_pair("task_id", task_id.expose())
                    .append_pair("source", "maka")
                    .append_pair("_wv", "2");
                Ok(Session {
                    verification_url: Secret::new(url.as_str())?,
                    poll_interval: Duration::from_secs(2),
                    expires_in: Duration::from_secs(600),
                    provider: self.provider,
                    token: Token::Qq { task_id, key },
                })
            }
            Provider::Wecom => {
                let request = self
                    .http
                    .client
                    .get(self.http.endpoint.url(&["ai", "qc", "generate"])?)
                    .query(&[("source", "maka"), ("plat", platform_code())]);
                let response = self.request(request, false).await?;
                Ok(Session {
                    verification_url: verification_url(required(&response["data"], "auth_url")?)?,
                    poll_interval: Duration::from_secs(5),
                    expires_in: Duration::from_secs(600),
                    provider: self.provider,
                    token: Token::Wecom(Secret::new(required(&response["data"], "scode")?)?),
                })
            }
            Provider::Feishu | Provider::Lark => {
                let init = self.form_post(&[("action", "init")]).await?;
                if !init["supported_auth_methods"]
                    .as_array()
                    .is_some_and(|methods| methods.iter().any(|method| method == "client_secret"))
                {
                    return Err(Error::Protocol(
                        "registration does not support client_secret",
                    ));
                }
                let begin = self
                    .form_post(&[
                        ("action", "begin"),
                        ("archetype", "PersonalAgent"),
                        ("auth_method", "client_secret"),
                        ("request_user_info", "open_id"),
                    ])
                    .await?;
                let verification =
                    verification_url(required(&begin, "verification_uri_complete")?)?;
                let mut url = Url::parse(verification.expose())
                    .map_err(|_| Error::Protocol("invalid verification URL"))?;
                let pairs: Vec<(String, String)> = url
                    .query_pairs()
                    .filter(|(key, _)| key != "from" && key != "lpv")
                    .map(|(key, value)| (key.into_owned(), value.into_owned()))
                    .collect();
                url.set_query(None);
                url.query_pairs_mut()
                    .extend_pairs(pairs)
                    .append_pair("from", "maka")
                    .append_pair("lpv", &self.product_version);
                self.device_session(&begin, url.as_str(), 600)
            }
            Provider::Dingtalk => {
                let init = self
                    .json_post(&["app", "registration", "init"], &json!({"source": "MAKA"}))
                    .await?;
                if init["errcode"].as_i64() != Some(0) {
                    return Err(Error::Protocol("DingTalk registration init failed"));
                }
                let begin = self
                    .json_post(
                        &["app", "registration", "begin"],
                        &json!({"nonce": required(&init, "nonce")?}),
                    )
                    .await?;
                let url_field = if begin
                    .get("pc_verification_uri_complete")
                    .is_some_and(|value| !value.is_null())
                {
                    "pc_verification_uri_complete"
                } else {
                    "verification_uri_complete"
                };
                self.device_session(&begin, required(&begin, url_field)?, 7200)
            }
        }
    }

    fn device_session(&self, begin: &Value, url: &str, default_ttl: u64) -> Result<Session> {
        let expiry = if matches!(self.provider, Provider::Feishu | Provider::Lark) {
            begin
                .get("expire_in")
                .filter(|value| !value.is_null())
                .or_else(|| begin.get("expires_in"))
        } else {
            begin.get("expires_in")
        };
        Ok(Session {
            verification_url: verification_url(url)?,
            poll_interval: seconds(begin.get("interval"), 5)?
                .clamp(Duration::from_secs(1), Duration::from_secs(30)),
            expires_in: seconds(expiry, default_ttl)?,
            provider: self.provider,
            token: Token::Device(Secret::new(required(begin, "device_code")?)?),
        })
    }

    pub async fn poll(&self, session: &Session, cancel: &CancellationToken) -> Result<PollResult> {
        if session.provider != self.provider {
            return Err(Error::Invalid(
                "onboarding session belongs to another provider",
            ));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = self.poll_inner(session) => result,
        }
    }

    async fn poll_inner(&self, session: &Session) -> Result<PollResult> {
        match (&session.token, self.provider) {
            (Token::Qq { task_id, key }, Provider::Qq) => {
                let response = self
                    .json_post(
                        &["lite", "poll_bind_result"],
                        &json!({"task_id": task_id.expose()}),
                    )
                    .await?;
                qq::poll(&response, key)
            }
            (Token::Wecom(scode), Provider::Wecom) => {
                let request = self
                    .http
                    .client
                    .get(self.http.endpoint.url(&["ai", "qc", "query_result"])?)
                    .query(&[("scode", scode.expose())]);
                let response = self.request(request, false).await?;
                let data = &response["data"];
                if data["status"] == "success" {
                    return self.credentials(&data["bot_info"], "botid", "secret");
                }
                let status = data["status"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if ["cancel", "reject", "refuse"]
                    .iter()
                    .any(|marker| status.contains(marker))
                {
                    Ok(PollResult::Denied)
                } else if ["expire", "timeout", "invalid", "fail"]
                    .iter()
                    .any(|marker| status.contains(marker))
                {
                    Ok(PollResult::Expired)
                } else {
                    Ok(PollResult::Pending)
                }
            }
            (Token::Device(code), Provider::Feishu | Provider::Lark) => {
                let response = self
                    .form_post(&[("action", "poll"), ("device_code", code.expose())])
                    .await?;
                if response["client_id"].is_string() && response["client_secret"].is_string() {
                    return self.credentials(&response, "client_id", "client_secret");
                }
                match response["error"].as_str() {
                    Some("authorization_pending") => Ok(PollResult::Pending),
                    Some("slow_down") => Ok(PollResult::SlowDown),
                    Some("expired_token") => Ok(PollResult::Expired),
                    Some("access_denied") => Ok(PollResult::Denied),
                    _ => Err(Error::Protocol("unknown registration poll status")),
                }
            }
            (Token::Device(code), Provider::Dingtalk) => {
                let response = self
                    .json_post(
                        &["app", "registration", "poll"],
                        &json!({"device_code": code.expose()}),
                    )
                    .await?;
                match response["status"].as_str() {
                    Some("SUCCESS") => self.credentials(&response, "client_id", "client_secret"),
                    Some("WAITING") => Ok(PollResult::Pending),
                    Some("EXPIRED") => Ok(PollResult::Expired),
                    Some("FAIL") => Ok(PollResult::Denied),
                    _ => Err(Error::Protocol("unknown registration poll status")),
                }
            }
            _ => Err(Error::Invalid("invalid onboarding session")),
        }
    }

    fn credentials(&self, data: &Value, id: &str, secret: &str) -> Result<PollResult> {
        Ok(PollResult::Confirmed(Credentials {
            provider: self.provider,
            app_id: required(data, id)?.to_owned(),
            app_secret: Secret::new(required(data, secret)?)?,
            user_id: data["user_info"]["open_id"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        }))
    }

    async fn json_post(&self, path: &[&str], body: &Value) -> Result<Value> {
        self.request(
            self.http
                .post(path, body)?
                .header("Accept", "application/json"),
            false,
        )
        .await
    }

    async fn form_post(&self, body: &[(&str, &str)]) -> Result<Value> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(body.iter().copied())
            .finish();
        let request = self
            .http
            .client
            .post(
                self.http
                    .endpoint
                    .url(&["oauth", "v1", "app", "registration"])?,
            )
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body);
        self.request(request, true).await
    }

    async fn request(&self, request: RequestBuilder, oauth_errors: bool) -> Result<Value> {
        let timeout = if self.provider == Provider::Qq {
            10
        } else {
            15
        };
        let request = request.timeout(Duration::from_secs(timeout)).build()?;
        #[cfg(not(test))]
        let mut response = self.http.client.execute(request).await?;
        #[cfg(test)]
        let mut response = self
            .transport
            .as_ref()
            .expect("onboarding unit tests require an in-memory transport")
            .send(request)
            .await;
        let status = response.status();
        if response
            .content_length()
            .is_some_and(|size| size > crate::http::MAX_BODY as u64)
        {
            return Err(Error::ResponseTooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if body.len() + chunk.len() > crate::http::MAX_BODY {
                return Err(Error::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        let json = serde_json::from_slice::<Value>(&body);
        if !status.is_success()
            && !(oauth_errors && json.as_ref().is_ok_and(|value| value["error"].is_string()))
        {
            return Err(Error::HttpStatus(status.as_u16()));
        }
        Ok(json?)
    }
}

fn seconds(value: Option<&Value>, fallback: u64) -> Result<Duration> {
    let seconds = match value.filter(|value| !value.is_null()) {
        None => fallback as f64,
        Some(Value::String(value)) => value
            .parse::<f64>()
            .map_err(|_| Error::Protocol("invalid registration duration"))?,
        Some(value) => value
            .as_f64()
            .ok_or(Error::Protocol("invalid registration duration"))?,
    };
    if seconds <= 0.0 {
        return Err(Error::Protocol("invalid registration duration"));
    }
    let duration = crate::http::retry_duration(seconds)?;
    if std::time::Instant::now().checked_add(duration).is_none()
        || std::time::SystemTime::now().checked_add(duration).is_none()
    {
        return Err(Error::Protocol("registration duration exceeds clock range"));
    }
    Ok(duration)
}

fn verification_url(value: &str) -> Result<Secret> {
    let url = Url::parse(value).map_err(|_| Error::Protocol("invalid verification URL"))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::Protocol(
            "verification URL must be HTTPS without credentials",
        ));
    }
    Secret::new(value)
}

fn platform_code() -> &'static str {
    if cfg!(target_os = "macos") {
        "1"
    } else if cfg!(target_os = "windows") {
        "2"
    } else if cfg!(target_os = "linux") {
        "3"
    } else {
        "0"
    }
}
