use std::{
    error::Error,
    io,
    time::{Duration, SystemTime},
};

use crate::{LlmError, TransientKind};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::Value;

/// Maximum retry delay accepted from an upstream `Retry-After` header.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);

pub fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    let delta = date.duration_since(SystemTime::now()).unwrap_or_default();
    Some(delta.min(MAX_RETRY_AFTER))
}

pub fn http(status: u16, body: &str, retry_after: Option<Duration>) -> Option<LlmError> {
    if (400..500).contains(&status) && crate::context_length_error(body) {
        return Some(LlmError::ContextLength);
    }
    if !matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529) {
        return None;
    }
    let data = serde_json::from_str::<Value>(body).unwrap_or_default();
    let lower = body.to_ascii_lowercase();
    if permanent(data.get("error").unwrap_or(&data))
        || [
            "insufficient_quota",
            "quota exceeded",
            "exceeded your current quota",
            "billing hard limit",
            "credit balance",
            "usage limit exceeded",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
        || crate::context_length_error(body)
    {
        return None;
    }
    Some(LlmError::Transient {
        kind: TransientKind::Http(status),
        retry_after,
        detail: None,
    })
}

pub fn event(error: &Value) -> Option<LlmError> {
    if permanent(error) {
        return None;
    }
    let code = error["code"].as_str().unwrap_or_default();
    let kind = error["type"].as_str().unwrap_or_default();
    if [code, kind].iter().any(|name| {
        matches!(
            *name,
            "server_error"
                | "overloaded_error"
                | "rate_limit_exceeded"
                | "rate_limit_error"
                | "request_timeout"
        )
    }) {
        return Some(LlmError::transient(TransientKind::Upstream));
    }
    None
}

fn permanent(error: &Value) -> bool {
    ["type", "code"]
        .iter()
        .filter_map(|key| error[key].as_str())
        .any(|name| {
            matches!(
                name,
                "insufficient_quota"
                    | "quota_exceeded"
                    | "billing_hard_limit_reached"
                    | "billing_error"
                    | "insufficient_credits"
                    | "invalid_api_key"
                    | "authentication_error"
                    | "permission_denied"
                    | "invalid_request_error"
                    | "invalid_parameter"
                    | "invalid_params"
                    | "unsupported_parameter"
                    | "context_length_exceeded"
            )
        })
}

pub fn network(error: &reqwest::Error) -> Option<LlmError> {
    if error.is_timeout() {
        return Some(LlmError::transient(TransientKind::Timeout));
    }
    if error.is_builder() || error.is_redirect() || error.is_status() {
        return None;
    }
    if error.is_body() {
        return Some(LlmError::transient(TransientKind::InterruptedStream));
    }
    // Reqwest wraps read failures from bytes_stream as decode errors. Inspect
    // the cause so an actual content decoding error remains permanent.
    let mut cause = error.source();
    while let Some(inner) = cause {
        if inner.downcast_ref::<io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::NotConnected
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::NetworkUnreachable
                    | io::ErrorKind::HostUnreachable
            )
        }) {
            let kind = if error.is_decode() {
                TransientKind::InterruptedStream
            } else {
                TransientKind::Connection
            };
            return Some(LlmError::transient(kind));
        }
        cause = inner.source();
    }
    None
}

pub fn reqwest(error: reqwest::Error) -> LlmError {
    network(&error).unwrap_or_else(|| LlmError::Provider(error.without_url().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, "12".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(12)));
        let target = SystemTime::now() + Duration::from_secs(120);
        headers.insert(
            RETRY_AFTER,
            httpdate::fmt_http_date(target).parse().unwrap(),
        );
        assert!(
            (Duration::from_secs(110)..=Duration::from_secs(120))
                .contains(&retry_after(&headers).unwrap())
        );
        headers.insert(
            RETRY_AFTER,
            "Thu, 01 Jan 1970 00:00:00 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
        headers.insert(RETRY_AFTER, "not a date".parse().unwrap());
        assert_eq!(retry_after(&headers), None);
    }

    #[test]
    fn retry_after_caps_oversized_seconds_and_far_future_http_dates() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, "999999999".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(MAX_RETRY_AFTER));
        headers.insert(RETRY_AFTER, u64::MAX.to_string().parse().unwrap());
        assert_eq!(retry_after(&headers), Some(MAX_RETRY_AFTER));
        let far_future = SystemTime::now() + Duration::from_secs(86_400);
        headers.insert(
            RETRY_AFTER,
            httpdate::fmt_http_date(far_future).parse().unwrap(),
        );
        assert_eq!(retry_after(&headers), Some(MAX_RETRY_AFTER));
    }

    #[test]
    fn rate_pressure_is_retryable_but_quota_and_invalid_requests_are_not() {
        let hint = Some(Duration::from_secs(4));
        assert!(
            matches!(http(429, r#"{"error":{"code":"rate_limit_exceeded"}}"#, hint),
            Some(LlmError::Transient { kind: TransientKind::Http(429), retry_after, .. }) if retry_after == hint)
        );
        for (status, body) in [
            (401, "bad key"),
            (400, "bad request"),
            (429, r#"{"error":{"code":"insufficient_quota"}}"#),
            (
                429,
                r#"{"error":{"code":"insufficient_quota"}}"#,
            ),
            (503, r#"{"error":{"type":"invalid_request_error"}}"#),
        ] {
            assert!(http(status, body, hint).is_none());
        }
    }
}
