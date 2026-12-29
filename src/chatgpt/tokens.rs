//! The tokens of a ChatGPT sign-in, their JSON form and what is read from the
//! access token, a JWT.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One hour, for a reply that says nothing about when its token ends.
const DEFAULT_LIFETIME: i64 = 3600;
const AUTH_CLAIM: &str = "https://api.openai.com/auth";

/// What a sign-in stores, sealed. It has no `Debug`: every field is a secret
/// or names one. Times are seconds since 1970.
#[derive(Clone, Serialize, Deserialize)]
pub struct ChatGptTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub account_id: String,
    pub expires_at: i64,
    pub obtained_at: i64,
}

impl ChatGptTokens {
    pub fn to_json(&self) -> Vec<u8> {
        // Strings and integers only, which always serialize.
        serde_json::to_vec(self).unwrap_or_default()
    }

    pub fn from_json(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }
}

/// The payload of a JWT. The signature is not checked: the token came from the
/// issuer over the connection torii made.
fn payload(jwt: &str) -> Option<Value> {
    let part = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The account the access token names, if it does.
pub fn account_id(jwt: &str) -> Option<String> {
    let id = payload(jwt)?
        .get(AUTH_CLAIM)?
        .get("chatgpt_account_id")?
        .as_str()?
        .to_string();
    (!id.is_empty()).then_some(id)
}

/// The claim `exp`, else `expires_in` seconds from `now`, else an hour from it.
pub fn expires_at(jwt: &str, expires_in: Option<i64>, now: i64) -> i64 {
    payload(jwt)
        .and_then(|claims| claims.get("exp")?.as_i64())
        .or(expires_in.map(|seconds| now.saturating_add(seconds)))
        .unwrap_or(now.saturating_add(DEFAULT_LIFETIME))
}

#[cfg(test)]
mod tests;
