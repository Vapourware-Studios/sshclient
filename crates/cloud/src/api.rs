//! HTTP to the sync server. The transport is a trait so the sync engine can
//! be tested against an in-memory server; [`HttpTransport`] is the real one.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde_json::{Value, json};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApiRequest {
    pub method: Method,
    pub url: String,
    pub token: Option<String>,
    pub body: Option<Value>,
}

/// A response: its status and its JSON body (`{}` when it had none).
#[derive(Debug, Clone, PartialEq)]
pub struct HttpReply {
    pub status: u16,
    pub json: Value,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait Transport: Send + Sync {
    /// Network failures are `Err`; any HTTP status is `Ok`.
    fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<HttpReply, String>>;
}

/// A failed API call, with the HTTP status when there was one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: Option<u16>,
    pub message: String,
}

impl ApiError {
    pub fn local(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<vault::VaultError> for ApiError {
    fn from(err: vault::VaultError) -> Self {
        Self::local(err.to_string())
    }
}

impl From<String> for ApiError {
    fn from(message: String) -> Self {
        Self::local(message)
    }
}

fn js_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "undefined".into(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// The sync server's reply as sync.js's `api()` reads it.
pub fn api_result(reply: HttpReply) -> Result<Value, ApiError> {
    if (200..300).contains(&reply.status) {
        return Ok(reply.json);
    }
    let error = reply.json.get("error").filter(|e| truthy(e));
    let message = match reply.json.get("record_id").filter(|id| truthy(id)) {
        Some(record_id) => format!(
            "{} (record_id: {})",
            js_text(error),
            js_text(Some(record_id))
        ),
        None => match error {
            Some(error) => js_text(Some(error)),
            None => format!("Sync server error ({})", reply.status),
        },
    };
    Err(ApiError {
        status: Some(reply.status),
        message,
    })
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        _ => true,
    }
}

pub struct HttpTransport {
    client: reqwest::Client,
}

impl HttpTransport {
    pub fn new() -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|err| err.to_string())?;
        Ok(Self { client })
    }
}

impl Transport for HttpTransport {
    fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<HttpReply, String>> {
        Box::pin(async move {
            let method = match request.method {
                Method::Get => reqwest::Method::GET,
                Method::Post => reqwest::Method::POST,
                Method::Put => reqwest::Method::PUT,
                Method::Delete => reqwest::Method::DELETE,
            };
            let mut builder = self.client.request(method, &request.url);
            if let Some(token) = &request.token {
                builder = builder.bearer_auth(token);
            }
            if let Some(body) = &request.body {
                builder = builder.json(body);
            }
            let response = builder.send().await.map_err(describe)?;
            let status = response.status().as_u16();
            let json = response.json::<Value>().await.unwrap_or_else(|_| json!({}));
            let json = if json.is_object() { json } else { json!({}) };
            Ok(HttpReply { status, json })
        })
    }
}

fn describe(err: reqwest::Error) -> String {
    if err.is_timeout() {
        "The operation was aborted due to timeout".into()
    } else if err.is_connect() {
        "fetch failed".into()
    } else {
        err.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, json: Value) -> HttpReply {
        HttpReply { status, json }
    }

    #[test]
    fn errors_read_like_sync_js() {
        assert_eq!(
            api_result(reply(200, json!({ "a": 1 }))).unwrap(),
            json!({ "a": 1 })
        );
        let err = api_result(reply(400, json!({ "error": "bad", "record_id": "r1" }))).unwrap_err();
        assert_eq!(err.message, "bad (record_id: r1)");
        assert_eq!(err.status, Some(400));
        assert_eq!(
            api_result(reply(403, json!({ "error": "nope" })))
                .unwrap_err()
                .message,
            "nope"
        );
        assert_eq!(
            api_result(reply(502, json!({}))).unwrap_err().message,
            "Sync server error (502)"
        );
    }
}
