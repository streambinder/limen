//! The web credential: a self-renewing session cookie.
//!
//! The operator seeds the cookie once through the environment.
//! This module owns it from there: it derives the web token
//! (the hatch token) through `POST /api/auth/check`,
//! `GET /api/session`, and `POST /api/hatch/token`, renews the
//! cookie on the same call (`auth/check` rotates it with a
//! 30-day `Max-Age`), persists the rotated value in the state
//! directory, and re-derives every 12 hours. The derived token
//! lives about 23 hours, so the cadence keeps a valid token
//! with margin and the session alive without operator action.
//!
//! The derivation calls carry browser headers: without them
//! the edge answers 403. The empty body on `auth/check` is
//! part of the contract. The rotation response sets two
//! cookies with the session name, a deletion cookie
//! (`Max-Age=0`, no `Domain`) and the new cookie (`Domain`
//! set), so the jar keys cookies by name, domain, and path
//! and keeps the host-only and domain variants apart.
//!
//! Degradation stays inside the web channel: a rejected
//! cookie or a failed derivation leaves the last derived
//! token in place until it expires, chat keeps working
//! through the gadget channel, and the refresh retries with
//! backoff. The log carries at most the operation, the
//! channel, and the status: never a cookie, token, or VM id
//! value. Exactly one process owns a cookie at a time.

use bytes::Bytes;
use cookie_store::{CookieStore, RawCookie};
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, StatusCode, Uri};
use hyper_rustls::{ConfigBuilderExt, HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde_json::{Value, json};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use url::Url;

use crate::config::{Config, log};

/// The shared HTTPS client type of the web channel.
pub type HttpsClient = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

/// Build the web channel HTTP client: hyper over rustls with
/// native roots, HTTP/1.1. The derivation measurement ran on
/// exactly this stack.
pub fn build_https_client() -> Result<HttpsClient, String> {
    let tls = rustls::ClientConfig::builder()
        .with_native_roots()
        .map_err(|err| format!("cannot load native root certificates: {err}"))?
        .with_no_client_auth();
    let https = HttpsConnectorBuilder::new()
        .with_tls_config(tls)
        .https_or_http()
        .enable_http1()
        .build();
    Ok(Client::builder(TokioExecutor::new()).build(https))
}

/// The browser user agent the derivation calls carry. The
/// edge requires browser headers; the exact version string
/// is part of the measured shape.
const BROWSER_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
AppleWebKit/537.36 (KHTML, like Gecko) Chrome/153.0.0.0 Safari/537.36";

/// The refresh cadence: half the measured token lifetime,
/// far inside the 30-day cookie renewal window.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(12 * 3600);

/// Backoff after a failed derivation, capped at one hour.
const BACKOFF: [Duration; 4] = [
    Duration::from_secs(60),
    Duration::from_secs(300),
    Duration::from_secs(900),
    Duration::from_secs(3600),
];

/// The minimum gap between on-demand derivations triggered by
/// a web operation that finds no token. The scheduled loop
/// is not bound by it.
const ON_DEMAND_MIN_GAP: Duration = Duration::from_secs(60);

/// The persisted cookie state file, inside the state
/// directory beside the pairing data.
const STATE_FILE: &str = "web-cookie-state.json";

/// The cookie jar: the seed cookies plus every rotation the
/// service sets, stored in `cookie_store` jars per RFC 6265.
///
/// Two stores, one for host-only cookies and one for cookies
/// with a `Domain` attribute. `cookie_store` keys both
/// variants under the same domain string, so one store would
/// let the host-only deletion cookie of a rotation expire
/// the domain variant when the headers arrive in the other
/// order. Apart, each variant deletes and replaces only
/// itself, and parsing, expiry, and domain and path matching
/// stay with the crate.
#[derive(Default)]
struct CookieJar {
    host_only: CookieStore,
    domain: CookieStore,
}

impl CookieJar {
    /// Parse the environment seed, `Cookie` header form
    /// (`name=value; name=value`). Seed cookies are host-only
    /// on path `/` for the base host. A malformed seed is a
    /// configuration error; the error never carries the value.
    fn parse_seed(raw: &str, base: &Url) -> Result<CookieJar, String> {
        let mut jar = CookieJar::default();
        let mut count = 0usize;
        for part in raw.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let Some((name, value)) = part.split_once('=') else {
                return Err("SHIM_WEB_COOKIE is not in Cookie header form".to_string());
            };
            let name = name.trim();
            let value = value.trim();
            if name.is_empty() || value.is_empty() {
                return Err("SHIM_WEB_COOKIE is not in Cookie header form".to_string());
            }
            let cookie = RawCookie::build((name.to_string(), value.to_string()))
                .path("/")
                .build();
            jar.host_only
                .insert_raw(&cookie, base)
                .map_err(|_| "SHIM_WEB_COOKIE is not in Cookie header form".to_string())?;
            count += 1;
        }
        if count == 0 {
            return Err("SHIM_WEB_COOKIE is not in Cookie header form".to_string());
        }
        Ok(jar)
    }

    /// Apply one `Set-Cookie` header received from
    /// `request_url`. A deletion cookie (`Max-Age=0` or a past
    /// `Expires`) expires only the exact name, domain, path,
    /// and host-only or domain variant it names. A cookie
    /// whose `Domain` does not match the request host is
    /// ignored. Returns whether the jar changed.
    fn apply_set_cookie(&mut self, header: &str, request_url: &Url) -> bool {
        let first = header.split(';').next().unwrap_or_default().trim();
        let Some((name, _)) = first.split_once('=') else {
            return false;
        };
        if name.trim().is_empty() {
            return false;
        }
        let Ok(cookie) = RawCookie::parse(header) else {
            return false;
        };
        let before = self.entries();
        let store = match cookie.domain() {
            Some(domain) if !domain.trim().trim_start_matches('.').is_empty() => &mut self.domain,
            _ => &mut self.host_only,
        };
        let _ = store.insert_raw(&cookie, request_url);
        self.entries() != before
    }

    /// The `Cookie` header value for a request to
    /// `request_url`: the unexpired cookies of both variants
    /// that domain- and path-match it, host-only first.
    fn header_value(&self, request_url: &Url) -> String {
        self.host_only
            .get_request_values(request_url)
            .chain(self.domain.get_request_values(request_url))
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// The persisted form of every unexpired cookie: name,
    /// domain, path, and value. A host-only cookie persists
    /// with an empty domain and a domain cookie with a
    /// leading dot, the form earlier state files carry.
    fn entries(&self) -> Vec<(String, String, String, String)> {
        let host_only = self.host_only.iter_unexpired().map(|cookie| {
            (
                cookie.name().to_string(),
                String::new(),
                cookie.path.to_string(),
                cookie.value().to_string(),
            )
        });
        let domain = self.domain.iter_unexpired().map(|cookie| {
            (
                cookie.name().to_string(),
                format!(".{}", cookie.domain.as_cow().unwrap_or_default()),
                cookie.path.to_string(),
                cookie.value().to_string(),
            )
        });
        host_only.chain(domain).collect()
    }

    fn to_json(&self) -> Value {
        json!(
            self.entries()
                .iter()
                .map(|(name, domain, path, value)| json!({
                    "name": name,
                    "domain": domain,
                    "path": path,
                    "value": value,
                }))
                .collect::<Vec<_>>()
        )
    }

    /// Rebuild a jar from the persisted form. `None` when an
    /// entry is malformed or its domain does not match the
    /// base host; the caller falls back to the seed.
    fn from_json(raw: &Value, base: &Url) -> Option<CookieJar> {
        let entries = raw.as_array()?;
        let mut jar = CookieJar::default();
        for entry in entries {
            let name = entry.get("name")?.as_str()?;
            let domain = entry.get("domain")?.as_str()?;
            let path = entry.get("path")?.as_str()?;
            let value = entry.get("value")?.as_str()?;
            if name.is_empty() || !path.starts_with('/') {
                return None;
            }
            let mut builder =
                RawCookie::build((name.to_string(), value.to_string())).path(path.to_string());
            let store = if domain.is_empty() {
                &mut jar.host_only
            } else {
                builder = builder.domain(domain.trim_start_matches('.').to_string());
                &mut jar.domain
            };
            store.insert_raw(&builder.build(), base).ok()?;
        }
        if jar.entries().is_empty() {
            return None;
        }
        Some(jar)
    }
}

/// A stable hash of the seed for change detection. FNV-1a:
/// the hash only tells a re-seed apart from the same seed,
/// it protects nothing.
fn seed_hash(seed: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in seed.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Load the persisted jar. The persisted cookie wins while
/// the seed is unchanged; a changed seed resets the state to
/// the new seed; a corrupt or unreadable state falls back to
/// the seed. Startup never blocks on the state file.
fn load_state(path: &Path, seed: &str, seed_jar: CookieJar, base: &Url) -> CookieJar {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return seed_jar;
    };
    let parsed: Result<Value, _> = serde_json::from_str(&raw);
    let Ok(state) = parsed else {
        log("web cookie state unreadable, falling back to the seed");
        return seed_jar;
    };
    if state.get("seed_hash").and_then(Value::as_str) != Some(seed_hash(seed).as_str()) {
        log("web cookie seed changed, resetting the persisted state");
        return seed_jar;
    }
    match state
        .get("cookies")
        .and_then(|raw| CookieJar::from_json(raw, base))
    {
        Some(jar) => jar,
        None => {
            log("web cookie state unreadable, falling back to the seed");
            seed_jar
        }
    }
}

/// Persist the jar beside the seed hash: mode 600, atomic
/// through a temporary file and rename in the same directory.
fn persist_state(path: &Path, seed: &str, jar: &CookieJar) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("web cookie state directory: {err}"))?;
    }
    let state = json!({
        "seed_hash": seed_hash(seed),
        "cookies": jar.to_json(),
    });
    let bytes =
        serde_json::to_vec(&state).map_err(|err| format!("web cookie state is not JSON: {err}"))?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .map_err(|err| format!("web cookie state write: {err}"))?;
        file.write_all(&bytes)
            .map_err(|err| format!("web cookie state write: {err}"))?;
    }
    std::fs::rename(&tmp, path).map_err(|err| format!("web cookie state rename: {err}"))
}

/// The derived credential web operations read at call time.
#[derive(Debug, Clone)]
struct Credential {
    token: String,
    vm_id: Option<String>,
}

/// The web credential owner: the jar, the persisted state,
/// the token cell, and the refresh loop.
pub struct WebChannel {
    client: HttpsClient,
    cookie_base: String,
    seed: String,
    jar: Mutex<CookieJar>,
    state_path: PathBuf,
    credential: RwLock<Option<Credential>>,
    vm_override: Option<String>,
    derive_lock: tokio::sync::Mutex<()>,
    last_attempt: Mutex<Option<Instant>>,
}

impl fmt::Debug for WebChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Credential values never appear in a debug rendering.
        f.debug_struct("WebChannel")
            .field("cookie_base", &self.cookie_base)
            .finish_non_exhaustive()
    }
}

impl WebChannel {
    /// Build the credential owner from the configuration,
    /// `None` when no cookie is configured. A malformed seed
    /// or an unusable base is logged and also yields `None`:
    /// the web channel stays down and chat keeps working.
    pub fn from_config(config: &Config) -> Option<Arc<WebChannel>> {
        let seed = config.web_cookie.clone()?;
        let cookie_base = config.web_cookie_base.trim_end_matches('/').to_string();
        let base_url = match Url::parse(&cookie_base) {
            Ok(url) if url.host_str().is_some() => url,
            Ok(_) => {
                log(&format!(
                    "web channel disabled: web cookie base {cookie_base:?} has no host"
                ));
                return None;
            }
            Err(err) => {
                log(&format!(
                    "web channel disabled: web cookie base {cookie_base:?} is not a URL: {err}"
                ));
                return None;
            }
        };
        let seed_jar = match CookieJar::parse_seed(&seed, &base_url) {
            Ok(jar) => jar,
            Err(err) => {
                log(&format!("web channel disabled: {err}"));
                return None;
            }
        };
        let client = match build_https_client() {
            Ok(client) => client,
            Err(err) => {
                log(&format!("web channel disabled: {err}"));
                return None;
            }
        };
        let state_path = config.state_dir.join(STATE_FILE);
        let jar = load_state(&state_path, &seed, seed_jar, &base_url);
        Some(Arc::new(WebChannel {
            client,
            cookie_base,
            seed,
            jar: Mutex::new(jar),
            state_path,
            credential: RwLock::new(None),
            vm_override: config.vm_id.clone(),
            derive_lock: tokio::sync::Mutex::new(()),
            last_attempt: Mutex::new(None),
        }))
    }

    /// A channel with a preset credential, for tests of the
    /// consumers. The derivation base points at the fake
    /// upstream, so a re-derivation is observable there.
    #[cfg(test)]
    pub fn for_test(cookie_base: &str, token: &str, vm_id: Option<&str>) -> Arc<WebChannel> {
        let base_url = Url::parse(cookie_base.trim_end_matches('/')).unwrap();
        Arc::new(WebChannel {
            client: build_https_client().unwrap(),
            cookie_base: cookie_base.trim_end_matches('/').to_string(),
            jar: Mutex::new(CookieJar::parse_seed("hatch_sess=test-seed", &base_url).unwrap()),
            seed: "hatch_sess=test-seed".to_string(),
            state_path: PathBuf::from("/nonexistent/web-cookie-state.json"),
            credential: RwLock::new(Some(Credential {
                token: token.to_string(),
                vm_id: vm_id.map(str::to_string),
            })),
            vm_override: None,
            derive_lock: tokio::sync::Mutex::new(()),
            last_attempt: Mutex::new(None),
        })
    }

    /// The current derived token, `None` before the first
    /// successful derivation.
    pub fn token(&self) -> Option<String> {
        self.credential
            .read()
            .unwrap()
            .as_ref()
            .map(|held| held.token.clone())
    }

    /// The VM id for the tunnel: the configured override
    /// wins, else the derived id. Never required from the
    /// operator.
    pub fn vm_id(&self) -> Option<String> {
        if let Some(override_id) = &self.vm_override {
            return Some(override_id.clone());
        }
        self.credential
            .read()
            .unwrap()
            .as_ref()
            .and_then(|held| held.vm_id.clone())
    }

    /// One derivation call with the browser headers the edge
    /// requires. Returns the status, the `Set-Cookie`
    /// headers, the parsed JSON body, and the request URL
    /// the cookies match against.
    async fn call(
        &self,
        method: Method,
        path: &str,
        access: Option<&str>,
        body: Option<Value>,
    ) -> Result<(StatusCode, Vec<String>, Value, Url), String> {
        let request_url = Url::parse(&format!("{}{path}", self.cookie_base))
            .map_err(|err| format!("web derivation URI is invalid: {err}"))?;
        let uri: Uri = request_url
            .as_str()
            .parse()
            .map_err(|err| format!("web derivation URI is invalid: {err}"))?;
        let cookie = self.jar.lock().unwrap().header_value(&request_url);
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("User-Agent", BROWSER_UA)
            .header("Referer", format!("{}/", self.cookie_base))
            .header("Origin", &self.cookie_base)
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Dest", "empty")
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("Cookie", cookie);
        if let Some(access) = access {
            request = request.header("Authorization", format!("Bearer {access}"));
        }
        let bytes = match &body {
            Some(body) => serde_json::to_vec(body)
                .map_err(|err| format!("web derivation body is not JSON: {err}"))?,
            None => Vec::new(),
        };
        let request = request
            .body(Full::new(Bytes::from(bytes)))
            .map_err(|err| format!("web derivation request build failed: {err}"))?;
        let response = self
            .client
            .request(request)
            .await
            .map_err(|err| format!("web derivation request failed: {err}"))?;
        let status = response.status();
        let set_cookies = response
            .headers()
            .get_all(hyper::header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok().map(str::to_string))
            .collect();
        let raw = response
            .into_body()
            .collect()
            .await
            .map_err(|err| format!("web derivation response read failed: {err}"))?
            .to_bytes();
        let parsed = if raw.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&raw).unwrap_or(Value::Null)
        };
        Ok((status, set_cookies, parsed, request_url))
    }

    /// Run the derivation chain once: `auth/check` renews
    /// the cookie and returns the access token, the session
    /// resolves the VM id unless the override is set, and
    /// `hatch/token` mints the web token into the cell.
    /// Serialized: concurrent callers queue instead of
    /// rotating against each other.
    pub async fn derive(&self) -> Result<(), String> {
        let _guard = self.derive_lock.lock().await;
        self.derive_locked().await
    }

    /// The derivation chain, with `derive_lock` held.
    async fn derive_locked(&self) -> Result<(), String> {
        *self.last_attempt.lock().unwrap() = Some(Instant::now());
        let (status, set_cookies, body, request_url) = self
            .call(Method::POST, "/api/auth/check", None, None)
            .await?;
        log(&format!("web auth/check status={status}"));
        if !status.is_success() {
            return Err(format!("web auth/check status={status}"));
        }
        let changed = {
            let mut jar = self.jar.lock().unwrap();
            let mut changed = false;
            for header in &set_cookies {
                changed |= jar.apply_set_cookie(header, &request_url);
            }
            if changed && let Err(err) = persist_state(&self.state_path, &self.seed, &jar) {
                log(&format!("web cookie state persist failed: {err}"));
            }
            changed
        };
        if changed {
            log("web cookie rotated and persisted");
        }
        let access = body
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| "web auth/check response has no access token".to_string())?
            .to_string();
        let vm_id = match &self.vm_override {
            Some(override_id) => Some(override_id.clone()),
            None => {
                let (status, _, body, _) = self
                    .call(Method::GET, "/api/session", Some(&access), None)
                    .await?;
                log(&format!("web session status={status}"));
                if !status.is_success() {
                    return Err(format!("web session status={status}"));
                }
                let resolved = ["vm_id", "vmId", "id"]
                    .iter()
                    .find_map(|key| body.get(key).and_then(Value::as_str))
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| "web session response has no VM id".to_string())?;
                Some(resolved.to_string())
            }
        };
        let vm = vm_id.as_deref().unwrap_or_default();
        let payload = json!({
            "vmAddress": format!("wss://{vm}.metaaivm.com/"),
            "vmName": vm,
        });
        let (status, _, body, _) = self
            .call(
                Method::POST,
                "/api/hatch/token",
                Some(&access),
                Some(payload),
            )
            .await?;
        log(&format!("web hatch/token status={status}"));
        if !status.is_success() {
            return Err(format!("web hatch/token status={status}"));
        }
        let token = ["token", "hatch_token", "auth_token"]
            .iter()
            .find_map(|key| body.get(key).and_then(Value::as_str))
            .filter(|token| !token.is_empty())
            .ok_or_else(|| "web hatch/token response has no token".to_string())?
            .to_string();
        *self.credential.write().unwrap() = Some(Credential { token, vm_id });
        log("web credential derived");
        Ok(())
    }

    /// The token for a web operation, deriving on demand when
    /// the cell is empty and the last attempt is not recent.
    /// `None` degrades the operation; chat is untouched.
    pub async fn ensure_token(&self) -> Option<String> {
        if let Some(token) = self.token() {
            return Some(token);
        }
        // Queue behind an in-flight derivation (the startup
        // refresh) instead of missing while it runs.
        let _guard = self.derive_lock.lock().await;
        if let Some(token) = self.token() {
            return Some(token);
        }
        let recent = self
            .last_attempt
            .lock()
            .unwrap()
            .is_some_and(|at| at.elapsed() < ON_DEMAND_MIN_GAP);
        if recent {
            return None;
        }
        if let Err(err) = self.derive_locked().await {
            log(&format!("web credential derivation failed: {err}"));
            return None;
        }
        self.token()
    }

    /// The refresh loop: derive now, then every interval;
    /// failures retry with backoff and degrade only the web
    /// channel. Runs until the process ends.
    pub async fn run_refresh_loop(&self, interval: Duration, backoff: &[Duration]) {
        let mut step = 0usize;
        loop {
            match self.derive().await {
                Ok(()) => {
                    step = 0;
                    tokio::time::sleep(interval).await;
                }
                Err(err) => {
                    log(&format!("web credential refresh failed: {err}"));
                    let wait = backoff.get(step).copied().unwrap_or(interval);
                    step = (step + 1).min(backoff.len().saturating_sub(1));
                    tokio::time::sleep(wait).await;
                }
            }
        }
    }

    /// Spawn the refresh loop on the production cadence.
    pub fn spawn_refresh_loop(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let channel = self.clone();
        tokio::spawn(async move {
            channel.run_refresh_loop(REFRESH_INTERVAL, &BACKOFF).await;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use std::convert::Infallible;
    use tokio::net::TcpListener;

    const SEED: &str = "hatch_sess=seed-value";

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        path: String,
        cookie: Option<String>,
        authorization: Option<String>,
        user_agent: Option<String>,
        sec_fetch_site: Option<String>,
        body: Vec<u8>,
    }

    /// One canned route of the fake derivation upstream.
    #[derive(Clone)]
    struct Route {
        status: StatusCode,
        set_cookies: Vec<String>,
        body: Value,
    }

    fn route(status: StatusCode, body: Value) -> Route {
        Route {
            status,
            set_cookies: Vec::new(),
            body,
        }
    }

    /// Serve the derivation routes on a local port; every
    /// request is recorded. Unknown paths answer 404.
    async fn start_fake_derivation(
        routes: Vec<(&'static str, Route)>,
    ) -> (String, Arc<Mutex<Vec<RecordedRequest>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let routes = Arc::new(routes);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let recorded = recorded.clone();
                let routes = routes.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                        let recorded = recorded.clone();
                        let routes = routes.clone();
                        async move {
                            let header = |name: &str| {
                                req.headers()
                                    .get(name)
                                    .and_then(|value| value.to_str().ok())
                                    .map(str::to_string)
                            };
                            let method = req.method().to_string();
                            let path = req.uri().path().to_string();
                            let cookie = header("Cookie");
                            let authorization = header("Authorization");
                            let user_agent = header("User-Agent");
                            let sec_fetch_site = header("Sec-Fetch-Site");
                            let raw = req.into_body().collect().await.unwrap().to_bytes();
                            recorded.lock().unwrap().push(RecordedRequest {
                                method,
                                path: path.clone(),
                                cookie,
                                authorization,
                                user_agent,
                                sec_fetch_site,
                                body: raw.to_vec(),
                            });
                            let canned = routes
                                .iter()
                                .find(|(route_path, _)| *route_path == path)
                                .map(|(_, route)| route.clone());
                            let mut builder = hyper::Response::builder()
                                .header("Content-Type", "application/json");
                            let (status, body) = match &canned {
                                Some(route) => {
                                    for set_cookie in &route.set_cookies {
                                        builder = builder.header("Set-Cookie", set_cookie);
                                    }
                                    (route.status, serde_json::to_vec(&route.body).unwrap())
                                }
                                None => (StatusCode::NOT_FOUND, b"{}".to_vec()),
                            };
                            let response = builder
                                .status(status)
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

    fn happy_routes() -> Vec<(&'static str, Route)> {
        vec![
            (
                "/api/auth/check",
                route(StatusCode::OK, json!({"access_token": "access-1"})),
            ),
            (
                "/api/session",
                route(StatusCode::OK, json!({"vm_id": "vm-1"})),
            ),
            (
                "/api/hatch/token",
                route(StatusCode::OK, json!({"token": "hatch-1"})),
            ),
        ]
    }

    fn channel_for(base: &str, state_dir: &Path) -> Arc<WebChannel> {
        let mut config = Config::test_default();
        config.web_cookie = Some(SEED.to_string());
        config.web_cookie_base = base.to_string();
        config.state_dir = state_dir.to_path_buf();
        WebChannel::from_config(&config).unwrap()
    }

    fn temp_state_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("limen-webcred-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The generic base of the jar tests: a subdomain, so a
    /// parent `Domain` and the host-only variant differ.
    fn jar_base() -> Url {
        Url::parse("https://app.example.test").unwrap()
    }

    fn jar_url(path: &str) -> Url {
        Url::parse(&format!("https://app.example.test{path}")).unwrap()
    }

    fn seed_jar() -> CookieJar {
        CookieJar::parse_seed(SEED, &jar_base()).unwrap()
    }

    #[test]
    fn jar_parse_seed_cases() {
        let jar = CookieJar::parse_seed("hatch_sess=abc; other=def=ghi", &jar_base()).unwrap();
        assert_eq!(
            jar.header_value(&jar_url("/api/auth/check")),
            "hatch_sess=abc; other=def=ghi"
        );
        for raw in ["", "no-equals", "=value", "name=", " ; "] {
            assert!(
                CookieJar::parse_seed(raw, &jar_base()).is_err(),
                "seed {raw:?} must fail"
            );
        }
    }

    #[test]
    fn jar_rotation_deletion_keys_by_domain() {
        // The measured rotation shape: a deletion cookie with
        // no Domain, then the new cookie with Domain set. The
        // deletion removes the seed variant only.
        let url = jar_url("/api/auth/check");
        let mut jar = seed_jar();
        assert!(jar.apply_set_cookie("hatch_sess=; Max-Age=0; Path=/", &url));
        assert_eq!(jar.header_value(&url), "");
        assert!(jar.apply_set_cookie(
            "hatch_sess=rotated; Max-Age=2592000; Domain=.example.test; Path=/; HttpOnly; Secure",
            &url
        ));
        assert_eq!(jar.header_value(&url), "hatch_sess=rotated");
        // A later deletion of the host-only variant must not
        // erase the domain variant.
        assert!(!jar.apply_set_cookie("hatch_sess=; Max-Age=0; Path=/", &url));
        assert_eq!(jar.header_value(&url), "hatch_sess=rotated");
        // Same value again: no change.
        assert!(!jar.apply_set_cookie(
            "hatch_sess=rotated; Max-Age=2592000; Domain=.example.test; Path=/",
            &url
        ));
        // Malformed headers change nothing.
        assert!(!jar.apply_set_cookie("no-equals", &url));
        assert!(!jar.apply_set_cookie("=value; Max-Age=0", &url));
    }

    #[test]
    fn jar_deletion_variants_do_not_cross() {
        let url = jar_url("/api/auth/check");
        // The new domain cookie first, the host-only deletion
        // after it: the domain variant survives either order.
        let mut jar = seed_jar();
        assert!(jar.apply_set_cookie("hatch_sess=rotated; Domain=.example.test; Path=/", &url));
        assert_eq!(
            jar.header_value(&url),
            "hatch_sess=seed-value; hatch_sess=rotated"
        );
        assert!(jar.apply_set_cookie("hatch_sess=; Max-Age=0; Path=/", &url));
        assert_eq!(jar.header_value(&url), "hatch_sess=rotated");
        // A deletion with Domain set expires the domain
        // variant only; the host-only variant stays.
        let mut jar = seed_jar();
        assert!(jar.apply_set_cookie("hatch_sess=rotated; Domain=.example.test; Path=/", &url));
        assert!(jar.apply_set_cookie("hatch_sess=; Max-Age=0; Domain=.example.test; Path=/", &url));
        assert_eq!(jar.header_value(&url), SEED);
        // A past Expires deletes like Max-Age=0.
        assert!(jar.apply_set_cookie(
            "hatch_sess=; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=/",
            &url
        ));
        assert_eq!(jar.header_value(&url), "");
    }

    #[test]
    fn jar_domain_and_path_matching() {
        let url = jar_url("/api/auth/check");
        let mut jar = seed_jar();
        // A Domain that does not match the request host is
        // ignored, never stored or sent.
        assert!(!jar.apply_set_cookie("other=x; Domain=.other.test; Path=/", &url));
        assert!(!jar.apply_set_cookie("other=x; Domain=sub.app.example.test; Path=/", &url));
        assert_eq!(jar.header_value(&url), SEED);
        // Domain casing does not matter.
        assert!(jar.apply_set_cookie("other=x; Domain=.EXAMPLE.TEST; Path=/", &url));
        assert_eq!(jar.header_value(&url), "hatch_sess=seed-value; other=x");
        assert!(jar.apply_set_cookie("other=; Max-Age=0; Domain=.example.test; Path=/", &url));
        assert_eq!(jar.header_value(&url), SEED);
        // A path-scoped cookie is sent under its path only,
        // and a deletion for another path leaves it alone.
        assert!(jar.apply_set_cookie("scoped=x; Path=/api", &url));
        assert_eq!(
            jar.header_value(&jar_url("/api/session")),
            "hatch_sess=seed-value; scoped=x"
        );
        assert_eq!(jar.header_value(&jar_url("/other")), SEED);
        assert!(!jar.apply_set_cookie("scoped=; Max-Age=0; Path=/", &url));
        assert!(jar.apply_set_cookie("scoped=; Max-Age=0; Path=/api", &url));
        assert_eq!(jar.header_value(&url), SEED);
        // No Path attribute: the default path is the request
        // path's directory, per RFC 6265.
        assert!(jar.apply_set_cookie("scoped=y", &url));
        assert_eq!(
            jar.header_value(&jar_url("/api/auth/refresh")),
            "hatch_sess=seed-value; scoped=y"
        );
        assert_eq!(jar.header_value(&jar_url("/api/session")), SEED);
    }

    #[test]
    fn jar_secure_cookie_needs_a_secure_scheme() {
        let mut jar = seed_jar();
        let url = jar_url("/api/auth/check");
        assert!(jar.apply_set_cookie(
            "hatch_sess=rotated; Domain=.example.test; Path=/; Secure",
            &url
        ));
        assert!(jar.header_value(&url).contains("hatch_sess=rotated"));
        let plain = Url::parse("http://app.example.test/api/auth/check").unwrap();
        assert_eq!(jar.header_value(&plain), SEED);
    }

    #[test]
    fn state_round_trip_and_seed_reset() {
        let dir = temp_state_dir("round-trip");
        let path = dir.join(STATE_FILE);
        let base = jar_base();
        let url = jar_url("/api/auth/check");
        let mut jar = seed_jar();
        jar.apply_set_cookie("hatch_sess=; Max-Age=0; Path=/", &url);
        jar.apply_set_cookie("hatch_sess=rotated; Domain=.example.test; Path=/", &url);
        persist_state(&path, SEED, &jar).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let loaded = load_state(&path, SEED, seed_jar(), &base);
        assert_eq!(loaded.header_value(&url), "hatch_sess=rotated");
        // A changed seed resets to the new seed.
        let reset = load_state(
            &path,
            "hatch_sess=new-seed",
            CookieJar::parse_seed("hatch_sess=new-seed", &base).unwrap(),
            &base,
        );
        assert_eq!(reset.header_value(&url), "hatch_sess=new-seed");
        // Corrupt state falls back to the seed.
        std::fs::write(&path, "not json").unwrap();
        let fallback = load_state(&path, SEED, seed_jar(), &base);
        assert_eq!(fallback.header_value(&url), SEED);
        // Missing state is the seed.
        let missing = load_state(&dir.join("absent.json"), SEED, seed_jar(), &base);
        assert_eq!(missing.header_value(&url), SEED);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_earlier_format_loads_both_variants() {
        // A state file in the form earlier versions wrote:
        // an empty domain for the host-only variant and a
        // leading dot for the domain variant.
        let dir = temp_state_dir("earlier-format");
        let path = dir.join(STATE_FILE);
        let state = json!({
            "seed_hash": seed_hash(SEED),
            "cookies": [
                {"name": "hatch_sess", "domain": "", "path": "/", "value": "seed-value"},
                {"name": "hatch_sess", "domain": ".example.test", "path": "/", "value": "rotated"},
            ],
        });
        std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        let loaded = load_state(&path, SEED, seed_jar(), &jar_base());
        assert_eq!(
            loaded.header_value(&jar_url("/api/auth/check")),
            "hatch_sess=seed-value; hatch_sess=rotated"
        );
        // A persisted domain that does not match the base
        // host falls back to the seed, as corrupt state does.
        let state = json!({
            "seed_hash": seed_hash(SEED),
            "cookies": [
                {"name": "hatch_sess", "domain": ".other.test", "path": "/", "value": "rotated"},
            ],
        });
        std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        let fallback = load_state(&path, SEED, seed_jar(), &jar_base());
        assert_eq!(fallback.header_value(&jar_url("/api/auth/check")), SEED);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn derive_runs_the_full_chain() {
        let (base, requests) = start_fake_derivation(happy_routes()).await;
        let dir = temp_state_dir("derive");
        let channel = channel_for(&base, &dir);
        channel.derive().await.unwrap();
        assert_eq!(channel.token().as_deref(), Some("hatch-1"));
        assert_eq!(channel.vm_id().as_deref(), Some("vm-1"));
        let recorded = requests.lock().unwrap().clone();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0].method, "POST");
        assert_eq!(recorded[0].path, "/api/auth/check");
        assert_eq!(recorded[0].cookie.as_deref(), Some(SEED));
        assert!(recorded[0].body.is_empty(), "auth/check body stays empty");
        assert_eq!(recorded[0].sec_fetch_site.as_deref(), Some("same-origin"));
        assert!(
            recorded[0]
                .user_agent
                .as_deref()
                .is_some_and(|ua| ua.contains("Chrome/"))
        );
        assert_eq!(recorded[1].method, "GET");
        assert_eq!(recorded[1].path, "/api/session");
        assert_eq!(
            recorded[1].authorization.as_deref(),
            Some("Bearer access-1")
        );
        assert_eq!(recorded[2].method, "POST");
        assert_eq!(recorded[2].path, "/api/hatch/token");
        assert_eq!(
            serde_json::from_slice::<Value>(&recorded[2].body).unwrap(),
            json!({"vmAddress": "wss://vm-1.metaaivm.com/", "vmName": "vm-1"})
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn derive_persists_rotation_across_restart() {
        let mut routes = happy_routes();
        routes[0].1.set_cookies = vec![
            "hatch_sess=; Max-Age=0; Path=/".to_string(),
            "hatch_sess=rotated; Max-Age=2592000; Domain=127.0.0.1; Path=/".to_string(),
        ];
        let (base, requests) = start_fake_derivation(routes).await;
        let dir = temp_state_dir("rotation");
        let channel = channel_for(&base, &dir);
        channel.derive().await.unwrap();
        // A fresh channel on the same state dir and seed uses
        // the persisted cookie, not the seed.
        let restarted = channel_for(&base, &dir);
        restarted.derive().await.unwrap();
        let recorded = requests.lock().unwrap().clone();
        let checks: Vec<_> = recorded
            .iter()
            .filter(|req| req.path == "/api/auth/check")
            .collect();
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0].cookie.as_deref(), Some(SEED));
        assert_eq!(checks[1].cookie.as_deref(), Some("hatch_sess=rotated"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn derive_override_skips_session() {
        let (base, requests) = start_fake_derivation(happy_routes()).await;
        let dir = temp_state_dir("override");
        let mut config = Config::test_default();
        config.web_cookie = Some(SEED.to_string());
        config.web_cookie_base = base.clone();
        config.state_dir = dir.clone();
        config.vm_id = Some("vm-override".to_string());
        let channel = WebChannel::from_config(&config).unwrap();
        channel.derive().await.unwrap();
        assert_eq!(channel.vm_id().as_deref(), Some("vm-override"));
        let recorded = requests.lock().unwrap().clone();
        assert!(recorded.iter().all(|req| req.path != "/api/session"));
        let payload = serde_json::from_slice::<Value>(&recorded[1].body).unwrap();
        assert_eq!(payload["vmName"], json!("vm-override"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn derive_rejected_cookie_degrades() {
        let routes = vec![(
            "/api/auth/check",
            route(StatusCode::UNAUTHORIZED, json!({"error": "dead"})),
        )];
        let (base, _) = start_fake_derivation(routes).await;
        let dir = temp_state_dir("rejected");
        let channel = channel_for(&base, &dir);
        let err = channel.derive().await.unwrap_err();
        assert!(err.contains("401"), "status only in the error: {err}");
        assert!(channel.token().is_none());
        assert!(channel.ensure_token().await.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn derive_missing_fields_are_errors() {
        let dir = temp_state_dir("missing");
        let (base, _) =
            start_fake_derivation(vec![("/api/auth/check", route(StatusCode::OK, json!({})))])
                .await;
        let channel = channel_for(&base, &dir);
        assert!(
            channel
                .derive()
                .await
                .unwrap_err()
                .contains("no access token")
        );
        let (base, _) = start_fake_derivation(vec![
            (
                "/api/auth/check",
                route(StatusCode::OK, json!({"access_token": "access-1"})),
            ),
            ("/api/session", route(StatusCode::OK, json!({}))),
        ])
        .await;
        let channel = channel_for(&base, &dir);
        assert!(channel.derive().await.unwrap_err().contains("no VM id"));
        let (base, _) = start_fake_derivation(vec![
            (
                "/api/auth/check",
                route(StatusCode::OK, json!({"access_token": "access-1"})),
            ),
            (
                "/api/session",
                route(StatusCode::OK, json!({"vm_id": "vm-1"})),
            ),
            ("/api/hatch/token", route(StatusCode::OK, json!({}))),
        ])
        .await;
        let channel = channel_for(&base, &dir);
        assert!(channel.derive().await.unwrap_err().contains("no token"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ensure_token_derives_on_demand() {
        let (base, _) = start_fake_derivation(happy_routes()).await;
        let dir = temp_state_dir("on-demand");
        let channel = channel_for(&base, &dir);
        assert_eq!(channel.ensure_token().await.as_deref(), Some("hatch-1"));
        assert_eq!(channel.ensure_token().await.as_deref(), Some("hatch-1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refresh_loop_derives_repeatedly() {
        let (base, requests) = start_fake_derivation(happy_routes()).await;
        let dir = temp_state_dir("loop");
        let channel = channel_for(&base, &dir);
        let runner = channel.clone();
        let handle = tokio::spawn(async move {
            runner
                .run_refresh_loop(Duration::from_millis(10), &[Duration::from_millis(10)])
                .await;
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        handle.abort();
        let checks = requests
            .lock()
            .unwrap()
            .iter()
            .filter(|req| req.path == "/api/auth/check")
            .count();
        assert!(checks >= 2, "loop derived {checks} times");
        assert_eq!(channel.token().as_deref(), Some("hatch-1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refresh_loop_backs_off_on_failure() {
        let routes = vec![(
            "/api/auth/check",
            route(StatusCode::FORBIDDEN, json!({"error": "dead"})),
        )];
        let (base, requests) = start_fake_derivation(routes).await;
        let dir = temp_state_dir("backoff");
        let channel = channel_for(&base, &dir);
        let runner = channel.clone();
        let handle = tokio::spawn(async move {
            runner
                .run_refresh_loop(
                    Duration::from_millis(10),
                    &[Duration::from_millis(30), Duration::from_millis(60)],
                )
                .await;
        });
        tokio::time::sleep(Duration::from_millis(160)).await;
        handle.abort();
        let checks = requests.lock().unwrap().len();
        assert!(checks >= 2, "loop retried {checks} times");
        assert!(channel.token().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_config_gates_on_cookie() {
        let mut config = Config::test_default();
        config.web_cookie = None;
        assert!(WebChannel::from_config(&config).is_none());
        config.web_cookie = Some("malformed".to_string());
        assert!(WebChannel::from_config(&config).is_none());
        config.web_cookie = Some(SEED.to_string());
        config.web_cookie_base = "http://[::1".to_string();
        assert!(WebChannel::from_config(&config).is_none());
        config.web_cookie_base = "file:///tmp".to_string();
        assert!(WebChannel::from_config(&config).is_none());
        config.web_cookie_base = "http://127.0.0.1:9".to_string();
        config.state_dir = temp_state_dir("gate");
        assert!(WebChannel::from_config(&config).is_some());
    }

    #[test]
    fn debug_never_carries_credential() {
        let channel = WebChannel::for_test("https://example.test", "hatch-1", Some("vm-1"));
        let rendered = format!("{channel:?}");
        assert!(!rendered.contains("hatch-1"));
        assert!(!rendered.contains("vm-1"));
        assert!(!rendered.contains("test-seed"));
    }
}
