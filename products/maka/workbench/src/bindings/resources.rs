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

use maka_capabilities::call::{Attachments, ReadResource, ResourceEncoding};
use maka_plugin_core::contract::{ResourceType, text_resource_type};
use serde_json::{Value, json};
use std::{ops::Range, sync::Arc};

pub(super) fn settings(
    endpoint: &str,
    method: &str,
    input: &Value,
    secret: Option<String>,
) -> Result<Attachments, String> {
    let (required, error) = match (endpoint, method) {
        ("web", "saveKey") => (true, "web.saveKey requires a secret"),
        ("settings", "channelSave") => (
            match input.get("credential").and_then(Value::as_str) {
                Some("replace") => true,
                Some("keep" | "delete") => false,
                _ => return Err("settings channel credential action is invalid".into()),
            },
            "settings.channelSave accepts a required secret only when replacing its credential",
        ),
        ("settings", "updateNetwork") => (
            match input.get("credential").and_then(Value::as_str) {
                Some("replace") => true,
                Some("keep" | "delete") => false,
                _ => return Err("settings network credential action is invalid".into()),
            },
            "settings.updateNetwork accepts a required secret only when replacing its credential",
        ),
        _ => (
            endpoint == "settings" && matches!(method, "saveCredential" | "saveUsageCredential"),
            "only Settings credential mutations accept a required secret",
        ),
    };
    match (required, secret) {
        (true, Some(secret)) => Ok(text("secret", secret)),
        (false, None) => Ok(Attachments::new()),
        _ => Err(error.into()),
    }
}

pub(super) fn text(slot: &str, value: String) -> Attachments {
    Attachments::from([(slot.into(), Arc::new(Text(value)) as Arc<dyn ReadResource>)])
}

struct Text(String);
impl ReadResource for Text {
    fn encoding(&self) -> ResourceEncoding {
        ResourceEncoding::Utf8
    }
    fn resource_type(&self) -> ResourceType {
        text_resource_type()
    }
    fn bytes(&self) -> usize {
        self.0.len()
    }
    fn metadata(&self) -> Value {
        json!({})
    }
    fn read(&self, range: Range<usize>) -> Result<Vec<u8>, String> {
        self.0
            .get(range)
            .map(|text| text.as_bytes().to_vec())
            .ok_or_else(|| "text resource range is not on UTF-8 boundaries".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_web_key_save_attaches_the_entered_secret() {
        let input = json!({});
        let entered = || Some("fixture".to_owned());
        let attachments = settings("web", "saveKey", &input, entered()).unwrap();
        assert_eq!(attachments.len(), 1);
        let secret = &attachments["secret"];
        assert_eq!(secret.read(0..secret.bytes()).unwrap(), b"fixture");
        assert!(settings("web", "saveKey", &input, None).is_err());
        for method in ["save", "deleteKey", "checkKey"] {
            assert!(settings("web", method, &input, entered()).is_err());
            assert!(settings("web", method, &input, None).unwrap().is_empty());
        }
    }

    #[test]
    fn channel_secret_is_an_optional_request_local_resource() {
        let mut input =
            json!({"id": "synthetic-channel", "provider": "telegram", "credential": "keep"});
        let unchanged = settings("settings", "channelSave", &input, None).unwrap();
        assert!(unchanged.is_empty());
        input["credential"] = json!("replace");
        let replaced = settings(
            "settings",
            "channelSave",
            &input,
            Some("synthetic-localhost-secret".into()),
        )
        .unwrap();
        let resource = replaced.get("secret").unwrap();
        assert_eq!(
            resource.read(0..resource.bytes()).unwrap(),
            b"synthetic-localhost-secret"
        );
        assert_eq!(resource.metadata(), json!({}));
        assert!(input.get("secret").is_none());
    }

    #[test]
    fn other_channel_methods_cannot_accept_credentials() {
        for method in ["channelQuery", "channelRemove", "channelPair"] {
            assert!(settings("settings", method, &json!({}), Some("synthetic".into())).is_err());
        }
        assert!(settings("agent", "channelSave", &json!({}), Some("synthetic".into())).is_err());
    }

    #[test]
    fn channel_credential_action_must_match_the_attachment() {
        for action in ["keep", "delete", "invalid"] {
            assert!(
                settings(
                    "settings",
                    "channelSave",
                    &json!({"credential": action}),
                    Some("synthetic".into())
                )
                .is_err()
            );
        }
        assert!(
            settings(
                "settings",
                "channelSave",
                &json!({"credential": "replace"}),
                None
            )
            .is_err()
        );
        assert!(settings("settings", "channelSave", &json!({}), None).is_err());
        assert!(
            settings(
                "settings",
                "channelSave",
                &json!({"credential": "delete"}),
                None
            )
            .unwrap()
            .is_empty()
        );
    }
}
