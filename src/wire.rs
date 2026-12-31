//! API wire formats the gateway can pass through, and the errors the gateway
//! itself answers with in each of them.

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::config::WireSetting;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wire {
    AnthropicMessages,
    OpenAiChat,
    OpenAiResponses,
    Opaque,
}

impl Wire {
    /// The name in the config file, the ledger and the log.
    pub fn name(self) -> &'static str {
        match self {
            Wire::AnthropicMessages => "anthropic-messages",
            Wire::OpenAiChat => "openai-chat",
            Wire::OpenAiResponses => "openai-responses",
            Wire::Opaque => "opaque",
        }
    }
}

/// The wire format of a request. `rest_path` is the path after the provider id.
pub fn detect(setting: &WireSetting, rest_path: &str) -> Wire {
    match setting {
        WireSetting::Fixed(wire) => *wire,
        WireSetting::Auto => detect_from_path(rest_path),
    }
}

fn detect_from_path(rest_path: &str) -> Wire {
    let path = rest_path
        .split_once('?')
        .map_or(rest_path, |(path, _)| path);
    let mut segments = path.trim_end_matches('/').rsplit('/');
    match (segments.next(), segments.next()) {
        (Some("messages"), _) => Wire::AnthropicMessages,
        (Some("completions"), Some("chat")) => Wire::OpenAiChat,
        (Some("responses"), _) | (Some("compact"), Some("responses")) => Wire::OpenAiResponses,
        _ => Wire::Opaque,
    }
}

/// Why the gateway refused a request without an upstream reply to hand back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GatewayErrorKind {
    Unauthorized,
    Forbidden,
    BadRequest,
    MethodNotAllowed,
    UnknownProvider,
    NoAccount,
    LimitExceeded,
    /// The provider could not be reached or did not answer in time.
    UpstreamUnavailable,
    /// The gateway's database cannot be reached or used for now.
    StoreUnavailable,
    /// The gateway's own store failed.
    Internal,
}

impl GatewayErrorKind {
    fn status_and_type(self) -> (StatusCode, &'static str) {
        match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "gateway_unauthorized"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "gateway_forbidden"),
            Self::BadRequest => (StatusCode::BAD_REQUEST, "gateway_bad_request"),
            Self::MethodNotAllowed => {
                (StatusCode::METHOD_NOT_ALLOWED, "gateway_method_not_allowed")
            }
            Self::UnknownProvider => (StatusCode::NOT_FOUND, "gateway_unknown_provider"),
            Self::NoAccount => (StatusCode::SERVICE_UNAVAILABLE, "gateway_no_account"),
            Self::LimitExceeded => (StatusCode::TOO_MANY_REQUESTS, "gateway_limit_exceeded"),
            Self::UpstreamUnavailable => (StatusCode::BAD_GATEWAY, "gateway_upstream_unavailable"),
            Self::StoreUnavailable => {
                (StatusCode::SERVICE_UNAVAILABLE, "gateway_store_unavailable")
            }
            Self::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "gateway_internal"),
        }
    }
}

/// An error response in the shape the caller's wire format expects. `message`
/// goes to the caller, so it must not hold a credential, key or body content.
pub fn gateway_error(wire: Wire, kind: GatewayErrorKind, message: &str) -> Response {
    let (status, error_type) = kind.status_and_type();
    let body = match wire {
        Wire::AnthropicMessages => json!({
            "type": "error",
            "error": {"type": error_type, "message": message},
        }),
        Wire::OpenAiChat | Wire::OpenAiResponses => json!({
            "error": {"message": message, "type": error_type, "code": error_type},
        }),
        Wire::Opaque => json!({
            "error": {"type": error_type, "message": message},
        }),
    };
    let headers = [(header::CONTENT_TYPE, "application/json")];
    (status, headers, body.to_string()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn auto_detects_from_path_suffix() {
        let auto = WireSetting::Auto;
        assert_eq!(detect(&auto, "v1/messages"), Wire::AnthropicMessages);
        assert_eq!(detect(&auto, "chat/completions"), Wire::OpenAiChat);
        assert_eq!(detect(&auto, "v1/responses"), Wire::OpenAiResponses);
        assert_eq!(detect(&auto, "v1/responses/compact"), Wire::OpenAiResponses);
        assert_eq!(detect(&auto, "v1/compact"), Wire::Opaque);
        assert_eq!(detect(&auto, "v1/messages/count_tokens"), Wire::Opaque);
        assert_eq!(detect(&auto, "models"), Wire::Opaque);
        assert_eq!(detect(&auto, "t/x/v1/systemone"), Wire::Opaque);
    }

    #[test]
    fn auto_matches_whole_segments_only() {
        let auto = WireSetting::Auto;
        assert_eq!(detect(&auto, "v1/xmessages"), Wire::Opaque);
        assert_eq!(detect(&auto, "v1/xchat/completions"), Wire::Opaque);
        assert_eq!(detect(&auto, "completions"), Wire::Opaque);
        assert_eq!(detect(&auto, ""), Wire::Opaque);
        assert_eq!(detect(&auto, "messages"), Wire::AnthropicMessages);
    }

    #[test]
    fn auto_ignores_a_trailing_slash_and_query() {
        let auto = WireSetting::Auto;
        assert_eq!(detect(&auto, "v1/messages/"), Wire::AnthropicMessages);
        assert_eq!(detect(&auto, "v1/responses?a=b/c"), Wire::OpenAiResponses);
    }

    #[test]
    fn fixed_setting_wins_over_path() {
        let fixed = WireSetting::Fixed(Wire::Opaque);
        assert_eq!(detect(&fixed, "v1/messages"), Wire::Opaque);
        let fixed = WireSetting::Fixed(Wire::OpenAiChat);
        assert_eq!(detect(&fixed, "models"), Wire::OpenAiChat);
    }

    async fn read(response: Response) -> (StatusCode, String, Value) {
        let status = response.status();
        let content_type = response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .to_string();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            content_type,
            serde_json::from_slice(&bytes).unwrap(),
        )
    }

    #[tokio::test]
    async fn error_shapes() {
        let t = "gateway_limit_exceeded";
        let openai = json!({"error": {"message": "m", "type": t, "code": t}});
        let cases = [
            (
                Wire::AnthropicMessages,
                json!({"type": "error", "error": {"type": t, "message": "m"}}),
            ),
            (Wire::OpenAiChat, openai.clone()),
            (Wire::OpenAiResponses, openai),
            (Wire::Opaque, json!({"error": {"type": t, "message": "m"}})),
        ];
        for (wire, expected) in cases {
            let response = gateway_error(wire, GatewayErrorKind::LimitExceeded, "m");
            let (status, content_type, body) = read(response).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{wire:?}");
            assert_eq!(content_type, "application/json", "{wire:?}");
            assert_eq!(body, expected, "{wire:?}");
        }
    }

    #[tokio::test]
    async fn each_kind_has_its_status_and_type() {
        use GatewayErrorKind::*;
        let cases = [
            (Unauthorized, 401, "gateway_unauthorized"),
            (Forbidden, 403, "gateway_forbidden"),
            (BadRequest, 400, "gateway_bad_request"),
            (MethodNotAllowed, 405, "gateway_method_not_allowed"),
            (UnknownProvider, 404, "gateway_unknown_provider"),
            (NoAccount, 503, "gateway_no_account"),
            (LimitExceeded, 429, "gateway_limit_exceeded"),
            (UpstreamUnavailable, 502, "gateway_upstream_unavailable"),
            (StoreUnavailable, 503, "gateway_store_unavailable"),
            (Internal, 500, "gateway_internal"),
        ];
        for (kind, code, name) in cases {
            let (status, _, body) = read(gateway_error(Wire::Opaque, kind, "m")).await;
            assert_eq!(status.as_u16(), code, "{kind:?}");
            assert_eq!(body["error"]["type"], name, "{kind:?}");
        }
    }

    #[tokio::test]
    async fn error_message_is_escaped() {
        let message = "a \"quoted\"\nline \\ here";
        let response = gateway_error(Wire::Opaque, GatewayErrorKind::BadRequest, message);
        let (_, _, body) = read(response).await;
        assert_eq!(body["error"]["message"], message);
    }
}
