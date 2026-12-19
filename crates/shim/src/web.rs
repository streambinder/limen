//! Plain-HTTPS web client (tier 1 of the web channel).
//!
//! The client talks to the plain-HTTPS gateway at the configured
//! base. The credential is the derived web token, read from the
//! shared cell at call time so a refresh swaps it without a
//! restart. Every operation is best-effort: a 401 or 403 means
//! the credential lacks the scope and returns a miss, never an
//! error. A 401 first triggers one re-derivation and one retry:
//! the token may simply have expired. The log carries at most
//! the operation, the channel, and the status: never the token,
//! the request body, or the response body.

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, StatusCode, Uri};
use serde_json::{Value, json};
use std::fmt;
use std::sync::Arc;

use crate::config::{Config, log};
use crate::webcred::{HttpsClient, WebChannel, build_https_client};

/// The web client: a hyper client, the gateway base URL, and
/// the shared web credential.
pub struct WebClient {
    client: HttpsClient,
    base: String,
    channel: Arc<WebChannel>,
}

impl Clone for WebClient {
    fn clone(&self) -> Self {
        WebClient {
            client: self.client.clone(),
            base: self.base.clone(),
            channel: self.channel.clone(),
        }
    }
}

impl fmt::Debug for WebClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token never appears in a debug rendering.
        f.debug_struct("WebClient")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

/// The log line for a web operation: operation, channel, status.
/// It never carries the token or any body.
fn status_line(op: &str, status: StatusCode) -> String {
    format!("web {op} status={status}")
}

/// A 401 or 403 means the credential lacks the scope: a
/// best-effort miss, not an error.
fn is_miss(status: StatusCode) -> bool {
    status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN
}

/// Percent-encode a query value: only unreserved bytes pass
/// through unchanged.
fn url_encode(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

impl WebClient {
    /// Build a client for `base` on the shared credential. The
    /// base must be a URL; a trailing slash is trimmed.
    pub fn new(base: &str, channel: Arc<WebChannel>) -> Result<WebClient, String> {
        let base = base.trim_end_matches('/').to_string();
        let _: Uri = base
            .parse()
            .map_err(|err| format!("web base {base:?} is not a URL: {err}"))?;
        let client = build_https_client()?;
        Ok(WebClient {
            client,
            base,
            channel,
        })
    }

    /// Build a client from the configuration and the shared
    /// credential. A bad base is logged and yields `None`: the
    /// web channel stays down and the gadget channel keeps
    /// serving.
    pub fn from_config(config: &Config, channel: Arc<WebChannel>) -> Option<WebClient> {
        match WebClient::new(&config.web_api_base, channel) {
            Ok(client) => Some(client),
            Err(err) => {
                log(&format!("web client disabled: {err}"));
                None
            }
        }
    }

    /// Send one request and return the status with the parsed
    /// JSON body. The token is read from the cell at call time;
    /// an empty cell derives on demand, and a 401 re-derives
    /// once and retries once. No token at all is a best-effort
    /// miss (401), never an error. An empty body parses as JSON
    /// null. The token, the request body, and the response body
    /// are never logged.
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), String> {
        let Some(token) = self.channel.ensure_token().await else {
            return Ok((StatusCode::UNAUTHORIZED, Value::Null));
        };
        let (status, parsed) = self
            .call_with_token(&token, method.clone(), path, body.clone())
            .await?;
        if status != StatusCode::UNAUTHORIZED {
            return Ok((status, parsed));
        }
        // The token may have expired: re-derive once, unless a
        // concurrent refresh already swapped it, and retry once.
        let fresh = match self.channel.token() {
            Some(current) if current != token => Some(current),
            _ => match self.channel.derive().await {
                Ok(()) => self.channel.token(),
                Err(err) => {
                    log(&format!("web credential re-derivation failed: {err}"));
                    None
                }
            },
        };
        match fresh {
            Some(fresh) => self.call_with_token(&fresh, method, path, body).await,
            None => Ok((status, parsed)),
        }
    }

    /// One request with an explicit token.
    async fn call_with_token(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), String> {
        let uri: Uri = format!("{}{path}", self.base)
            .parse()
            .map_err(|err| format!("web request URI is invalid: {err}"))?;
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("Authorization", format!("Bearer {token}"));
        if body.is_some() {
            request = request.header("Content-Type", "application/json");
        }
        let bytes = match &body {
            Some(body) => serde_json::to_vec(body)
                .map_err(|err| format!("web request body is not JSON: {err}"))?,
            None => Vec::new(),
        };
        let request = request
            .body(Full::new(Bytes::from(bytes)))
            .map_err(|err| format!("web request build failed: {err}"))?;
        let response = self
            .client
            .request(request)
            .await
            .map_err(|err| format!("web request failed: {err}"))?;
        let status = response.status();
        let raw = response
            .into_body()
            .collect()
            .await
            .map_err(|err| format!("web response read failed: {err}"))?
            .to_bytes();
        let parsed = if raw.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&raw)
                .map_err(|err| format!("web response is not JSON: {err}"))?
        };
        Ok((status, parsed))
    }

    /// Mark a thread seen through the web channel. Returns `true`
    /// when the call succeeded, `false` when the credential lacks
    /// the scope (401/403). Any other failure is an error.
    pub async fn mark_seen(&self, thread_id: &str) -> Result<bool, String> {
        let (status, _) = self
            .call(
                Method::POST,
                &format!("/api/chat/{thread_id}/seen"),
                Some(json!({"thread_id": thread_id})),
            )
            .await?;
        log(&status_line("mark_seen", status));
        if is_miss(status) {
            return Ok(false);
        }
        if !status.is_success() {
            return Err(format!("web mark_seen failed with status {status}"));
        }
        Ok(true)
    }

    /// List the sessions through the web channel. Returns `None`
    /// when the credential lacks the scope (401/403).
    pub async fn sessions_list(&self) -> Result<Option<Value>, String> {
        let (status, body) = self.call(Method::GET, "/api/session/list", None).await?;
        log(&status_line("sessions_list", status));
        if is_miss(status) {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(format!("web sessions_list failed with status {status}"));
        }
        Ok(Some(body))
    }

    /// Fetch the history of a thread through the web channel: the
    /// poll primitive for the web-only chat path. Returns `None`
    /// when the credential lacks the scope (401/403).
    pub async fn history(&self, thread_id: &str) -> Result<Option<Value>, String> {
        let (status, body) = self
            .call(
                Method::GET,
                &format!("/chat/history?thread_id={}", url_encode(thread_id)),
                None,
            )
            .await?;
        log(&status_line("history", status));
        if is_miss(status) {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(format!("web history failed with status {status}"));
        }
        Ok(Some(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use std::convert::Infallible;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    const TEST_TOKEN: &str = "test-web-token";
    const THREAD_ID: &str = "12345678-1234-1234-1234-1234567890ab";

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        path: String,
        authorization: Option<String>,
        body: Vec<u8>,
    }

    /// Serve canned responses on a local port; every request is
    /// recorded. Returns the base URL and the recorded requests.
    async fn start_fake_web(
        status: StatusCode,
        body: Value,
    ) -> (String, Arc<Mutex<Vec<RecordedRequest>>>) {
        start_fake_web_raw(status, serde_json::to_vec(&body).unwrap()).await
    }

    /// Serve canned raw bytes on a local port; every request is
    /// recorded. Returns the base URL and the recorded requests.
    async fn start_fake_web_raw(
        status: StatusCode,
        body: Vec<u8>,
    ) -> (String, Arc<Mutex<Vec<RecordedRequest>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let recorded = recorded.clone();
                let status = status;
                let body = body.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                        let recorded = recorded.clone();
                        let status = status;
                        let body = body.clone();
                        async move {
                            let method = req.method().to_string();
                            let path = req
                                .uri()
                                .path_and_query()
                                .map(|part| part.to_string())
                                .unwrap_or_default();
                            let authorization = req
                                .headers()
                                .get("Authorization")
                                .and_then(|value| value.to_str().ok())
                                .map(str::to_string);
                            let raw = req.into_body().collect().await.unwrap().to_bytes();
                            recorded.lock().unwrap().push(RecordedRequest {
                                method,
                                path,
                                authorization,
                                body: raw.to_vec(),
                            });
                            let response = hyper::Response::builder()
                                .status(status)
                                .header("Content-Type", "application/json")
                                .body(Full::new(Bytes::from(body)))
                                .unwrap();
                            Ok::<_, Infallible>(response)
                        }
                    });
                    let _ = http1::Builder::new().serve_connection(io, service).await;
                });
            }
        });
        (format!("http://{addr}"), requests)
    }

    fn client_for(base: &str) -> WebClient {
        WebClient::new(base, WebChannel::for_test(base, TEST_TOKEN, Some("vm-1"))).unwrap()
    }

    fn recorded(requests: &Arc<Mutex<Vec<RecordedRequest>>>) -> RecordedRequest {
        requests.lock().unwrap().first().unwrap().clone()
    }

    #[tokio::test]
    async fn mark_seen_sends_post_with_bearer_and_body() {
        let (base, requests) = start_fake_web(StatusCode::OK, json!({"ok": true})).await;
        let client = client_for(&base);
        assert!(client.mark_seen(THREAD_ID).await.unwrap());
        let request = recorded(&requests);
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, format!("/api/chat/{THREAD_ID}/seen"));
        assert_eq!(request.authorization, Some(format!("Bearer {TEST_TOKEN}")));
        assert_eq!(
            serde_json::from_slice::<Value>(&request.body).unwrap(),
            json!({"thread_id": THREAD_ID})
        );
    }

    #[tokio::test]
    async fn sessions_list_sends_get_with_bearer() {
        let (base, requests) = start_fake_web(StatusCode::OK, json!({"sessions": []})).await;
        let client = client_for(&base);
        let list = client.sessions_list().await.unwrap();
        assert_eq!(list, Some(json!({"sessions": []})));
        let request = recorded(&requests);
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/api/session/list");
        assert_eq!(request.authorization, Some(format!("Bearer {TEST_TOKEN}")));
        assert!(request.body.is_empty());
    }

    #[tokio::test]
    async fn history_sends_get_with_thread_id() {
        let (base, requests) = start_fake_web(StatusCode::OK, json!({"messages": []})).await;
        let client = client_for(&base);
        let history = client.history(THREAD_ID).await.unwrap();
        assert_eq!(history, Some(json!({"messages": []})));
        let request = recorded(&requests);
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, format!("/chat/history?thread_id={THREAD_ID}"));
        assert_eq!(request.authorization, Some(format!("Bearer {TEST_TOKEN}")));
    }

    #[tokio::test]
    async fn forbidden_returns_miss_not_error() {
        let (base, _) = start_fake_web(StatusCode::FORBIDDEN, json!({"error": "no scope"})).await;
        let client = client_for(&base);
        assert!(!client.mark_seen(THREAD_ID).await.unwrap());
        assert_eq!(client.sessions_list().await.unwrap(), None);
        assert_eq!(client.history(THREAD_ID).await.unwrap(), None);
    }

    #[tokio::test]
    async fn unauthorized_returns_miss_not_error() {
        let (base, _) =
            start_fake_web(StatusCode::UNAUTHORIZED, json!({"error": "no scope"})).await;
        let client = client_for(&base);
        assert!(!client.mark_seen(THREAD_ID).await.unwrap());
        assert_eq!(client.sessions_list().await.unwrap(), None);
        assert_eq!(client.history(THREAD_ID).await.unwrap(), None);
    }

    #[tokio::test]
    async fn other_status_is_an_error() {
        let (base, _) =
            start_fake_web(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": "boom"})).await;
        let client = client_for(&base);
        assert!(client.mark_seen(THREAD_ID).await.is_err());
        assert!(client.sessions_list().await.is_err());
        assert!(client.history(THREAD_ID).await.is_err());
    }

    #[tokio::test]
    async fn call_to_closed_port_is_an_error() {
        let client = client_for("http://127.0.0.1:9");
        assert!(
            client
                .call(Method::GET, "/api/session/list", None)
                .await
                .is_err()
        );
        assert!(client.mark_seen(THREAD_ID).await.is_err());
    }

    #[tokio::test]
    async fn non_json_response_is_an_error() {
        let (base, _) = start_fake_web_raw(StatusCode::OK, b"not json".to_vec()).await;
        let client = client_for(&base);
        assert!(
            client
                .call(Method::GET, "/api/session/list", None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn clone_shares_client() {
        let (base, requests) = start_fake_web(StatusCode::OK, json!({"ok": true})).await;
        let client = client_for(&base).clone();
        assert!(client.mark_seen(THREAD_ID).await.unwrap());
        assert_eq!(recorded(&requests).method, "POST");
    }

    #[tokio::test]
    async fn unauthorized_rederives_and_retries_once() {
        // The first mark_seen answers 401 (expired token); the
        // client re-derives through the fake derivation routes
        // and retries with the fresh token.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_calls = Arc::new(Mutex::new(0usize));
        let counter = seen_calls.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let counter = counter.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                        let counter = counter.clone();
                        async move {
                            let path = req.uri().path().to_string();
                            let _ = req.into_body().collect().await;
                            let (status, body) = match path.as_str() {
                                "/api/auth/check" => {
                                    (StatusCode::OK, json!({"access_token": "access-1"}))
                                }
                                "/api/session" => (StatusCode::OK, json!({"vm_id": "vm-1"})),
                                "/api/hatch/token" => {
                                    (StatusCode::OK, json!({"token": "fresh-token"}))
                                }
                                _ => {
                                    let mut n = counter.lock().unwrap();
                                    *n += 1;
                                    if *n == 1 {
                                        (StatusCode::UNAUTHORIZED, json!({"error": "expired"}))
                                    } else {
                                        (StatusCode::OK, json!({"ok": true}))
                                    }
                                }
                            };
                            let response = hyper::Response::builder()
                                .status(status)
                                .header("Content-Type", "application/json")
                                .body(Full::new(Bytes::from(serde_json::to_vec(&body).unwrap())))
                                .unwrap();
                            Ok::<_, Infallible>(response)
                        }
                    });
                    let _ = http1::Builder::new().serve_connection(io, service).await;
                });
            }
        });
        let base = format!("http://{addr}");
        let client = client_for(&base);
        assert!(client.mark_seen(THREAD_ID).await.unwrap());
        assert_eq!(*seen_calls.lock().unwrap(), 2);
    }

    #[test]
    fn status_line_never_carries_token() {
        assert_eq!(
            status_line("mark_seen", StatusCode::OK),
            "web mark_seen status=200 OK"
        );
        assert_eq!(
            status_line("sessions_list", StatusCode::FORBIDDEN),
            "web sessions_list status=403 Forbidden"
        );
        for line in [
            status_line("mark_seen", StatusCode::OK),
            status_line("history", StatusCode::UNAUTHORIZED),
        ] {
            assert!(!line.contains(TEST_TOKEN));
        }
    }

    #[test]
    fn debug_never_carries_token() {
        let channel = WebChannel::for_test("https://example.test", TEST_TOKEN, Some("vm-1"));
        let client = WebClient::new("https://example.test", channel).unwrap();
        assert!(!format!("{client:?}").contains(TEST_TOKEN));
    }

    #[test]
    fn new_rejects_bad_base() {
        let channel = WebChannel::for_test("https://example.test", TEST_TOKEN, Some("vm-1"));
        assert!(WebClient::new("http://[::1", channel).is_err());
    }

    #[test]
    fn from_config_builds_on_channel() {
        let mut config = Config::test_default();
        config.web_api_base = "http://127.0.0.1:9".to_string();
        let channel = WebChannel::for_test("https://example.test", TEST_TOKEN, Some("vm-1"));
        assert!(WebClient::from_config(&config, channel).is_some());
    }

    #[test]
    fn from_config_with_bad_base_returns_none() {
        let mut config = Config::test_default();
        config.web_api_base = "http://[::1".to_string();
        let channel = WebChannel::for_test("https://example.test", TEST_TOKEN, Some("vm-1"));
        assert!(WebClient::from_config(&config, channel).is_none());
    }

    #[test]
    fn url_encode_cases() {
        assert_eq!(url_encode("abc-123_~."), "abc-123_~.");
        assert_eq!(url_encode("a b/c?d"), "a%20b%2Fc%3Fd");
    }
}
