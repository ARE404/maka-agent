use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::Value;

use super::{Credentials, PollResult, Provider};
use crate::{Error, Result, Secret, identifier, required};

pub(super) fn generate_key() -> Result<Secret> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Protocol("QQ binding key generation failed"))?;
    Secret::new(STANDARD.encode(bytes))
}

pub(super) fn data(response: &Value) -> Result<&Value> {
    match response["retcode"].as_i64() {
        Some(0) => response
            .get("data")
            .filter(|value| value.is_object())
            .ok_or(Error::Protocol("missing QQ binding response data")),
        Some(code) => Err(Error::Api { code }),
        None => Err(Error::Protocol("missing QQ binding response code")),
    }
}

pub(super) fn poll(response: &Value, key: &Secret) -> Result<PollResult> {
    let data = data(response)?;
    match data["status"].as_i64() {
        Some(3) => Ok(PollResult::Expired),
        Some(2) => Ok(PollResult::Confirmed(Credentials {
            provider: Provider::Qq,
            app_id: identifier(&data["bot_appid"])?,
            app_secret: decrypt(required(data, "bot_encrypt_secret")?, key)?,
            user_id: None,
        })),
        _ => Ok(PollResult::Pending),
    }
}

fn decrypt(payload: &str, key: &Secret) -> Result<Secret> {
    let key = STANDARD
        .decode(key.expose())
        .map_err(|_| Error::Protocol("invalid QQ binding key"))?;
    let mut payload = STANDARD
        .decode(payload)
        .map_err(|_| Error::Protocol("invalid QQ encrypted secret"))?;
    if key.len() != 32 || payload.len() <= 28 {
        return Err(Error::Protocol("invalid QQ encrypted secret envelope"));
    }
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, &key)
        .map_err(|_| Error::Protocol("invalid QQ binding key"))?;
    let nonce = aead::Nonce::try_assume_unique_for_key(&payload[..12])
        .map_err(|_| Error::Protocol("invalid QQ encrypted secret nonce"))?;
    let plaintext = aead::LessSafeKey::new(key)
        .open_in_place(nonce, aead::Aad::empty(), &mut payload[12..])
        .map_err(|_| Error::Protocol("QQ encrypted secret authentication failed"))?;
    let plaintext =
        std::str::from_utf8(plaintext).map_err(|_| Error::Protocol("QQ secret is not UTF-8"))?;
    Secret::new(plaintext)
}
