//! The requests to the issuer: start, poll, exchange and refresh. An error or a
//! log line never holds a token, a code or text from a reply's body.

use std::time::Duration;

use hyper::body::Bytes;
use serde_json::Value;
use url::Url;
use zeroize::Zeroizing;

use super::tokens::{self, ChatGptTokens};
use crate::clock::Clock;

const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(20);
/// Sent with the others. It is taken out only to be wiped.
const UNUSED_TOKEN: &str = "id_token";
const MAX_BODY: usize = 1024 * 1024;
const DEFAULT_INTERVAL: u64 = 5;
const SLOW_DOWN_BY: u64 = 5;

/// Why a sign-in step ended. None of these holds text from a reply.
#[derive(Debug, thiserror::Error)]
pub enum IssuerError {
    #[error("the issuer answered the {step} step with status {status}")]
    Status { step: &'static str, status: u16 },
    #[error("the issuer could not be reached for the {step} step ({reason})")]
    Unreachable {
        step: &'static str,
        reason: &'static str,
    },
    #[error("the issuer's reply to the {step} step could not be read")]
    Unreadable { step: &'static str },
    #[error("the access token names no ChatGPT account")]
    NoAccount,
}

/// A started sign-in. It has no `Debug`: the code is a secret.
pub struct DeviceCode {
    pub device_auth_id: String,
    pub user_code: String,
    pub interval: Duration,
    /// Where the operator enters the code.
    pub verification_url: String,
}

/// The authorization the operator approved. No `Debug`.
pub struct Authorized {
    pub authorization_code: String,
    pub code_verifier: String,
    /// The one the authorization was asked for with.
    pub redirect_uri: String,
}

pub enum Poll {
    /// Not yet; poll again after this long.
    Pending(Duration),
    Ready(Authorized),
}

/// How a refresh ended.
pub enum Refresh {
    Renewed(ChatGptTokens),
    /// The issuer refuses for good.
    Ended,
    /// Nothing is known to be wrong with the sign-in; try again later.
    Failed,
}

/// Where the issuer is and who is asking.
pub struct Issuer<'a> {
    pub http: &'a reqwest::Client,
    pub base: &'a Url,
    pub client_id: &'a str,
}

/// `path` after `base`, keeping the path `base` has, with one `/` between.
pub fn join(base: &Url, path: &str) -> String {
    format!(
        "{}/{}",
        base.as_str().trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

struct Reply {
    status: u16,
    body: Zeroizing<Vec<u8>>,
}

impl Reply {
    fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }

    /// `error`, or `error.code` when `error` is an object.
    fn error_code(&self) -> Option<String> {
        let body = self.json()?;
        match body.get("error")? {
            Value::String(code) => Some(code.clone()),
            Value::Object(error) => error.get("code")?.as_str().map(str::to_string),
            _ => None,
        }
    }
}

impl Issuer<'_> {
    async fn send(
        &self,
        step: &'static str,
        request: reqwest::RequestBuilder,
        timeout: Duration,
    ) -> Result<Reply, IssuerError> {
        let unreachable = |error: reqwest::Error| IssuerError::Unreachable {
            step,
            reason: if error.is_timeout() {
                "timed out"
            } else if error.is_connect() {
                "connect"
            } else {
                "failed"
            },
        };
        let work = async {
            let mut response = request.send().await?;
            let status = response.status().as_u16();
            let mut body = Zeroizing::new(Vec::new());
            while let Some(chunk) = response.chunk().await? {
                body.extend_from_slice(&chunk);
                if body.len() > MAX_BODY {
                    body.truncate(MAX_BODY);
                    break;
                }
            }
            Ok::<_, reqwest::Error>(Reply { status, body })
        };
        // The request's own timeout would not cover a body that stalls.
        match tokio::time::timeout(timeout, work).await {
            Ok(done) => done.map_err(unreachable),
            Err(_) => Err(IssuerError::Unreachable {
                step,
                reason: "timed out",
            }),
        }
    }

    fn json_post(&self, path: &str, body: &Value) -> reqwest::RequestBuilder {
        self.http
            .post(join(self.base, path))
            .header("content-type", "application/json")
            .body(body.to_string())
    }

    fn form(&self, path: &str, fields: &[(&str, &str)]) -> reqwest::RequestBuilder {
        // Wiped when sent. Room for all of it from the start, as growing would
        // leave copies behind: a byte becomes at most three.
        let longest = fields.iter().map(|(k, v)| 3 * (k.len() + v.len()) + 2);
        let mut body = Zeroizing::new(String::with_capacity(longest.sum()));
        url::form_urlencoded::Serializer::new(&mut *body).extend_pairs(fields);
        self.http
            .post(join(self.base, path))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Bytes::from_owner(body))
    }

    /// Asks for a code the operator enters at `verification_url`.
    pub async fn start(&self) -> Result<DeviceCode, IssuerError> {
        let step = "start";
        let request = self.json_post(
            "/api/accounts/deviceauth/usercode",
            &serde_json::json!({ "client_id": self.client_id }),
        );
        let reply = self.send(step, request, SIGN_IN_TIMEOUT).await?;
        if reply.status != 200 {
            return Err(IssuerError::Status {
                step,
                status: reply.status,
            });
        }
        let unreadable = || IssuerError::Unreadable { step };
        let body = reply.json().ok_or_else(unreadable)?;
        let text = |name: &str| body.get(name)?.as_str().map(str::to_string);
        let interval = match body.get("interval") {
            None | Some(Value::Null) => DEFAULT_INTERVAL,
            Some(Value::Number(number)) => number.as_u64().ok_or_else(unreadable)?,
            Some(Value::String(digits)) => digits.trim().parse().map_err(|_| unreadable())?,
            Some(_) => return Err(unreadable()),
        };
        Ok(DeviceCode {
            device_auth_id: text("device_auth_id").ok_or_else(unreadable)?,
            user_code: text("user_code")
                .or_else(|| text("usercode"))
                .ok_or_else(unreadable)?,
            interval: Duration::from_secs(interval),
            verification_url: join(self.base, "/codex/device"),
        })
    }

    /// One poll. `interval` is the one in use; a pending answer says the next.
    pub async fn poll(&self, code: &DeviceCode, interval: Duration) -> Result<Poll, IssuerError> {
        let step = "poll";
        let request = self.json_post(
            "/api/accounts/deviceauth/token",
            &serde_json::json!({
                "device_auth_id": code.device_auth_id,
                "user_code": code.user_code,
            }),
        );
        let reply = self.send(step, request, SIGN_IN_TIMEOUT).await?;
        match reply.status {
            200 => {
                let unreadable = || IssuerError::Unreadable { step };
                let body = reply.json().ok_or_else(unreadable)?;
                let text = |name: &str| body.get(name)?.as_str().map(str::to_string);
                Ok(Poll::Ready(Authorized {
                    authorization_code: text("authorization_code").ok_or_else(unreadable)?,
                    code_verifier: text("code_verifier").ok_or_else(unreadable)?,
                    redirect_uri: join(self.base, "/deviceauth/callback"),
                }))
            }
            _ if reply.error_code().as_deref() == Some("slow_down") => Ok(Poll::Pending(
                interval.saturating_add(Duration::from_secs(SLOW_DOWN_BY)),
            )),
            403 | 404 => Ok(Poll::Pending(interval)),
            status => Err(IssuerError::Status { step, status }),
        }
    }

    /// Trades the approved authorization for tokens.
    pub async fn exchange(
        &self,
        authorized: &Authorized,
        clock: &dyn Clock,
    ) -> Result<ChatGptTokens, IssuerError> {
        let step = "exchange";
        let request = self.form(
            "/oauth/token",
            &[
                ("grant_type", "authorization_code"),
                ("client_id", self.client_id),
                ("code", authorized.authorization_code.as_str()),
                ("code_verifier", authorized.code_verifier.as_str()),
                ("redirect_uri", authorized.redirect_uri.as_str()),
            ],
        );
        let reply = self.send(step, request, SIGN_IN_TIMEOUT).await?;
        if reply.status != 200 {
            return Err(IssuerError::Status {
                step,
                status: reply.status,
            });
        }
        let unreadable = || IssuerError::Unreadable { step };
        let mut body = reply.json().ok_or_else(unreadable)?;
        let mut text = |name: &str| taken(&mut body, name);
        let access_token = text("access_token").ok_or_else(unreadable)?;
        let refresh_token = text("refresh_token").ok_or_else(unreadable)?;
        drop(text(UNUSED_TOKEN));
        let account_id = tokens::account_id(&access_token).ok_or(IssuerError::NoAccount)?;
        Ok(renewed(
            access_token,
            refresh_token,
            account_id,
            &body,
            clock,
        ))
    }

    /// Renews `current`. The account id and, when the reply has none, the
    /// refresh token are kept.
    pub async fn refresh(&self, current: &ChatGptTokens, clock: &dyn Clock) -> Refresh {
        let request = self.form(
            "/oauth/token",
            &[
                ("grant_type", "refresh_token"),
                ("client_id", self.client_id),
                ("refresh_token", current.refresh_token.as_str()),
            ],
        );
        let Ok(reply) = self.send("refresh", request, REFRESH_TIMEOUT).await else {
            return Refresh::Failed;
        };
        // Not looked for in a good reply: that would be a copy of its tokens.
        let error = (reply.status != 200).then(|| reply.error_code()).flatten();
        match (reply.status, error.as_deref()) {
            (200, _) => {}
            (401, code) if code != Some("invalid_client") => return Refresh::Ended,
            (
                400,
                Some(
                    "invalid_grant"
                    | "refresh_token_expired"
                    | "refresh_token_reused"
                    | "refresh_token_invalidated",
                ),
            ) => return Refresh::Ended,
            _ => return Refresh::Failed,
        }
        let Some(mut body) = reply.json() else {
            return Refresh::Failed;
        };
        let mut text = |name: &str| taken(&mut body, name);
        let Some(access_token) = text("access_token") else {
            return Refresh::Failed;
        };
        let refresh_token =
            text("refresh_token").unwrap_or_else(|| current.refresh_token.clone().into());
        drop(text(UNUSED_TOKEN));
        Refresh::Renewed(renewed(
            access_token,
            refresh_token,
            current.account_id.clone(),
            &body,
            clock,
        ))
    }
}

/// The text `name` holds, moved out so that no copy of it stays in `body`.
fn taken(body: &mut Value, name: &str) -> Option<Zeroizing<String>> {
    match body.get_mut(name)?.take() {
        Value::String(text) => Some(text.into()),
        _ => None,
    }
}

fn renewed(
    mut access_token: Zeroizing<String>,
    mut refresh_token: Zeroizing<String>,
    account_id: String,
    body: &Value,
    clock: &dyn Clock,
) -> ChatGptTokens {
    let now = clock
        .now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    let expires_in = body.get("expires_in").and_then(Value::as_i64);
    ChatGptTokens {
        expires_at: tokens::expires_at(&access_token, expires_in, now),
        access_token: std::mem::take(&mut *access_token),
        refresh_token: std::mem::take(&mut *refresh_token),
        account_id,
        obtained_at: now,
    }
}

#[cfg(test)]
mod tests;
